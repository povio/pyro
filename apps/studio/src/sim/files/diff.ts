/**
 * Line diffs. A hunk holds only changed lines; `line` is the 1-based line in the NEW text where
 * the hunk starts (for a pure deletion: the line that now follows the removed ones).
 */
import type { FileEdit, Hunk } from '@/model/types';

/** LCS line diff. Edits that touch each other become one hunk. */
export function diffLines(a: readonly string[], b: readonly string[]): Hunk[] {
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const n = endA - start;
  const m = endB - start;
  if (!n && !m) return [];
  // lcs[i * w + j] = longest common subsequence of a[start + i ..] and b[start + j ..]
  const w = m + 1;
  const lcs = new Uint32Array((n + 1) * w);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) lcs[i * w + j] = a[start + i] === b[start + j] ? lcs[(i + 1) * w + j + 1]! + 1 : Math.max(lcs[(i + 1) * w + j]!, lcs[i * w + j + 1]!);
  }
  const hunks: Hunk[] = [];
  let cur: Hunk | null = null;
  let i = 0;
  let j = 0;
  const open = (): Hunk => {
    if (!cur) hunks.push((cur = { line: start + j + 1, del: [], add: [] }));
    return cur;
  };
  while (i < n || j < m) {
    if (i < n && j < m && a[start + i] === b[start + j]) {
      cur = null;
      i++;
      j++;
    } else if (i < n && (j === m || lcs[(i + 1) * w + j]! >= lcs[i * w + j + 1]!)) {
      open().del.push(a[start + i]!);
      i++;
    } else {
      open().add.push(b[start + j]!);
      j++;
    }
  }
  return hunks;
}

type Token = { kind: 'keep' } | { kind: 'add'; text: string } | { kind: 'del'; text: string };

/**
 * Several edits of one file, oldest first, as one: the diff from before the first to after the last.
 * A line added by one edit and changed by a later one shows once, with its final text.
 * null = the file was created and deleted again, or nothing is left of the edits.
 */
export function composeEdits(edits: readonly FileEdit[]): { isNew: boolean; isDeleted: boolean; hunks: Hunk[] } | null {
  if (!edits.length) return null;
  const startsNew = !!edits[0]!.isNew;
  const endsDeleted = !!edits[edits.length - 1]!.isDeleted;
  if (startsNew && endsDeleted) return null;
  // The file as tokens: lines still as they were, lines added, and tombstones of removed original lines.
  const doc: Token[] = [];
  const live = (t: Token) => t.kind !== 'del';
  let known = 0;
  for (const edit of edits) {
    for (const hunk of edit.hunks) {
      // Original lines the edits have not reached yet are still there, in order.
      const need = hunk.line - 1 + hunk.del.length;
      for (known = doc.filter(live).length; known < need && !startsNew; known++) doc.push({ kind: 'keep' });
      let at = 0;
      for (let seen = 0; at < doc.length && seen < hunk.line - 1; at++) if (live(doc[at]!)) seen++;
      for (const text of hunk.del) {
        while (at < doc.length && !live(doc[at]!)) at++;
        if (at >= doc.length) break;
        if (doc[at]!.kind === 'keep') doc[at++] = { kind: 'del', text };
        else doc.splice(at, 1);
      }
      doc.splice(at, 0, ...hunk.add.map((text): Token => ({ kind: 'add', text })));
    }
  }
  const hunks: Hunk[] = [];
  let cur: Hunk | null = null;
  let line = 1;
  for (const t of doc) {
    if (t.kind === 'keep') {
      cur = null;
      line++;
      continue;
    }
    if (!cur) hunks.push((cur = { line, del: [], add: [] }));
    if (t.kind === 'del') cur.del.push(t.text);
    else {
      cur.add.push(t.text);
      line++;
    }
  }
  const real = hunks.filter((h) => h.del.length !== h.add.length || h.del.some((l, i) => l !== h.add[i]));
  if (!real.length && !startsNew && !endsDeleted) return null;
  return { isNew: startsNew, isDeleted: endsDeleted, hunks: real };
}
