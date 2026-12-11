/**
 * Pyro Studio — the model.
 *
 * This file is the contract every mode, the store and the simulator agree on.
 * Prose version: docs/plans/studio/model.md. If the two disagree, fix both.
 *
 * The one rule: everything a mode shows is "of the current workspace"
 * (except the projects home and Overview, which look at the whole project).
 *
 * Nothing in here is UI state. Zoom levels, open panels and selected tabs live in the modes.
 */

// ───────────────────────────── primitives ─────────────────────────────

export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
/** Path into an AppSpec, e.g. ['nodes', 'pricing.card.pro', 'padding']. */
export type Path = (string | number)[];
/** Milliseconds since epoch. */
export type Time = number;

export type PersonId = string;
export type ProjectId = string;
export type WorkspaceId = string;
export type TicketKey = string; // 'ACME-151'
export type CommitId = string; // 7 hex chars
export type BranchName = string;
export type ThreadId = string;
export type RunId = string;
export type EnvId = string; // 'local:acme-151' | 'preview:128' | 'staging' | 'production'
export type RoutePath = string; // '/pricing'
export type NodeId = string; // 'pricing.card.pro.cta'
export type StateId = string; // 'signed-in'
export type TestPlanId = string;
export type ApiId = string; // 'GET /api/plans'
export type FeatureId = string;

export type Viewport = 'phone' | 'tablet' | 'desktop';
export const VIEWPORTS: Record<Viewport, { label: string; short: string; width: number; height: number }> = {
  phone: { label: 'Phone', short: 'P', width: 390, height: 844 },
  tablet: { label: 'Tablet', short: 'T', width: 820, height: 1180 },
  desktop: { label: 'Desktop', short: 'D', width: 1280, height: 800 },
};

// ───────────────────────────── people ─────────────────────────────

export type Role = 'Product' | 'Design' | 'Developer' | 'QA';
export interface Person {
  id: PersonId;
  name: string;
  initials: string;
  role: Role;
  color: string;
}

export type AgentKind = 'claude-code' | 'codex' | 'robodev';
export const AGENTS: Record<AgentKind, { label: string; runs: 'local' | 'cloud' }> = {
  'claude-code': { label: 'Claude Code', runs: 'local' },
  codex: { label: 'Codex', runs: 'local' },
  robodev: { label: 'Robodev agent', runs: 'cloud' },
};

/** Who did something: a person, an agent, or CI. */
export type Author = { kind: 'person'; id: PersonId } | { kind: 'agent'; agent: AgentKind } | { kind: 'ci' };

// ───────────────────────── the app as data (what a branch contains) ─────────────────────────

/**
 * The demo app's "code". A branch's app is the root spec plus the changes of its commits;
 * a workspace's app is its branch plus its unsaved changes. The simulator renders screens,
 * runs tests and answers API calls from this one structure, so a renamed button or a new
 * column exists on that branch only, in every mode at once.
 */
export interface AppSpec {
  /** Theme variables (apps/fe/src/styles/theme.css). */
  tokens: Record<string, string>;
  /** Blocks of UI/behaviour that exist in the code. A ticket's work usually turns one on. */
  features: Record<FeatureId, boolean>;
  /** Editable props of UI elements: text, padding, variant, hidden... */
  nodes: Record<NodeId, NodeProps>;
  /** Screens that exist (apps/fe/src/routes). */
  routes: Record<RoutePath, RouteSpec>;
  /** Tables (robodev/database.ts). */
  data: DataSpec;
  /** API handlers (apps/robodev-be/src/api). */
  api: Record<ApiId, ApiSpec>;
  /** End-to-end test plans (tests/e2e). */
  tests: Record<TestPlanId, TestPlan>;
  /** Studio-only files (.pyro-studio/). The app never imports them. */
  studio: StudioFiles;
}

export type NodeProps = { [prop: string]: Json };

export interface RouteSpec {
  title: string;
  file: string;
  auth: 'public' | 'signed-in';
  /** Shown in the app's navigation. */
  nav?: boolean;
}

export type ColumnType = 'uuid' | 'text' | 'integer' | 'numeric' | 'boolean' | 'timestamp' | 'json';
export interface ColumnSpec {
  type: ColumnType;
  nullable?: boolean;
  default?: string;
  pk?: boolean;
  unique?: boolean;
  enum?: string[];
  ref?: { table: string; column: string; onDelete?: 'cascade' | 'set null' | 'restrict' };
  note?: string;
}
export interface TableSpec {
  /** Column order is insertion order. */
  columns: Record<string, ColumnSpec>;
  note?: string;
}
export interface DataSpec {
  tables: Record<string, TableSpec>;
}

export interface ApiSpec {
  method: 'GET' | 'POST' | 'PATCH' | 'DELETE';
  path: string;
  file: string;
  summary: string;
  auth: 'public' | 'user' | 'admin';
  reads: string[];
  writes: string[];
  /** Screens that call it. */
  usedBy: RoutePath[];
  /** Behaviour switches the simulator's handler looks at, e.g. { handlesEmpty: false }. */
  flags?: Record<string, boolean>;
}

// ── tests

export type AriaRole = 'button' | 'link' | 'tab' | 'checkbox' | 'switch' | 'radio' | 'textbox' | 'heading' | 'alert';

export type StepAction =
  | { kind: 'goto'; route: RoutePath; state?: StateId }
  | { kind: 'click'; role: AriaRole; name: string; within?: string }
  | { kind: 'fill'; label: string; value: string }
  | { kind: 'expectText'; text: string; within?: string }
  | { kind: 'expectNoText'; text: string; within?: string }
  | { kind: 'expectVisible'; role: AriaRole; name: string; within?: string }
  | { kind: 'expectUrl'; route: RoutePath };

export interface TestStep {
  id: string;
  /** Plain words, what a person reads. */
  text: string;
  /** The Playwright line it maps to. */
  code: string;
  do: StepAction;
}
export interface TestPlan {
  id: TestPlanId;
  title: string;
  file: string;
  steps: TestStep[];
  flaky?: boolean;
  /** Drafted by AI and not yet accepted. Drafts are not run by "Run all". */
  draft?: boolean;
  /** Where it came from: an acceptance criterion of a ticket. */
  origin?: { ticket: TicketKey; criterion: number };
}

// ── .pyro-studio files

export interface MockRule {
  api: ApiId;
  status: number;
  /** 'empty' returns no rows, 'error' returns a server error; otherwise the JSON body. */
  body?: 'empty' | 'error' | Json;
  delayMs?: number;
}
/** A named situation the app can be in. .pyro-studio/states/<id>.ts */
export interface StateDef {
  id: StateId;
  name: string;
  color: string;
  description?: string;
  /** Screens it is offered for. Omitted = every screen. */
  routes?: RoutePath[];
  /** App variables it sets, e.g. { auth: 'signed-in' }. */
  vars?: Record<string, Json>;
  /** Network answers it replaces. */
  mocks?: MockRule[];
  /** Form fields it pre-fills, by label. */
  prefill?: Record<string, string>;
  /** Forced pseudo-states. */
  pseudo?: { node: NodeId; state: 'hover' | 'focus' | 'active' | 'disabled' }[];
}

export interface ScreenFrame {
  id: string;
  route: RoutePath;
  x: number;
  y: number;
  /** Columns, left to right. */
  viewports: Viewport[];
  /** Rows, top to bottom. */
  states: StateId[];
}
export interface FrameLink {
  id: string;
  from: { frame: string; state?: StateId; node?: NodeId };
  to: { frame: string; state?: StateId };
  label?: string;
}
export interface StickyNote {
  id: string;
  x: number;
  y: number;
  text: string;
  color: string;
}
/** A canvas page. .pyro-studio/pages/<id>.json */
export interface CanvasPage {
  id: string;
  name: string;
  frames: ScreenFrame[];
  links: FrameLink[];
  notes: StickyNote[];
}

export interface DemoStep {
  id: string;
  route: RoutePath;
  state?: StateId;
  viewport?: Viewport;
  /** Elements to point at. */
  focus?: NodeId[];
  title: string;
  /** What the viewer hears/reads. */
  narration: string;
  /** Internal notes, never exported. */
  notes?: string;
  /** Something to do on this step. */
  do?: StepAction;
}
/** A demo: a guided walkthrough of the app, played live or exported as a video. .pyro-studio/demos/<id>.ts */
export interface Demo {
  id: string;
  name: string;
  folder: string;
  status: 'draft' | 'ready' | 'published';
  description?: string;
  /** Overlay drawn over the focused element. None by default, as when presenting live. */
  overlay: 'none' | 'outline' | 'spotlight';
  steps: DemoStep[];
}

export type PlanLayer = 'data' | 'api' | 'route' | 'flow' | 'screen' | 'test';
/** One planned effect on the app: "at this path the app will have this value". undefined = removed. */
export interface Effect {
  path: Path;
  value: Json | undefined;
}
export interface PlanItem {
  id: string;
  layer: PlanLayer;
  op: 'add' | 'change' | 'remove';
  /** A table, API id, route or flow name. */
  target: string;
  title: string;
  detail?: string;
  /** What the app looks like once this item is built. Empty for free-text items. */
  effects: Effect[];
  /** For free-text items: ticked by hand. */
  done?: boolean;
  /** Acceptance criteria (indexes into the ticket's brief) this item serves. */
  criteria?: number[];
}
/** The change plan for a ticket. .pyro-studio/plans/<ticket>.json, on the ticket's branch. */
export interface ChangePlan {
  ticket: TicketKey;
  status: 'draft' | 'approved' | 'changes-requested';
  items: PlanItem[];
  /** People asked to approve it. */
  reviewers?: PersonId[];
  approvedBy?: PersonId;
  approvedAt?: Time;
  note?: string;
}

export interface Whiteboard {
  id: string;
  name: string;
  /** An arrow joins two shapes by id: `from` → `to`. Either end may be left out (the arrow then starts or ends at its own x, y, w, h). */
  shapes: { id: string; kind: 'box' | 'note' | 'text' | 'arrow'; x: number; y: number; w?: number; h?: number; text?: string; color?: string; from?: string; to?: string }[];
}

export interface StudioFiles {
  states: Record<StateId, StateDef>;
  pages: Record<string, CanvasPage>;
  demos: Record<string, Demo>;
  plans: Record<TicketKey, ChangePlan>;
  whiteboards: Record<string, Whiteboard>;
}

// ───────────────────────────── git ─────────────────────────────

export type ChangeLayer = 'screen' | 'tokens' | 'data' | 'api' | 'route' | 'test' | 'state' | 'canvas' | 'demo' | 'plan';

export interface Hunk {
  /** 1-based line where the hunk starts. */
  line: number;
  del: string[];
  add: string[];
}
export interface FileEdit {
  file: string;
  isNew?: boolean;
  isDeleted?: boolean;
  hunks: Hunk[];
}

/** One edit to the app, by a person or an agent. Unsaved until it is part of a commit. */
export interface Change {
  id: string;
  path: Path;
  /** undefined = did not exist. */
  before: Json | undefined;
  /** undefined = removed. */
  after: Json | undefined;
  /** One plain sentence: "Pro card padding 24 → 16". */
  title: string;
  layer: ChangeLayer;
  /** Source files this edit touches, with the lines. */
  files: FileEdit[];
  by: Author;
  at: Time;
}
/** What callers pass to make a change; the store fills in the rest. */
export interface ChangeInput {
  path: Path;
  value: Json | undefined;
  /** Written for you when omitted. */
  title?: string;
  /** Written for you when omitted. */
  files?: FileEdit[];
}

export interface Commit {
  id: CommitId;
  parent: CommitId | null;
  message: string;
  author: Author;
  at: Time;
  changes: Change[];
  /** Set on squash merges into base. */
  merged?: { pr: number; branch: BranchName; ticket?: TicketKey };
}

export interface Branch {
  name: BranchName;
  /** The branch it was started from and merges back into. Omitted = the project's base branch. Variants name their parent's branch. */
  base?: BranchName;
  /** Local head. */
  head: CommitId;
  /** The commit of its base this branch last met (fork point, moved by "Update from main"). */
  forkPoint: CommitId;
  /** What GitHub has. null = never pushed. May be ahead of `head` when a teammate pushed. */
  remoteHead: CommitId | null;
}

/** A file-level view of a set of changes, for diff lists. */
export interface FileDiff {
  file: string;
  added: number;
  removed: number;
  isNew: boolean;
  isDeleted: boolean;
  hunks: Hunk[];
  /** The changes that touch it. */
  changeIds: string[];
}

export interface Conflict {
  path: Path;
  title: string;
  file: string;
  /** What the thing the value belongs to is called, when the app names it: a test's title, a screen's title, a state's name. */
  name?: string;
  base: Json | undefined;
  mine: Json | undefined;
  theirs: Json | undefined;
}

// ───────────────────────────── workspace ─────────────────────────────

/**
 * One branch, checked out in its own worktree, with its own running app and local database.
 * - base:    the default branch. Read-only: you look, click and test, you do not edit.
 * - ticket:  work on a Boards card. A ticket has at most one workspace.
 * - scratch: work without a ticket. Can be attached to one later.
 * - variant: a child of another workspace, for trying an alternative.
 */
export type WorkspaceKind = 'base' | 'ticket' | 'scratch' | 'variant';

/**
 * How it runs for the person looking at it (see runsFor in model/workspace.ts):
 * - local:   worktree + dev server on your machine. Full editing.
 * - preview: someone else's branch as GitHub has it (its deployed preview once it has a pull request).
 *            "Open locally" makes it local for you.
 * - cloud:   a Robodev agent's branch; you see its plan, messages, pull request and preview.
 */
export type WorkspaceRuns = 'local' | 'preview' | 'cloud';

export type WorkspaceStatus = 'active' | 'parked' | 'merged' | 'discarded';

/** What a variant varies: the selection it was made from (an element, several, a screen, several screens). */
export interface VariantTarget {
  /** The screens that contain the selection, in the order they were picked. */
  routes: RoutePath[];
  /** The elements picked on them; empty for whole screens. */
  nodes: NodeId[];
  /** "Pro card", "Pricing", "Pricing and Checkout". */
  label: string;
}

export interface CanvasComment {
  id: string;
  by: PersonId;
  at: Time;
  text: string;
  route: RoutePath;
  state?: StateId;
  viewport?: Viewport;
  node?: NodeId;
  /** Position inside the frame, 0..1. */
  x: number;
  y: number;
  resolved?: boolean;
  replies?: { by: PersonId; at: Time; text: string }[];
}

export interface Workspace {
  id: WorkspaceId;
  kind: WorkspaceKind;
  title: string;
  ticket?: TicketKey;
  parent?: WorkspaceId;
  /** For a variant: what it varies, picked on the parent's canvas. Its screens are drawn there, beside the originals. */
  varies?: VariantTarget;
  branch: BranchName;
  /** Who started it. */
  owner: PersonId;
  /** True when the work is done by a Robodev agent in the cloud and nobody needs a checkout. */
  cloud: boolean;
  /** People who have it checked out on their machine. The owner of a local workspace is in here from the start. */
  checkedOutBy: PersonId[];
  status: WorkspaceStatus;
  /** Local only. */
  worktree?: string;
  devPort?: number;
  /** Unsaved edits, oldest first. Local only. */
  working: Change[];
  /** Undone edits that can be redone. */
  redo: Change[];
  threads: ThreadId[];
  pr?: number;
  /** A pull request number set aside for this work (the demo's stories name them). Share opens the pull request with it while it is free. */
  reservedPr?: number;
  comments: CanvasComment[];
  createdAt: Time;
}

export interface Check {
  name: string;
  status: 'pass' | 'pending' | 'fail';
  detail?: string;
}
export interface PullRequest {
  number: number;
  branch: BranchName;
  title: string;
  body: string;
  author: PersonId;
  /** Who opened it: you, a teammate, or an agent that opened it for its author (Claude Code, the Robodev agent). */
  openedBy?: Author;
  state: 'open' | 'merged' | 'closed';
  checks: Check[];
  reviews: { by: PersonId; state: 'requested' | 'approved' | 'changes-requested'; at?: Time; note?: string }[];
  preview?: EnvId;
  createdAt: Time;
  mergedAt?: Time;
  mergeCommit?: CommitId;
}

// ───────────────────────────── Boards ─────────────────────────────

export type StatusGroup = 'todo' | 'in_progress' | 'done';
export interface BoardColumn {
  id: string;
  title: string;
  statusGroup: StatusGroup;
  color: string;
}
export interface Milestone {
  id: string;
  name: string;
  phase: string;
}
export interface Board {
  key: string;
  title: string;
  url: string;
  columns: BoardColumn[];
  milestones: Milestone[];
}

export interface Brief {
  problem: string;
  /** "As a ... I want ... so that ..." */
  stories: string[];
  /** Acceptance criteria. Tests are drafted from these. */
  criteria: string[];
  outOfScope?: string[];
}
export interface TicketComment {
  id: string;
  by: Author;
  at: Time;
  text: string;
}
export type Priority = 'highest' | 'high' | 'medium' | 'low' | 'lowest';
export type TicketType = 'feature' | 'bug' | 'error' | 'plan';

/** A Povio Boards card. */
export interface Ticket {
  key: TicketKey;
  title: string;
  summary: string;
  brief: Brief;
  column: string;
  priority: Priority;
  type: TicketType;
  assignees: PersonId[];
  reporter: PersonId;
  milestone?: string;
  comments: TicketComment[];
  related?: TicketKey[];
  blockedBy?: TicketKey[];
  /** Design review on the work. */
  design: 'none' | 'requested' | 'approved';
  /** The branch recorded on the card once work started. */
  branch?: BranchName;
  createdAt: Time;
}

// ───────────────────────────── threads ─────────────────────────────

export interface WorkStep {
  text: string;
  status: 'todo' | 'running' | 'done';
  files?: string[];
}
export interface RawLine {
  tool: 'Read' | 'Grep' | 'Edit' | 'Write' | 'Bash' | 'Test' | 'Think';
  text: string;
  detail?: string;
}

interface MsgBase {
  id: string;
  at: Time;
}
export type Message =
  /** What a person wrote. */
  | (MsgBase & { kind: 'user'; by: PersonId; text: string; context?: string[] })
  /** What the agent wrote. */
  | (MsgBase & { kind: 'agent'; text: string })
  /** One collapsed summary of the work of one agent turn. Opens into steps, files, diff, raw log. */
  | (MsgBase & { kind: 'work'; title: string; status: 'running' | 'done' | 'stopped'; steps: WorkStep[]; raw: RawLine[]; commit?: CommitId; endedAt?: Time })
  /** The agent needs an answer to continue. */
  | (MsgBase & { kind: 'question'; text: string; options: { id: string; label: string; detail?: string }[]; answer?: string })
  /** The agent proposes the plan and waits for a go-ahead. */
  | (MsgBase & { kind: 'plan'; text: string; decision?: 'approved' | 'changes-requested'; note?: string })
  /** Result of a test run. */
  | (MsgBase & { kind: 'tests'; run: RunId })
  /** Something Studio did: workspace created, pull request opened, parked... */
  | (MsgBase & { kind: 'note'; text: string; tone?: 'info' | 'ok' | 'warn' });

export type ThreadStatus = 'idle' | 'working' | 'question' | 'plan-review' | 'done' | 'stopped';

/** A conversation with an agent working in one workspace. */
export interface Thread {
  id: ThreadId;
  workspace: WorkspaceId;
  agent: AgentKind;
  /** A local thread is visible to this person only; a cloud thread to everyone on the board. */
  startedBy: PersonId;
  status: ThreadStatus;
  messages: Message[];
  startedAt: Time;
  /** Mock agent adapter only: the turns this agent still has to play. See adapters/agent. */
  script: ScriptTurn[];
  /**
   * Mock agent adapter only: how far the first turn of `script` has played, and when its next step is due.
   * `held`: the turn waits for its project to be opened (the demo's seeded agents); opening it starts the wait.
   */
  cursor?: { beat: number; due: Time; held?: boolean };
}

/** Mock agent adapter: one scripted turn. */
export interface ScriptTurn {
  id: string;
  /**
   * When it plays: right after the previous turn ('auto'), when the plan is approved,
   * when a question is answered with a given option, or on the next user message.
   */
  when: 'auto' | 'plan-approved' | `answer:${string}` | 'message';
  /** Text before the work. */
  say?: string;
  work?: {
    title: string;
    steps: { text: string; files?: string[]; ms?: number }[];
    raw?: RawLine[];
    changes?: ChangeInput[];
    commitMessage?: string;
  };
  /** Text after the work. */
  done?: string;
  ask?: { text: string; options: { id: string; label: string; detail?: string }[] };
  proposePlan?: string;
  runTests?: 'related' | 'all';
  openPr?: boolean;
  /** Thread status after the turn. Default: 'working' if another auto turn follows, else 'done'. */
  then?: ThreadStatus;
}

// ───────────────────────────── tests ─────────────────────────────

/** Where the app was when a step ran, enough to re-render that moment. */
export interface Moment {
  route: RoutePath;
  state?: StateId;
  vars: Record<string, Json>;
}
export interface StepResult {
  status: 'pass' | 'fail' | 'skipped';
  ms: number;
  moment: Moment;
  /** Failure text in plain words. */
  message?: string;
  /** The closest thing that was on the screen, e.g. the button's new name. */
  found?: string;
}
export interface PlanResult {
  plan: TestPlanId;
  viewport: Viewport;
  status: 'pass' | 'fail';
  /** Index of the failing step. */
  failedAt?: number;
  steps: StepResult[];
  ms: number;
}
/** These tests, on this branch at this commit, against this target. */
export interface TestRun {
  id: RunId;
  workspace: WorkspaceId;
  branch: BranchName;
  commit: CommitId;
  /** True when unsaved changes were part of what ran. */
  dirty: boolean;
  /** The ids of the unsaved changes that were part of what ran. Left out when there were none. */
  dirtyIds?: string[];
  /** The commit a Save made of exactly what ran (`commit` plus those unsaved changes): the run describes it too. */
  savedAs?: CommitId;
  target: EnvId;
  viewports: Viewport[];
  by: Author;
  startedAt: Time;
  endedAt?: Time;
  status: 'running' | 'pass' | 'fail';
  results: PlanResult[];
  /** While running: the plans still to run, in order. */
  queue?: TestPlanId[];
}

// ───────────────────────────── backend ─────────────────────────────

export type EnvKind = 'local' | 'preview' | 'staging' | 'production';
export type Row = { [column: string]: Json };

export interface LogEntry {
  id: string;
  at: Time;
  level: 'info' | 'warn' | 'error';
  method?: string;
  path?: string;
  status?: number;
  ms?: number;
  message: string;
  /** The screen that made the call. */
  route?: RoutePath;
  stack?: string[];
  /** A ticket already filed for it. */
  ticket?: TicketKey;
}
export interface Deploy {
  id: string;
  commit: CommitId;
  at: Time;
  by: Author;
  status: 'live' | 'building' | 'failed' | 'replaced';
}
/**
 * A running copy of the backend.
 * local: one per local workspace (own database). preview: one per pull request.
 * staging and production track base and are read-only from Studio.
 */
export interface Environment {
  id: EnvId;
  kind: EnvKind;
  name: string;
  url: string;
  workspace?: WorkspaceId;
  pr?: number;
  branch: BranchName;
  /** The commit that is deployed. Local environments follow the workspace. */
  commit: CommitId;
  writable: boolean;
  status: 'running' | 'stopped' | 'deploying';
  /** The schema that is actually in its database. Differs from the branch while migrations are pending. */
  schema: DataSpec;
  rows: Record<string, Row[]>;
  logs: LogEntry[];
  deploys: Deploy[];
  createdAt: Time;
  expiresAt?: Time;
}
export interface Migration {
  id: string;
  title: string;
  sql: string[];
  /** Plain-word warnings: data loss, locks, missing defaults. */
  warnings: string[];
  destructive: boolean;
}
export interface Backup {
  id: string;
  env: EnvId;
  at: Time;
  kind: 'auto' | 'manual';
  sizeMb: number;
}
export interface BackendInfo {
  linked: boolean;
  /** Robodev project name. */
  name: string;
  secrets: { name: string; envs: EnvKind[]; updatedAt: Time }[];
  signIn: { method: string; enabled: boolean }[];
  backups: Backup[];
}

// ───────────────────────────── project & app state ─────────────────────────────

export type ActivityKind = 'commit' | 'pr' | 'agent' | 'board' | 'test' | 'deploy' | 'plan' | 'comment' | 'workspace';
export interface Activity {
  id: string;
  at: Time;
  by: Author;
  kind: ActivityKind;
  text: string;
  ticket?: TicketKey;
  workspace?: WorkspaceId;
}

/** One app repo opened in Studio. */
export interface Project {
  id: ProjectId;
  name: string;
  /** GitHub slug. */
  repo: string;
  /** Local folder. */
  folder: string;
  stack: string[];
  color: string;
  /** Home screen folder it is filed under. */
  group?: string;
  baseBranch: BranchName;
  people: Person[];
  /** null = Povio Boards not connected. */
  board: Board | null;
  tickets: Record<TicketKey, Ticket>;
  /** The app at the very first commit. Every other state of the app is this plus commits. */
  rootSpec: AppSpec;
  commits: Record<CommitId, Commit>;
  branches: Record<BranchName, Branch>;
  workspaces: Record<WorkspaceId, Workspace>;
  prs: Record<number, PullRequest>;
  threads: Record<ThreadId, Thread>;
  runs: Record<RunId, TestRun>;
  envs: Record<EnvId, Environment>;
  backend: BackendInfo;
  activity: Activity[];
  /** Next numbers to hand out. */
  next: { pr: number; ticket: number; port: number };
  createdAt: Time;
  openedAt: Time;
}

export interface Accounts {
  github: { signedIn: boolean; user?: string };
  claude: { signedIn: boolean };
  codex: { signedIn: boolean };
  robodev: { signedIn: boolean };
  boards: { signedIn: boolean };
}

/** Everything the app knows. One store, persisted as one document. */
export interface StudioState {
  version: number;
  me: PersonId;
  projects: Record<ProjectId, Project>;
  projectOrder: ProjectId[];
  groups: string[];
  accounts: Accounts;
  /** The workspace each project was last on. */
  lastWorkspace: Record<ProjectId, WorkspaceId>;
  /** Mock adapters only. */
  demo: { agentSpeed: 'live' | 'fast' | 'paused' };
}

// ───────────────────────────── derived views (computed, never stored) ─────────────────────────────

/** Where you are. Resolved from the address; every mode reads this. */
export interface Context {
  project: Project;
  workspace: Workspace;
  /** The ticket in focus: the workspace's ticket, or a ticket whose work has not started (workspace is then base). */
  ticket?: Ticket;
  /** The app as this workspace has it, unsaved changes included. */
  spec: AppSpec;
  /** The app on base at the fork point: "Now". */
  now: AppSpec;
  /** Can edits be made here, and if not, why and what to offer. */
  editable: Editable;
}
export type Editable =
  | { ok: true }
  | { ok: false; reason: 'base'; offer: 'start-branch' }
  | { ok: false; reason: 'not-started'; offer: 'start-work' }
  | { ok: false; reason: 'preview' | 'cloud'; offer: 'open-locally' }
  | { ok: false; reason: 'parked'; offer: 'resume' }
  | { ok: false; reason: 'merged' | 'discarded'; offer: 'none' };

/** What the switcher and Overview show for one workspace. */
export interface WorkspaceSummary {
  id: WorkspaceId;
  kind: WorkspaceKind;
  title: string;
  ticket?: TicketKey;
  branch: BranchName;
  runs: WorkspaceRuns;
  status: WorkspaceStatus;
  owner: PersonId;
  unsaved: number;
  /** Commits not on GitHub yet. */
  unpushed: number;
  /** Commits on this branch that base does not have. */
  ahead: number;
  /** Commits base has that this branch does not. */
  behind: number;
  /** Commits a teammate pushed to this branch that you do not have. */
  incoming: number;
  agent?: { kind: AgentKind; status: ThreadStatus };
  pr?: { number: number; state: PullRequest['state']; checks: 'pass' | 'pending' | 'fail'; review: 'none' | 'requested' | 'approved' | 'changes-requested' };
  plan?: ChangePlan['status'];
  /** Latest test run on this branch. `stale` = the branch has moved since. */
  tests?: { pass: number; fail: number; stale: boolean; run: RunId };
  /** What it needs from you, if anything. */
  waiting?: Waiting;
}
export type WaitingKind = 'answer' | 'approve-plan' | 'sign-off' | 'review' | 'conflict' | 'triage';
export interface Waiting {
  kind: WaitingKind;
  text: string;
}

/** Now · Planned · Built for one plan item. */
export type PlanItemStatus = 'built' | 'partly' | 'not-built' | 'manual-done' | 'manual-open';
export interface Drift {
  /** Planned but not built. */
  missing: PlanItem[];
  /** Built but not in the plan. */
  extra: Change[];
}
