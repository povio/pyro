import type { ComponentProps } from 'react';
import { cn } from './cn';
import { buttonBase, buttonVariant, type ButtonVariant } from './Button';
import { renderIcon, type IconLike } from './icon';
import type { Placement } from './position';
import { Spinner } from './Spinner';
import type { Size } from './styles';
import { Tooltip } from './Tooltip';

export interface IconButtonProps extends Omit<ComponentProps<'button'>, 'children'> {
  /** Required: the accessible name, also shown as the tooltip. */
  label: string;
  icon: IconLike;
  variant?: ButtonVariant;
  size?: Size;
  /** Pressed look for toggles. Sets aria-pressed. */
  pressed?: boolean;
  loading?: boolean;
  /** Shortcut shown in the tooltip, for example "Cmd Z". */
  shortcut?: string;
  /** Set false to drop the tooltip (the label stays as the accessible name). */
  tooltip?: boolean;
  tooltipPlacement?: Placement;
}

const box: Record<Size, string> = { sm: 'size-6', md: 'size-7' };

export function IconButton({
  label,
  icon,
  variant = 'ghost',
  size = 'md',
  pressed,
  loading,
  shortcut,
  tooltip = true,
  tooltipPlacement = 'bottom',
  disabled,
  className,
  type = 'button',
  ...rest
}: IconButtonProps) {
  const button = (
    <button
      type={type}
      aria-label={label}
      aria-pressed={pressed}
      aria-busy={loading || undefined}
      disabled={disabled || loading}
      className={cn(
        buttonBase,
        box[size],
        'px-0',
        buttonVariant[variant],
        variant === 'ghost' && !pressed && 'text-muted hover:text-ink',
        pressed && variant === 'ghost' && 'bg-press text-ink hover:bg-press',
        pressed && variant === 'default' && 'bg-panel-3 hover:bg-panel-3',
        className,
      )}
      {...rest}
    >
      {loading ? <Spinner size={14} /> : renderIcon(icon, size === 'sm' ? 'size-3.5' : 'size-4')}
    </button>
  );
  if (!tooltip) return button;
  return (
    <Tooltip content={label} shortcut={shortcut} placement={tooltipPlacement}>
      {button}
    </Tooltip>
  );
}
