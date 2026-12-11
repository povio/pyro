/**
 * The one store. It holds StudioState plus a `ui` bag for mode view state, and is persisted as
 * one localStorage document. Modes read through the hooks below and change things through
 * store/actions.ts; nothing else writes.
 *
 * Every hook returns a referentially stable value: derived views (Context, summaries, waiting)
 * are memoized per Project object, and reuse the previous result when nothing in them changed.
 */
import { useStore } from 'zustand';
import { createStore } from 'zustand/vanilla';
import { branchOf, specAt } from '@/model/git';
import { applyChanges, deepEqual } from '@/model/spec';
import type { AppSpec, Change, Context, Environment, Json, PersonId, Project, ProjectId, StudioState, TestRun, Thread, Ticket, TicketKey, Time, WorkspaceId, WorkspaceSummary } from '@/model/types';
import { mainThread, resolveContext, runsFor, summarize, visibleWorkspaces, waitingList } from '@/model/workspace';
import type { WaitingItem } from '@/model/workspace';
import { buildAcme } from '@/sim/world/acme';
import { ME } from '@/sim/world/base';
import { releaseHeld } from '@/sim/world/play';
import { starterSignedOff } from '@/sim/world/starter';

export interface StoreState extends StudioState {
  /** Mode view state (selected tab, zoom, open panels), by key. Never facts about the project. */
  ui: Record<string, Json>;
}
export const STORAGE_KEY = 'pyro-studio:v2';
/** Bumped whenever the seeded world or the shape of the document changes: a saved document of another version is rebuilt from the seed. */
export const VERSION = 8;

/** The demo as it is on first load. */
export function seedState(now: Time = Date.now()): StoreState {
  const acme = buildAcme(now);
  const dashboard = { ...starterSignedOff({ name: 'Acme dashboard', source: 'robodev', robodev: true, group: 'Acme' }, now - 6 * 86_400_000), openedAt: now - 2 * 86_400_000 };
  const portfolio = { ...starterSignedOff({ name: 'Portfolio site', source: 'folder', group: 'Personal' }, now - 20 * 86_400_000), openedAt: now - 9 * 86_400_000 };
  return {
    version: VERSION, me: ME,
    projects: { [acme.id]: acme, [dashboard.id]: dashboard, [portfolio.id]: portfolio },
    projectOrder: [acme.id, dashboard.id, portfolio.id], groups: ['Acme', 'Personal'],
    accounts: { github: { signedIn: true, user: 'urban-l' }, claude: { signedIn: true }, codex: { signedIn: false }, robodev: { signedIn: true }, boards: { signedIn: true } },
    lastWorkspace: {}, demo: { agentSpeed: 'live' }, ui: {},
  };
}

const storage = (): Storage | undefined => {
  try {
    return typeof localStorage === 'undefined' ? undefined : localStorage;
  } catch {
    return undefined;
  }
};
function load(): StoreState {
  try {
    const raw = storage()?.getItem(STORAGE_KEY);
    if (raw) {
      const doc = JSON.parse(raw) as StoreState;
      if (doc && doc.version === VERSION && doc.projects && doc.projectOrder && doc.me) return { ...doc, ui: doc.ui ?? {} };
    }
  } catch {
    // A document that cannot be read is replaced by the seed.
  }
  return seedState();
}

export const store = createStore<StoreState>(() => load());
export const getState = (): StoreState => store.getState();

let saveTimer: ReturnType<typeof setTimeout> | undefined;
/** Writes the document now. Called (debounced) after every change. */
export function persistNow(): void {
  saveTimer = undefined;
  try {
    storage()?.setItem(STORAGE_KEY, JSON.stringify(store.getState()));
  } catch {
    // Storage full or blocked: the session goes on in memory.
  }
}
store.subscribe(() => {
  if (!storage() || saveTimer) return;
  saveTimer = setTimeout(persistNow, 400);
});

/**
 * Rebuilds everything from the seed. A reset is made from inside the app, so the demo starts over at once: the
 * agents that are at work when it opens go on from now instead of waiting for their project to be opened.
 */
export function resetDemo(): void {
  const now = Date.now();
  const seed = seedState(now);
  store.setState({ ...seed, projects: Object.fromEntries(Object.entries(seed.projects).map(([id, p]) => [id, releaseHeld(p, now)])) }, true);
  persistNow();
}
/** Replaces the whole state with a document (used by tests for the JSON round trip). */
export function loadState(doc: StoreState): void {
  store.setState(doc, true);
}

export function setUi(key: string, value: Json | undefined): void {
  const { ui } = store.getState();
  if (deepEqual(ui[key], value)) return;
  const { [key]: _gone, ...rest } = ui;
  store.setState({ ui: value === undefined ? rest : { ...ui, [key]: value } });
}

export type Theme = 'system' | 'light' | 'dark';
/** Studio's own colour theme. Kept in the persisted view-state bag under `theme`; read it with `useUi('theme', 'system')`. */
export function setTheme(theme: Theme): void {
  setUi('theme', theme);
}

// ───────────────────────────── memoized views ─────────────────────────────

/** A cache per Project object: a project is immutable, so anything derived from it stays right. */
function perProject<T>(): (p: Project, key: string, make: () => T) => T {
  const cache = new WeakMap<Project, Map<string, T>>();
  return (p, key, make) => {
    let m = cache.get(p);
    if (!m) cache.set(p, (m = new Map()));
    if (!m.has(key)) m.set(key, make());
    return m.get(key)!;
  };
}
/** Keeps the previous object when the new one is equal, so a re-render is not triggered for nothing. */
function stable<T>(): (key: string, value: T) => T {
  const last = new Map<string, T>();
  return (key, value) => {
    const prev = last.get(key);
    if (prev !== undefined && deepEqual(prev, value)) return prev;
    last.set(key, value);
    return value;
  };
}

// The app with unsaved changes applied is rebuilt only when the commit or the list of changes changes.
const workingSpecs = new WeakMap<AppSpec, WeakMap<Change[], AppSpec>>();
function workingSpec(committed: AppSpec, working: Change[]): AppSpec {
  if (!working.length) return committed;
  let m = workingSpecs.get(committed);
  if (!m) workingSpecs.set(committed, (m = new WeakMap()));
  let spec = m.get(working);
  if (!spec) m.set(working, (spec = applyChanges(committed, working)));
  return spec;
}

const contexts = perProject<Context>();
const lastContext = new Map<string, Context>();
/** Where you are: the Context of a workspace (or of a ticket whose work has not started, on base). */
export function contextFor(p: Project, me: PersonId, wsId?: WorkspaceId, ticketKey?: TicketKey): Context {
  const key = `${me}|${wsId ?? ''}|${ticketKey ?? ''}`;
  return contexts(p, key, () => {
    const ctx = resolveContext(p, wsId, me, ticketKey);
    const b = branchOf(p, ctx.workspace);
    const spec = b && runsFor(ctx.workspace, me) === 'local' ? workingSpec(specAt(p, b.head), ctx.workspace.working) : ctx.spec;
    const next: Context = { ...ctx, spec };
    const k = `${p.id}|${key}`;
    const prev = lastContext.get(k);
    // The same place in an unchanged project reads as the same object.
    if (prev && prev.project === next.project && prev.workspace === next.workspace && prev.ticket === next.ticket && prev.spec === next.spec && prev.now === next.now && deepEqual(prev.editable, next.editable)) return prev;
    lastContext.set(k, next);
    return next;
  });
}

const summaries = perProject<WorkspaceSummary | undefined>();
const stableSummary = stable<WorkspaceSummary | undefined>();
export function summaryFor(p: Project, me: PersonId, wsId: WorkspaceId): WorkspaceSummary | undefined {
  return summaries(p, `${me}|${wsId}`, () => {
    const ws = p.workspaces[wsId];
    return stableSummary(`${p.id}|${me}|${wsId}`, ws ? summarize(p, ws, me) : undefined);
  });
}
const summaryLists = perProject<WorkspaceSummary[]>();
const lastLists = new Map<string, WorkspaceSummary[]>();
/** Every workspace you can see, base first, then newest first. */
export function summariesFor(p: Project, me: PersonId): WorkspaceSummary[] {
  return summaryLists(p, me, () => {
    const list = visibleWorkspaces(p, me)
      .sort((a, b) => (a.kind === 'base' ? -1 : b.kind === 'base' ? 1 : b.createdAt - a.createdAt))
      .map((w) => summaryFor(p, me, w.id)!);
    const key = `${p.id}|${me}`;
    const prev = lastLists.get(key);
    if (prev && prev.length === list.length && prev.every((s, i) => s === list[i])) return prev;
    lastLists.set(key, list);
    return list;
  });
}
const waitings = perProject<WaitingItem[]>();
const stableWaiting = stable<WaitingItem[]>();
export function waitingFor(p: Project, me: PersonId): WaitingItem[] {
  return waitings(p, me, () => stableWaiting(`${p.id}|${me}`, waitingList(p, me)));
}
export function latestRun(p: Project, wsId: WorkspaceId): TestRun | undefined {
  let out: TestRun | undefined;
  for (const r of Object.values(p.runs)) if (r.workspace === wsId && (!out || r.startedAt > out.startedAt)) out = r;
  return out;
}

// ───────────────────────────── hooks ─────────────────────────────

export function useStudio<T>(selector: (s: StoreState) => T): T {
  return useStore(store, selector);
}
export const useProject = (id: ProjectId | undefined): Project | undefined => useStudio((s) => (id ? s.projects[id] : undefined));
/** Your person id. Your Person is in `project.people`. */
export const useMe = (): PersonId => useStudio((s) => s.me);
export const useContextFor = (projectId: ProjectId, workspaceId?: WorkspaceId, ticketKey?: TicketKey): Context | undefined =>
  useStudio((s) => (s.projects[projectId] ? contextFor(s.projects[projectId]!, s.me, workspaceId, ticketKey) : undefined));
export const useSummary = (projectId: ProjectId, wsId: WorkspaceId): WorkspaceSummary | undefined => useStudio((s) => (s.projects[projectId] ? summaryFor(s.projects[projectId]!, s.me, wsId) : undefined));
const NO_SUMMARIES: WorkspaceSummary[] = [];
export const useSummaries = (projectId: ProjectId): WorkspaceSummary[] => useStudio((s) => (s.projects[projectId] ? summariesFor(s.projects[projectId]!, s.me) : NO_SUMMARIES));
const NO_WAITING: WaitingItem[] = [];
export const useWaiting = (projectId: ProjectId): WaitingItem[] => useStudio((s) => (s.projects[projectId] ? waitingFor(s.projects[projectId]!, s.me) : NO_WAITING));
export const useTicket = (projectId: ProjectId, key: TicketKey | undefined): Ticket | undefined => useStudio((s) => (key ? s.projects[projectId]?.tickets[key] : undefined));
/** The thread you see in a workspace: your local one, or the cloud agent's. */
export const useThread = (projectId: ProjectId, wsId: WorkspaceId): Thread | undefined =>
  useStudio((s) => {
    const p = s.projects[projectId];
    const ws = p?.workspaces[wsId];
    return p && ws ? mainThread(p, ws, s.me) : undefined;
  });
/** The newest test run on a workspace, a running one included. */
export const useLatestRun = (projectId: ProjectId, wsId: WorkspaceId): TestRun | undefined => useStudio((s) => (s.projects[projectId] ? latestRun(s.projects[projectId]!, wsId) : undefined));
export const useEnv = (projectId: ProjectId, envId: string | undefined): Environment | undefined => useStudio((s) => (envId ? s.projects[projectId]?.envs[envId] : undefined));
/** One value of the persisted view-state bag. Pass a stable fallback. */
export function useUi<T extends Json>(key: string, fallback: T): T {
  const value = useStudio((s) => s.ui[key]);
  return (value === undefined ? fallback : value) as T;
}

export type { WaitingItem };
