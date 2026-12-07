/**
 * A project without a board. Overview is still the whole project: it offers to connect Povio
 * Boards, and lists the work that exists anyway (the base branch and branches without a ticket).
 */
import { useMemo, useState } from 'react';
import { Check, GitBranch, SquareKanban } from 'lucide-react';
import type { Project, ProjectId } from '@/model/types';
import { baseWorkspace } from '@/model/workspace';
import { go } from '@/shell/router';
import { starterBoard } from '@/sim/world/starter';
import { getState, useStudio } from '@/store';
import * as actions from '@/store/actions';
import { Banner, Button, ListRow, SectionTitle, StatusDot, cn, toast } from '@/ui';
import type { Facts } from './facts';
import { StateLine, spaceMarks } from './state';
import { plural } from './words';

interface BoardOption {
  key: string;
  title: string;
  cards: number;
  /** Another project that already reads this board. It can still be picked: a board can serve two projects. */
  linkedTo?: string;
  /** The board Boards suggests: it has this project's name. */
  suggested?: boolean;
}

const GIVES = [
  'Every ticket here, with its Studio state: plan, agent, branch, pull request and tests.',
  'One list of what is waiting for you, across every branch.',
  'Start work from a ticket: the branch is recorded on the card, and the card moves as the work does.',
];

export function ConnectBoards({ project, projectId, facts, me }: { project: Project; projectId: ProjectId; facts: Facts; me: string }) {
  // Accounts are the store's: signing in here is the same sign-in the Projects page shows.
  const signedIn = useStudio((s) => s.accounts.boards.signedIn);
  const projects = useStudio((s) => s.projects);
  // The boards your Povio account can see: the one with this project's name, and the ones other projects here read.
  const options = useMemo<BoardOption[]>(() => {
    const own = starterBoard(project, 0);
    const seen = new Set([own.board.key]);
    const others: BoardOption[] = [];
    for (const p of Object.values(projects)) {
      if (p.id === projectId || !p.board || seen.has(p.board.key)) continue;
      seen.add(p.board.key);
      others.push({ key: p.board.key, title: p.board.title, cards: Object.keys(p.tickets).length, linkedTo: p.name });
    }
    return [{ key: own.board.key, title: own.board.title, cards: Object.keys(own.tickets).length, suggested: true }, ...others];
    // The suggestion depends on the project's name only.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [project.name, projectId, projects]);
  const [picked, setPicked] = useState(options[0]!.key);
  const chosen = options.find((o) => o.key === picked) ?? options[0]!;

  const connect = () => {
    const res = actions.connectBoard(projectId, { key: chosen.key, title: chosen.title });
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    // Say what is really here now: the board the store linked and the tickets it brought.
    const now = getState().projects[projectId];
    const count = Object.keys(now?.tickets ?? {}).length;
    toast(`Connected ${now?.board?.title ?? chosen.title}`, { tone: 'ok', description: count ? `${plural(count, 'ticket')} ${count === 1 ? 'is' : 'are'} here now, each with its Studio state.` : 'It has no cards yet. New ticket adds the first one.' });
  };

  return (
    <div className="min-h-0 flex-1 overflow-y-auto scroll-thin">
      <div className="mx-auto flex w-full max-w-[720px] flex-col gap-4 px-4 py-6">
        <section aria-label="Connect Povio Boards" className="rounded-lg border border-line bg-panel p-5">
          <div className="flex items-start gap-3">
            <span className="flex size-9 shrink-0 items-center justify-center rounded-md border border-line bg-panel-2 text-muted"><SquareKanban className="size-4" aria-hidden /></span>
            <div className="min-w-0 flex-1">
              <h2 className="text-lg font-semibold">Connect Povio Boards</h2>
              <p className="text-muted">{project.name} is not linked to a board yet. Tickets stay on Boards; Studio reads them and moves a card when the work moves.</p>
            </div>
          </div>

          <ul className="mt-4 flex flex-col gap-1.5">
            {GIVES.map((text) => (
              <li key={text} className="flex items-start gap-2">
                <Check className="mt-0.5 size-3.5 shrink-0 text-ok-ink" aria-hidden />
                <span>{text}</span>
              </li>
            ))}
          </ul>

          <div className="mt-5 flex items-center justify-between gap-3">
            <SectionTitle level={3}>Board for this project</SectionTitle>
            {signedIn ? <StatusDot tone="ok">Signed in to Povio Boards</StatusDot> : <StatusDot hollow>Not signed in to Povio Boards</StatusDot>}
          </div>
          {!signedIn && (
            <Banner tone="warn" className="mt-1" action={<Button size="sm" onClick={() => { actions.setAccount('boards', true); toast('Signed in to Povio Boards', { tone: 'ok' }); }}>Sign in</Button>}>
              Sign in to Povio Boards with your Povio account to pick a board.
            </Banner>
          )}
          <div role="radiogroup" aria-label="Board for this project" className="mt-1.5 flex flex-col gap-1.5">
            {options.map((o) => {
              const on = chosen.key === o.key;
              return (
                <button
                  key={o.key}
                  type="button"
                  role="radio"
                  aria-checked={on}
                  aria-label={`${o.title}, ${o.key}, ${plural(o.cards, 'card')}${o.linkedTo ? `, also read by ${o.linkedTo}` : ''}`}
                  onClick={() => setPicked(o.key)}
                  className={cn('flex items-center gap-3 rounded-md border px-3 py-2 text-left transition-colors duration-150', on ? 'border-blue bg-blue-soft shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line hover:border-line-strong')}
                >
                  <span className={cn('flex size-4 shrink-0 items-center justify-center rounded-full border', on ? 'border-blue bg-blue' : 'border-line-strong bg-field')}>{on && <span className="size-1.5 rounded-full bg-on-solid" />}</span>
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate font-medium">{o.title}</span>
                    <span className="text-xs text-muted"><span className="font-mono">{o.key}</span> · {plural(o.cards, 'card')}</span>
                  </span>
                  <span className="shrink-0 text-xs text-muted">{o.suggested ? 'Same name as this project' : o.linkedTo ? `Also read by ${o.linkedTo}` : ''}</span>
                </button>
              );
            })}
          </div>
          {chosen.linkedTo && <p className="mt-1.5 text-xs text-muted">{chosen.linkedTo} reads this board too. Both projects will show the same cards; a card's branch belongs to the project that started it.</p>}

          <div className="mt-5 flex items-center gap-2">
            <Button variant="primary" disabled={!signedIn} onClick={connect}>Connect {chosen.title}</Button>
            <Button variant="ghost" onClick={() => go({ mode: 'design' })}>Continue without Boards</Button>
          </div>
        </section>

        <section aria-label="Work in this project" className="rounded-lg border border-line bg-panel p-3">
          <SectionTitle className="px-2" meta={`${facts.spaces.length + 1}`}>Work in this project</SectionTitle>
          <p className="px-2 pb-1 text-xs text-muted">Branches exist with or without tickets. Open one to design, build and test on it.</p>
          <ListRow
            icon={GitBranch}
            title={<span className="font-mono text-xs">{project.baseBranch}</span>}
            description="The base branch: look, click and test. The first edit starts a branch."
            trailing="Read-only"
            onClick={() => go({ w: baseWorkspace(project).id, mode: 'design' })}
            aria-label={`Open ${project.baseBranch} in Design`}
          />
          {facts.spaces.map((s) => (
            <ListRow
              key={s.ws.id}
              icon={GitBranch}
              title={s.ws.title}
              description={<span className="font-mono text-2xs">{s.ws.branch}</span>}
              trailing={<StateLine marks={spaceMarks(s, project, me)} className="justify-end" />}
              onClick={() => go({ w: s.ws.id, mode: 'design' })}
              aria-label={`Open ${s.ws.title} in Design`}
            />
          ))}
        </section>
      </div>
    </div>
  );
}
