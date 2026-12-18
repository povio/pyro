/**
 * The mock agent, as pure functions over Project: how a thread's scripted turns play.
 * The store's clock (store/agent.ts) calls these over time; the world (acme.ts) calls them to
 * leave a turn half played.
 *
 * A turn is a list of beats, in this order: say · work (the steps tick) · commit · tests ·
 * pull request · closing text · question · plan proposal. `thread.cursor.beat` is the next beat.
 * A thread plays while its status is `working` and its first turn is `auto`; a turn that waits
 * (plan approval, an answer, a message) is made `auto` by triggerTurn.
 */
import { addActivity, commitChanges, commitRemote, patchThread, patchWs, pushWorkspace, rebaseWorking, runTestsNow, share, triggerTurn } from '@/model/actions';
import { newId } from '@/model/git';
import { AGENTS } from '@/model/types';
import type { AgentKind, Author, ChangePlan, CommitId, Json, Message, PersonId, Project, ScriptTurn, Thread, ThreadId, Ticket, TicketKey, Time, WorkspaceId } from '@/model/types';
import { loadSampleData } from '@/sim/backend';

/** About how long one step takes when the demo plays live. */
export const STEP_MS = 1200;

export type Beat = 'say' | 'work' | `step:${number}` | 'commit' | 'tests' | 'pr' | 'done' | 'ask' | 'plan';
export function beatsOf(turn: ScriptTurn): Beat[] {
  const out: Beat[] = [];
  if (turn.say) out.push('say');
  if (turn.work) {
    out.push('work');
    turn.work.steps.forEach((_, i) => out.push(`step:${i}`));
    out.push('commit');
  }
  if (turn.runTests) out.push('tests');
  if (turn.openPr) out.push('pr');
  if (turn.done) out.push('done');
  if (turn.ask) out.push('ask');
  if (turn.proposePlan) out.push('plan');
  return out;
}
export const isPlaying = (t: Thread | undefined): boolean => !!t && t.status === 'working' && t.script[0]?.when === 'auto';

/** How long a beat takes when the demo plays live: a step its own `ms`, anything else a little less than a step. */
export function waitBefore(turn: ScriptTurn, beat: Beat | undefined, stepMs = STEP_MS): number {
  return beat?.startsWith('step:') ? (turn.work?.steps[Number(beat.slice(5))]?.ms ?? stepMs) : Math.round(stepMs * 0.7);
}

/**
 * Holds a thread's turn where it is until its project is opened (`releaseHeld`). The demo's seeded agents are
 * held, so a story opened later still finds them at work, and their turn plays from that moment.
 */
export function holdThread(p: Project, threadId: ThreadId): Project {
  const t = p.threads[threadId];
  return t?.cursor && !t.cursor.held ? patchThread(p, threadId, { cursor: { ...t.cursor, held: true } }) : p;
}
/** Lets every held turn of a project go on from `at`: its next beat is due as long after `at` as that beat takes. */
export function releaseHeld(p: Project, at: Time): Project {
  let project = p;
  for (const t of Object.values(p.threads)) {
    if (!t.cursor?.held) continue;
    const turn = t.script[0];
    const due = at + (turn ? waitBefore(turn, beatsOf(turn)[t.cursor.beat]) : 0);
    project = patchThread(project, t.id, { cursor: { beat: t.cursor.beat, due } });
  }
  return project;
}

/** The work step a cloud agent's last turn ends with: its preview gets the sample data. */
export const SAMPLE_DATA_STEP = 'Load sample data into the preview';
/** A turn the user asked for in the chat (a follow-up message), as opposed to a turn of the ticket's script. */
export const isChatTurn = (turn: ScriptTurn | undefined): boolean => !!turn && turn.id.startsWith('chat-');

/**
 * Queues a turn the user asked for in the chat. It plays next: at once when the agent is free, after
 * the turn in progress when it is busy. Afterwards the thread goes back to what it was waiting for
 * (an answer, a plan approval, "continue"), so a follow-up never swallows a question.
 */
export function queueTurn(p: Project, threadId: ThreadId, turn: ScriptTurn): Project {
  const t = p.threads[threadId];
  if (!t) return p;
  if (isPlaying(t)) {
    // Behind the turn in progress, and behind follow-ups that are already waiting.
    let at = 1;
    while (isChatTurn(t.script[at])) at++;
    return patchThread(p, threadId, { script: [...t.script.slice(0, at), { ...turn, when: 'auto' }, ...t.script.slice(at)] });
  }
  const back: Thread['status'] = t.status === 'idle' || t.status === 'working' ? 'done' : t.status;
  return patchThread(p, threadId, { script: [{ ...turn, when: 'auto', then: back }, ...t.script], status: 'working', cursor: undefined });
}

type NewMessage = Message extends infer M ? (M extends Message ? Omit<M, 'id' | 'at'> : never) : never;
type WorkMessage = Extract<Message, { kind: 'work' }>;

/** Starts a thread in a workspace. */
export function newThread(p: Project, wsId: WorkspaceId, input: { agent: AgentKind; startedBy: PersonId; at: Time; script?: ScriptTurn[]; messages?: Message[]; status?: Thread['status']; id?: ThreadId }): { project: Project; thread: Thread } {
  const ws = p.workspaces[wsId]!;
  const script = input.script ?? [];
  const thread: Thread = { id: input.id ?? newId('th'), workspace: wsId, agent: input.agent, startedBy: input.startedBy, status: input.status ?? (script[0]?.when === 'auto' ? 'working' : 'idle'), messages: input.messages ?? [], startedAt: input.at, script };
  const project = patchWs({ ...p, threads: { ...p.threads, [thread.id]: thread } }, wsId, { threads: [...ws.threads, thread.id] });
  return { project, thread };
}

/** Plays the next beat of a thread's first turn. Nothing happens when the thread is not playing. */
export function playBeat(p: Project, threadId: ThreadId, at: Time, stepMs = STEP_MS): Project {
  const t = p.threads[threadId];
  if (!t || !isPlaying(t)) return p;
  const ws = p.workspaces[t.workspace];
  const turn = t.script[0]!;
  const beats = beatsOf(turn);
  const index = Math.min(t.cursor?.beat ?? 0, beats.length);
  const agent: Author = { kind: 'agent', agent: t.agent };
  const cloud = AGENTS[t.agent].runs === 'cloud';
  let project = p;
  const post = (m: NewMessage) => {
    project = patchThread(project, threadId, { messages: [...project.threads[threadId]!.messages, { id: newId('m'), at, ...m } as Message] });
  };
  const patchWork = (fn: (w: WorkMessage) => WorkMessage) => {
    const messages = project.threads[threadId]!.messages;
    const i = messages.findLastIndex((m) => m.kind === 'work' && m.status === 'running');
    if (i >= 0) project = patchThread(project, threadId, { messages: messages.map((m, k) => (k === i && m.kind === 'work' ? fn(m) : m)) });
  };
  const beat = beats[index];
  if (beat === 'say') post({ kind: 'agent', text: turn.say! });
  else if (beat === 'work') post({ kind: 'work', title: turn.work!.title, status: 'running', steps: turn.work!.steps.map((s, i) => ({ text: s.text, status: i === 0 ? 'running' : 'todo', ...(s.files ? { files: s.files } : {}) })), raw: [] });
  else if (beat?.startsWith('step:')) {
    const i = Number(beat.slice(5));
    const raw = turn.work!.raw ?? [];
    const total = turn.work!.steps.length;
    patchWork((w) => ({ ...w, steps: w.steps.map((s, k) => ({ ...s, status: k <= i ? 'done' : k === i + 1 ? 'running' : 'todo' })), raw: raw.slice(0, Math.ceil(((i + 1) / total) * raw.length)) }));
  } else if (beat === 'commit') {
    const work = turn.work!;
    let commit: CommitId | undefined;
    if (ws && work.changes?.length) {
      const meta = { message: work.commitMessage ?? work.title, author: agent, at };
      // A cloud agent commits on GitHub; a local one in your worktree, under your unsaved changes.
      const res = cloud ? commitRemote(project, ws.branch, work.changes, meta, ws.checkedOutBy.length > 0) : commitChanges(project, ws.branch, work.changes, meta);
      project = res.project;
      commit = res.commit?.id;
      if (!cloud) project = rebaseWorking(project, ws.id);
      if (res.commit) project = addActivity(project, { at, by: agent, kind: 'commit', text: res.commit.message.split('\n')[0]!, ticket: ws.ticket, workspace: ws.id });
      // Every turn's commit is pushed, like a Save. While a teammate's commits are not pulled it stays local.
      if (res.commit && !cloud) {
        const pushed = pushWorkspace(project, ws.id, agent, at);
        if (pushed.ok) project = pushed.project;
      }
    }
    patchWork((w) => ({ ...w, status: 'done', endedAt: at, ...(commit ? { commit } : {}), steps: w.steps.map((s) => ({ ...s, status: 'done' })), raw: work.raw ?? w.raw }));
  } else if (beat === 'tests' && ws) {
    const res = runTestsNow(project, ws.id, { plans: turn.runTests, by: agent, at });
    project = res.project;
    if (res.run) post({ kind: 'tests', run: res.run.id });
  } else if (beat === 'pr' && ws) {
    const shared = share(project, ws.id, t.startedBy, at, { by: agent, ignoreUnsaved: true });
    if (shared.ok) {
      project = shared.project;
      // A cloud agent fills the preview it creates, so the pull request can be reviewed on real-looking data.
      const preview = cloud && shared.opened ? project.prs[shared.pr]?.preview : undefined;
      const loaded = preview ? loadSampleData(project, preview, at) : undefined;
      if (loaded?.ok) project = loaded.project;
      post({ kind: 'note', text: shared.opened ? `Pull request #${shared.pr} opened` : shared.pushed ? `Pushed to pull request #${shared.pr}` : `Pull request #${shared.pr} is already open`, tone: 'ok' });
    } else post({ kind: 'note', text: `The pull request was not opened: ${shared.text}`, tone: 'warn' });
  } else if (beat === 'done') post({ kind: 'agent', text: turn.done! });
  else if (beat === 'ask') post({ kind: 'question', text: turn.ask!.text, options: turn.ask!.options });
  else if (beat === 'plan') post({ kind: 'plan', text: turn.proposePlan! });

  const cur = project.threads[threadId]!;
  if (index + 1 < beats.length) return patchThread(project, threadId, { cursor: { beat: index + 1, due: at + waitBefore(turn, beats[index + 1], stepMs) } });
  // The turn is over.
  let script = cur.script.slice(1);
  const ended: Thread['status'] = turn.ask ? 'question' : turn.proposePlan ? 'plan-review' : (turn.then ?? (script[0]?.when === 'auto' ? 'working' : 'done'));
  let status = ended;
  // A follow-up that was sent while this turn played goes next; the thread then returns to where it would be now.
  if (status !== 'working' && isChatTurn(script[0]) && script[0]!.when === 'auto') {
    script = [{ ...script[0]!, then: status === 'idle' ? 'done' : status }, ...script.slice(1)];
    status = 'working';
  }
  project = patchThread(project, threadId, { script, status, cursor: undefined });
  if (ended !== 'working' && ws) {
    const label = AGENTS[t.agent].label;
    const where = ws.ticket ? ` on ${ws.ticket}` : ` in ${ws.title}`;
    // A follow-up that hands the thread back to an open question is a finished turn, not a new question.
    const asked = !isChatTurn(turn) && ended === 'question';
    const proposed = !isChatTurn(turn) && ended === 'plan-review';
    project = addActivity(project, { at, by: agent, kind: 'agent', text: asked ? `${label} has a question${where}` : proposed ? `${label} proposed a plan${where}` : `${label} finished a turn${where}`, ticket: ws.ticket, workspace: ws.id });
  }
  return project;
}

/** Plays what is left of the thread's current turn. */
export function playTurn(p: Project, threadId: ThreadId, at: Time): Project {
  const turn = p.threads[threadId]?.script[0]?.id;
  let project = p;
  for (let i = 0; i < 200 && isPlaying(project.threads[threadId]) && project.threads[threadId]!.script[0]!.id === turn; i++) project = playBeat(project, threadId, at + i * 250);
  return project;
}
/** Plays turn after turn until the thread waits for someone or is done. */
export function playToEnd(p: Project, threadId: ThreadId, at: Time): Project {
  let project = p;
  for (let i = 0; i < 50 && isPlaying(project.threads[threadId]); i++) project = playTurn(project, threadId, at + i * 5000);
  return project;
}

/**
 * Plays out follow-ups that are in flight. An answer or a plan approval lands on a settled thread:
 * the scripted turn it sets off replaces what is waiting, and must not cut a follow-up in half.
 */
export function settleChat(p: Project, threadId: ThreadId, at: Time): Project {
  let project = p;
  for (let i = 0; i < 20 && isPlaying(project.threads[threadId]) && isChatTurn(project.threads[threadId]!.script[0]); i++) project = playTurn(project, threadId, at);
  return project;
}

/** Answers the open question with one of its options (by id or label) and lets the matching turn play. */
export function answerQuestion(p0: Project, threadId: ThreadId, messageId: string, optionOrText: string, me: PersonId, at: Time): { project: Project; ok: boolean } {
  const p = settleChat(p0, threadId, at);
  const t = p.threads[threadId];
  const q = t?.messages.find((m) => m.id === messageId);
  if (!t || !q || q.kind !== 'question' || q.answer) return { project: p, ok: false };
  const text = optionOrText.trim();
  const option = q.options.find((o) => o.id === text) ?? q.options.find((o) => o.label.toLowerCase() === text.toLowerCase());
  if (!option) {
    const messages: Message[] = [...t.messages, { id: newId('m'), at, kind: 'user', by: me, text }, { id: newId('m'), at: at + 1, kind: 'agent', text: `This demo agent can go on with one of the options it offered: ${q.options.map((o) => o.label).join(', or ')}.` }];
    return { project: patchThread(p, threadId, { messages }), ok: false };
  }
  let next: Thread = { ...t, messages: t.messages.map((m) => (m.id === messageId && m.kind === 'question' ? { ...m, answer: option.id } : m)) };
  const when = `answer:${option.id}` as const;
  next = next.script.some((s) => s.when === when) ? triggerTurn(next, when) : { ...next, status: 'idle' };
  return { project: { ...p, threads: { ...p.threads, [threadId]: next } }, ok: true };
}

/** Stops the agent: the running work is marked stopped and nothing more plays until it is asked to continue. */
export function stopThread(p: Project, threadId: ThreadId, at: Time): Project {
  const t = p.threads[threadId];
  if (!t || t.status !== 'working') return p;
  const messages = t.messages.map((m) => (m.kind === 'work' && m.status === 'running' ? { ...m, status: 'stopped' as const, endedAt: at, steps: m.steps.map((s) => (s.status === 'running' ? { ...s, status: 'todo' as const } : s)) } : m));
  return patchThread(p, threadId, { messages, status: 'stopped', cursor: undefined });
}
/** Lets a stopped thread play its current turn again from the start. */
export function continueThread(p: Project, threadId: ThreadId): Project {
  const t = p.threads[threadId];
  if (!t || t.status !== 'stopped' || !t.script.length) return p;
  return patchThread(p, threadId, { status: 'working', cursor: undefined, script: [{ ...t.script[0]!, when: 'auto' }, ...t.script.slice(1)] });
}

/**
 * A draft plan made from nothing but the ticket: one free-text item per acceptance criterion (or one from
 * the summary when there are none). Free-text items say what to do and carry no effects to build from.
 */
export function criteriaPlan(ticket: Ticket): ChangePlan {
  const criteria = ticket.brief.criteria.length ? ticket.brief.criteria : [ticket.summary];
  return { ticket: ticket.key, status: 'draft', items: criteria.map((c, i) => ({ id: `item-${i + 1}`, layer: 'flow', op: 'change', target: ticket.title, title: c.replace(/\.$/, ''), effects: [], ...(ticket.brief.criteria.length ? { criteria: [i] } : {}) })) };
}

/**
 * The script for a ticket that has no scripted run: the agent proposes a short plan from the
 * ticket's criteria and waits; once it is approved it says plainly that it is a demo agent.
 */
export function genericScript(ticket: Ticket, scripted: TicketKey[]): ScriptTurn[] {
  const criteria = ticket.brief.criteria.length ? ticket.brief.criteria : [ticket.summary];
  const plan = criteriaPlan(ticket);
  const key = ticket.key.toLowerCase();
  return [
    {
      id: `${key}-plan`, when: 'auto',
      say: `I read ${ticket.key} "${ticket.title}". Here is a short plan made from what the ticket asks for.`,
      work: { title: 'Planning', steps: [{ text: 'Read the ticket' }, { text: 'Look at the screens and data it touches' }, { text: 'Write the plan' }], changes: [{ path: ['studio', 'plans', ticket.key], value: plan as unknown as Json, title: `Plan for ${ticket.key}` }], commitMessage: `Plan: ${ticket.title.toLowerCase()}` },
      proposePlan: criteria.map((c, i) => `${i + 1}. ${c}`).join('\n'),
    },
    {
      id: `${key}-honest`, when: 'plan-approved',
      say: `Thanks. I have to be straight with you: I am a demo agent and I can only build the tickets that were scripted for this demo. The plan stays on the branch, and nothing else was changed.${scripted.length ? ` Tickets with a full run: ${scripted.join(', ')}.` : ''}`,
      then: 'idle',
    },
  ];
}
