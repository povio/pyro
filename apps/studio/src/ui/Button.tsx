import type { ComponentProps, ReactNode } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';
import { Spinner } from './Spinner';
import type { Size } from './styles';

export type ButtonVariant = 'primary' | 'default' | 'ghost' | 'danger';

export interface ButtonProps extends Omit<ComponentProps<'button'>, 'children'> {
  variant?: ButtonVariant;
  size?: Size;
  /** Leading icon: a lucide icon component or an element. */
  icon?: IconLike;
  /** Trailing icon, for example a chevron on a button that opens a menu. */
  iconRight?: IconLike;
  /** Shows a spinner in place of the leading icon and blocks clicks. */
  loading?: boolean;
  /** Pressed look for toggle buttons. Sets aria-pressed. */
  pressed?: boolean;
  /** Stretch to the container width. */
  block?: boolean;
  children?: ReactNode;
}

export const buttonVariant: Record<ButtonVariant, string> = {
  primary: 'border-transparent bg-accent text-on-solid hover:bg-accent-hover active:bg-accent-hover',
  default: 'border-line bg-panel text-ink hover:bg-panel-2 active:bg-panel-3',
  ghost: 'border-transparent bg-transparent text-ink hover:bg-hover active:bg-press',
  danger: 'border-transparent bg-bad text-on-solid hover:bg-bad-hover active:bg-bad-hover',
};

export const buttonSize: Record<Size, string> = {
  sm: 'h-6 gap-1 px-2 text-xs',
  md: 'h-7 gap-1.5 px-2.5 text-sm',
};

export const buttonBase =
  'inline-flex shrink-0 select-none items-center justify-center whitespace-nowrap rounded-sm border font-medium transition-colors duration-150 disabled:opacity-50';

export function Button({
  variant = 'default',
  size = 'md',
  icon,
  iconRight,
  loading,
  pressed,
  block,
  disabled,
  className,
  children,
  type = 'button',
  ...rest
}: ButtonProps) {
  const iconClass = 'size-3.5 shrink-0';
  return (
    <button
      type={type}
      disabled={disabled || loading}
      aria-busy={loading || undefined}
      aria-pressed={pressed}
      className={cn(
        buttonBase,
        buttonSize[size],
        buttonVariant[variant],
        pressed && variant === 'default' && 'bg-panel-3 hover:bg-panel-3',
        pressed && variant === 'ghost' && 'bg-press hover:bg-press',
        block && 'w-full',
        className,
      )}
      {...rest}
    >
      {loading ? <Spinner size={14} /> : renderIcon(icon, iconClass)}
      {typeof children === 'string' || typeof children === 'number' ? <span className="truncate">{children}</span> : children}
      {renderIcon(iconRight, cn(iconClass, variant === 'default' || variant === 'ghost' ? 'text-muted' : ''))}
    </button>
  );
}
