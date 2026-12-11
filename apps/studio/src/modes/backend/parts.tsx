/** Small pieces every Backend section uses. */
import { useState } from 'react';
import type { ReactNode } from 'react';
import { Check, ChevronRight, Copy, Lock, PenLine } from 'lucide-react';
import type { EnvKind, Environment, Migration } from '@/model/types';
import { Badge, CodeBlock, StatusDot, cn, copyText, toast } from '@/ui';
import type { Tone } from '@/ui';
import { ENV_TONE, METHOD_TONE, envName } from './lib';
import type { Mark } from './lib';

export function EnvDot({ kind }: { kind: EnvKind }) {
  return <StatusDot tone={ENV_TONE[kind]} />;
}
/** The coloured dot and the name: "Preview pr-128". */
export function EnvChip({ env, className }: { env: Environment; className?: string }) {
  return (
    <span className={cn('inline-flex items-center gap-1.5 whitespace-nowrap', className)}>
      <EnvDot kind={env.kind} />
      <span>{envName(env)}</span>
    </span>
  );
}
export function Access({ env }: { env: Environment }) {
  return env.writable ? <Badge tone="ok" icon={PenLine}>writes allowed</Badge> : <Badge icon={Lock}>read-only</Badge>;
}

export function Method({ method }: { method?: string }) {
  if (!method) return null;
  const tone: Tone = METHOD_TONE[method as keyof typeof METHOD_TONE] ?? 'neutral';
  return <Badge tone={tone} className="w-[40px] font-mono">{method}</Badge>;
}
export function StatusCode({ status, className }: { status?: number; className?: string }) {
  if (status == null) return null;
  return <span className={cn('font-mono text-xs font-semibold tnum', status >= 500 ? 'text-bad-ink' : status >= 400 ? 'text-warn-ink' : 'text-ok-ink', className)}>{status}</span>;
}
const MARK_TONE: Record<Mark, Tone> = { new: 'ok', changed: 'blue', removed: 'bad' };
export function MarkBadge({ mark }: { mark?: Mark }) {
  return mark ? <Badge tone={MARK_TONE[mark]}>{mark}</Badge> : null;
}

/** A line that opens to show more: a file, a statement, a history. */
export function Disclosure({ title, meta, children, defaultOpen = false, className }: { title: ReactNode; meta?: ReactNode; children: ReactNode; defaultOpen?: boolean; className?: string }) {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div className={className}>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="flex min-h-6 w-full items-center gap-1.5 rounded-sm text-left text-xs font-medium text-muted hover:text-ink">
        <ChevronRight className={cn('size-3.5 shrink-0 transition-transform duration-150', open && 'rotate-90')} aria-hidden />
        <span className="min-w-0 truncate">{title}</span>
        {meta != null && <span className="ml-auto shrink-0 font-normal text-faint">{meta}</span>}
      </button>
      {open && <div className="mt-1.5">{children}</div>}
    </div>
  );
}

export function CopyButton({ text, label = 'Copy', className }: { text: string; label?: string; className?: string }) {
  const [done, setDone] = useState(false);
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={async () => {
        const ok = await copyText(text);
        setDone(ok);
        toast(ok ? 'Copied' : 'Copying is blocked here', { tone: ok ? 'ok' : 'warn', duration: 1600 });
        window.setTimeout(() => setDone(false), 1400);
      }}
      className={cn('inline-flex size-5 shrink-0 items-center justify-center rounded-xs text-faint hover:bg-hover hover:text-ink', className)}
    >
      {done ? <Check className="size-3 text-ok-ink" aria-hidden /> : <Copy className="size-3" aria-hidden />}
    </button>
  );
}

/** Robodev CLI commands that do the same as the buttons next to them. */
export function Cli({ lines, className }: { lines: string[]; className?: string }) {
  return (
    <div className={cn('rounded-sm border border-line bg-panel-2 px-2 py-1', className)}>
      {lines.map((line) => (
        <div key={line} className="flex h-5 items-center gap-1.5 font-mono text-2xs text-muted">
          <span className="select-none text-faint" aria-hidden>$</span>
          <span className="min-w-0 flex-1 truncate text-ink">{line}</span>
          <CopyButton text={line} label={`Copy ${line}`} />
        </div>
      ))}
    </div>
  );
}

/** One migration: what it does, its statement and what to watch out for. */
export function MigrationBody({ m, open = true, maxHeight = 220 }: { m: Migration; open?: boolean; maxHeight?: number }) {
  return (
    <div className="flex flex-col gap-2">
      {m.warnings.map((w) => (
        <div key={w} className={cn('flex items-start gap-1.5 rounded-sm border px-2 py-1 text-xs', m.destructive ? 'border-bad-line bg-bad-soft text-bad-ink' : 'border-warn-line bg-warn-soft text-warn-ink')}>{w}</div>
      ))}
      {open ? <CodeBlock code={m.sql.join('\n')} maxHeight={maxHeight} /> : <Disclosure title="Statement">{<CodeBlock code={m.sql.join('\n')} maxHeight={maxHeight} />}</Disclosure>}
    </div>
  );
}

/** The scrolling body of a section. */
export function Page({ children, className, wide }: { children: ReactNode; className?: string; wide?: boolean }) {
  return (
    <div className="min-h-0 flex-1 overflow-auto scroll-thin">
      <div className={cn('flex flex-col gap-3 p-4', !wide && 'max-w-[1120px]', className)}>{children}</div>
    </div>
  );
}

/** A framed block with a small header. */
export function Block({ title, meta, actions, children, className, flush }: { title?: ReactNode; meta?: ReactNode; actions?: ReactNode; children?: ReactNode; className?: string; flush?: boolean }) {
  return (
    <section className={cn('min-w-0 rounded-md border border-line bg-panel', className)}>
      {title != null && (
        <header className="flex min-h-9 items-center gap-2 border-b border-line px-3 py-1">
          <h3 className="min-w-0 truncate text-sm font-semibold text-ink">{title}</h3>
          {meta != null && <span className="min-w-0 truncate text-xs text-muted">{meta}</span>}
          {actions != null && <div className="ml-auto flex shrink-0 items-center gap-1.5">{actions}</div>}
        </header>
      )}
      <div className={flush ? '' : 'p-3'}>{children}</div>
    </section>
  );
}

export const Mono = ({ children, className }: { children: ReactNode; className?: string }) => <span className={cn('font-mono text-xs', className)}>{children}</span>;
