/**
 * Database · Migrations: the schema changes this branch has that base does not, and for each
 * environment whether they are there. Local when you apply them, the preview when the pull request
 * is opened, staging and production when the work is merged and deployed.
 */
import { useMemo } from 'react';
import type { ReactNode } from 'react';
import { DatabaseZap, GitMerge, History } from 'lucide-react';
import type { Environment, Migration } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { migrationsBetween, pendingMigrations, schemaChecks } from '@/sim/backend';
import { shell } from '@/shell/api';
import * as actions from '@/store/actions';
import { Badge, Button, CodeBlock, EmptyState, StatusDot, cn, toast } from '@/ui';
import type { Tone } from '@/ui';
import type { BE } from './be';
import { appliedAt, appliedIn, branchMigrations, clock, envName, plural, short, when } from './lib';
import type { Applied } from './lib';
import { Block, EnvChip, MigrationBody, Mono, Page } from './parts';

interface Status {
  tone: Tone;
  text: string;
  hollow?: boolean;
}
/** Where one of the branch's migrations stands in one environment, in the environment's own words. */
function statusIn(env: Environment, state: Applied, at: number | undefined, pendingThere: boolean): Status {
  switch (env.kind) {
    case 'local':
      return state === 'applied' ? { tone: 'ok', text: at ? `Applied ${when(at)}` : 'Applied' } : state === 'partly' ? { tone: 'warn', text: 'Partly applied: a later change is not' } : { tone: 'warn', text: 'Not applied' };
    case 'preview':
      if (state === 'applied') return { tone: 'ok', text: at && at - env.createdAt > 60_000 ? `Applied by a deploy, ${when(at)}` : 'Applied when the pull request was opened' };
      return pendingThere ? { tone: 'warn', text: 'Not applied yet' } : { tone: 'neutral', hollow: true, text: 'Will apply when you save: the preview follows the branch' };
    default:
      return state === 'applied' ? { tone: 'ok', text: at ? `Applied by a deploy, ${when(at)}` : 'Applied' } : { tone: 'neutral', hollow: true, text: 'After it is merged and deployed' };
  }
}

export function MigrationsView({ be }: { be: BE }) {
  const { here, env, envs, local, preview } = be;
  const { ctx, project, projectId, me } = here;
  const ws = ctx.workspace;
  const isBase = ws.kind === 'base';
  const runs = runsFor(ws, me);
  const forkPoint = project.branches[ws.branch]?.forkPoint;
  // One step per schema change as it was made, so each says for itself where it is applied (and matches what Apply runs).
  const migrations = useMemo(() => branchMigrations(project, ctx, me), [project, ctx, me]);
  /** Per environment: what its database lacks against this branch's schema, and what Apply would run there. */
  const per = useMemo(
    () => envs.map((e) => ({ env: e, lacking: migrationsBetween(e.schema, ctx.spec.data), pending: pendingMigrations(project, e.id, me) })),
    [envs, ctx.spec.data, project, me],
  );
  const unsaved = ws.working.filter((c) => c.path[0] === 'data').length;
  const apply = (e: Environment) => {
    const res = actions.applyMigrations(projectId, e.id);
    toast(res.ok ? (res.applied ? `Applied ${plural(res.applied, 'migration')} to ${envName(e)}. Nothing else changed.` : `${envName(e)} is already up to date.`) : res.text, { tone: res.ok ? 'ok' : 'warn' });
  };
  const history = [...env.logs].filter((l) => !l.method).reverse();
  const none: Status = { tone: 'neutral', text: 'Nothing to apply' };

  return (
    <Page>
      <p className="text-sm text-muted">
        {isBase ? (
          <>This is <Mono className="text-ink">{project.baseBranch}</Mono>, the base. It has no migrations of its own: a schema change is made on a branch and lands here when that branch is signed off.</>
        ) : (
          <>The schema changes <Mono className="text-ink">{ws.branch}</Mono> has that <Mono className="text-ink">{project.baseBranch}</Mono> at <Mono className="text-ink">{short(forkPoint)}</Mono> does not. Each environment has its own database, so each says for itself whether they are applied.</>
        )}
      </p>

      <Block title="Where they are applied" meta={migrations.length ? `${plural(migrations.length, 'migration')} on this branch` : undefined} flush>
        <div className="flex flex-col">
          {!local && (runs !== 'local' || ws.status === 'parked') && (
            <Row name="Local" status={{ tone: 'neutral', text: 'No database' }} about={runs === 'local' ? 'This workspace is parked, so its local database is freed. Resume it to get the database back with these migrations applied.' : 'You see this branch as GitHub has it. Open it locally to get your own database to try migrations on.'} />
          )}
          {per.filter((x) => x.env.kind === 'local' || x.env.kind === 'preview').map(({ env: e, lacking, pending }) => (
            <Row
              key={e.id}
              name={<EnvChip env={e} />}
              status={pending.length ? { tone: 'warn', text: `${pending.length} not applied` } : lacking.length ? { tone: 'neutral', text: 'When you save' } : migrations.length ? { tone: 'ok', text: 'Applied' } : none}
              about={
                pending.length ? (
                  <>
                    Apply runs: <span className="text-ink">{pending.map((m) => m.title).join(' · ')}</span>. Only this database changes.
                    {schemaChecks(e.schema, ctx.spec.data, e.rows).map((w) => <span key={w} className="mt-0.5 block text-warn-ink">{w}</span>)}
                    {/* The statement that will run in this database, which is not always the branch's whole migration. */}
                    <CodeBlock code={pending.flatMap((m) => m.sql).join('\n')} copy={false} maxHeight={132} className="mt-1.5" />
                  </>
                ) : lacking.length ? (
                  <>{plural(lacking.length, 'unsaved change')} of this branch {lacking.length === 1 ? 'is' : 'are'} not there. The preview follows what is saved on the branch.</>
                ) : e.kind === 'local' ? (
                  migrations.length ? 'This database has every schema change of this branch.' : `Its schema is ${project.baseBranch}'s.`
                ) : migrations.length ? 'Applied when the pull request was opened.' : `Its schema is ${project.baseBranch}'s.`
              }
              action={
                pending.length ? <Button size="sm" variant="primary" icon={DatabaseZap} onClick={() => apply(e)}>Apply to {e.kind === 'local' ? 'Local' : e.name}</Button>
                : lacking.length && unsaved ? <Button size="sm" onClick={() => shell.save(here)}>Save</Button>
                : undefined
              }
            />
          ))}
          {!preview && !isBase && (
            <Row name="Preview" status={migrations.length ? { tone: 'neutral', text: 'When you share' } : none} about={migrations.length ? "Robodev creates the preview for the pull request and applies this branch's migrations there." : 'Created when you share this branch.'} action={migrations.length && runs === 'local' ? <Button size="sm" onClick={() => shell.share(here)}>Share</Button> : undefined} />
          )}
          {per.filter((x) => x.env.kind === 'staging' || x.env.kind === 'production').map(({ env: e, lacking, pending }) => {
            const ofBranch = migrations.filter((m) => appliedIn(m, lacking, migrations) !== 'applied').length;
            return (
              <Row
                key={e.id}
                name={<EnvChip env={e} />}
                status={isBase ? (pending.length ? { tone: 'warn', text: `${pending.length} wait for a deploy` } : { tone: 'ok', text: 'Up to date' }) : ofBranch ? { tone: 'neutral', text: 'After merge and deploy' } : migrations.length ? { tone: 'ok', text: 'Applied' } : none}
                about={
                  isBase ? (pending.length ? `${project.baseBranch} has moved since the last deploy: ${pending.map((m) => m.title).join(' · ')}` : `Runs ${short(e.commit)}. Its database matches the schema of the commit it runs.`)
                  : ofBranch ? 'Read-only from Studio: it gets them when this branch is merged and then deployed.'
                  : migrations.length ? 'A deploy has applied them.' : `Runs ${short(e.commit)}.`
                }
                action={isBase && pending.length ? <Button size="sm" icon={GitMerge} onClick={() => be.nav('environments')}>Deploy in Environments</Button> : undefined}
              />
            );
          })}
        </div>
      </Block>

      <div className="mt-1 flex items-center gap-2">
        <h2 className="text-sm font-semibold text-ink">{isBase ? `Migrations of ${project.baseBranch}` : 'Migrations of this branch'}</h2>
        <span className="text-xs text-muted">{migrations.length ? `${plural(migrations.length, 'step')}, in the order they run` : ''}</span>
        {unsaved > 0 && <Badge tone="warn">{plural(unsaved, 'unsaved change')} included</Badge>}
      </div>
      {migrations.length === 0 ? (
        <Block>
          <EmptyState compact icon={DatabaseZap} title="No schema changes on this branch" text={isBase ? 'Edit the schema and Studio offers to start a branch for the change.' : `Its schema is the same as ${project.baseBranch}'s. Change a table in Schema and its migration shows here.`} action={<Button onClick={() => be.nav('database', { view: undefined })}>Open the schema</Button>} />
        </Block>
      ) : (
        migrations.map((m, i) => <MigrationCard key={`${i}:${m.id}`} index={i + 1} m={m} steps={migrations} per={per} hasPreview={!!preview} hasLocal={!!local} />)
      )}

      <Block title={<span className="inline-flex items-center gap-1.5"><History className="size-3.5 text-muted" aria-hidden />History of {envName(env)}</span>} meta="migrations and deploys, from its log" flush>
        {history.length === 0 ? <p className="p-3 text-sm text-muted">Nothing has been deployed or migrated here yet.</p> : (
          <ul className="flex flex-col">
            {history.slice(0, 12).map((l, i) => (
              <li key={l.id} className={cn('flex min-h-8 items-center gap-3 px-3 py-1 text-sm', i > 0 && 'border-t border-line')}>
                <span className="w-[112px] shrink-0 font-mono text-2xs text-muted tnum" title={clock(l.at)}>{when(l.at)}</span>
                <StatusDot tone={l.level === 'warn' ? 'warn' : l.level === 'error' ? 'bad' : l.message.startsWith('Applied') ? 'ok' : 'blue'} />
                <span className="min-w-0 flex-1 text-ink">{l.message}</span>
              </li>
            ))}
          </ul>
        )}
      </Block>
    </Page>
  );
}

/** One environment: its name, where it stands, what that means, and the one thing you can do about it. */
function Row({ name, status, about, action }: { name: ReactNode; status: Status; about: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex items-start gap-3 border-b border-line px-3 py-2 last:border-b-0">
      <span className="flex h-[18px] w-[120px] shrink-0 items-center gap-1.5 text-sm font-medium text-ink">{typeof name === 'string' ? <><StatusDot hollow />{name}</> : name}</span>
      <span className="flex w-[148px] shrink-0"><Badge tone={status.tone} dot={status.tone !== 'neutral'}>{status.text}</Badge></span>
      <div className="min-w-0 flex-1 text-sm text-muted">{about}</div>
      {action && <div className="-my-0.5 flex shrink-0 items-center gap-1.5">{action}</div>}
    </div>
  );
}

function MigrationCard({ index, m, steps, per, hasPreview, hasLocal }: { index: number; m: Migration; steps: Migration[]; per: { env: Environment; lacking: Migration[]; pending: Migration[] }[]; hasPreview: boolean; hasLocal: boolean }) {
  const line = (x: { env: Environment; lacking: Migration[]; pending: Migration[] }) => <Line key={x.env.id} name={envName(x.env)} status={statusIn(x.env, appliedIn(m, x.lacking, steps), appliedAt(x.env, m), x.pending.length > 0)} />;
  return (
    <Block
      title={<span className="inline-flex items-center gap-2"><span className="font-mono text-xs text-faint tnum">{index}</span>{m.title}</span>}
      actions={m.destructive ? <Badge tone="bad">loses data</Badge> : m.warnings.length ? <Badge tone="warn">{plural(m.warnings.length, 'warning')}</Badge> : <Badge tone="ok">nothing to lose</Badge>}
    >
      <div className="flex flex-col gap-2.5">
        <div className="grid grid-cols-2 gap-x-6 gap-y-1">
          {hasLocal ? per.filter((x) => x.env.kind === 'local').map(line) : <Line name="Local" status={{ tone: 'neutral', hollow: true, text: 'No local database for this branch' }} />}
          {hasPreview ? per.filter((x) => x.env.kind === 'preview').map(line) : <Line name="Preview" status={{ tone: 'neutral', hollow: true, text: 'Will apply when you share' }} />}
          {per.filter((x) => x.env.kind === 'staging' || x.env.kind === 'production').map(line)}
        </div>
        <MigrationBody m={m} />
      </div>
    </Block>
  );
}
function Line({ name, status }: { name: string; status: Status }) {
  return (
    <div className="flex min-w-0 items-center gap-2 text-xs">
      <span className="w-[104px] shrink-0 truncate text-muted">{name}</span>
      <StatusDot tone={status.tone} hollow={status.hollow} />
      <span className={cn('min-w-0 truncate', status.tone === 'ok' ? 'text-ok-ink' : status.tone === 'warn' ? 'font-medium text-warn-ink' : 'text-muted')} title={status.text}>{status.text}</span>
    </div>
  );
}
