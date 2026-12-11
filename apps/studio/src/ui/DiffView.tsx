import { useState } from 'react';
import { ChevronRight } from 'lucide-react';
import { cn } from './cn';

export interface DiffHunk {
  /** The line number where this change starts. */
  line: number;
  /** Removed lines. */
  del: string[];
  /** Added lines. */
  add: string[];
}

export interface DiffFile {
  file: string;
  added: number;
  removed: number;
  isNew?: boolean;
  isDeleted?: boolean;
  hunks: DiffHunk[];
}

export interface DiffViewProps {
  files: DiffFile[];
  /** Files open at first: "all" (default), "none", or the first N. */
  defaultOpen?: 'all' | 'none' | number;
  className?: string;
}

function DiffLine({ sign, number, text }: { sign: '+' | '-'; number: number; text: string }) {
  const add = sign === '+';
  return (
    <div className={cn('flex min-w-max', add ? 'bg-diff-add' : 'bg-diff-del')}>
      <span className={cn('w-10 shrink-0 select-none px-2 text-right text-faint tnum', add ? 'bg-diff-add-strong' : 'bg-diff-del-strong')}>{number}</span>
      <span className={cn('w-5 shrink-0 select-none text-center', add ? 'text-ok-ink' : 'text-bad-ink')} aria-hidden>
        {sign}
      </span>
      <span className="whitespace-pre pr-3">{text || ' '}</span>
    </div>
  );
}

/** What changed, file by file: collapsible sections with added and removed lines. */
export function DiffView({ files, defaultOpen = 'all', className }: DiffViewProps) {
  const [closed, setClosed] = useState<Record<string, boolean>>(() => {
    const out: Record<string, boolean> = {};
    files.forEach((f, index) => {
      out[f.file] = defaultOpen === 'none' || (typeof defaultOpen === 'number' && index >= defaultOpen);
    });
    return out;
  });
  return (
    <div className={cn('flex flex-col gap-2', className)}>
      {files.map((f) => {
        const open = !closed[f.file];
        return (
          <section key={f.file} className="overflow-hidden rounded-md border border-line bg-panel">
            <button
              type="button"
              aria-expanded={open}
              onClick={() => setClosed({ ...closed, [f.file]: open })}
              className={cn('flex h-8 w-full items-center gap-2 bg-panel-2 pl-2 pr-3 text-left hover:bg-panel-3 focus-ring-inset', open && 'border-b border-line')}
            >
              <ChevronRight className={cn('size-3.5 shrink-0 text-muted transition-transform duration-150', open && 'rotate-90')} aria-hidden />
              <span className="min-w-0 flex-1 truncate font-mono text-xs text-ink">{f.file}</span>
              {f.isNew && <span className="shrink-0 rounded-xs border border-ok-line bg-ok-soft px-1.5 text-2xs font-medium text-ok-ink">New</span>}
              {f.isDeleted && <span className="shrink-0 rounded-xs border border-bad-line bg-bad-soft px-1.5 text-2xs font-medium text-bad-ink">Deleted</span>}
              <span className="shrink-0 font-mono text-xs tnum">
                <span className="text-ok-ink">+{f.added}</span> <span className="text-bad-ink">-{f.removed}</span>
              </span>
            </button>
            {open && (
              <div className="overflow-x-auto font-mono text-xs leading-[18px] text-ink scroll-thin">
                {f.hunks.map((hunk, index) => (
                  <div key={index} className={cn('min-w-max', index > 0 && 'border-t border-dashed border-line')}>
                    {hunk.del.map((text, i) => (
                      <DiffLine key={`d${i}`} sign="-" number={hunk.line + i} text={text} />
                    ))}
                    {hunk.add.map((text, i) => (
                      <DiffLine key={`a${i}`} sign="+" number={hunk.line + i} text={text} />
                    ))}
                  </div>
                ))}
                {f.hunks.length === 0 && <div className="px-3 py-2 font-sans text-xs text-muted">No line changes to show.</div>}
              </div>
            )}
          </section>
        );
      })}
    </div>
  );
}
