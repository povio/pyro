import type { Ref, RefCallback, RefObject } from 'react';

/* Shared class strings and small helpers. Internal to the kit. */

export type Size = 'sm' | 'md';
export type Tone = 'neutral' | 'blue' | 'ok' | 'warn' | 'bad' | 'accent' | 'violet';

/** Tinted background, readable text and a matching border. */
export const toneSoft: Record<Tone, string> = {
  neutral: 'bg-panel-2 text-muted border-line',
  blue: 'bg-blue-soft text-blue-ink border-blue-line',
  ok: 'bg-ok-soft text-ok-ink border-ok-line',
  warn: 'bg-warn-soft text-warn-ink border-warn-line',
  bad: 'bg-bad-soft text-bad-ink border-bad-line',
  accent: 'bg-accent-soft text-accent-ink border-accent-line',
  violet: 'bg-violet-soft text-violet-ink border-violet-line',
};

/** Filled background with white text. */
export const toneSolid: Record<Tone, string> = {
  neutral: 'bg-muted text-panel border-transparent',
  blue: 'bg-blue text-on-solid border-transparent',
  ok: 'bg-ok text-on-solid border-transparent',
  warn: 'bg-warn text-on-solid border-transparent',
  bad: 'bg-bad text-on-solid border-transparent',
  accent: 'bg-accent text-on-solid border-transparent',
  violet: 'bg-violet text-on-solid border-transparent',
};

export const toneText: Record<Tone, string> = {
  neutral: 'text-muted',
  blue: 'text-blue-ink',
  ok: 'text-ok-ink',
  warn: 'text-warn-ink',
  bad: 'text-bad-ink',
  accent: 'text-accent-ink',
  violet: 'text-violet-ink',
};

export const toneFill: Record<Tone, string> = {
  neutral: 'bg-faint',
  blue: 'bg-blue',
  ok: 'bg-ok',
  warn: 'bg-warn',
  bad: 'bg-bad',
  accent: 'bg-accent',
  violet: 'bg-violet',
};

/** The box around a text control. */
export const fieldBox =
  'flex items-center rounded-sm border border-line bg-field text-ink transition-[border-color,box-shadow] duration-150 field-ring hover:border-line-strong';
export const fieldInvalid = 'border-bad hover:border-bad';
export const fieldDisabled = 'opacity-55 pointer-events-none';
export const fieldSize: Record<Size, string> = {
  sm: 'h-6 gap-1 px-1.5 text-xs',
  md: 'h-7 gap-1.5 px-2 text-sm',
};
export const fieldInput =
  'h-full w-full min-w-0 flex-1 bg-transparent p-0 text-inherit outline-none placeholder:text-faint';

/** A floating surface: menus, popovers, listboxes. */
export const popSurface = 'rounded-md border border-line bg-panel text-ink shadow-pop';

/** A row inside a floating list. */
export const menuRow =
  'flex h-7 w-full select-none items-center gap-2 rounded-sm px-2 text-left text-sm text-ink';

export function mergeRefs<T>(...refs: (Ref<T> | undefined | null)[]): RefCallback<T> {
  return (node) => {
    for (const ref of refs) {
      if (typeof ref === 'function') ref(node);
      else if (ref) (ref as RefObject<T | null>).current = node;
    }
  };
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}
