/** The six summary tiles. Every number is counted from the project; pressing a tile filters the tickets to it. */
import { Fragment } from 'react';
import { ArrowDownToLine, Bot, ClipboardList, FlaskConical, GitPullRequest, Inbox } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { cn } from '@/ui';
import { TONE_TEXT, Tip } from './bits';
import type { Show, Tile } from './facts';

const ICON: Record<Show, LucideIcon> = { agents: Bot, waiting: Inbox, prs: GitPullRequest, tests: FlaskConical, plans: ClipboardList, behind: ArrowDownToLine };

export function Tiles({ tiles, show, onShow }: { tiles: Tile[]; show: Show | ''; onShow: (show: Show | undefined) => void }) {
  return (
    <div role="group" aria-label="Summary" className="grid grid-cols-6 gap-2">
      {tiles.map((tile) => {
        const Icon = ICON[tile.id];
        const on = show === tile.id;
        return (
          <Tip key={tile.id} content={tile.detail}>
            <button
              type="button"
              aria-pressed={on}
              aria-label={`${tile.label}: ${tile.value}. ${tile.hint}`}
              onClick={() => onShow(on ? undefined : tile.id)}
              className={cn(
                'flex min-w-0 flex-col gap-0.5 rounded-md border px-3 py-2 text-left transition-colors duration-150',
                on ? 'border-blue bg-blue-soft shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line bg-panel hover:border-line-strong',
              )}
            >
              <span className="flex items-center gap-1.5 text-xs text-muted">
                <Icon className={cn('size-3.5 shrink-0', tile.value ? TONE_TEXT[tile.tone] : 'text-faint')} aria-hidden />
                <span className="truncate">{tile.label}</span>
              </span>
              <span className="flex items-baseline gap-2">
                <span className={cn('text-lg font-semibold leading-6 tnum', !tile.value && 'text-faint')}>{tile.value}</span>
                {/* The few words under the number wrap rather than lose their end ("ACME-142 +2, 1 not re-run"), a part at a time. */}
                <span className="min-w-0 flex-1 text-xs leading-4 text-muted">
                  <span className="line-clamp-2 break-words">
                    {tile.hint.split(', ').map((part, i, all) => (
                      <Fragment key={i}>
                        <span className="inline-block max-w-full">{part}{i < all.length - 1 ? ',' : ''}</span>{i < all.length - 1 ? ' ' : ''}
                      </Fragment>
                    ))}
                  </span>
                </span>
              </span>
            </button>
          </Tip>
        );
      })}
    </div>
  );
}
