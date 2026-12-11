/**
 * Plain words and times for Overview.
 *
 * What the shell says too (how long ago, a plural, a conflict, what is waiting, what an agent is
 * doing, where a workspace runs) is the shell's wording, imported from `@/shell/words`, so the
 * top bar, the switcher and Overview cannot drift apart. Only what Overview alone says is written here.
 */
import { useEffect, useState } from 'react';
import type { Time } from '@/model/types';

export { ago, agentWords, baseName, conflictWords, placeWords, plural, possessive, waitingWords } from '@/shell/words';

export const firstName = (name: string): string => name.split(' ')[0] ?? name;
/** "working" → "Working": a word of the shell's at the start of a label. */
export const cap = (s: string): string => s.charAt(0).toUpperCase() + s.slice(1);

/** "A", "A and B", "A, B and C". With `max`: "A, B and 2 more". */
export function list(items: string[], max = Number.POSITIVE_INFINITY): string {
  const shown = items.length > max ? [...items.slice(0, max), `${items.length - max} more`] : items;
  if (shown.length <= 1) return shown[0] ?? '';
  return `${shown.slice(0, -1).join(', ')} and ${shown[shown.length - 1]}`;
}

// ───────────────────────────── time ─────────────────────────────

const DAY = 86_400_000;
const WEEKDAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const two = (n: number): string => String(n).padStart(2, '0');
export const dayStart = (t: Time): number => {
  const d = new Date(t);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
};
export const clock = (t: Time): string => `${two(new Date(t).getHours())}:${two(new Date(t).getMinutes())}`;
/** "Today", "Yesterday", "Monday", "30 Nov". */
export function dayLabel(t: Time, now: Time): string {
  const days = Math.round((dayStart(now) - dayStart(t)) / DAY);
  if (days <= 0) return 'Today';
  if (days === 1) return 'Yesterday';
  const d = new Date(t);
  return days < 7 ? WEEKDAYS[d.getDay()]! : `${d.getDate()} ${MONTHS[d.getMonth()]}`;
}
/** The current time, refreshed so that "5 min ago" stays true while the page is open. */
export function useNow(everyMs = 30_000): Time {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), everyMs);
    return () => clearInterval(id);
  }, [everyMs]);
  return now;
}
