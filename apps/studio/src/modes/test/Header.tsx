/**
 * The strip across the top: which tests these are (branch, commit, unsaved changes), where they
 * run (target, sizes), the two run buttons, and the latest run of this workspace.
 */
import { FlaskConical, Monitor, Play, Smartphone, Tablet } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { Viewport } from '@/model/types';
import { Badge, Button, IconButton, Pill, Progress, Select, Tooltip } from '@/ui';
import { StatusIcon } from './bits';
import { ago, byOf, countsOf, plural, short, targetName } from './data';
import type { Model } from './model';

const SIZE_ICON = { phone: Smartphone, tablet: Tablet, desktop: Monitor } as const;
const SIZES: Viewport[] = ['phone', 'tablet', 'desktop'];

export function Header({ m }: { m: Model }) {
  const { here, head, runs, sizes, plans } = m;
  const { project, ctx } = here;
  const ws = ctx.workspace;
  const latest = runs[0];
  const running = runs.find((r) => r.status === 'running');
  const toggle = (v: Viewport) => {
    const next = sizes.includes(v) ? sizes.filter((x) => x !== v) : [...sizes, v];
    if (next.length) m.setSizes(next);
  };

  let summary = <span>No tests have run on this branch yet.</span>;
  if (running) {
    const c = countsOf(running);
    summary = (
      <>
        <span className="font-medium text-ink">Running {Math.min(c.done + 1, c.total)} of {plural(c.total, 'test')}</span>
        <Progress value={c.done} max={Math.max(1, c.total)} label="Running tests" className="w-32" />
        <span>on {short(running.commit)} against {targetName(project, running.target)}</span>
      </>
    );
  } else if (latest) {
    const c = countsOf(latest);
    const stale = m.stale(latest);
    summary = (
      <>
        <StatusIcon status={latest.status === 'fail' ? 'fail' : 'pass'} stale={!!stale} className="size-3.5" />
        <span className={stale ? undefined : 'font-medium text-ink'}>
          {c.pass} passed{c.fail ? `, ${c.fail} failed` : ''}
        </span>
        <span>
          on <span className="font-mono text-[11.5px]">{short(latest.commit)}</span>
          {latest.dirty ? ' with unsaved changes' : ''} against {targetName(project, latest.target)}
        </span>
        <span>{latest.viewports.map((v) => VIEWPORTS[v].label).join(', ')}</span>
        <span>
          run by {byOf(project, latest)}, {ago(latest.endedAt ?? latest.startedAt)}
        </span>
        {/* The real reason, not a general one: the branch moved, or the unsaved changes are not what ran. */}
        {stale && (
          <Tooltip content={`${stale.text} Run again to know.`}>
            <span className="shrink-0"><Badge tone="warn">{stale.badge}</Badge></span>
          </Tooltip>
        )}
      </>
    );
  }

  return (
    <header className="flex shrink-0 items-center gap-4 border-b border-line bg-panel px-3 py-2">
      <div className="min-w-0 flex-1">
        <h1 className="flex items-center gap-1.5 text-sm font-medium">
          <FlaskConical className="size-4 shrink-0 text-muted" aria-hidden />
          <span>Tests on</span>
          <Pill mono maxWidth={300} title={ws.branch}>{ws.branch}</Pill>
          <span>at</span>
          <Pill mono>{short(head.commit)}</Pill>
          {head.dirty && <Badge tone="warn">with {plural(head.working.length, 'unsaved change')}</Badge>}
          {!head.local && <span className="font-normal text-muted">as GitHub has it</span>}
        </h1>
        <div className="mt-1 flex h-[18px] items-center gap-2 overflow-hidden whitespace-nowrap text-xs text-muted" aria-live="polite">
          {!running && latest && <span>Latest run:</span>}
          {summary}
        </div>
      </div>
      <div className="flex shrink-0 items-center gap-2">
        {m.targets.length > 0 && (
          <Select
            size="sm"
            aria-label="Target"
            value={m.target}
            onChange={m.setTarget}
            options={m.targets.map((t) => ({ value: t.id, label: t.label, hint: t.hint }))}
            placement="bottom-end"
          />
        )}
        <div role="group" aria-label="Sizes to run" className="inline-flex h-7 shrink-0 items-center gap-0.5 rounded-sm border border-line bg-panel-2 p-0.5" style={{ minWidth: 80 }}>
          {SIZES.map((v) => (
            <IconButton key={v} size="sm" label={VIEWPORTS[v].label} icon={SIZE_ICON[v]} pressed={sizes.includes(v)} onClick={() => toggle(v)} className={sizes.includes(v) ? 'shrink-0 bg-panel text-ink shadow-sm' : 'shrink-0'} />
          ))}
        </div>
        {ws.kind !== 'base' && (
          <Tooltip content={m.related.length ? 'The tests that touch what this branch changed' : 'No test touches what this branch changed'}>
            <Button size="sm" icon={Play} disabled={!!running || !m.related.length} onClick={() => m.run('related')}>
              Run related{m.related.length ? ` (${m.related.length})` : ''}
            </Button>
          </Tooltip>
        )}
        <Button size="sm" variant="primary" icon={Play} loading={!!running} disabled={!plans.length} onClick={() => m.run('all')}>
          Run all
        </Button>
      </div>
    </header>
  );
}
