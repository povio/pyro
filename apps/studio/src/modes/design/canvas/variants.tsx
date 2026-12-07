/**
 * Variants on the canvas. A variant is a child workspace (a branch `variant/<name>` off this
 * workspace's branch) made from a selection on the canvas: an element, several, a screen, several.
 * It remembers what it varies (`Workspace.varies`), and the canvas draws the screens that contain
 * that selection from the variant's app, in a group beside the originals:
 *   on the parent's canvas   one group per variant (Keep · Park · Discard · Open); a parked one is a chip with Resume
 *   inside a variant         the original beside the variant's own (editable) screens
 */
import { useMemo, useState } from 'react';
import { authorName, routesTouched } from '@/model/actions';
import { workspaceChanges } from '@/model/git';
import type { AppSpec, Author, Change, ChangeInput, NodeId, PersonId, Project, ProjectId, RoutePath, ScreenFrame, VariantTarget, Workspace, WorkspaceId } from '@/model/types';
import { branchNameFor, isLive, variantsOf } from '@/model/workspace';
import { nodeLabel } from '@/sim/files';
import { shell } from '@/shell/api';
import type { Here } from '@/shell/here';
import { go } from '@/shell/router';
import { worldOf } from '@/shell/world';
import type { Rows } from '@/shell/world';
import { contextFor } from '@/store';
import * as actions from '@/store/actions';
import { COLOR_NAMES, understand, variantTitle } from '@/store/assistant';
import { Button, Dialog, Field, Input, confirm, toast } from '@/ui';
import type { Sel } from './view';

export interface GroupAction {
  label: string;
  /** Accessible name, with the variant's name in it ("Keep Dense cards"). */
  name: string;
  primary?: boolean;
  danger?: boolean;
  run(): void;
}
/** One group the stage draws beside the screens it varies. */
export interface VariantGroup {
  /** The variant's workspace, or the parent's for the original. */
  id: WorkspaceId;
  kind: 'variant' | 'original';
  title: string;
  branch: string;
  /** "5 changes · You, with the assistant". */
  meta: string;
  parked: boolean;
  spec: AppSpec;
  rows: Rows;
  /** The screens it is drawn beside. */
  routes: RoutePath[];
  /** Elements Mark changes outlines: on the group's screens (a variant), or on the page's own (inside a variant). */
  marks: NodeId[];
  /** A change that reaches the whole screen (a theme token): the whole frame is marked. */
  whole: boolean;
  actions: GroupAction[];
}

const plural = (n: number, one: string): string => `${n} ${one}${n === 1 ? '' : 's'}`;
/** "Pricing", "Pricing and Checkout", "Pricing, Checkout and Payment complete". */
const listed = (words: string[]): string => (words.length < 2 ? (words[0] ?? '') : `${words.slice(0, -1).join(', ')} and ${words[words.length - 1]}`);

/** What a selection on the canvas is, as something a variant can vary. */
export function targetOf(sel: Sel, frames: ScreenFrame[], spec: AppSpec): VariantTarget | undefined {
  const picked = sel.frames.map((id) => frames.find((f) => f.id === id)).filter((f): f is ScreenFrame => !!f);
  if (!picked.length) return undefined;
  if (sel.node) {
    const nodes = [sel.node, ...(sel.nodes ?? []).filter((n) => n !== sel.node)];
    return { routes: [picked[0]!.route], nodes, label: nodes.length > 2 ? `${nodes.length} elements` : listed(nodes.map(nodeLabel)) };
  }
  const routes = [...new Set(picked.map((f) => f.route))];
  return { routes, nodes: [], label: routes.length > 3 ? `${routes.length} screens` : listed(routes.map((r) => spec.routes[r]?.title ?? r)) };
}

/** Where a variant made before variants remembered their selection is drawn: the screens most of its changes are on. */
function derivedTarget(spec: AppSpec, changes: Change[]): VariantTarget {
  const count = new Map<RoutePath, number>();
  const every = Object.keys(spec.routes).length;
  for (const c of changes) {
    const touched = routesTouched(spec, [c]);
    if (touched.length >= every) continue;
    for (const r of touched) count.set(r, (count.get(r) ?? 0) + 1);
  }
  let best: RoutePath | undefined;
  for (const [r, n] of count) if (best === undefined || n > count.get(best)!) best = r;
  const onCanvas = Object.values(spec.studio.pages).flatMap((pg) => pg.frames.map((f) => f.route)).find((r) => r in spec.routes);
  const route = best ?? onCanvas ?? Object.keys(spec.routes)[0] ?? '/';
  return { routes: [route], nodes: [], label: spec.routes[route]?.title ?? route };
}
export const targetOfVariant = (p: Project, ws: Workspace, spec: AppSpec): VariantTarget => ws.varies ?? derivedTarget(spec, workspaceChanges(p, ws));

const WITH_ASSISTANT = 'with the assistant';
/**
 * Who made a variant: the agent or person behind most of its changes, else whoever started it. An agent's change that is
 * still unsaved was made with the assistant, which edits the way you do: that variant reads "You, with the assistant".
 */
function madeBy(p: Project, ws: Workspace, changes: Change[], me: PersonId): string {
  const unsaved = new Set(ws.working.filter((c) => c.by.kind === 'agent').flatMap((c) => [c.id, JSON.stringify(c.path)]));
  const nameOf = (c: Change): string => (c.by.kind === 'agent' && (unsaved.has(c.id) || unsaved.has(JSON.stringify(c.path))) ? WITH_ASSISTANT : authorName(p, c.by));
  const count = new Map<string, number>();
  for (const c of changes) count.set(nameOf(c), (count.get(nameOf(c)) ?? 0) + 1);
  const top = [...count].sort((a, b) => b[1] - a[1])[0]?.[0];
  const owner = ws.owner === me ? 'You' : (p.people.find((x) => x.id === ws.owner)?.name ?? ws.owner);
  if (top === WITH_ASSISTANT) return `${owner}, ${WITH_ASSISTANT}`;
  return top ?? owner;
}

const changedNodes = (changes: Change[]): NodeId[] => [...new Set(changes.filter((c) => c.path[0] === 'nodes' && typeof c.path[1] === 'string').map((c) => String(c.path[1])))];
const reachesAll = (changes: Change[]): boolean => changes.some((c) => c.path[0] === 'tokens');

/** The buttons of a variant, the same from its group on the parent's canvas and from inside it. */
export function variantFlows(here: Here, ws: Workspace) {
  const { project, projectId } = here;
  const parent = ws.parent ? project.workspaces[ws.parent] : undefined;
  const parentName = parent ? (parent.ticket ?? parent.title) : 'the original';
  const leave = () => {
    if (here.wsId === ws.id && parent) go({ w: parent.id, mode: 'design', sub: [], params: {} });
  };
  return {
    async keep() {
      const n = workspaceChanges(project, ws).length;
      const ok = await confirm({
        title: `Keep "${ws.title}"?`,
        body: `Its ${plural(n, 'change')} ${n === 1 ? 'is' : 'are'} saved on ${parent?.branch ?? 'its parent'} as one change, and the variant is removed.${ws.working.length ? ' What is unsaved in it is saved first.' : ''}`,
        confirmLabel: 'Keep variant',
      });
      if (!ok) return;
      leave();
      actions.keepVariant(projectId, ws.id);
      toast(`Kept "${ws.title}".`, { tone: 'ok', description: `${parentName} now has it${parent?.pr ? `, and so does pull request #${parent.pr}` : ''}.` });
    },
    async discard() {
      const n = workspaceChanges(project, ws).length;
      const ok = await confirm({ title: `Discard "${ws.title}"?`, body: `Its branch ${ws.branch} and its ${plural(n, 'change')} are deleted. ${parentName} is not touched.`, confirmLabel: 'Discard variant', tone: 'danger' });
      if (!ok) return;
      leave();
      actions.discardWorkspace(projectId, ws.id);
      toast(`Discarded "${ws.title}".`);
    },
    // The shell parks: with unsaved changes it asks whether to save or discard them first, as everywhere.
    park: () => shell.park({ projectId, wsId: ws.id }),
    resume() {
      actions.resume(projectId, ws.id);
      toast(`Resumed "${ws.title}".`, { tone: 'ok' });
    },
    open: () => go({ w: ws.id, mode: 'design', sub: [], params: {} }),
  };
}

/** The groups this workspace's canvas draws: its variants, or, inside a variant, the original. */
export function useVariantGroups(here: Here): VariantGroup[] {
  const { project, me, ctx } = here;
  const ws = ctx.workspace;
  return useMemo(() => {
    const worldFor = (id: WorkspaceId) => worldOf(project, contextFor(project, me, id), me, 'built');
    if (ws.kind === 'variant') {
      const parent = ws.parent ? project.workspaces[ws.parent] : undefined;
      if (!parent || !isLive(ws)) return [];
      const changes = workspaceChanges(project, ws);
      const world = worldFor(parent.id);
      const flows = variantFlows(here, ws);
      const name = parent.ticket ? `${parent.ticket} ${parent.title}` : parent.title;
      return [{
        id: parent.id, kind: 'original', title: name, branch: parent.branch, meta: `What "${ws.title}" varies`, parked: false,
        spec: world.spec, rows: world.rows, routes: targetOfVariant(project, ws, ctx.spec).routes, marks: changedNodes(changes), whole: reachesAll(changes),
        actions: [
          { label: 'Keep this variant', name: `Keep ${ws.title}`, primary: true, run: () => void flows.keep() },
          { label: 'Discard', name: `Discard ${ws.title}`, danger: true, run: () => void flows.discard() },
          { label: `Open ${parent.ticket ?? parent.title}`, name: `Open ${parent.ticket ?? parent.title}`, run: () => go({ w: parent.id, mode: 'design', sub: [], params: {} }) },
        ],
      } satisfies VariantGroup];
    }
    return variantsOf(project, ws.id)
      .filter(isLive)
      .sort((a, b) => a.createdAt - b.createdAt)
      .map((v): VariantGroup => {
        const world = worldFor(v.id);
        const changes = workspaceChanges(project, v);
        const flows = variantFlows(here, v);
        const parked = v.status === 'parked';
        return {
          id: v.id, kind: 'variant', title: v.title, branch: v.branch, meta: `${plural(changes.length, 'change')} · ${madeBy(project, v, changes, me)}`, parked,
          spec: world.spec, rows: world.rows, routes: targetOfVariant(project, v, world.spec).routes, marks: changedNodes(changes), whole: reachesAll(changes),
          actions: parked
            ? [{ label: 'Resume', name: `Resume ${v.title}`, primary: true, run: flows.resume }, { label: 'Discard', name: `Discard ${v.title}`, danger: true, run: () => void flows.discard() }]
            : [
              { label: 'Keep', name: `Keep ${v.title}`, primary: true, run: () => void flows.keep() },
              { label: 'Park', name: `Park ${v.title}`, run: flows.park },
              { label: 'Discard', name: `Discard ${v.title}`, danger: true, run: () => void flows.discard() },
              { label: 'Open', name: `Open ${v.title}`, run: flows.open },
            ],
        };
      });
    // `here` changes with the project and the workspace, which are listed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [project, me, ws, ctx.spec]);
}

// ───────────────────────────── making one ─────────────────────────────

/** "from 24 to 16" and "from "Upgrade" to "Get Pro"" said the way the assistant reads it. */
function plainWish(wish: string): string {
  return wish.trim().replace(/[.!]+$/, '')
    .replace(/^(?:please )?(?:try |make )?(?:a |an )?variant\s*(?:with|where|that has|in which|of|:|,)?\s*/i, '')
    .replace(/\b(padding|gap|radius)\s+(?:from\s+)?\d+(?:px)?\s*(?:to|->|→)\s*(\d+)/i, '$1 $2')
    .replace(/\bfrom\s+\d+(?:px)?\s+to\s+(\d+)/i, 'to $1')
    .replace(/^(.+?)\s+from\s+["“]?.+?["”]?\s+to\s+["“](.+?)["”]$/i, '$1 says "$2"');
}

/**
 * Makes the variant: the assistant works out the changes from `wish` (none when it is empty), and the store starts the
 * child workspace off this one with them, unsaved, remembering what it varies.
 */
export function makeVariant(projectId: ProjectId, parentWs: WorkspaceId, target: VariantTarget, name: string, wish: string): { ok: true; workspace: WorkspaceId; changes: number } | { ok: false; text: string } {
  const said = plainWish(wish);
  let inputs: ChangeInput[] = [];
  if (said) {
    const it = understand(projectId, parentWs, COLOR_NAMES[said.toLowerCase()] ? `primary colour ${said}` : said, { node: target.nodes[0], route: target.routes[0] });
    if (it.kind !== 'edit' || !it.inputs.length) return { ok: false, text: `I could not tell what to change from "${wish.trim()}". Say it like "tighter plan cards", "the Pro button says Get Pro" or "a violet primary colour", or leave it empty and change the variant yourself.` };
    inputs = it.inputs;
  }
  const title = name.trim() || (said ? variantTitle(said) : `${target.label} variant`);
  // The assistant made the changes, unsaved, as you would: the variant reads "You, with the assistant".
  const by: Author | undefined = inputs.length ? { kind: 'agent', agent: 'claude-code' } : undefined;
  const res = actions.startVariant(projectId, parentWs, title, inputs, by, target);
  if (!res.ok) return { ok: false, text: res.text };
  return { ok: true, workspace: res.workspace, changes: inputs.length };
}

export function MakeVariantDialog({ here, target, onClose, onMade }: { here: Here; target: VariantTarget; onClose(): void; onMade(ws: WorkspaceId): void }) {
  const ws = here.ctx.workspace;
  const [name, setName] = useState('');
  const [wish, setWish] = useState('');
  const [error, setError] = useState<string | undefined>();
  const title = name.trim() || (wish.trim() ? variantTitle(plainWish(wish)) : `${target.label} variant`);
  const screens = listed(target.routes.map((r) => here.ctx.spec.routes[r]?.title ?? r));
  const make = () => {
    const res = makeVariant(here.projectId, ws.id, target, name, wish);
    if (!res.ok) return setError(res.text);
    const made = here.project.workspaces[res.workspace];
    onMade(res.workspace);
    toast(`Made the variant "${made?.title ?? title}" beside ${screens}.`, { tone: 'ok', description: res.changes ? `The assistant made ${plural(res.changes, 'change')} in it, unsaved. ${ws.ticket ?? ws.title} itself did not change.` : `It is a copy for now: Open it to change it. ${ws.ticket ?? ws.title} itself did not change.` });
  };
  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title="Make a variant"
      description={`Of ${target.label}${target.nodes.length ? ` on ${screens}` : ''}. Its screens show beside the originals on this canvas, and nothing here changes until you keep it.`}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" onClick={make}>Make variant</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <Field label="Name">
          <Input value={name} onValueChange={setName} placeholder={`${target.label} variant`} data-autofocus="" onKeyDown={(e) => e.key === 'Enter' && make()} />
        </Field>
        <Field label="What to change" hint={'Optional, from this to this: "tighter plan cards", "the Pro button says Get Pro", "padding 24 to 16". The assistant makes it. Leave it empty to change the variant yourself.'} error={error}>
          <Input value={wish} onValueChange={(v) => { setWish(v); setError(undefined); }} placeholder="tighter plan cards" onKeyDown={(e) => e.key === 'Enter' && make()} />
        </Field>
        <p className="text-xs text-muted">
          Branch <span className="font-mono text-ink">{branchNameFor({ kind: 'variant', title })}</span> off <span className="font-mono text-ink">{ws.branch}</span>
        </p>
      </div>
    </Dialog>
  );
}
