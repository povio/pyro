import type { ReactNode } from 'react';
import { Check, Circle, CircleSlash, X } from 'lucide-react';
import { cn } from './cn';
import { Spinner } from './Spinner';

export type StepStatus = 'todo' | 'running' | 'done' | 'failed' | 'skipped';

export interface Step {
  id?: string;
  label: ReactNode;
  status: StepStatus;
  /** A muted line under the label: what happened, an error. */
  detail?: ReactNode;
  /** Right-aligned: a file count, a link. */
  meta?: ReactNode;
}

export interface StepsProps {
  steps: Step[];
  /** Tighter rows. */
  compact?: boolean;
  className?: string;
}

const statusWord: Record<StepStatus, string> = { todo: 'To do', running: 'Running', done: 'Done', failed: 'Failed', skipped: 'Skipped' };

function StepIcon({ status }: { status: StepStatus }) {
  const ring = 'flex size-4 shrink-0 items-center justify-center rounded-full';
  switch (status) {
    case 'done':
      return (
        <span className={cn(ring, 'bg-ok text-on-solid')}>
          <Check className="size-2.5" strokeWidth={3.5} aria-hidden />
        </span>
      );
    case 'failed':
      return (
        <span className={cn(ring, 'bg-bad text-on-solid')}>
          <X className="size-2.5" strokeWidth={3.5} aria-hidden />
        </span>
      );
    case 'running':
      return (
        <span className={cn(ring, 'text-blue-ink')}>
          <Spinner size={14} />
        </span>
      );
    case 'skipped':
      return (
        <span className={cn(ring, 'text-faint')}>
          <CircleSlash className="size-3.5" aria-hidden />
        </span>
      );
    default:
      return (
        <span className={cn(ring, 'text-faint')}>
          <Circle className="size-3.5" aria-hidden />
        </span>
      );
  }
}

/** A vertical list of steps with their state: what an agent did, what a test run is doing. */
export function Steps({ steps, compact, className }: StepsProps) {
  return (
    <ol className={cn('flex flex-col', className)}>
      {steps.map((step, index) => {
        const last = index === steps.length - 1;
        return (
          <li key={step.id ?? index} className="flex gap-2.5">
            <div className="flex flex-col items-center">
              <span className="flex h-[18px] items-center">
                <StepIcon status={step.status} />
              </span>
              {!last && <span className="w-px flex-1 bg-line" aria-hidden />}
            </div>
            <div className={cn('flex min-w-0 flex-1 items-start gap-2', !last && (compact ? 'pb-1.5' : 'pb-3'))}>
              <div className="min-w-0 flex-1">
                <div
                  className={cn(
                    'text-sm',
                    step.status === 'todo' && 'text-muted',
                    step.status === 'skipped' && 'text-faint line-through',
                    step.status === 'running' && 'font-medium text-ink',
                    step.status === 'failed' && 'text-bad-ink',
                  )}
                >
                  {step.label}
                  <span className="sr-only"> ({statusWord[step.status]})</span>
                </div>
                {step.detail != null && <div className="mt-0.5 text-xs text-muted">{step.detail}</div>}
              </div>
              {step.meta != null && <div className="shrink-0 text-xs text-muted">{step.meta}</div>}
            </div>
          </li>
        );
      })}
    </ol>
  );
}
