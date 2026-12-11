/**
 * Environments: one card per environment that exists for this workspace. Local is this workspace's
 * own; the preview belongs to this branch's pull request; staging and production are the same
 * from every workspace and are changed only by a deploy.
 */
import { DatabaseZap, Eye, ListTree, Rocket, Rows3, Share2, Sprout, Trash2 } from 'lucide-react';
import { authorName } from '@/model/actions';
import { branchCommits } from '@/model/git';
import type { Deploy, Environment } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { pendingMigrations } from '@/sim/backend';
import { shell } from '@/shell/api';
import * as actions from '@/store/actions';
import { Badge, Button, Tag, cn, confirm, toast } from '@/ui';
import type { Tone } from '@/ui';
import type { BE } from './be';
import { hasNoAppRows, runLoadSample } from './Data';
import { deployPlan, envCli, envCommit, envName, plural, short, when } from './lib';
import type { DeployPlan } from './lib';
import { Access, Cli, CopyButton, Disclosure, EnvDot, Mono, Page } from './parts';

const STATUS: Record<Environment['status'], { tone: Tone; text: string }> = { running: { tone: 'ok', text: 'Running' }, stopped: { tone: 'neutral', text: 'Stopped' }, deploying: { tone: 'blue', text: 'Deploying' } };
const DEPLOY_TONE: Record<Deploy['status'], Tone> = { live: 'ok', building: 'blue', failed: 'bad', replaced: 'neutral' };

export function Environments({ be }: { be: BE }) {
  const { here, envs, local, preview } = be;
  const { ctx, project, projectId, wsId, me } = here;
  const ws = ctx.workspace;
  const runs = runsFor(ws, me);
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  const saved = branchCommits(project, ws.branch).length;
  return (
    <Page>
      <p className="text-sm text-muted">
        {plural(envs.length, 'environment')} for <Mono className="text-ink">{ws.branch}</Mono>. {ownWords(!!local, !!preview)}Staging and production are the same from every workspace: they change only by a deploy.
      </p>
      <div className="grid grid-cols-2 items-start gap-3">
        {/* Every workspace you have checked out has a local database, main included. It is missing only while the workspace is parked, or when the branch is not on your machine. */}
        {local ? <EnvCard be={be} env={local} /> : runs !== 'local' ? (
          <Missing
            name="Local"
            text="You are looking at this branch as GitHub has it, so there is no local database. Open it locally to get your own running app and database."
            cli={[`git worktree add ../${ws.branch.split('/').pop()} ${ws.branch}`, 'robodev dev']}
            action={<Button size="sm" variant="primary" onClick={() => { const res = actions.openLocally(projectId, wsId); toast(res.ok ? `Opened locally. ${ws.branch} has its own database now.` : res.text, { tone: res.ok ? 'ok' : 'warn' }); }}>Open locally</Button>}
          />
        ) : ws.status === 'parked' ? (
          <Missing
            name="Local"
            text="This workspace is parked: its worktree, its running app and its local database are freed. Resuming creates the database again with this branch's migrations applied."
            cli={['robodev dev']}
            action={<Button size="sm" variant="primary" onClick={() => { const ok = actions.resume(projectId, wsId); toast(ok ? `Resumed. ${ws.branch} has its local database back.` : 'This workspace cannot be resumed.', { tone: ok ? 'ok' : 'warn' }); }}>Resume</Button>}
          />
        ) : null}
        {preview ? <EnvCard be={be} env={preview} /> : ws.kind !== 'base' ? (
          <Missing
            name="Preview"
            text={pr?.state === 'open' ? `Pull request #${pr.number} has no preview right now. Creating one deploys what GitHub has of this branch, with its migrations applied and no app rows.` : saved ? 'This branch has no pull request yet. Sharing it opens one, and Robodev creates its preview: the tables and the sign-in users, this branch\'s migrations applied, no app rows.' : 'Nothing is saved on this branch yet. A preview is created when the branch is shared.'}
            cli={pr ? [`robodev env create pr-${pr.number}`] : ['robodev env create pr-<number>']}
            action={
              pr?.state === 'open' ? <Button size="sm" variant="primary" onClick={() => { const res = actions.createPreview(projectId, wsId); toast(res.ok ? 'Preview created.' : res.text, { tone: res.ok ? 'ok' : 'warn' }); }}>Create preview</Button>
              : <Button size="sm" variant="primary" icon={Share2} disabled={!saved || runs !== 'local'} onClick={() => shell.share(here)}>Share to create a preview</Button>
            }
          />
        ) : null}
        {envs.filter((e) => e.kind === 'staging' || e.kind === 'production').map((e) => <EnvCard key={e.id} be={be} env={e} />)}
      </div>
    </Page>
  );
}

/** What belongs to this branch alone, said only of what exists: Local, the preview, both or neither. */
function ownWords(local: boolean, preview: boolean): string {
  if (local && preview) return 'Local and the preview belong to this branch and can be written to. ';
  if (local) return 'Local belongs to this branch and can be written to. ';
  if (preview) return 'The preview belongs to this branch and can be written to. ';
  return '';
}

function Missing({ name, text, cli, action }: { name: string; text: string; cli: string[]; action: React.ReactNode }) {
  return (
    <section aria-label={name} className="flex flex-col gap-2.5 rounded-md border border-dashed border-line-strong p-3">
      <div className="flex h-6 items-center gap-2">
        <span className="size-2 rounded-full border-[1.5px] border-faint" aria-hidden />
        <h3 className="text-sm font-semibold text-ink">{name}</h3>
        <Badge>does not exist</Badge>
      </div>
      <p className="text-sm text-muted">{text}</p>
      <Cli lines={cli} />
      <div className="mt-auto flex items-center gap-1.5">{action}</div>
    </section>
  );
}

/** What a deploy will change, shown before it happens. */
function DeployBody({ env, plan, base }: { env: Environment; plan: DeployPlan; base: string }) {
  return (
    <div className="flex flex-col gap-2.5 text-sm">
      <p>{envName(env)} runs <Mono className="text-ink">{short(env.commit)}</Mono> now. It will run <Mono className="text-ink">{short(plan.commit)}</Mono>, {plan.from}.</p>
      <div>
        <div className="mb-1 text-xs font-medium text-ink">{plural(plan.commits.length, 'commit')} it brings</div>
        <ul className="flex flex-col gap-0.5">
          {plan.commits.map((c) => <li key={c.id} className="flex items-baseline gap-2"><Mono className="text-muted">{short(c.id)}</Mono><span className="min-w-0 flex-1 truncate text-ink">{c.message}</span></li>)}
        </ul>
      </div>
      <div>
        <div className="mb-1 text-xs font-medium text-ink">{plan.migrations.length ? `${plural(plan.migrations.length, 'migration')} that will run on its database` : 'No migrations: its database stays as it is'}</div>
        <ul className="flex flex-col gap-0.5">
          {plan.migrations.map((m) => (
            <li key={m.id} className="flex flex-col">
              <span className={m.destructive ? 'font-medium text-bad-ink' : 'text-ink'}>{m.title}{m.destructive ? ' (loses data)' : ''}</span>
              {m.warnings.map((w) => <span key={w} className="text-xs text-warn-ink">{w}</span>)}
            </li>
          ))}
        </ul>
      </div>
      {env.kind === 'production' ? <p className="text-bad-ink">This changes what real users see.</p> : env.kind === 'staging' ? <p>Staging is shared: everyone on {base} sees it.</p> : null}
    </div>
  );
}

function EnvCard({ be, env }: { be: BE; env: Environment }) {
  const { here } = be;
  const { project, projectId, wsId, me } = here;
  const pending = pendingMigrations(project, env.id, me);
  const live = [...env.deploys].reverse().find((d) => d.status === 'live') ?? env.deploys.at(-1);
  const plan = deployPlan(project, env);
  const looking = be.env.id === env.id;
  const commit = project.commits[env.commit];
  const status = STATUS[env.status];
  const name = envName(env);
  // The button and the confirm say the same words, and name the environment: there is no plain "Deploy".
  const deployLabel = `Deploy to ${env.name}`;

  const deploy = async () => {
    const ok = await confirm({ title: `Deploy to ${name}?`, body: <DeployBody env={env} plan={plan} base={project.baseBranch} />, confirmLabel: deployLabel, tone: env.kind === 'production' ? 'danger' : 'default' });
    if (!ok) return;
    const res = actions.deploy(projectId, env.id);
    toast(res.ok ? `${name} now runs ${short(res.commit)}.` : res.text, { tone: res.ok ? 'ok' : 'warn' });
  };
  const remove = async () => {
    const ok = await confirm({ title: `Delete the preview ${env.name}?`, body: `Its database, its rows and its logs are gone for good. The pull request and the branch are not touched. A new preview can be created again, without app rows.`, confirmLabel: 'Delete preview', tone: 'danger' });
    if (ok && actions.deletePreview(projectId, wsId)) toast(`Deleted the preview ${env.name}.`, { tone: 'ok' });
  };
  const apply = () => {
    const res = actions.applyMigrations(projectId, env.id);
    toast(res.ok ? `Applied ${plural(res.applied, 'migration')} to ${name}.` : res.text, { tone: res.ok ? 'ok' : 'warn' });
  };

  const rows: [string, React.ReactNode][] = [
    ['Address', <span key="u" className="flex min-w-0 items-center gap-1"><Mono className="min-w-0 truncate text-blue-ink">{env.url}</Mono><CopyButton text={env.url} label={`Copy the address of ${name}`} /></span>],
    ['Branch', <span key="b" className="flex min-w-0 items-baseline gap-1.5"><Mono className="shrink-0 text-ink">{env.branch}</Mono><span className="shrink-0 text-xs text-muted">at</span><Mono className="shrink-0 text-ink">{short(envCommit(project, env))}</Mono><span className="min-w-0 truncate text-xs text-muted">{env.kind === 'local' ? 'follows your worktree' : commit?.message}</span></span>],
    ['Data', <span key="d" className="flex items-center gap-2"><Access env={env} /><span className="truncate text-xs text-muted">{env.kind === 'local' ? 'its own rows, yours only' : env.kind === 'preview' ? (hasNoAppRows(env) ? 'no app rows yet' : 'its own rows') : env.kind === 'production' ? 'changed only by the app' : 'changed only by a deploy'}</span></span>],
    ['Deployed', env.kind === 'local' ? <span key="l" className="text-muted">Runs from your worktree, not deployed. Database created {when(env.createdAt)}.</span> : live ? <span key="p">{when(live.at)} <span className="text-muted">by {authorName(project, live.by)}</span></span> : <span key="n" className="text-muted">never</span>],
    ...(env.expiresAt ? [['Expires', <span key="e">{when(env.expiresAt)} <span className="text-muted">Robodev removes it then</span></span>] as [string, React.ReactNode]] : []),
    ['Migrations', pending.length ? <button key="m" type="button" onClick={() => be.nav('database', { view: 'migrations', env: env.id })} className="font-medium text-warn-ink hover:underline">{plural(pending.length, 'migration')} not applied</button> : <span key="m0" className="text-muted">none pending</span>],
  ];

  return (
    <section aria-label={name} className={cn('flex min-w-0 flex-col gap-2.5 rounded-md border bg-panel p-3', looking ? 'border-blue shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line')}>
      <div className="flex h-6 items-center gap-2">
        <EnvDot kind={env.kind} />
        <h3 className="text-sm font-semibold text-ink">{name}</h3>
        {env.kind === 'local' && <Tag>this workspace</Tag>}
        {env.kind === 'preview' && env.pr !== undefined && <Tag>pull request #{env.pr}</Tag>}
        <span className="flex-1" />
        <Badge tone={status.tone} dot>{status.text}</Badge>
        {looking ? <Badge tone="blue" icon={Eye}>looking at</Badge> : <Button size="sm" variant="ghost" onClick={() => be.setEnv(env.id)}>Look at this</Button>}
      </div>
      <dl className="flex flex-col gap-1.5">
        {rows.map(([label, value]) => (
          <div key={label} className="flex min-w-0 items-baseline gap-3">
            <dt className="w-[76px] shrink-0 text-xs text-muted">{label}</dt>
            <dd className="min-w-0 flex-1 text-sm text-ink">{value}</dd>
          </div>
        ))}
      </dl>
      <Cli lines={envCli(env)} />
      <div className="flex flex-wrap items-center gap-1.5">
        {env.writable && pending.length > 0 && <Button size="sm" variant="primary" icon={DatabaseZap} onClick={apply}>Apply {plural(pending.length, 'migration')}</Button>}
        {env.kind === 'preview' && hasNoAppRows(env) && <Button size="sm" variant="primary" icon={Sprout} onClick={() => runLoadSample(be, env.id, name)}>Load sample data</Button>}
        {env.kind !== 'local' && (plan.upToDate ? <span className="inline-flex h-6 items-center rounded-sm border border-line bg-panel-2 px-2 text-xs text-muted">Up to date with {plan.source}</span> : <Button size="sm" variant={env.kind === 'staging' ? 'primary' : 'default'} icon={Rocket} onClick={deploy}>{deployLabel}</Button>)}
        <Button size="sm" icon={ListTree} onClick={() => be.nav('logs', { env: env.id })}>Logs</Button>
        <Button size="sm" icon={Rows3} onClick={() => be.nav('database', { view: 'data', env: env.id })}>Data</Button>
        {env.kind === 'preview' && <><span className="flex-1" /><Button size="sm" variant="ghost" icon={Trash2} className="text-bad-ink" onClick={remove}>Delete preview</Button></>}
      </div>
      {env.deploys.length > 0 && (
        <Disclosure title="Deploy history" meta={plural(env.deploys.length, 'deploy')}>
          <ul className="flex flex-col rounded-sm border border-line">
            {[...env.deploys].reverse().map((d, i) => (
              <li key={d.id} className={cn('flex h-7 items-center gap-2 px-2 text-xs', i > 0 && 'border-t border-line')}>
                <Badge tone={DEPLOY_TONE[d.status]} className="w-[62px]">{d.status}</Badge>
                <Mono className="shrink-0 text-ink">{short(d.commit)}</Mono>
                <span className="min-w-0 flex-1 truncate text-muted">{project.commits[d.commit]?.message}</span>
                <span className="shrink-0 text-muted">{when(d.at)} · {authorName(project, d.by)}</span>
              </li>
            ))}
          </ul>
        </Disclosure>
      )}
    </section>
  );
}
