import type { CSSProperties } from 'react';
import { cn } from './cn';

export interface SkeletonProps {
  width?: number | string;
  height?: number | string;
  /** A round placeholder (avatars). */
  circle?: boolean;
  className?: string;
  style?: CSSProperties;
}

/** A grey placeholder block while something loads. */
export function Skeleton({ width, height = 12, circle, className, style }: SkeletonProps) {
  return (
    <div
      aria-hidden
      className={cn('animate-pulse bg-panel-3', circle ? 'rounded-full' : 'rounded-xs', className)}
      style={{ width: width ?? (circle ? height : '100%'), height, ...style }}
    />
  );
}
