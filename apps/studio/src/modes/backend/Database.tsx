/** Database: Schema (of the branch), Data (of the chosen environment), Migrations (the branch's, per environment). */
import { useMemo } from 'react';
import { migrationsBetween } from '@/sim/backend';
import { Tabs } from '@/ui';
import type { BE } from './be';
import { DataView } from './Data';
import { DB_VIEWS, branchMigrations, envName } from './lib';
import type { DbView } from './lib';
import { MigrationsView } from './Migrations';
import { SchemaView } from './Schema';

export function DatabaseSection({ be }: { be: BE }) {
  const { here, env, local } = be;
  const { ctx, route, project, me } = here;
  const view: DbView = (DB_VIEWS as string[]).includes(route.params.view ?? '') ? (route.params.view as DbView) : 'schema';
  const table = route.params.table;
  const tables = Object.keys(ctx.spec.data.tables).length;
  const migrations = useMemo(() => branchMigrations(project, ctx, me).length, [project, ctx, me]);
  const notLocal = useMemo(() => (local ? migrationsBetween(local.schema, ctx.spec.data).length : 0), [local, ctx.spec.data]);
  return (
    <>
      <div className="flex h-9 shrink-0 items-end gap-4 border-b border-line bg-panel px-4">
        <Tabs
          aria-label="Database views"
          size="sm"
          className="border-b-0"
          value={view}
          onChange={(v) => be.nav('database', { view: v === 'schema' ? undefined : v, table })}
          items={[
            { value: 'schema', label: 'Schema', count: tables },
            { value: 'data', label: 'Data' },
            { value: 'migrations', label: 'Migrations', count: migrations || undefined, trailing: notLocal ? <span className="size-1.5 rounded-full bg-warn" title="Not applied on Local" /> : undefined },
          ]}
        />
        <span className="flex-1" />
        <span className="self-center truncate text-xs text-muted">
          {view === 'schema' ? 'robodev/database.ts on this branch. The same in every environment once it is applied there.' : view === 'data' ? `The rows of ${envName(env)}. Other environments have their own.` : 'What this branch changes, and where it is applied.'}
        </span>
      </div>
      {view === 'schema' && <SchemaView be={be} />}
      {view === 'data' && <DataView be={be} />}
      {view === 'migrations' && <MigrationsView be={be} />}
    </>
  );
}
