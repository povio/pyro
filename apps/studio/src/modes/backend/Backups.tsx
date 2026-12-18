/**
 * Backups of this workspace's environments. A backup can be restored from Studio only into an
 * environment you may write to (Local, previews); staging and production are restored by an owner
 * through Robodev.
 */
import { Archive, ArchiveRestore } from 'lucide-react';
import type { Backup } from '@/model/types';
import * as actions from '@/store/actions';
import { Badge, Banner, Button, EmptyState, cn, confirm, toast } from '@/ui';
import type { BE } from './be';
import { envFlag, envName, when } from './lib';
import { Block, Cli, EnvChip, Mono, Page } from './parts';

const size = (mb: number): string => (mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${mb} MB`);

export function Backups({ be }: { be: BE }) {
  const { here, env, envs } = be;
  const { project, projectId } = here;
  const name = envName(env);
  // Only the environments of this workspace: another workspace's local database is not yours to see here.
  const list = project.backend.backups.filter((b) => envs.some((e) => e.id === b.env)).sort((a, b) => b.at - a.at);
  const backUp = () => {
    const res = actions.addBackup(projectId, env.id);
    toast(res.ok ? `Backed up ${name}.` : res.text, { tone: res.ok ? 'ok' : 'warn' });
  };
  const restore = async (b: Backup) => {
    const target = envs.find((e) => e.id === b.env)!;
    const ok = await confirm({
      title: `Restore this backup into ${envName(target)}?`,
      body: <>The rows of {envName(target)} are replaced by the backup of {when(b.at)}. Rows added or changed since then are lost. No other environment is touched.</>,
      confirmLabel: 'Restore',
      tone: 'danger',
    });
    if (!ok) return;
    const res = actions.restoreBackup(projectId, b.id);
    toast(res.ok ? `Restored the backup of ${when(b.at)} into ${envName(target)}.` : res.text, { tone: res.ok ? 'ok' : 'warn', description: res.ok ? 'Simulated: the demo keeps no copies of rows, so only the log says so.' : undefined });
  };

  return (
    <Page className="max-w-[880px]">
      <div className="flex items-center gap-3">
        <p className="min-w-0 flex-1 text-sm text-muted">Robodev backs up staging and production every night. You can back up any environment of this workspace by hand, and restore into the ones you may write to.</p>
        <Button variant="primary" icon={Archive} onClick={backUp}>Back up {name} now</Button>
      </div>
      <Block title="Backups" meta={`${list.length} for this workspace's environments`} flush>
        {list.length === 0 ? <EmptyState compact icon={Archive} title="No backups yet" text={`Back up ${name} to get the first one.`} /> : (
          <table aria-label="Backups" className="w-full border-separate border-spacing-0 text-sm">
            <thead>
              <tr>
                {[['Environment', ''], ['When', 'w-[150px]'], ['Kind', 'w-[90px]'], ['Size', 'w-[80px] text-right'], ['', 'w-[250px]']].map(([h, c], i) => <th key={i} scope="col" className={cn('h-7 border-b border-line bg-panel-2 px-3 text-left text-xs font-medium text-muted', c)}>{h}</th>)}
              </tr>
            </thead>
            <tbody>
              {list.map((b, i) => {
                const target = envs.find((e) => e.id === b.env)!;
                const cell = cn('h-9 px-3', i < list.length - 1 && 'border-b border-line');
                return (
                  <tr key={b.id}>
                    <td className={cell}><EnvChip env={target} className="font-medium text-ink" /></td>
                    <td className={cn(cell, 'text-ink')}>{when(b.at)}</td>
                    <td className={cell}><Badge tone={b.kind === 'manual' ? 'blue' : 'neutral'}>{b.kind === 'auto' ? 'nightly' : 'by hand'}</Badge></td>
                    <td className={cn(cell, 'text-right font-mono text-xs text-muted tnum')}>{size(b.sizeMb)}</td>
                    <td className={cn(cell, 'text-right')}>
                      {target.writable ? <Button size="sm" icon={ArchiveRestore} aria-label={`Restore the backup of ${when(b.at)} into ${envName(target)}`} onClick={() => restore(b)}>Restore into {envName(target)}</Button> : <span className="text-xs text-muted">Restored by an owner through Robodev</span>}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </Block>
      <Banner tone="info" title="Staging and production are not restored from Studio.">
        They are read-only here. An owner restores them with the Robodev CLI, which asks for the project name first: <Mono className="text-ink">robodev backup restore &lt;id&gt; --env production</Mono>.
      </Banner>
      <Cli lines={[`robodev backup list${envFlag(env)}`, `robodev backup create${envFlag(env)}`]} className="max-w-[420px]" />
    </Page>
  );
}
