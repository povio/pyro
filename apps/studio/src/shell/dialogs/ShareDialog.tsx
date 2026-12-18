/**
 * Share: opens the pull request. Save has pushed the branch already, so Share only opens the pull
 * request; with unsaved changes it is "Save and share", with the save step inline. Says what
 * happens next (beside the reviewers, so it is in view without scrolling) and shows the most
 * changed screen before and after.
 */
import { useMemo, useState } from 'react';
import { ArrowRight, Check, GitBranch } from 'lucide-react';
import { routesTouched, sharedBody } from '@/model/actions';
import { branchCommits, unpushedCommits, workspaceChanges } from '@/model/git';
import { planOf } from '@/model/plan';
import type { AppSpec, Change, Context, PersonId, Project, RoutePath, Workspace } from '@/model/types';
import { AppFrame } from '@/sim/app/view';
import { useContextFor, useMe, useProject } from '@/store';
import * as actions from '@/store/actions';
import { Avatar, Banner, Button, Dialog, Field, Input, Pill, Textarea, cn, toast } from '@/ui';
import type { Where } from '../api';
import { refusedShare } from '../flows';
import { worldOf } from '../world';
import { firstName, plural } from '../words';
import { ChangePicker, usePicker } from './ChangePicker';
import { saveNow } from './SaveDialog';
import { closeDialog } from './state';

/** The screen this work changes most. Falls back to the first screen on the canvas. */
function mostChangedRoute(spec: AppSpec, changes: Change[], project: Project, ws: Workspace): RoutePath | undefined {
  const tally = new Map<RoutePath, number>();
  const add = (route: RoutePath, weight: number) => tally.set(route, (tally.get(route) ?? 0) + weight);
  for (const c of changes) for (const r of routesTouched(spec, [c])) add(r, c.path[0] === 'tokens' ? 0.2 : c.layer === 'screen' ? 2 : 1);
  for (const r of routesTouched(spec, [], planOf(spec, ws.ticket))) add(r, 0.5);
  const best = [...tally.entries()].sort((a, b) => b[1] - a[1])[0]?.[0];
  return best ?? Object.values(spec.studio.pages)[0]?.frames[0]?.route ?? Object.keys(spec.routes)[0];
}

/** "Build, Unit tests, E2E and Preview deploy". */
const andList = (words: string[]): string => (words.length < 2 ? (words[0] ?? '') : `${words.slice(0, -1).join(', ')} and ${words.at(-1)}`);

const SCALE = 0.255;
function Still({ label, sub, world, route }: { label: string; sub: string; world: { spec: AppSpec; rows: Record<string, any> }; route: RoutePath }) {
  const exists = !!world.spec.routes[route];
  return (
    <figure className="flex min-w-0 flex-1 flex-col gap-1.5">
      <figcaption className="flex items-baseline gap-2 text-xs">
        <span className="font-semibold text-ink">{label}</span>
        <span className="truncate text-muted">{sub}</span>
      </figcaption>
      <div className="overflow-hidden rounded-md border border-line bg-panel-2" style={{ width: 1280 * SCALE + 2, height: 800 * SCALE + 2 }}>
        {exists ? (
          <AppFrame spec={world.spec} rows={world.rows} route={route} viewport="desktop" interactive={false} scale={SCALE} />
        ) : (
          <div className="grid h-full place-items-center text-xs text-muted">This screen does not exist here yet</div>
        )}
      </div>
    </figure>
  );
}

export function ShareDialog({ where }: { where: Where }) {
  const project = useProject(where.projectId);
  const ctx = useContextFor(where.projectId, where.wsId, where.ticketKey);
  const ws = project?.workspaces[where.wsId];
  if (!project || !ws || !ctx) return null;
  return <ShareBody where={where} project={project} ws={ws} ctx={ctx} />;
}

function ShareBody({ where, project, ws, ctx }: { where: Where; project: Project; ws: Workspace; ctx: Context }) {
  const me = useMe();
  const ticket = ws.ticket ? project.tickets[ws.ticket] : undefined;
  const picker = usePicker(ws.working);
  const unsaved = ws.working.length;
  const changes = useMemo(() => workspaceChanges(project, ws), [project, ws]);
  const shown = changes.filter((c) => c.layer !== 'plan');
  const [title, setTitle] = useState(ticket?.title ?? ws.title);
  // Starts as the description the pull request would get anyway (the ticket's line and the changes), for you to edit.
  const [body, setBody] = useState(() => sharedBody(project, where.wsId));
  const others = project.people.filter((x) => x.id !== me);
  const [reviewers, setReviewers] = useState<PersonId[]>(() => (ticket && ticket.reporter !== me ? [ticket.reporter] : []));
  const route = useMemo(() => mostChangedRoute(ctx.spec, changes, project, ws), [ctx.spec, changes, project, ws]);
  const now = useMemo(() => worldOf(project, ctx, me, 'now'), [project, ctx, me]);
  const built = useMemo(() => worldOf(project, ctx, me, 'built'), [project, ctx, me]);
  const checks = useMemo(() => Object.values(project.prs)[0]?.checks.map((c) => c.name) ?? ['Build', 'Unit tests', 'E2E', 'Preview deploy'], [project.prs]);
  // Saved but not on GitHub yet (a save made while a teammate's commits were not pulled): Share pushes those.
  const unpushed = useMemo(() => unpushedCommits(project, ws.branch).length, [project, ws.branch]);
  const nothing = !unsaved && !branchCommits(project, ws.branch).length;
  const saving = unsaved > 0;
  const blocked = nothing || (saving && !picker.picked.length) || !title.trim();

  const share = () => {
    if (blocked) return;
    if (saving && !saveNow(where, project, ws, picker.message, picker.ids, true)) return;
    // The description goes along as written: the pull request keeps what you typed here.
    const res = actions.share(where.projectId, where.wsId, { reviewers, title: title.trim(), body });
    if (!res.ok) {
      // The save went through; only the share was refused.
      if (res.reason === 'unsaved') return void toast('Saved the picked changes. Save or discard the rest to share.', { tone: 'warn' });
      closeDialog();
      return void refusedShare(where, res.text, res.reason);
    }
    closeDialog(true);
    const follow = [project.backend.linked ? 'Its preview environment is being created' : '', ticket ? `${ticket.key} moved to Review` : ''].filter(Boolean).join('. ');
    toast(`Shared as pull request #${res.pr}`, { tone: 'ok', description: follow ? `${follow}.` : undefined });
  };

  return (
    <Dialog
      open
      size="lg"
      onClose={() => closeDialog()}
      title={saving ? 'Save and share' : 'Share for review'}
      description={
        <span className="flex flex-wrap items-center gap-1.5">
          Opens a pull request from
          <Pill icon={GitBranch} mono>{ws.branch}</Pill>
          <ArrowRight className="size-3.5 text-muted" aria-hidden />
          <Pill icon={GitBranch} mono>{project.baseBranch}</Pill>
        </span>
      }
      footerStart={nothing ? 'Nothing is saved on this branch yet.' : `${plural(shown.length, 'change')} against ${project.baseBranch}`}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" disabled={blocked} onClick={share}>{saving ? 'Save and share' : 'Share'}</Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        {saving && (
          <section aria-label="Save first" className="flex flex-col gap-2">
            <Banner tone="info">{plural(unsaved, 'unsaved change')} {unsaved === 1 ? 'is' : 'are'} saved on this branch and pushed first.</Banner>
            <ChangePicker working={ws.working} picker={picker} me={me} />
            <Field label="Save message">
              <Textarea autoGrow minRows={1} maxRows={5} value={picker.message} onValueChange={picker.setMessage} />
            </Field>
          </section>
        )}
        <div className="grid grid-cols-[1fr_232px] gap-4">
          <div className="flex flex-col gap-3">
            <Field label="Title">
              <Input value={title} onValueChange={setTitle} data-autofocus="" />
            </Field>
            {/* As tall as the reviewers and "What happens" beside it, so the two columns end together. */}
            <Field label="Description">
              <Textarea autoGrow minRows={10} maxRows={12} value={body} onValueChange={setBody} />
            </Field>
          </div>
          <div className="flex flex-col gap-3">
            <div className="flex flex-col gap-1">
              <span className="text-xs font-medium text-muted">Reviewers</span>
              <div role="group" aria-label="Reviewers" className="flex flex-col gap-0.5">
                {others.map((x) => {
                  const on = reviewers.includes(x.id);
                  return (
                    <button
                      key={x.id}
                      type="button"
                      role="checkbox"
                      aria-checked={on}
                      onClick={() => setReviewers(on ? reviewers.filter((r) => r !== x.id) : [...reviewers, x.id])}
                      className={cn('flex h-8 items-center gap-2 rounded-sm border px-2 text-left text-sm focus-ring-inset', on ? 'border-blue-line bg-blue-soft' : 'border-transparent hover:bg-hover')}
                    >
                      <Avatar name={x.name} color={x.color} size="sm" />
                      <span className="min-w-0 flex-1 truncate">{x.name}</span>
                      <span className="text-xs text-muted">{x.role}</span>
                      <Check className={cn('size-3.5 shrink-0 text-blue-ink', !on && 'invisible')} aria-hidden />
                    </button>
                  );
                })}
              </div>
            </div>
            <section aria-label="What happens" className="flex flex-col gap-1.5 rounded-md border border-line bg-panel-2 px-2.5 py-2 text-xs">
              <span className="font-semibold text-ink">What happens</span>
              <ul className="flex list-disc flex-col gap-1 pl-3.5 leading-[17px] text-muted marker:text-faint">
                {/* Save pushes, so the branch is on GitHub already: Share only opens the pull request. */}
                {saving ? (
                  <li>{plural(unsaved, 'unsaved change')} {unsaved === 1 ? 'is' : 'are'} saved and pushed first.</li>
                ) : unpushed > 0 ? (
                  <li>{plural(unpushed, 'saved change')} not on GitHub yet {unpushed === 1 ? 'is' : 'are'} pushed first.</li>
                ) : null}
                <li>A pull request to {project.baseBranch} is opened.</li>
                <li>Checks run: {andList(checks)}.</li>
                {project.backend.linked && <li>A preview environment is created.</li>}
                {ticket && <li>{ticket.key} moves to Review.</li>}
                {reviewers.length > 0 && <li>{andList(reviewers.map((r) => firstName(project, r)))} {reviewers.length === 1 ? 'is' : 'are'} asked to review.</li>}
              </ul>
            </section>
          </div>
        </div>
        {route && (
          <section aria-label="Before and after" className="flex flex-col gap-2">
            <div className="flex gap-4">
              <Still label="Before" sub={`${project.baseBranch} · ${now.spec.routes[route]?.title ?? route}`} world={now} route={route} />
              <Still label="After" sub={`this branch · ${built.spec.routes[route]?.title ?? route}`} world={built} route={route} />
            </div>
            <p className="text-xs text-muted">
              <span className="font-mono">{route}</span> is the screen this work changes most. Captures of every changed screen go on the pull request.
            </p>
          </section>
        )}
      </div>
    </Dialog>
  );
}
