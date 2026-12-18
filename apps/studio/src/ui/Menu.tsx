import { useCallback, useId, useState, type MouseEvent, type ReactElement, type ReactNode } from 'react';
import { Check } from 'lucide-react';
import { cn } from './cn';
import { lastInputWasKeyboard } from './focus';
import { hotkeyLabel, useControllable } from './hooks';
import { renderIcon, type IconLike } from './icon';
import { useListNav } from './listnav';
import { FloatingPanel, useTrigger } from './Popover';
import type { Anchor, Placement } from './position';
import { menuRow } from './styles';

export type MenuItem =
  | {
      type?: 'item';
      /** Stable key. Defaults to the label. */
      id?: string;
      label: string;
      icon?: IconLike;
      /** A combo such as "mod+k" (shown as Cmd K / Ctrl K), or literal text. Display only. */
      shortcut?: string;
      /** Muted text after the label. */
      hint?: ReactNode;
      /** true or false makes this a checkable item and shows a check mark column. */
      checked?: boolean;
      disabled?: boolean;
      /** Red text, for destructive actions. */
      danger?: boolean;
      onSelect?: () => void;
      /** Keep the menu open after selecting (toggles). */
      keepOpen?: boolean;
    }
  | { type: 'separator' }
  | { type: 'section'; label: string };

type ActionItem = Extract<MenuItem, { label: string; type?: 'item' }>;

function isAction(item: MenuItem): item is ActionItem {
  return item.type === undefined || item.type === 'item';
}

function shortcutText(shortcut: string): string {
  return shortcut.includes('+') || /^(escape|enter|tab|delete|backspace)$/i.test(shortcut)
    ? hotkeyLabel(shortcut).join(' ')
    : shortcut;
}

interface MenuPanelProps {
  open: boolean;
  onClose: () => void;
  anchor: Anchor;
  insideRefs?: Parameters<typeof FloatingPanel>[0]['insideRefs'];
  items: MenuItem[];
  placement?: Placement;
  'aria-label'?: string;
  /** Minimum width in px. Default 184. */
  minWidth?: number;
  className?: string;
  id?: string;
}

/** The list itself. Menu and ContextMenu put it next to a trigger or a point. */
export function MenuPanel({ open, onClose, anchor, insideRefs, items, placement = 'bottom-start', minWidth = 184, className, id, ...aria }: MenuPanelProps) {
  const base = useId();
  const idOf = (index: number) => `${base}-${index}`;
  const hasChecks = items.some((item) => isAction(item) && item.checked !== undefined);
  const hasIcons = items.some((item) => isAction(item) && item.icon);

  const select = (index: number) => {
    const item = items[index];
    if (!item || !isAction(item) || item.disabled) return;
    if (!item.keepOpen) onClose();
    item.onSelect?.();
  };
  const skip = (index: number) => {
    const item = items[index];
    return !isAction(item) || !!item.disabled;
  };
  const firstEnabled = items.findIndex((_, index) => !skip(index));
  const nav = useListNav({
    open,
    count: items.length,
    skip,
    onSelect: select,
    labelOf: (index) => {
      const item = items[index];
      return isAction(item) ? item.label : '';
    },
    // Opened from the keyboard: start on the first item.
    initial: lastInputWasKeyboard() ? firstEnabled : -1,
    idOf,
  });

  return (
    <FloatingPanel
      open={open}
      onClose={onClose}
      anchor={anchor}
      insideRefs={insideRefs}
      placement={placement}
      autoFocus="panel"
      role="menu"
      id={id}
      aria-label={aria['aria-label']}
      aria-activedescendant={nav.active >= 0 ? idOf(nav.active) : undefined}
      onKeyDown={(event) => {
        if (event.key === 'Tab') {
          event.preventDefault();
          onClose();
          return;
        }
        nav.onKeyDown(event);
      }}
      style={{ minWidth }}
      className={cn('p-1', className)}
    >
      {items.map((item, index) => {
        if (item.type === 'separator') return <div key={index} role="separator" className="-mx-1 my-1 h-px bg-line" />;
        if (item.type === 'section') {
          return (
            <div key={index} role="presentation" className="px-2 pb-1 pt-1.5 text-2xs font-medium text-faint">
              {item.label}
            </div>
          );
        }
        const active = nav.active === index;
        const checkable = item.checked !== undefined;
        return (
          <div
            key={item.id ?? item.label}
            id={idOf(index)}
            role={checkable ? 'menuitemcheckbox' : 'menuitem'}
            aria-checked={checkable ? item.checked : undefined}
            aria-disabled={item.disabled || undefined}
            onPointerMove={() => {
              if (!item.disabled && nav.active !== index) nav.setActive(index);
            }}
            onPointerLeave={() => nav.setActive(-1)}
            onClick={(event: MouseEvent) => {
              event.stopPropagation();
              select(index);
            }}
            className={cn(
              menuRow,
              item.danger && 'text-bad-ink',
              item.disabled ? 'opacity-45' : active && (item.danger ? 'bg-bad-soft' : 'bg-hover'),
            )}
          >
            {hasChecks && (
              <span className="flex size-3.5 shrink-0 items-center justify-center text-blue-ink">
                {item.checked && <Check className="size-3.5" strokeWidth={2.5} aria-hidden />}
              </span>
            )}
            {hasIcons && (
              <span className={cn('flex size-3.5 shrink-0 items-center justify-center', item.danger ? 'text-bad-ink' : 'text-muted')}>
                {renderIcon(item.icon, 'size-3.5')}
              </span>
            )}
            <span className="min-w-0 flex-1 truncate">{item.label}</span>
            {item.hint != null && <span className="shrink-0 text-xs text-muted">{item.hint}</span>}
            {item.shortcut && (
              <span className="shrink-0 pl-3 text-xs text-faint" aria-hidden>
                {shortcutText(item.shortcut)}
              </span>
            )}
          </div>
        );
      })}
    </FloatingPanel>
  );
}

export interface MenuProps {
  /** The button that opens the menu. It gets the click handler and aria state. */
  trigger: ReactElement<any>;
  items: MenuItem[];
  placement?: Placement;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** Accessible name of the list. */
  'aria-label'?: string;
  minWidth?: number;
  className?: string;
}

/** A button-triggered list of actions: icons, shortcuts, separators, check marks, sections. */
export function Menu({ trigger, items, placement = 'bottom-start', open: openProp, onOpenChange, minWidth, className, ...aria }: MenuProps) {
  const [open, setOpen] = useControllable(openProp, false, onOpenChange);
  const id = useId();
  const [triggerNode, triggerRef] = useTrigger(trigger, { open, setOpen, popup: 'menu', controls: id });
  const close = useCallback(() => setOpen(false), [setOpen]);
  return (
    <>
      {triggerNode}
      <MenuPanel
        id={id}
        open={open}
        onClose={close}
        anchor={triggerRef}
        insideRefs={[triggerRef]}
        items={items}
        placement={placement}
        minWidth={minWidth}
        className={className}
        aria-label={aria['aria-label']}
      />
    </>
  );
}

export interface ContextMenuProps {
  items: MenuItem[];
  /** The area that answers to a right click. */
  children: ReactNode;
  'aria-label'?: string;
  className?: string;
}

/** The same list, opened where the pointer is on right click. */
export function ContextMenu({ items, children, className, ...aria }: ContextMenuProps) {
  const [point, setPoint] = useState<{ x: number; y: number } | null>(null);
  const close = useCallback(() => setPoint(null), []);
  return (
    <div
      className={className}
      onContextMenu={(event) => {
        event.preventDefault();
        setPoint({ x: event.clientX, y: event.clientY });
      }}
    >
      {children}
      {point && <MenuPanel open onClose={close} anchor={point} items={items} placement="bottom-start" aria-label={aria['aria-label']} />}
    </div>
  );
}
