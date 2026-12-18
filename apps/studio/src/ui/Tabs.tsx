import { useRef, type KeyboardEvent, type ReactNode } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';
import type { Size } from './styles';

export interface TabItem<T extends string = string> {
  value: T;
  label: ReactNode;
  icon?: IconLike;
  /** A small count after the label. */
  count?: number;
  /** Anything after the label: a Badge, a dot. */
  trailing?: ReactNode;
  disabled?: boolean;
  /** Accessible name when the label is not text. */
  ariaLabel?: string;
}

export interface TabsProps<T extends string = string> {
  value: T;
  onChange: (value: T) => void;
  items: TabItem<T>[];
  /** underline: section tabs on a panel edge. pill: mode switches in a bar. */
  variant?: 'underline' | 'pill';
  size?: Size;
  /** Tabs share the width equally. */
  stretch?: boolean;
  /** Accessible name of the tab list. */
  'aria-label'?: string;
  /** Prefix for tab and panel ids, to connect <TabPanel>. */
  idBase?: string;
  className?: string;
}

/** Controlled tabs. Arrow keys move between tabs. Render the content yourself, or in a <TabPanel>. */
export function Tabs<T extends string = string>({ value, onChange, items, variant = 'underline', size = 'md', stretch, idBase, className, ...aria }: TabsProps<T>) {
  const list = useRef<HTMLDivElement | null>(null);
  const onKeyDown = (event: KeyboardEvent) => {
    const enabled = items.filter((item) => !item.disabled);
    const at = enabled.findIndex((item) => item.value === value);
    let next = -1;
    if (event.key === 'ArrowRight') next = (at + 1) % enabled.length;
    else if (event.key === 'ArrowLeft') next = (at - 1 + enabled.length) % enabled.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = enabled.length - 1;
    if (next < 0 || !enabled[next]) return;
    event.preventDefault();
    onChange(enabled[next].value);
    list.current?.querySelector<HTMLElement>(`[data-tab="${CSS.escape(enabled[next].value)}"]`)?.focus();
  };

  return (
    <div
      ref={list}
      role="tablist"
      aria-label={aria['aria-label']}
      onKeyDown={onKeyDown}
      className={cn(
        'flex shrink-0 items-stretch',
        variant === 'underline' ? 'gap-3 border-b border-line' : 'gap-0.5',
        variant === 'underline' && (size === 'sm' ? 'h-8' : 'h-9'),
        className,
      )}
    >
      {items.map((item) => {
        const selected = item.value === value;
        return (
          <button
            key={item.value}
            type="button"
            role="tab"
            id={idBase ? `${idBase}-tab-${item.value}` : undefined}
            aria-controls={idBase ? `${idBase}-panel-${item.value}` : undefined}
            aria-selected={selected}
            aria-label={item.ariaLabel}
            data-tab={item.value}
            tabIndex={selected ? 0 : -1}
            disabled={item.disabled}
            onClick={() => onChange(item.value)}
            className={cn(
              'relative inline-flex select-none items-center justify-center gap-1.5 whitespace-nowrap font-medium transition-colors duration-150 focus-ring-inset disabled:opacity-45',
              size === 'sm' ? 'text-xs' : 'text-sm',
              stretch && 'flex-1',
              variant === 'underline'
                ? cn('-mb-px border-b-2 px-0.5', selected ? 'border-ink text-ink' : 'border-transparent text-muted hover:text-ink')
                : cn('rounded-sm px-2.5', size === 'sm' ? 'h-6' : 'h-7', selected ? 'bg-press text-ink' : 'text-muted hover:bg-hover hover:text-ink'),
            )}
          >
            {renderIcon(item.icon, 'size-3.5 shrink-0')}
            {item.label}
            {item.count != null && (
              <span className={cn('rounded-full px-1.5 text-2xs tnum', selected ? 'bg-panel-3 text-ink' : 'bg-panel-2 text-muted')}>{item.count}</span>
            )}
            {item.trailing}
          </button>
        );
      })}
    </div>
  );
}

export interface TabPanelProps {
  /** The same `idBase` as on <Tabs>. */
  idBase: string;
  value: string;
  children?: ReactNode;
  className?: string;
}

/** Optional wrapper that ties content to its tab for assistive tech. */
export function TabPanel({ idBase, value, children, className }: TabPanelProps) {
  return (
    <div role="tabpanel" id={`${idBase}-panel-${value}`} aria-labelledby={`${idBase}-tab-${value}`} className={className}>
      {children}
    </div>
  );
}
