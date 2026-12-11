/**
 * Plain words for what the shell shows: who did something, when, what a workspace needs,
 * what an agent is doing, and a conflict as one sentence. Pure: no React, no store.
 */
import { AGENTS } from '@/model/types';
import type { AgentKind, Author, ChangeLayer, Conflict, Json, PersonId, Project, PullRequest, ThreadStatus, Time, WaitingKind, Workspace, WorkspaceRuns } from '@/model/types';
import { nodeLabel } from '@/sim/files';
import type { Tone } from '@/ui';

export const plural = (n: number, one: string, many = `${one}s`): string => `${n} ${n === 1 ? one : many}`;
export const personOf = (p: Project, id: PersonId) => p.people.find((x) => x.id === id);
export const firstName = (p: Project, id: PersonId): string => (personOf(p, id)?.name ?? id).split(' ')[0]!;
export const possessive = (name: string): string => (name.endsWith('s') ? `${name}'` : `${name}'s`);
export const baseName = (file: string): string => file.split('/').pop() ?? file;

/** "You", "Maya Kovac", "Claude Code", "CI". */
export function authorWords(p: Project, by: Author, me: PersonId): string {
  if (by.kind === 'person') return by.id === me ? 'You' : (personOf(p, by.id)?.name ?? by.id);
  return by.kind === 'agent' ? AGENTS[by.agent].label : 'CI';
}
/**
 * Who opened a pull request, from its own record (`openedBy`): an agent opens it for the person it
 * works for. A pull request recorded before that field existed falls back to its activity line, then
 * to its author.
 */
export function openerOf(p: Project, pr: PullRequest): Author {
  if (pr.openedBy) return pr.openedBy;
  const line = p.activity.find((a) => a.kind === 'pr' && a.text.startsWith(`Opened pull request #${pr.number}:`));
  return line?.by ?? { kind: 'person', id: pr.author };
}
/** "opened by Claude Code just now", "opened by you 2 days ago". */
export function openedWords(p: Project, pr: PullRequest, me: PersonId, now: Time = Date.now()): string {
  const who = authorWords(p, openerOf(p, pr), me);
  return `opened by ${who === 'You' ? 'you' : who} ${ago(pr.createdAt, now)}`;
}
/** Who made an unsaved change: you, or the assistant. */
export const editorWords = (by: Author, me: PersonId): string => (by.kind === 'person' && by.id === me ? 'You' : by.kind === 'agent' ? 'Assistant' : 'Teammate');
export const authorColor = (p: Project, by: Author): string | undefined => (by.kind === 'person' ? personOf(p, by.id)?.color : by.kind === 'agent' ? (by.agent === 'robodev' ? '#5f6571' : '#d9480f') : '#5f6571');

/** How long ago something happened. Never a prediction. */
export function ago(at: Time, now: Time = Date.now()): string {
  const s = Math.max(0, now - at) / 1000;
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86_400) return `${Math.floor(s / 3600)} h ago`;
  const d = Math.floor(s / 86_400);
  return d === 1 ? 'yesterday' : `${d} days ago`;
}

/** What a workspace needs from you, as the thing to do. */
export function waitingWords(kind: WaitingKind, text: string): string {
  return kind === 'answer' ? 'Answer the agent' : text;
}

export interface AgentWords {
  /** "Claude Code is working" */
  text: string;
  /** "working" */
  short: string;
  tone: Tone;
  pulse: boolean;
}
/** An agent's status in words, when it is working or waiting. Nothing for an agent that is done or idle. */
export function agentWords(agent: { kind: AgentKind; status: ThreadStatus } | undefined): AgentWords | undefined {
  if (!agent) return undefined;
  const name = AGENTS[agent.kind].label;
  switch (agent.status) {
    case 'working': return { text: `${name} is working`, short: 'working', tone: 'accent', pulse: true };
    case 'question': return { text: `${name} has a question`, short: 'has a question', tone: 'warn', pulse: false };
    case 'plan-review': return { text: `${name} waits for the plan`, short: 'plan to approve', tone: 'violet', pulse: false };
    case 'stopped': return { text: `${name} was stopped`, short: 'stopped', tone: 'neutral', pulse: false };
    default: return undefined;
  }
}

/** Where a workspace runs for you, in two or three words. */
export function placeWords(p: Project, ws: Workspace, runs: WorkspaceRuns): string {
  if (ws.kind === 'base') return 'read-only';
  if (ws.status === 'merged') return 'merged';
  if (ws.status === 'parked') return 'parked';
  if (runs === 'cloud') return 'cloud agent';
  if (runs === 'preview') return `${possessive(firstName(p, ws.owner))} branch`;
  return 'local';
}

export const LAYER_GROUPS: { label: string; layers: ChangeLayer[] }[] = [
  { label: 'Screens', layers: ['screen', 'route'] },
  { label: 'Tokens', layers: ['tokens'] },
  { label: 'Data', layers: ['data'] },
  { label: 'API', layers: ['api'] },
  { label: 'Tests', layers: ['test'] },
  { label: 'States', layers: ['state'] },
  { label: 'Canvas', layers: ['canvas'] },
  { label: 'Demos', layers: ['demo'] },
  { label: 'Plan', layers: ['plan'] },
];

/**
 * A conflict as one plain sentence, "Both changed the Pro card padding: main has 16, yours 12.", and what both
 * sides changed, "the Pro card padding". Written once in the simulator (it knows what elements and tests are
 * called), so the strip, the dialog, Overview and Sign off say the same.
 */
export { conflictSubject, conflictWords } from '@/sim/files';
