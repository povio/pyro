/**
 * What the chat shows, in order: the thread's messages, plus what happened in the same workspace
 * that is not a message: test runs you started, commits nobody's work summary covers (your own
 * saves, a teammate's pulled commits), the pull request your own Share opened, and each update
 * from main.
 */
import { branchCommits } from '@/model/git';
import type { Commit, Message, Project, TestRun, Thread, Time, Workspace } from '@/model/types';

export type Entry =
  | { kind: 'message'; id: string; at: Time; message: Message }
  | { kind: 'run'; id: string; at: Time; run: TestRun }
  | { kind: 'commit'; id: string; at: Time; commit: Commit }
  /** A thin line for something Studio did, as the agent's own notes are ("Pull request #128 opened"). */
  | { kind: 'note'; id: string; at: Time; text: string; tone?: 'info' | 'ok' | 'warn' };

/** Survives "Update from main", which replays a branch's commits under new ids. */
export const commitKey = (c: Commit): string => `${c.at}|${c.message}`;

/** The commit of a work summary as the branch has it now (its id changes when the branch is updated from main). */
export function commitOnBranch(p: Project, ws: Workspace, id: string | undefined): Commit | undefined {
  const c = id ? p.commits[id] : undefined;
  if (!c) return undefined;
  return branchCommits(p, ws.branch).find((x) => commitKey(x) === commitKey(c)) ?? c;
}

/** The activity line the store writes for "Update from main": "Updated <branch> from main (2 commits)". */
const UPDATED = /^Updated \S+ from \S+ \((\d+) commits?\)$/;

export function timeline(p: Project, ws: Workspace, thread: Thread): Entry[] {
  const messages: Entry[] = thread.messages.map((m) => ({ kind: 'message', id: m.id, at: m.at, message: m }));
  const extra: Entry[] = [];
  const shownRuns = new Set(thread.messages.flatMap((m) => (m.kind === 'tests' ? [m.run] : [])));
  for (const r of Object.values(p.runs)) {
    if (r.workspace === ws.id && r.by.kind === 'person' && !shownRuns.has(r.id) && r.startedAt >= thread.startedAt) extra.push({ kind: 'run', id: r.id, at: r.startedAt, run: r });
  }
  const covered = new Set(thread.messages.flatMap((m) => (m.kind === 'work' && m.commit && p.commits[m.commit] ? [commitKey(p.commits[m.commit]!)] : [])));
  for (const c of branchCommits(p, ws.branch)) {
    // The plan file's own commits (the proposal, an approval) are told by the plan card.
    if (c.at < thread.startedAt || covered.has(commitKey(c)) || c.changes.every((ch) => ch.layer === 'plan')) continue;
    extra.push({ kind: 'commit', id: `c-${c.id}`, at: c.at, commit: c });
  }
  // An agent that opens the pull request says so in the thread; your own Share gets the same line.
  const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (pr && pr.createdAt >= thread.startedAt && !thread.messages.some((m) => m.kind === 'note' && m.text.includes(`#${pr.number}`))) {
    extra.push({ kind: 'note', id: `pr-${pr.number}`, at: pr.createdAt, text: `Pull request #${pr.number} opened`, tone: 'ok' });
  }
  // Base's commits come in without a commit of this branch to show for it: one line says when.
  for (const a of p.activity) {
    const n = a.workspace === ws.id && a.at >= thread.startedAt ? Number(UPDATED.exec(a.text)?.[1] ?? 0) : 0;
    if (n > 0) extra.push({ kind: 'note', id: `up-${a.id}`, at: a.at, text: `Brought in ${n} ${n === 1 ? 'commit' : 'commits'} from ${p.baseBranch}` });
  }
  if (!extra.length) return messages;
  extra.sort((a, b) => a.at - b.at);
  const out: Entry[] = [];
  let i = 0;
  for (const m of messages) {
    while (i < extra.length && extra[i]!.at < m.at) out.push(extra[i++]!);
    out.push(m);
  }
  return [...out, ...extra.slice(i)];
}
