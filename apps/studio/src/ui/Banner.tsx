import type { ReactNode } from 'react';
import { CircleAlert, CircleCheck, Info, TriangleAlert, X } from 'lucide-react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';

export type BannerTone = 'info' | 'ok' | 'warn' | 'bad';

export interface BannerProps {
  tone?: BannerTone;
  /** Bold first words. */
  title?: ReactNode;
  /** The message. */
  children?: ReactNode;
  /** A Button or Link at the right. */
  action?: ReactNode;
  /** Shows a close button. */
  onDismiss?: () => void;
  /** Replace the tone's icon. */
  icon?: IconLike;
  /** No rounded corners or side borders: a strip across the top of a pane. */
  flush?: boolean;
  className?: string;
}

const tones: Record<BannerTone, { box: string; ink: string; icon: IconLike }> = {
  info: { box: 'bg-blue-soft border-blue-line', ink: 'text-blue-ink', icon: Info },
  ok: { box: 'bg-ok-soft border-ok-line', ink: 'text-ok-ink', icon: CircleCheck },
  warn: { box: 'bg-warn-soft border-warn-line', ink: 'text-warn-ink', icon: TriangleAlert },
  bad: { box: 'bg-bad-soft border-bad-line', ink: 'text-bad-ink', icon: CircleAlert },
};

/** An inline message with an optional action: base moved, checks failed, this branch is read-only. */
export function Banner({ tone = 'info', title, children, action, onDismiss, icon, flush, className }: BannerProps) {
  const t = tones[tone];
  return (
    <div
      role={tone === 'bad' ? 'alert' : 'status'}
      className={cn('flex items-start gap-2 px-3 py-2 text-sm text-ink', t.box, flush ? 'border-b' : 'rounded-md border', className)}
    >
      <span className={cn('flex h-[18px] shrink-0 items-center', t.ink)}>{renderIcon(icon ?? t.icon, 'size-3.5')}</span>
      <div className="min-w-0 flex-1">
        {title != null && <span className="font-semibold">{title} </span>}
        {children}
      </div>
      {action != null && <div className="-my-[3px] flex shrink-0 items-center gap-1.5">{action}</div>}
      {onDismiss && (
        <button
          type="button"
          aria-label="Dismiss"
          onClick={onDismiss}
          className="-my-0.5 -mr-1 inline-flex size-[22px] shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-ink"
        >
          <X className="size-3.5" aria-hidden />
        </button>
      )}
    </div>
  );
}
