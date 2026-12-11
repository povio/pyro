/**
 * Fuzzy matching for Cmd K: every word of the query has to be in the title or the keywords.
 * A title that starts with the query wins, then a word that starts with it, then a hit anywhere,
 * then a hit in the keywords only. Short typos ("acm151") still find a title by its letters in order.
 */
export interface Match {
  /** Higher is better. */
  score: number;
  /** The part of the title to mark: [start, end). */
  mark?: [number, number];
}

const BREAK = /[\s/._:-]/;

export function match(query: string, title: string, keywords = ''): Match | null {
  const q = query.trim().toLowerCase();
  if (!q) return { score: 0 };
  const t = title.toLowerCase();
  const hay = `${t} ${keywords.toLowerCase()}`;
  const words = q.split(/\s+/);
  if (words.every((w) => hay.includes(w))) {
    const whole = t.indexOf(q);
    const at = whole >= 0 ? whole : t.indexOf(words[0]!);
    const len = whole >= 0 ? q.length : words[0]!.length;
    if (at < 0) return { score: 40 };
    // The closer the title is to what was typed, the better: "Pricing" before "Pricing shows three plans".
    const tight = Math.min(18, (t.length - q.length) * 0.4);
    if (at === 0) return { score: 100 - tight, mark: [0, len] };
    const wordStart = BREAK.test(t[at - 1]!);
    return { score: (wordStart ? 80 : 62) - Math.min(at, 30) * 0.4 - tight * 0.3, mark: [at, at + len] };
  }
  // Letters in order, close together.
  const s = q.replace(/\s+/g, '');
  if (s.length < 3) return null;
  let j = 0;
  let start = -1;
  let end = -1;
  for (let n = 0; n < t.length && j < s.length; n++) {
    if (t[n] !== s[j]) continue;
    if (j === 0) start = n;
    end = n;
    j++;
  }
  if (j < s.length) return null;
  const span = end - start + 1;
  if (span > s.length * 2) return null;
  return { score: 24 - Math.min(12, span - s.length) - Math.min(8, start * 0.3) };
}
