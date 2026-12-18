/**
 * The workspace switcher: the button in the top bar that says where you are, and the list of
 * every workspace you can see. Choosing one goes there in the mode you are in.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent, ReactNode, RefObject } from 'react';
import {
  ArrowDown, ArrowDownToLine, ArrowUp, ChevronsUpDown, CircleCheck, CircleX, Cloud, CornerDownRight, Ellipsis, Files, GitBranch, GitPullRequest,
  Laptop, Lock, Pause, Play, Plus, Tag as TagIcon, Ticket as TicketIcon, Trash2, Users,
} from 'lucide-react';
import { base } from '@/model/git';
import type { Project, WorkspaceSummary } from '@/model/types';
import { overlaps } from '@/model/workspace';
import { useSummaries, useSummary, useWaiting } from '@/store';
import { Badge, Button, IconButton, Kbd, Menu, Pill, Popover, SearchInput, StatusDot, Tooltip, cn } from '@/ui';
import type { MenuItem, Tone } from '@/ui';
import { shell } from './api';
import { BranchPill } from './BranchPill';
import { notStarted } from './dialogs/UnlockDialog';
import { openDialog, openDrawer } from './dialogs/state';
import * as flows from './flows';
import type { Here } from './here';
import { go } from './router';
import { agentWords, baseName, placeWords, plural, waitingWords } from './words';

const CHECK_TONE: Record<'pass' | 'pending' | 'fail', Tone> = { pass: 'ok', pending: 'warn', fail: 'bad' };
const CHECK_WORDS: Record<'pass' | 'pending' | 'fail', string> = { pass: 'checks pass', pending: 'checks running', fail: 'checks failing' };

// ───────────────────────────── fitting the bar ─────────────────────────────

/** The narrowest a ticket title is shown at, cut with an ellipsis. Below it the title goes. */
const MIN_TITLE = 64;
const width = (el: Element | null | undefined): number => (el ? el.getBoundingClientRect().width : 0);
const shown = (el: Element | null | undefined): el is HTMLElement => !!el && getComputedStyle(el).display !== 'none';
const marginLeft = (el: Element): number => parseFloat(getComputedStyle(el).marginLeft) || 0;

/**
 * How much of the workspace's words the top bar has room for. 0: everything (the title cut with an
 * ellipsis when it must be); 1: no title; 2: no title, and the status words give way to their dots;
 * 3: the words of how far the branch is ahead of or behind base give way too ("5 ahead" → arrow and 5);
 * 4: even that does not fit, and the branch is cut in its middle (narrower than any window the app is
 * made for). The ticket key and the branch never give way before that.
 *
 * The room is measured the same way whatever is shown now (the free space in the bar, plus what the
 * title and the words take now, minus what spills over), so the answer does not flip back and
 * forth. The natural widths come from an unseen copy of the words (`data-ghost`).
 */
function useBarFit(wrapper: RefObject<HTMLDivElement | null>, enabled: boolean): number {
  const [level, setLevel] = useState(0);
  const measure = useCallback(() => {
    const box = wrapper.current;
    const row = box?.closest('[data-topbar-row]');
    const button = box?.querySelector<HTMLElement>('[data-fit-button]');
    if (!enabled || !box || !row || !button) return setLevel(0);
    const slack = Array.from(row.querySelectorAll('[data-bar-spacer]')).reduce((n, s) => n + width(s), 0);
    const style = getComputedStyle(button);
    const gap = parseFloat(style.columnGap) || 0;
    const kids = Array.from(button.children).filter(shown);
    const content = kids.reduce((n, k) => n + width(k), 0) + gap * Math.max(0, kids.length - 1) + (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0) + (parseFloat(style.borderLeftWidth) || 0) + (parseFloat(style.borderRightWidth) || 0);
    const spill = Math.max(0, content - width(button));
    const cut = Math.max(0, width(button.querySelector('[data-branch-whole]')) - width(button.querySelector('[data-branch-box]')));
    const title = button.querySelector('[data-fit="title"]');
    // The words in the switcher button and next to it (ahead and behind): what they take now.
    const words = Array.from(box.querySelectorAll('[data-fit="words"]')).filter((w) => shown(w) && shown(w.parentElement));
    const now = (title ? width(title) + gap : 0) + words.reduce((n, w) => n + width(w) + marginLeft(w), 0);
    const room = slack + now - cut - spill + 1;
    // What the words would take whole: the status words of the items that are on screen, ahead and behind, and the title.
    const items = Array.from(box.querySelectorAll<HTMLElement>('[data-words-of]')).filter(shown);
    const needOf = (list: HTMLElement[]) => list.reduce((n, item) => n + width(box.querySelector(`[data-ghost="${item.dataset.wordsOf}"]`)) + 6, 0);
    const sync = needOf(items.filter((i) => i.dataset.wordsOf === 'sync'));
    const need = sync + needOf(items.filter((i) => i.dataset.wordsOf !== 'sync'));
    const ghostTitle = width(box.querySelector('[data-ghost="title"]'));
    const next = ghostTitle && room >= need + Math.min(ghostTitle, MIN_TITLE) + gap ? 0 : room >= need ? 1 : room >= sync ? 2 : room >= 0 ? 3 : 4;
    setLevel(next);
  }, [wrapper, enabled]);
  // After every render: what is in the bar may have changed (an agent finished, a count appeared).
  useLayoutEffect(measure);
  // And whenever the bar or anything in it changes size (the window, the buttons on the right).
  useEffect(() => {
    const row = wrapper.current?.closest('[data-topbar-row]');
    if (!enabled || !row || typeof ResizeObserver === 'undefined') return;
    const watch = new ResizeObserver(() => measure());
    watch.observe(row);
    for (const s of Array.from(row.querySelectorAll('[data-bar-spacer]'))) watch.observe(s);
    for (const c of Array.from(row.children)) watch.observe(c);
    return () => watch.disconnect();
  }, [wrapper, enabled, measure]);
  return enabled ? level : 0;
}

// ───────────────────────────── the button ─────────────────────────────

/** The words that go with the counts next to the branch: "ahead", "behind", "incoming". */
const syncWords = (sum: WorkspaceSummary): string[] => [sum.ahead > 0 ? 'ahead' : '', sum.behind > 0 ? 'behind' : '', sum.incoming > 0 ? 'incoming' : ''].filter(Boolean);

export function Switcher({ here }: { here: Here }) {
  const [open, setOpen] = useState(false);
  const { project, ctx, me, projectId, wsId } = here;
  const ws = ctx.workspace;
  const sum = useSummary(projectId, wsId);
  const overview = here.mode === 'overview';
  const isBase = ws.kind === 'base';
  const pending = isBase && !!here.ticketKey && ctx.editable.ok === false && ctx.editable.reason === 'not-started';
  const ticket = ctx.ticket;
  const agent = overview ? undefined : agentWords(sum?.agent);
  const place = sum ? placeWords(project, ws, sum.runs) : 'read-only';
  const head = project.commits[base(project).head];
  const PlaceIcon = place === 'local' ? Laptop : place === 'cloud agent' ? Cloud : place === 'parked' ? Pause : place === 'read-only' || place === 'merged' ? Lock : Users;
  const wrapper = useRef<HTMLDivElement | null>(null);
  const fits = !overview && !(isBase && !pending);
  const level = useBarFit(wrapper, fits);

  let label: string;
  let body: ReactNode;
  let ghost: ReactNode = null;
  if (overview) {
    label = 'Workspaces: every branch of this project';
    body = (
      <>
        <GitBranch className="size-3.5 shrink-0 text-muted" aria-hidden />
        <span className="shrink-0">Every branch</span>
        <span className="min-w-0 truncate font-normal text-muted">Overview looks at the whole project</span>
      </>
    );
  } else if (isBase && !pending) {
    label = `Workspace ${ws.branch}, read-only`;
    body = (
      <>
        <Pill icon={GitBranch} mono className="bg-panel">{ws.branch}</Pill>
        <span className="inline-flex shrink-0 items-center gap-1 text-xs font-normal text-muted"><Lock className="size-3" aria-hidden />read-only</span>
        {head && (
          <span className="min-w-0 truncate text-xs font-normal text-muted">
            <span className="font-mono">{head.id}</span> {head.message.split('\n')[0]}
          </span>
        )}
      </>
    );
  } else {
    const key = ticket?.key ?? ws.ticket;
    const title = pending ? (ticket?.title ?? '') : ws.title;
    label = `Workspace ${key ? `${key}: ` : ''}${title}, ${pending ? `not started, on ${ws.branch}` : `on ${ws.branch}`}`;
    const words = level < 2;
    body = (
      <>
        {key && <span className="shrink-0 font-mono text-xs font-normal text-muted">{key}</span>}
        {/* When space is tight the title gives way first (cut, then gone), then the status words. The key and the branch stay whole. */}
        {level === 0 && title && <span data-fit="title" className="min-w-0 shrink truncate">{title}</span>}
        {pending && <span className="shrink-0 text-xs font-normal text-muted">not started ·</span>}
        <BranchPill name={ws.branch} cut={level >= 4} hint={level > 0 && title ? `${key ? `${key} ` : ''}${title} · ${ws.branch}` : ws.branch} />
        {!pending && (
          <span data-words-of="place" title={place === 'local' ? 'On this machine' : place} className={cn('shrink-0 items-center text-xs font-normal', place === 'local' ? 'hidden text-muted min-[1560px]:inline-flex' : 'inline-flex', place === 'parked' ? 'text-warn-ink' : 'text-muted')}>
            <PlaceIcon className="size-3" aria-hidden />
            {words && <span data-fit="words" className="ml-1.5">{place}</span>}
          </span>
        )}
        {agent && (
          <span data-words-of="agent" title={agent.text} className="inline-flex shrink-0 items-center text-xs font-normal text-muted">
            <StatusDot tone={agent.tone} pulse={agent.pulse} label={words ? undefined : agent.text} />
            {words && <span data-fit="words" className="ml-1.5">{agent.short}</span>}
          </span>
        )}
      </>
    );
    // The words at their natural widths, unseen, so the bar knows what would fit (see useBarFit).
    ghost = (
      <span aria-hidden className="pointer-events-none invisible absolute left-0 top-0 flex whitespace-nowrap">
        {title && <span data-ghost="title" className="text-sm font-medium">{title}</span>}
        <span data-ghost="place" className="text-xs">{place}</span>
        {agent && <span data-ghost="agent" className="text-xs">{agent.short}</span>}
        {sum && <span data-ghost="sync" className="text-xs">{syncWords(sum).join(' ')}</span>}
      </span>
    );
  }
  // How far the branch is from base, with words ("5 ahead", "1 behind") while there is room for them.
  const syncWordsShown = level < 3;

  return (
    <div ref={wrapper} className="relative flex min-w-0 shrink items-center gap-1">
      {ghost}
      <Popover
        aria-label="Workspaces"
        padded={false}
        width={540}
        open={open}
        onOpenChange={setOpen}
        trigger={
          // Left-aligned and clipped: in a window too narrow for even the key and the branch, what does not fit goes off the end instead of over its neighbours.
          <Button variant="ghost" aria-label={label} data-fit-button="" className="min-w-0 shrink justify-start gap-2 overflow-hidden px-2">
            {body}
            <ChevronsUpDown className="size-3.5 shrink-0 text-muted" aria-hidden />
          </Button>
        }
      >
        {({ close }) => <Panel here={here} close={close} />}
      </Popover>
      {!overview && sum && sum.unsaved > 0 && (
        <Tooltip content="Show the unsaved changes" placement="bottom">
          <button type="button" aria-label={`${plural(sum.unsaved, 'unsaved change')}: show them`} onClick={() => shell.openChanges(here)} className="inline-flex h-6 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-sm px-1.5 text-xs font-medium text-warn-ink hover:bg-hover">
            <span className="size-1.5 rounded-full bg-warn" aria-hidden />
            {sum.unsaved} unsaved
          </button>
        </Tooltip>
      )}
      {!overview && sum && !isBase && sum.ahead + sum.behind + sum.incoming > 0 && (
        <Tooltip
          placement="bottom"
          content={[sum.ahead ? `${plural(sum.ahead, 'commit')} on this branch that ${project.baseBranch} does not have` : '', sum.behind ? `${project.baseBranch} has ${plural(sum.behind, 'new commit')}` : '', sum.incoming ? `${plural(sum.incoming, 'commit')} pushed by a teammate` : ''].filter(Boolean).join(' · ')}
        >
          <button
            type="button"
            data-words-of="sync"
            aria-label={`${sum.ahead} ahead of ${project.baseBranch}, ${sum.behind} behind${sum.incoming ? `, ${sum.incoming} incoming` : ''}: show the saved changes`}
            onClick={() => openDrawer(here, 'branch')}
            className="inline-flex h-6 shrink-0 items-center gap-2 whitespace-nowrap rounded-sm px-1.5 text-xs text-muted tnum hover:bg-hover hover:text-ink"
          >
            {/* The number and its word (with its space) are one run of text, so a word that gives way takes exactly its own width with it (see useBarFit). */}
            {sum.ahead > 0 && <span className="inline-flex items-center gap-0.5"><ArrowUp className="size-3" aria-hidden /><span>{sum.ahead}{syncWordsShown && <span data-fit="words">{' ahead'}</span>}</span></span>}
            {sum.behind > 0 && <span className="inline-flex items-center gap-0.5 text-warn-ink"><ArrowDown className="size-3" aria-hidden /><span>{sum.behind}{syncWordsShown && <span data-fit="words">{' behind'}</span>}</span></span>}
            {sum.incoming > 0 && <span className="inline-flex items-center gap-0.5 text-blue-ink"><ArrowDownToLine className="size-3" aria-hidden /><span>{sum.incoming}{syncWordsShown && <span data-fit="words">{' incoming'}</span>}</span></span>}
          </button>
        </Tooltip>
      )}
    </div>
  );
}

// ───────────────────────────── the list ─────────────────────────────

interface Row {
  id: string;
  /** The workspace part of the address it goes to. */
  w: string;
  key?: string;
  title: string;
  branch: string;
  sum?: WorkspaceSummary;
  /** What it needs from you (Waiting for you). */
  needs?: string;
  /** A variant, listed under its parent. */
  child?: boolean;
  notStarted?: boolean;
  search: string;
}
interface Group {
  label: string;
  rows: Row[];
  /** How many there are of this kind, when some of them are listed under Waiting for you instead. */
  all?: number;
}

function buildGroups(project: Project, me: string, summaries: WorkspaceSummary[], waiting: ReturnType<typeof useWaiting>): Group[] {
  const live = summaries.filter((s) => s.kind !== 'base' && (s.status === 'active' || s.status === 'parked'));
  const toRow = (s: WorkspaceSummary, extra: Partial<Row> = {}): Row => ({ id: `ws:${s.id}`, w: s.id, key: s.ticket, title: s.title, branch: s.branch, sum: s, child: s.kind === 'variant', search: `${s.ticket ?? ''} ${s.title} ${s.branch}`.toLowerCase(), ...extra });
  const parentOf = (s: WorkspaceSummary) => project.workspaces[s.id]?.parent;
  // A variant sits right under its parent, wherever the parent is listed.
  const withVariants = (list: WorkspaceSummary[], extra: (s: WorkspaceSummary) => Partial<Row> = () => ({})): Row[] =>
    list.filter((s) => s.kind !== 'variant' || !live.some((x) => x.id === parentOf(s))).flatMap((s) => [toRow(s, extra(s)), ...live.filter((v) => v.kind === 'variant' && parentOf(v) === s.id).map((v) => toRow(v))]);

  const needs = new Map<string, string>();
  for (const w of waiting) if (w.workspace) needs.set(w.workspace, waitingWords(w.waiting.kind, w.waiting.text));
  const waitingRows: Row[] = withVariants(live.filter((s) => needs.has(s.id)), (s) => ({ needs: needs.get(s.id) }));
  for (const w of waiting) {
    const t = !w.workspace && w.ticket ? project.tickets[w.ticket] : undefined;
    if (t) waitingRows.push({ id: `t:${t.key}`, w: t.key.toLowerCase(), key: t.key, title: t.title, branch: project.baseBranch, needs: waitingWords(w.waiting.kind, w.waiting.text), notStarted: true, search: `${t.key} ${t.title}`.toLowerCase() });
  }
  const rest = live.filter((s) => !needs.has(s.id));
  const listed = new Set(waitingRows.map((r) => r.id));
  const tickets = notStarted(project, me).filter((t) => !listed.has(`t:${t.key}`));
  const ticketRow = (t: (typeof tickets)[number]): Row => ({ id: `t:${t.key}`, w: t.key.toLowerCase(), key: t.key, title: t.title, branch: project.baseBranch, notStarted: true, search: `${t.key} ${t.title}`.toLowerCase() });
  const main = summaries.find((s) => s.kind === 'base');
  // A place counts every workspace it has, also those listed under Waiting for you ("On this machine 3", two of them above).
  const place = (label: string, of: (s: WorkspaceSummary) => boolean): Group => {
    const all = live.filter(of).length;
    return { label, rows: withVariants(rest.filter(of)), all };
  };
  return [
    { label: 'Waiting for you', rows: waitingRows },
    place('On this machine', (s) => s.runs === 'local' && s.status === 'active'),
    place('Cloud agents', (s) => s.runs === 'cloud' && s.status === 'active'),
    place("Teammates' branches", (s) => s.runs === 'preview' && s.status === 'active'),
    place('Parked', (s) => s.status === 'parked'),
    { label: 'Not started', rows: tickets.filter((t) => t.assignees.includes(me)).map(ticketRow) },
    // Other people's tickets without a branch are found by searching.
    { label: 'Not started, not yours', rows: tickets.filter((t) => !t.assignees.includes(me)).map(ticketRow) },
    { label: project.baseBranch, rows: main ? [toRow(main, { title: 'What is live', search: `${main.branch} main base live read-only` })] : [] },
  ];
}

function Panel({ here, close }: { here: Here; close: () => void }) {
  const { project, me, projectId } = here;
  const summaries = useSummaries(projectId);
  const waiting = useWaiting(projectId);
  const [query, setQuery] = useState('');
  const groups = useMemo(() => {
    const q = query.trim().toLowerCase();
    return buildGroups(project, me, summaries, waiting)
      .map((g) => ({ ...g, rows: q ? g.rows.filter((r) => q.split(/\s+/).every((word) => r.search.includes(word))) : g.label === 'Not started, not yours' ? [] : g.rows }))
      // While searching, a group says what it shows; and a place whose workspaces all wait for you is said in its count above.
      .map((g) => (q ? { ...g, all: undefined } : g))
      .filter((g) => g.rows.length);
  }, [project, me, summaries, waiting, query]);
  const flat = useMemo(() => groups.flatMap((g) => g.rows), [groups]);
  const currentId = here.mode === 'overview' ? undefined : here.ticketKey && here.ctx.workspace.kind === 'base' ? `t:${here.ticketKey}` : `ws:${here.wsId}`;
  const [active, setActive] = useState(-1);
  const list = useRef<HTMLDivElement | null>(null);
  // Start on where you are, so Enter stays and one arrow moves on.
  useEffect(() => {
    setActive(query ? 0 : Math.max(0, flat.findIndex((r) => r.id === currentId)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query]);
  useEffect(() => {
    list.current?.querySelector(`[data-row="${active}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [active]);

  const choose = (row: Row | undefined) => {
    if (!row) return;
    close();
    go({ w: row.w });
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (!flat.length) return;
    if (e.key === 'ArrowDown') { e.preventDefault(); setActive((active + 1) % flat.length); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setActive((active - 1 + flat.length) % flat.length); }
    else if (e.key === 'Home') { e.preventDefault(); setActive(0); }
    else if (e.key === 'End') { e.preventDefault(); setActive(flat.length - 1); }
    else if (e.key === 'Enter') { e.preventDefault(); choose(flat[active]); }
  };

  let index = -1;
  return (
    <div className="flex flex-col" onKeyDown={onKeyDown}>
      <div className="border-b border-line p-2">
        <SearchInput value={query} onValueChange={setQuery} placeholder="Find a workspace, ticket or branch" aria-controls="switcher-list" aria-activedescendant={active >= 0 ? `switcher-row-${active}` : undefined} />
      </div>
      <div ref={list} id="switcher-list" role="listbox" aria-label="Workspaces" className="flex max-h-[min(640px,calc(100vh-140px))] flex-col overflow-y-auto p-1 scroll-thin">
        {groups.map((g) => (
          <div key={g.label} role="group" aria-label={g.label} className="flex flex-col">
            <div className="flex h-6 items-center gap-1.5 px-2 pt-1 text-2xs font-medium text-faint">
              {g.label}
              <span className="tnum">{g.all ?? g.rows.length}</span>
              {g.all !== undefined && g.all > g.rows.length && <span className="font-normal">· {g.all - g.rows.length} under Waiting for you</span>}
            </div>
            {g.rows.map((row) => {
              index++;
              const i = index;
              return <RowView key={row.id} here={here} row={row} index={i} active={i === active} current={row.id === currentId} onHover={() => setActive(i)} onChoose={() => choose(row)} close={close} />;
            })}
          </div>
        ))}
        {flat.length === 0 && <div className="px-3 py-6 text-center text-sm text-muted">Nothing matches "{query}". Try a ticket key, a word of the title or a branch name.</div>}
      </div>
      <div className="flex items-center justify-between gap-3 border-t border-line bg-panel-2 px-2 py-1.5">
        <Button size="sm" variant="ghost" icon={Plus} onClick={() => { close(); openDialog({ kind: 'new-branch', projectId }); }}>New branch without a ticket…</Button>
        <span className="flex items-center gap-1.5 pr-1 text-2xs text-muted">
          <Kbd><ArrowUp className="size-2.5" aria-hidden /></Kbd>
          <Kbd><ArrowDown className="size-2.5" aria-hidden /></Kbd>
          to move
          <Kbd keys="enter" />
          to open
        </span>
      </div>
    </div>
  );
}

function RowView({ here, row, index, active, current, onHover, onChoose, close }: { here: Here; row: Row; index: number; active: boolean; current: boolean; onHover: () => void; onChoose: () => void; close: () => void }) {
  const { project } = here;
  const s = row.sum;
  const isMain = s?.kind === 'base';
  const agent = agentWords(s?.agent);
  const shared = useMemo(() => (s && !isMain ? overlaps(project, s.id) : []), [project, s, isMain]);
  const place = s && !isMain ? placeWords(project, project.workspaces[s.id]!, s.runs) : undefined;
  // "PlanCard.tsx with ACME-149, database.ts with ACME-151 and ACME-163": one line, the app's own files first.
  const sharedWords = useMemo(() => {
    const byFile = new Map<string, string[]>();
    for (const o of shared) for (const f of o.files) byFile.set(f, [...(byFile.get(f) ?? []), project.workspaces[o.workspace]?.ticket ?? project.workspaces[o.workspace]?.title ?? o.workspace]);
    return [...byFile.entries()].sort((a, b) => a[1].length - b[1].length).map(([f, who]) => `${baseName(f)} with ${who.join(' and ')}`).join(', ');
  }, [shared, project]);
  return (
    <div className="relative">
      <div
        role="option"
        id={`switcher-row-${index}`}
        data-row={index}
        aria-selected={current}
        aria-label={`${row.key ? `${row.key} ` : ''}${row.title}`}
        onClick={onChoose}
        onPointerMove={onHover}
        className={cn('flex select-none flex-col gap-0.5 rounded-sm py-1.5 pr-2', row.child ? 'pl-7' : 'pl-2', current ? 'bg-blue-soft' : active && 'bg-hover')}
      >
        <div className={cn('flex items-center gap-2', current && 'pr-7')}>
          {row.child && <CornerDownRight className="-ml-5 size-3.5 shrink-0 text-faint" aria-hidden />}
          {isMain ? <Pill icon={GitBranch} mono className="bg-panel">{row.branch}</Pill> : row.key ? <span className="shrink-0 font-mono text-xs text-muted">{row.key}</span> : <TagIcon className="size-3.5 shrink-0 text-faint" aria-hidden />}
          <span className={cn('min-w-0 flex-1 truncate text-sm', isMain ? 'text-muted' : 'font-medium text-ink')}>{row.title}</span>
          {row.needs ? <Badge tone="warn">{row.needs}</Badge> : agent ? <StatusDot tone={agent.tone} pulse={agent.pulse}>{agent.text}</StatusDot> : null}
          {s?.pr && s.pr.state === 'open' && <Badge tone={CHECK_TONE[s.pr.checks]} icon={GitPullRequest} title={CHECK_WORDS[s.pr.checks]}>#{s.pr.number}</Badge>}
        </div>
        <div className="flex items-center gap-2 text-xs text-muted">
          {!isMain && <span className={cn('min-w-0 truncate font-mono text-2xs', row.notStarted && 'font-sans')}>{row.notStarted ? `not started · ${row.branch}` : row.branch}</span>}
          {isMain && <span className="inline-flex items-center gap-1"><Lock className="size-3" aria-hidden />read-only · your first change starts a branch</span>}
          {place && place !== 'local' && <span className="shrink-0">{place}</span>}
          <span className="flex-1" />
          {s && s.unsaved > 0 && <span className="inline-flex shrink-0 items-center gap-1 font-medium text-warn-ink"><span className="size-1.5 rounded-full bg-warn" aria-hidden />{s.unsaved} unsaved</span>}
          {s && s.incoming > 0 && <span className="inline-flex shrink-0 items-center gap-0.5 text-blue-ink"><ArrowDownToLine className="size-3" aria-hidden />{s.incoming} incoming</span>}
          {s && !isMain && s.ahead > 0 && <span className="inline-flex shrink-0 items-center gap-0.5 tnum" title={`${plural(s.ahead, 'commit')} on this branch that ${project.baseBranch} does not have`}><ArrowUp className="size-3" aria-hidden />{s.ahead} ahead</span>}
          {s && !isMain && s.behind > 0 && <span className="inline-flex shrink-0 items-center gap-0.5 text-warn-ink tnum" title={`${project.baseBranch} has ${plural(s.behind, 'new commit')}`}><ArrowDown className="size-3" aria-hidden />{s.behind} behind</span>}
          {s?.tests && (s.tests.pass > 0 || s.tests.fail > 0) && (
            // A run from before the last change is not this workspace's result any more: it says so, as Test, the board and the drawer do.
            <span className="inline-flex shrink-0 items-center gap-1 tnum" title={s.tests.stale ? 'The last test run, from before the last change: not re-run since' : 'The last test run'}>
              {s.tests.fail > 0 ? <CircleX className={cn('size-3', s.tests.stale ? 'text-faint' : 'text-bad-ink')} aria-hidden /> : <CircleCheck className={cn('size-3', s.tests.stale ? 'text-faint' : 'text-ok-ink')} aria-hidden />}
              <span>
                {s.tests.pass > 0 && <span className={s.tests.stale ? undefined : 'text-ok-ink'}>{s.tests.pass} passed</span>}
                {s.tests.pass > 0 && s.tests.fail > 0 && ', '}
                {s.tests.fail > 0 && <span className={s.tests.stale ? undefined : 'text-bad-ink'}>{s.tests.fail} failed</span>}
                {s.tests.stale && ', not re-run'}
              </span>
            </span>
          )}
        </div>
        {sharedWords && (
          <div className="flex items-center gap-1.5 text-2xs text-warn-ink">
            <Files className="size-3 shrink-0" aria-hidden />
            <span className="truncate">also changes {sharedWords}</span>
          </div>
        )}
      </div>
      {current && <RowMenu here={here} row={row} close={close} />}
    </div>
  );
}

/** What you can do with the workspace you are in, without leaving the switcher. */
function RowMenu({ here, row, close }: { here: Here; row: Row; close: () => void }) {
  const { projectId, project } = here;
  const s = row.sum;
  const where = { projectId, wsId: s?.id ?? here.wsId, ticketKey: row.key };
  const then = (fn: () => void) => () => {
    close();
    fn();
  };
  const items: MenuItem[] = [];
  if (row.notStarted && row.key) items.push({ label: 'Start work…', icon: Play, onSelect: then(() => shell.startWork(projectId, row.key!)) });
  if (s && s.kind !== 'base') {
    const local = s.runs === 'local';
    items.push({ label: 'Show changes', icon: Files, onSelect: then(() => shell.openChanges(where)) });
    if (!local) items.push({ label: 'Open locally', icon: Laptop, onSelect: then(() => void flows.openLocally(where)) });
    if (local && s.status === 'active') items.push({ label: 'Park', icon: Pause, onSelect: then(() => flows.park(where)) });
    if (local && s.status === 'parked') items.push({ label: 'Resume', icon: Play, onSelect: then(() => void flows.resume(where)) });
    if (s.kind === 'scratch') {
      items.push({ type: 'separator' });
      items.push({ label: 'Create a ticket from this', icon: TicketIcon, disabled: !project.board, onSelect: then(() => flows.createTicket(where)) });
      items.push({ label: 'Attach to a ticket…', icon: TagIcon, onSelect: then(() => openDialog({ kind: 'attach', where })) });
    }
    if (local) {
      items.push({ type: 'separator' });
      items.push({ label: 'Discard…', icon: Trash2, danger: true, onSelect: then(() => void flows.discardWorkspace(where)) });
    }
  }
  if (!items.length) return null;
  return (
    <div className="absolute right-1.5 top-1">
      <Menu aria-label="Workspace actions" placement="bottom-end" items={items} trigger={<IconButton label="Workspace actions" icon={Ellipsis} size="sm" tooltip={false} />} />
    </div>
  );
}
