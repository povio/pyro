import { useEffect, useRef, useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { cn } from './cn';

export interface CodeBlockProps {
  code: string;
  /** A caption in the header: a file path or a language. */
  title?: string;
  lineNumbers?: boolean;
  /** Show a copy button. Default true. */
  copy?: boolean;
  /** Wrap long lines instead of scrolling sideways. */
  wrap?: boolean;
  /** Limit the height (px); the block scrolls inside. */
  maxHeight?: number;
  /** Lines to highlight (1-based). */
  highlight?: number[];
  className?: string;
}

/** Copy text without the async clipboard permission dance; falls back to a hidden textarea. */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    try {
      const area = document.createElement('textarea');
      area.value = text;
      area.style.position = 'fixed';
      area.style.opacity = '0';
      document.body.appendChild(area);
      area.select();
      const ok = document.execCommand('copy');
      area.remove();
      return ok;
    } catch {
      return false;
    }
  }
}

/** Mono text in a box, with optional line numbers and a copy button. */
export function CodeBlock({ code, title, lineNumbers, copy = true, wrap, maxHeight, highlight, className }: CodeBlockProps) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);
  useEffect(() => () => {
    if (timer.current != null) window.clearTimeout(timer.current);
  }, []);
  const lines = code.replace(/\n$/, '').split('\n');
  const marks = new Set(highlight ?? []);
  const onCopy = async () => {
    await copyText(code);
    setCopied(true);
    if (timer.current != null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setCopied(false), 1400);
  };
  const copyButton = copy && (
    <button
      type="button"
      aria-label={copied ? 'Copied' : 'Copy code'}
      onClick={onCopy}
      className={cn(
        'inline-flex size-6 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-ink',
        !title && 'absolute right-1.5 top-1.5 bg-panel-2',
      )}
    >
      {copied ? <Check className="size-3.5 text-ok-ink" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
    </button>
  );
  return (
    <div className={cn('relative overflow-hidden rounded-md border border-line bg-panel-2', className)}>
      {title && (
        <div className="flex h-8 items-center gap-2 border-b border-line pl-3 pr-1">
          <span className="min-w-0 flex-1 truncate font-mono text-xs text-muted">{title}</span>
          {copyButton}
        </div>
      )}
      <pre className="m-0 overflow-auto py-2 font-mono text-xs leading-[18px] text-ink scroll-thin" style={maxHeight ? { maxHeight } : undefined}>
        <code className="block min-w-max">
          {lines.map((line, index) => (
            <span key={index} className={cn('flex px-3', marks.has(index + 1) && 'bg-blue-soft')}>
              {lineNumbers && <span className="mr-3 w-6 shrink-0 select-none text-right text-faint tnum">{index + 1}</span>}
              <span className={cn('min-w-0 flex-1', wrap ? 'whitespace-pre-wrap break-words' : 'whitespace-pre')}>{line || ' '}</span>
            </span>
          ))}
        </code>
      </pre>
      {!title && copyButton}
    </div>
  );
}
