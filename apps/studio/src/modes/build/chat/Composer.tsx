/**
 * The composer: grows with the text, Enter sends, Shift+Enter is a new line, @ picks a file,
 * and the selection another mode reported is offered as a chip. While the agent works, Stop
 * is next to Send: a follow-up sent then waits behind the turn in progress and is listed as
 * queued under the composer until it plays. The chat saves by itself: each agent turn ends in a
 * commit, so nothing is saved from here.
 */
import { useMemo, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import { ArrowUp, AtSign, Clock, FileCode, MousePointerClick, Square, X } from 'lucide-react';
import type { Thread } from '@/model/types';
import { useSelection } from '@/shell/api';
import { useHere } from '@/shell/here';
import { repoFiles } from '@/sim/files';
import { isChatTurn, isPlaying } from '@/sim/world/play';
import * as actions from '@/store/actions';
import { Badge, Button, IconButton, Textarea, cn, toast } from '@/ui';
import { agentLabel } from '../lib';

const AT = /(^|\s)@([\w./-]*)$/;

/**
 * The follow-ups that wait behind the turn in progress, in the order they will play, with the
 * words they were asked in (a follow-up and its message carry the same moment in their ids).
 */
export function queuedOf(thread: Thread | undefined): { id: string; text: string }[] {
  if (!thread || !isPlaying(thread)) return [];
  return thread.script.slice(1).filter(isChatTurn).map((turn) => {
    const at = Number.parseInt(turn.id.split('-')[1] ?? '', 36);
    const asked = thread.messages.find((m) => m.kind === 'user' && m.id === `m-${at}-u`);
    return { id: turn.id, text: asked?.kind === 'user' ? asked.text : (turn.work?.title ?? 'A follow-up') };
  });
}

export function Composer({ thread }: { thread: Thread | undefined }) {
  const { projectId, wsId, ctx } = useHere();
  const [text, setText] = useState('');
  const [files, setFiles] = useState<string[]>([]);
  const [caret, setCaret] = useState(0);
  const [pick, setPick] = useState(0);
  const [withSelection, setWithSelection] = useState(false);
  const selection = useSelection();
  const box = useRef<HTMLTextAreaElement>(null);
  const working = thread?.status === 'working';
  const queued = useMemo(() => queuedOf(thread), [thread]);
  const agent = thread?.agent ?? 'claude-code';

  const all = useMemo(() => repoFiles(ctx.spec), [ctx.spec]);
  const at = AT.exec(text.slice(0, caret));
  const query = at ? at[2]!.toLowerCase() : null;
  const matches = useMemo(() => {
    if (query === null) return [];
    const hit = all.filter((f) => f.toLowerCase().includes(query) && !f.startsWith('.pyro-studio/'));
    // File names first, then paths.
    return hit.sort((a, b) => Number(!a.split('/').pop()!.toLowerCase().includes(query)) - Number(!b.split('/').pop()!.toLowerCase().includes(query))).slice(0, 7);
  }, [all, query]);
  const picking = query !== null && matches.length > 0;

  const choose = (file: string) => {
    const head = text.slice(0, caret).replace(AT, (_, space: string) => `${space}@${file.split('/').pop()} `);
    setText(head + text.slice(caret));
    setFiles((f) => (f.includes(file) ? f : [...f, file]));
    setCaret(head.length);
    setPick(0);
    requestAnimationFrame(() => {
      box.current?.focus();
      box.current?.setSelectionRange(head.length, head.length);
    });
  };
  const send = () => {
    const body = text.trim();
    if (!body) return;
    const context = [...files.map((f) => `file:${f}`), ...(withSelection && selection?.node ? [`node:${selection.node}`] : []), ...(withSelection && selection?.route ? [`route:${selection.route}`] : [])];
    // The agent's answer comes back through the thread: for an edit, a turn that ends in a commit
    // (after the turn in progress, when the agent is busy).
    const res = actions.sendMessage(projectId, wsId, body, context);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    setText('');
    setFiles([]);
    setWithSelection(false);
    setCaret(0);
  };
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (picking) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        setPick((p) => (p + (e.key === 'ArrowDown' ? 1 : matches.length - 1)) % matches.length);
        return;
      }
      if (e.key === 'Enter' || e.key === 'Tab') {
        e.preventDefault();
        choose(matches[Math.min(pick, matches.length - 1)]!);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setCaret(0);
        return;
      }
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      send();
    }
  };
  const startAt = () => {
    const el = box.current;
    const pos = el?.selectionStart ?? text.length;
    const next = `${text.slice(0, pos)}${pos > 0 && !/\s$/.test(text.slice(0, pos)) ? ' ' : ''}@`;
    setText(next + text.slice(pos));
    setCaret(next.length);
    requestAnimationFrame(() => {
      el?.focus();
      el?.setSelectionRange(next.length, next.length);
    });
  };

  return (
    <div data-docked="" className="shrink-0 px-4 pb-3 pt-2">
      <div className="relative mx-auto w-full max-w-[720px]">
        {picking && (
          <ul role="listbox" aria-label="Files" className="absolute bottom-full left-0 z-20 mb-1.5 w-full max-w-[520px] overflow-hidden rounded-md border border-line bg-panel py-1 shadow-pop">
            {matches.map((f, i) => {
              const name = f.split('/').pop()!;
              return (
                <li key={f} role="option" aria-selected={i === pick}>
                  <button type="button" tabIndex={-1} onMouseDown={(e) => e.preventDefault()} onClick={() => choose(f)} onMouseEnter={() => setPick(i)} className={cn('flex h-7 w-full items-center gap-2 px-2.5 text-left text-sm', i === pick && 'bg-blue-soft')}>
                    <FileCode className="size-3.5 shrink-0 text-muted" aria-hidden />
                    <span className="shrink-0 font-mono text-xs text-ink">{name}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-2xs text-faint">{f.slice(0, f.length - name.length - 1)}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
        <div className="rounded-lg border border-line-strong bg-field shadow-raise transition-[border-color,box-shadow] duration-150 focus-within:border-blue field-ring">
          {(files.length > 0 || selection) && (
            <div className="flex flex-wrap items-center gap-1.5 px-3 pt-2.5">
              {selection && (
                <button type="button" aria-pressed={withSelection} onClick={() => setWithSelection(!withSelection)} className={cn('flex h-6 items-center gap-1 rounded-sm border px-1.5 text-xs focus-ring', withSelection ? 'border-blue-line bg-blue-soft text-blue-ink' : 'border-dashed border-line-strong text-muted hover:bg-hover')}>
                  <MousePointerClick className="size-3" aria-hidden />
                  {withSelection ? '' : 'Add selection: '}{selection.label ?? selection.node ?? selection.route}
                </button>
              )}
              {files.map((f) => (
                <span key={f} className="flex h-6 items-center gap-1 rounded-sm border border-line bg-panel-2 pl-1.5 pr-0.5 font-mono text-2xs text-ink" title={f}>
                  <FileCode className="size-3 text-muted" aria-hidden />
                  {f.split('/').pop()}
                  <button type="button" aria-label={`Remove ${f.split('/').pop()}`} onClick={() => setFiles(files.filter((x) => x !== f))} className="flex size-4 items-center justify-center rounded-xs text-muted hover:bg-hover hover:text-ink"><X className="size-3" aria-hidden /></button>
                </span>
              ))}
            </div>
          )}
          <Textarea
            ref={box}
            bare
            autoGrow
            minRows={1}
            maxRows={8}
            aria-label={`Message ${agentLabel(agent)}`}
            placeholder={working ? `${agentLabel(agent)} is working. A message sent now waits for this turn to finish.` : `Message ${agentLabel(agent)}. Type @ to mention a file.`}
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              setCaret(e.target.selectionStart ?? e.target.value.length);
              setPick(0);
            }}
            onSelect={(e) => setCaret(e.currentTarget.selectionStart ?? 0)}
            onKeyDown={onKeyDown}
            className="px-3 pb-1 pt-2.5 text-base leading-[20px]"
          />
          <div className="flex items-center gap-2 px-2 pb-2 pt-1">
            <IconButton label="Mention a file" icon={AtSign} variant="ghost" size="sm" onClick={startAt} />
            <span className="min-w-0 flex-1 truncate text-2xs text-faint">{working ? 'Enter to send next · Shift+Enter for a new line' : 'Enter to send · Shift+Enter for a new line'}</span>
            {working && <Button size="sm" icon={Square} onClick={() => actions.stopAgent(projectId, wsId)}>Stop</Button>}
            <Button size="sm" variant={working ? 'default' : 'primary'} icon={ArrowUp} disabled={!text.trim()} onClick={send}>{working ? 'Send next' : 'Send'}</Button>
          </div>
        </div>
        {queued.length > 0 && (
          <ul aria-label="Queued messages" className="mt-1.5 flex flex-col gap-1 px-1">
            {queued.map((q, i) => (
              <li key={q.id} className="flex items-center gap-1.5 text-xs text-muted">
                <Clock className="size-3.5 shrink-0" aria-hidden />
                <Badge tone="blue">Queued</Badge>
                <span className="min-w-0 flex-1 truncate text-ink" title={q.text}>{q.text}</span>
                <span className="shrink-0 text-faint">{i === 0 ? 'plays when this turn is done' : 'after that'}</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
