/**
 * Backend mode: the database, APIs, environments and logs of a Robodev-linked project, for the
 * current workspace's branch.
 *
 * Two things vary independently and the header always shows both:
 *   the branch       its schema is ctx.spec.data, its handlers ctx.spec.api; edits go through useEdit()
 *   the environment  Local (this workspace's own database), its preview, staging, production:
 *                    each with its own rows, applied schema, logs and deploys
 *
 * Address: #/p/<project>/w/<workspace>/backend[/database|apis|environments|logs|settings|backups]
 * Params:  env=<envId or kind>  table=<name>  view=schema|data|migrations  api=<id>  log=<id>  tab=<settings tab>
 */
import { useCallback, useMemo } from 'react';
import { Archive, Code2, Database, GitBranch, Link2, ListTree, Server, Settings as SettingsIcon } from 'lucide-react';
import type { Environment } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { envFor, pendingMigrations } from '@/sim/backend';
import { useSpotlightSource } from '@/shell/api';
import type { SpotlightItem } from '@/shell/api';
import { useHere } from '@/shell/here';
import type { Here } from '@/shell/here';
import { A, go, setParams } from '@/shell/router';
import { Badge, Button, Divider, EmptyState, Pill, Select, StatusDot, cn, toast } from '@/ui';
import type { IconLike, SelectOption } from '@/ui';
import { Apis } from './Apis';
import { Backups } from './Backups';
import type { BE } from './be';
import { DatabaseSection } from './Database';
import { Environments } from './Environments';
import { ENV_TONE, SECTIONS, envAbout, envName, envsOf, pickEnv } from './lib';
import type { Section } from './lib';
import { Logs } from './Logs';
import { Access, Cli, CopyButton, EnvDot } from './parts';
import { hasNoAppRows, runLoadSample } from './Data';
import * as actions from '@/store/actions';
import { Settings } from './Settings';

const LABEL: Record<Section, string> = { database: 'Database', apis: 'APIs', environments: 'Environments', logs: 'Logs', settings: 'Settings', backups: 'Backups' };
const ICON: Record<Section, IconLike> = { database: Database, apis: Code2, environments: Server, logs: ListTree, settings: SettingsIcon, backups: Archive };
/** How the header names the two things that vary, per section. */
const WORDS: Record<Section, [string, string]> = {
  database: ['Schema of', 'Data in'],
  apis: ['Handlers of', 'Calls go to'],
  environments: ['Environments of', 'Looking at'],
  logs: ['Branch', 'Logs of'],
  settings: ['Branch', 'Environment'],
  backups: ['Branch', 'Environment'],
};

export default function BackendMode() {
  const here = useHere();
  return here.project.backend?.linked ? <Linked here={here} /> : <NotLinked here={here} />;
}

function Linked({ here }: { here: Here }) {
  const { project, ctx, me, route } = here;
  const ws = ctx.workspace;
  const envs = useMemo(() => envsOf(project, ws, me), [project, ws, me]);
  const fallback = useMemo(() => envFor(project, ws, me), [project, ws, me]);
  const env = pickEnv(envs, route.params.env, fallback);
  const section: Section = (SECTIONS as string[]).includes(route.sub[0] ?? '') ? (route.sub[0] as Section) : 'database';
  // The address names the environment only when it is not the workspace's own default, so a link without it follows the workspace.
  const envParam = env && env.id !== fallback?.id ? env.id : undefined;
  const to = useCallback<BE['to']>((s, params = {}) => ({ sub: [s], params: { env: envParam, ...params } }), [envParam]);
  const nav = useCallback<BE['nav']>((s, params) => go(to(s, params)), [to]);
  const setEnv = useCallback((id: string) => setParams({ env: id === fallback?.id ? undefined : id, log: undefined }), [fallback?.id]);

  // Cmd K while Backend is on screen: its sections, and what can be done to this workspace's environments right now.
  const { projectId, wsId } = here;
  useSpotlightSource('backend', () => {
    const items: SpotlightItem[] = SECTIONS.map((s) => ({ id: `backend:${s}`, group: 'Go to', title: `Backend: ${LABEL[s]}`, keywords: `backend ${s} ${s === 'database' ? 'schema tables data migrations' : ''}`, run: () => nav(s) }));
    const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
    for (const e of envs) {
      if (!e.writable) continue;
      const pending = pendingMigrations(project, e.id, me).length;
      if (pending) {
        items.push({
          id: `backend:apply:${e.id}`, group: 'Actions', title: `Apply ${pending === 1 ? 'the migration' : `${pending} migrations`} to ${envName(e)}`, keywords: 'apply migrations migrate database', hint: 'Only that database changes',
          run: () => {
            const res = actions.applyMigrations(projectId, e.id);
            toast(res.ok ? `Applied ${res.applied === 1 ? '1 migration' : `${res.applied} migrations`} to ${envName(e)}.` : res.text, { tone: res.ok ? 'ok' : 'warn' });
            nav('database', { view: 'migrations' });
          },
        });
      }
      if (hasNoAppRows(e)) items.push({ id: `backend:seed:${e.id}`, group: 'Actions', title: `Load sample data into ${envName(e)}`, keywords: 'load sample data seed preview rows', hint: 'It has no app rows yet', run: () => runLoadSample({ here, envs, env: e, to, nav, setEnv }, e.id, envName(e)) });
    }
    if (pr?.state === 'open' && !envs.some((e) => e.kind === 'preview')) {
      items.push({
        id: 'backend:preview', group: 'Actions', title: `Create the preview of pull request #${pr.number}`, keywords: 'create preview environment', hint: 'Its migrations applied, no app rows',
        run: () => {
          const res = actions.createPreview(projectId, wsId);
          toast(res.ok ? `Preview pr-${pr.number} created.` : res.text, { tone: res.ok ? 'ok' : 'warn' });
          nav('environments');
        },
      });
    }
    return items;
  }, [envs, project, me, ws, projectId, wsId, nav, to, setEnv, here]);

  if (!env) return <EmptyState icon={Server} title="No environment is running yet" text="Robodev is linked, but this project has no staging or production environment. Deploy it once with robodev deploy." />;

  const local = envs.find((e) => e.kind === 'local');
  const preview = envs.find((e) => e.kind === 'preview');
  const be: BE = { here, envs, env, local, preview, to, nav, setEnv };
  const runs = runsFor(ws, me);
  const pendingLocal = local ? pendingMigrations(project, local.id, me).length : 0;
  const errors = env.logs.filter((l) => (l.status ?? 0) >= 500).length;
  const counts: Partial<Record<Section, { n: number; tone: 'warn' | 'bad' | 'neutral'; title: string }>> = {
    ...(pendingLocal ? { database: { n: pendingLocal, tone: 'warn' as const, title: `${pendingLocal} not applied on Local` } } : {}),
    environments: { n: envs.length, tone: 'neutral', title: 'Environments of this workspace' },
    ...(errors ? { logs: { n: errors, tone: 'bad' as const, title: `${errors} server errors in ${envName(env)}` } } : {}),
  };

  const options: SelectOption[] = [
    ...(local || (runs === 'local' && ws.status !== 'parked') ? [] : [{ value: 'none:local', label: 'Local', icon: <StatusDot hollow />, hint: runs === 'local' ? 'parked' : 'not checked out', disabled: true }]),
    ...envs.map((e: Environment) => ({ value: e.id, label: envName(e), icon: <StatusDot tone={ENV_TONE[e.kind]} />, hint: e.writable ? 'writes allowed' : 'read-only' })),
  ];
  if (!preview && ws.kind !== 'base') options.splice(local ? 1 : 1, 0, { value: 'none:preview', label: 'Preview', icon: <StatusDot hollow />, hint: ws.pr !== undefined ? 'not created' : 'after you share', disabled: true });
  const [branchWord, envWord] = WORDS[section];

  return (
    <div className="flex min-h-0 flex-1">
      <nav aria-label="Backend sections" className="flex w-[184px] shrink-0 flex-col border-r border-line bg-panel">
        <div className="flex flex-col gap-0.5 p-2">
          {SECTIONS.map((s) => {
            const on = s === section;
            const count = counts[s];
            return (
              <A key={s} to={to(s)} aria-current={on ? 'page' : undefined} className={cn('flex h-8 items-center gap-2 rounded-sm px-2 text-sm focus-ring-inset', on ? 'bg-blue-soft font-medium text-ink' : 'text-muted hover:bg-hover hover:text-ink')}>
                {(() => {
                  const Icon = ICON[s] as React.ComponentType<{ className?: string }>;
                  return <Icon className={cn('size-3.5 shrink-0', on && 'text-blue-ink')} aria-hidden />;
                })()}
                <span className="min-w-0 flex-1 truncate">{LABEL[s]}</span>
                {count && <Badge tone={count.tone} title={count.title}>{count.n}</Badge>}
              </A>
            );
          })}
        </div>
        <div data-docked="" className="mt-auto flex flex-col gap-1 border-t border-line p-3 text-xs">
          <div className="flex items-center gap-1.5 font-medium text-ink"><EnvDot kind={env.kind} />{envName(env)}</div>
          <div className="flex items-center gap-1">
            <span className="min-w-0 flex-1 truncate font-mono text-2xs text-muted" title={env.url}>{env.url.replace(/^https?:\/\//, '')}</span>
            <CopyButton text={env.url} label="Copy the address" />
          </div>
          <div className="text-muted">{env.writable ? 'Writes are allowed here.' : 'Read-only from Studio.'}</div>
          <div className="mt-1 truncate text-2xs text-faint" title={`Robodev project ${project.backend.name}`}>Robodev · {project.backend.name}</div>
        </div>
      </nav>

      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header className="flex h-11 shrink-0 items-center gap-2 border-b border-line bg-panel px-4">
          <h1 className="shrink-0 text-base font-semibold text-ink">{LABEL[section]}</h1>
          <Divider vertical className="mx-1.5" />
          <span className="shrink-0 text-xs text-muted">{branchWord}</span>
          <Pill mono icon={GitBranch} maxWidth={300} title={ws.branch}>{ws.branch}</Pill>
          <span className="shrink-0 text-faint" aria-hidden>·</span>
          <span className="shrink-0 text-xs text-muted">{envWord}</span>
          <Select aria-label="Environment" size="sm" value={env.id} onChange={setEnv} options={options} className="w-[150px] shrink-0" />
          <span className="min-w-0 truncate text-xs text-muted">({envAbout(project, env)})</span>
          <span className="flex-1" />
          <Access env={env} />
        </header>
        {section === 'database' && <DatabaseSection be={be} />}
        {section === 'apis' && <Apis be={be} />}
        {section === 'environments' && <Environments be={be} />}
        {section === 'logs' && <Logs be={be} />}
        {section === 'settings' && <Settings be={be} />}
        {section === 'backups' && <Backups be={be} />}
      </div>
    </div>
  );
}

/** The top bar hides Backend for a project that is not linked, so this is only where a stale link lands. */
function NotLinked({ here }: { here: Here }) {
  const { project } = here;
  return (
    <div className="grid min-h-0 flex-1 place-items-center overflow-auto p-6">
      <div className="flex w-[520px] max-w-full flex-col gap-3 rounded-md border border-line bg-panel p-5">
        <span className="flex size-9 items-center justify-center rounded-md border border-line bg-panel-2 text-muted"><Database className="size-4" aria-hidden /></span>
        <h1 className="text-lg font-semibold text-ink">Connect Robodev to see the backend</h1>
        <p className="text-sm text-muted">
          <span className="font-medium text-ink">{project.name}</span> is not linked to a Robodev project. Once it is, Studio shows its database, APIs, environments, logs, settings and backups here, for the branch you are on.
        </p>
        <ul className="flex list-disc flex-col gap-1 pl-5 text-sm text-muted">
          <li>Linking adds <span className="font-mono text-xs text-ink">robodev/.robodev</span> to the repo, nothing else.</li>
          <li>Each workspace gets its own local database, so you can change data and try migrations safely.</li>
          <li>Staging and production stay read-only from Studio.</li>
        </ul>
        <section aria-label="Link a Robodev project" className="mt-1 flex flex-col gap-2 rounded-md border border-line bg-panel-2 p-3">
          <h2 className="text-sm font-semibold text-ink">Link a Robodev project</h2>
          <p className="text-xs text-muted">Run this in <span className="font-mono text-ink">{project.folder}</span>, pick the Robodev project that backs this app, and commit the file it writes. It reaches the team as a branch and a pull request, like any other change.</p>
          <Cli lines={['robodev link']} className="bg-panel" />
          <div>
            <Button variant="primary" icon={Link2} onClick={() => toast('Would run: robodev link', { tone: 'info', description: `In ${project.folder}. Linking is not simulated in this demo.` })}>Link a Robodev project</Button>
          </div>
        </section>
      </div>
    </div>
  );
}
