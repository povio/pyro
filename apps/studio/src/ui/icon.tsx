import { createElement, isValidElement, type ComponentType, type ReactElement, type ReactNode } from 'react';
import type { LucideIcon } from 'lucide-react';

/**
 * An icon prop: a lucide icon component (`icon={Save}`, sized by the kit) or a ready element
 * (`icon={<StatusDot tone="ok" />}`, rendered as given).
 */
export type IconLike = LucideIcon | ComponentType<{ className?: string }> | ReactElement;

export function renderIcon(icon: IconLike | null | undefined, className?: string): ReactNode {
  if (!icon) return null;
  if (isValidElement(icon)) return icon;
  return createElement(icon as ComponentType<{ className?: string; 'aria-hidden'?: boolean }>, {
    className,
    'aria-hidden': true,
  });
}
