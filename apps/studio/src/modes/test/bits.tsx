/** Small pieces shared by the three panes of Test mode. */
import { CircleCheck, CircleDashed, CircleX, Clock, CircleMinus } from 'lucide-react';
import { Spinner, cn } from '@/ui';
import type { PlanStatus } from './data';

const WORD: Record<string, string> = { pass: 'Passed', fail: 'Failed', running: 'Running', queued: 'Waiting to run', none: 'Not run', skipped: 'Not reached', changed: 'Changed since this run' };

/** The state of a plan, a run or a step. `stale` greys it: the branch has moved since. */
export function StatusIcon({ status, stale, className }: { status: PlanStatus | 'skipped' | 'changed'; stale?: boolean; className?: string }) {
  const cls = cn('size-4 shrink-0', stale && 'opacity-45 saturate-0', className);
  const label = `${WORD[status]}${stale ? ', stale' : ''}`;
  if (status === 'running') return <Spinner size={14} label={label} className={cn('m-px shrink-0', className)} />;
  const Icon = status === 'pass' ? CircleCheck : status === 'fail' ? CircleX : status === 'queued' ? Clock : status === 'skipped' ? CircleMinus : CircleDashed;
  const tone = status === 'pass' ? 'text-ok' : status === 'fail' ? 'text-bad' : 'text-faint';
  return <Icon className={cn(cls, tone)} role="img" aria-label={label} />;
}
