import type { ComponentProps } from 'react';
import { ExternalLink } from 'lucide-react';
import { cn } from './cn';

export interface LinkProps extends ComponentProps<'a'> {
  /** Quiet: ink colour, underline on hover. Default is blue. */
  quiet?: boolean;
  /** Adds a small "opens elsewhere" icon and target=_blank. */
  external?: boolean;
}

/** A text link. Without href it renders a button that looks like a link. */
export function Link({ quiet, external, className, children, href, onClick, ...rest }: LinkProps) {
  const cls = cn(
    'inline-flex items-center gap-1 rounded-xs font-medium underline-offset-2 hover:underline',
    quiet ? 'text-ink' : 'text-blue-ink',
    className,
  );
  if (!href) {
    return (
      <button type="button" className={cls} onClick={onClick as any} {...(rest as any)}>
        {children}
      </button>
    );
  }
  return (
    <a
      href={href}
      onClick={onClick}
      className={cls}
      {...(external ? { target: '_blank', rel: 'noreferrer' } : null)}
      {...rest}
    >
      {children}
      {external && <ExternalLink className="size-3 shrink-0" aria-hidden />}
    </a>
  );
}
