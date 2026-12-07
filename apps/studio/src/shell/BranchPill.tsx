/**
 * A branch name that gives way in the middle when there is no room: `studio/acme-160-onb…checklist`.
 * The end of a branch name is what tells two branches apart, so it stays; the full name is in the
 * tooltip. Branch names are set in the mono font, so what fits is a count of characters.
 */
import { useLayoutEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { GitBranch } from 'lucide-react';
import { Pill, Tooltip, cn } from '@/ui';

/** The most of the start that is kept at the tightest, in characters: `studio/acme`. */
const HEAD_KEPT = 11;
/** A last word longer than this is cut to its end. */
const TAIL_MAX = 14;

/** `studio/acme-160-onboarding-checklist` → [`studio/acme-160-onboarding-`, `checklist`]. A name of one word is all head. */
export function splitBranch(name: string): [string, string] {
  const cut = Math.max(name.lastIndexOf('-'), name.lastIndexOf('/'), name.lastIndexOf('_')) + 1;
  if (cut <= 0 || cut >= name.length) return [name, ''];
  const at = Math.max(cut, name.length - TAIL_MAX);
  return [name.slice(0, at), name.slice(at)];
}
/** The fewest characters a branch name is cut down to (the ellipsis is one of them). */
export function branchFloor(name: string): number {
  const [head, tail] = splitBranch(name);
  const floor = Math.min(head.length, HEAD_KEPT) + 1 + tail.length;
  // A short name stays whole: an ellipsis that saves three characters costs more than it gives.
  return name.length - floor < 4 ? name.length : floor;
}
/** The name in `room` characters: whole when it fits, else the start, an ellipsis and the last word. */
export function middleCut(name: string, room: number): string {
  if (room >= name.length) return name;
  const [head, tail] = splitBranch(name);
  const keep = Math.max(1, room - 1 - tail.length);
  return `${head.slice(0, Math.min(keep, head.length)).replace(/[-/_]$/, '')}…${tail}`;
}

/**
 * The name alone, cut in the middle to the width it is given. It asks for the width of the whole
 * name and shows what fits in the width it gets, so it grows back when there is room again.
 * Its parent must let it shrink (`min-w-0`).
 */
export function BranchName({ name, className }: { name: string; className?: string }) {
  const box = useRef<HTMLSpanElement | null>(null);
  const whole = useRef<HTMLSpanElement | null>(null);
  const [room, setRoom] = useState(name.length);
  useLayoutEffect(() => {
    const el = box.current;
    const full = whole.current;
    if (!el || !full) return;
    const measure = () => {
      const width = full.getBoundingClientRect().width;
      if (!width) return;
      // Half a pixel of slack: widths are fractional, and a name that fits must not lose a character to rounding.
      setRoom(Math.floor(((el.getBoundingClientRect().width + 0.5) * name.length) / width));
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const watch = new ResizeObserver(measure);
    watch.observe(el);
    return () => watch.disconnect();
  }, [name]);
  const shown = middleCut(name, room);
  return (
    // Left-aligned by name: inside a button, text would otherwise be centred in the unseen full width.
    <span ref={box} data-branch-box="" className={cn('grid min-w-0 justify-items-start overflow-hidden whitespace-nowrap text-left', className)}>
      {/* The whole name, unseen, keeps asking for its full width. */}
      <span ref={whole} data-branch-whole="" aria-hidden className="invisible col-start-1 row-start-1 w-max">{name}</span>
      <span className="col-start-1 row-start-1">{shown}</span>
    </span>
  );
}

/**
 * The branch as a pill. In the top bar it keeps the whole name: everything next to it gives way
 * first. Only with `cut` (a window too narrow even for the ticket key, the branch and the status
 * dots) may it shrink, in its middle, down to its floor (`studio/acme…checklist`). `ch` here is the
 * width of one mono character.
 */
export function BranchPill({ name, cut = false, hint, className }: { name: string; cut?: boolean; hint?: ReactNode; className?: string }) {
  return (
    <Tooltip content={hint ?? name} placement="bottom">
      <span className={cn('flex font-mono text-[11.5px]', cut ? 'min-w-0 shrink' : 'shrink-0')} style={cut ? { minWidth: `calc(${branchFloor(name)}ch + 38px)` } : undefined}>
        <Pill icon={GitBranch} mono className={cn('min-w-0 shrink bg-panel', className)}>
          <BranchName name={name} />
        </Pill>
      </span>
    </Tooltip>
  );
}
