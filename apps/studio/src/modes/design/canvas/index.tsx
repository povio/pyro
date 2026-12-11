/**
 * The design canvas: this branch's screens as a free canvas (sizes as columns, states as rows),
 * with pages, layers and states on the left and Design · Tokens · Code on the right.
 *
 * Everything drawn is `useWorld('built')`, every edit is `useEdit()` with a path into the spec:
 *   an element      ['nodes', id, key]
 *   a token         ['tokens', name]
 *   the page file   ['studio', 'pages', pageId, 'frames' | 'notes' | 'links' | 'name', ...]
 *   a state file    ['studio', 'states', id]
 * so on main or on a teammate's branch the first edit gets the shell's standard offer.
 *
 * Address params: page=<id>, screen=<route> (select and centre it), node=<id> (select the element).
 *
 * "Before" is `useWorld('now')`: main at the point this branch last met it. The switch above the
 * canvas draws every frame from it, or the selected screen from both.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Brush, GitCompareArrows, GitFork, Hand, Maximize, MessageCircle, MousePointer2, Palette, Play, Plus, ZoomIn } from 'lucide-react';
import { newId, workspaceChanges } from '@/model/git';
import { applyChanges, pathKey } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, CanvasPage, ChangeInput, FrameLink, Json, Moment, NodeId, Path, ScreenFrame, StateDef, StateId, StickyNote, Viewport } from '@/model/types';
import { initialMoment, layers, nodeMeta } from '@/sim/app';
import type { LayerNode } from '@/sim/app';
import { nodeLabel } from '@/sim/files';
import { SETUP_WORKSPACE } from '@/sim/world/starter';
import { setSelection, useEdit, useSpotlightSource } from '@/shell/api';
import type { SpotlightItem } from '@/shell/api';
import { useHere } from '@/shell/here';
import type { Here } from '@/shell/here';
import { go, setParams } from '@/shell/router';
import { useWorld } from '@/shell/world';
import { getState, setUi, useUi } from '@/store';
import * as actions from '@/store/actions';
import { confirm, toast } from '@/ui';
import { cellKey, sortViewports } from './geometry';
import type { Camera } from './geometry';
import { Left, NewStateDialog } from './Left';
import { Right } from './Right';
import { Stage, newRegistry } from './Stage';
import type { CommentApi, PageOps, StageApi } from './Stage';
import { MakeVariantDialog, targetOf, useVariantGroups } from './variants';
import type { VariantTarget } from '@/model/types';
import { loadView, saveView, viewKey } from './view';
import type { CompareView, RightTab, Sel, Tool, ViewState } from './view';

const json = (v: unknown): Json => v as Json;
/** "tablet", "tablet and phone", "tablet, phone and desktop". */
const listed = (words: string[]): string => (words.length < 2 ? (words[0] ?? '') : `${words.slice(0, -1).join(', ')} and ${words[words.length - 1]}`);

export default function CanvasView() {
  const here = useHere();
  // A workspace is another app: the whole canvas starts over with that branch's pages and its own view.
  return <Canvas key={viewKey(here.projectId, here.wsId)} here={here} />;
}

function Canvas({ here }: { here: Here }) {
  const { projectId, wsId, ctx } = here;
  const { spec, rows } = useWorld('built');
  const now = useWorld('now');
  const rawEdit = useEdit();
  const reg = useMemo(newRegistry, []);
  const stageApi = useRef<StageApi | null>(null);
  const ctxRef = useRef(ctx);
  ctxRef.current = ctx;
  // Does this workspace differ from main at all? Only then is there something to compare with.
  const differs = useMemo(() => workspaceChanges(ctx.project, ctx.workspace).length > 0, [ctx.project, ctx.workspace]);
  const before = useMemo(() => (differs ? { spec: now.spec, rows: now.rows } : null), [differs, now.spec, now.rows]);

  // ── view state, kept per workspace in memory
  const [view, setViewState] = useState<ViewState>(() => loadView(projectId, wsId));
  const viewRef = useRef(view);
  const setView = useCallback((fn: (v: ViewState) => ViewState) => {
    const next = fn(viewRef.current);
    viewRef.current = next;
    saveView(projectId, wsId, next);
    setViewState(next);
  }, [projectId, wsId]);
  useEffect(() => saveView(projectId, wsId, viewRef.current), [projectId, wsId]);

  // ── the page
  const pages = useMemo<CanvasPage[]>(() => Object.values(spec.studio.pages), [spec.studio.pages]);
  const page = (view.page ? spec.studio.pages[view.page] : undefined) ?? pages[0];
  const pageId = page?.id;
  const extra = (pageId && view.extra[pageId]) || NONE;
  // A branch without canvas pages: main of a new project, until Studio's setup (which brings the Home page) is signed off.
  const setupWs = ctx.project.workspaces[SETUP_WORKSPACE];
  const setupOpen = setupWs && setupWs.id !== ctx.workspace.id && (setupWs.status === 'active' || setupWs.status === 'parked') ? setupWs : undefined;
  const empty = pages.length
    ? undefined
    : setupOpen
      ? { title: `${ctx.workspace.branch} has no canvas pages yet.`, text: `Studio's setup, with the Home page, is on ${setupOpen.branch} until it is signed off.`, action: { label: `Open ${setupOpen.branch}`, onClick: () => go({ w: setupOpen.id }) } }
      : { title: `${ctx.workspace.branch} has no canvas pages yet.`, text: 'Add page, next to Pages, starts one.' };
  const frames = useMemo<ScreenFrame[]>(() => (page ? [...page.frames, ...extra.filter((e) => !page.frames.some((f) => f.id === e.id))] : []), [page, extra]);
  const unsaved = useMemo(() => new Set(extra.filter((e) => !page?.frames.some((f) => f.id === e.id)).map((e) => e.id)), [extra, page]);
  const pageRef = useRef(page);
  pageRef.current = page;

  // ── edits. Where the workspace cannot be edited the shell asks first: one question at a time.
  const asking = useRef(false);
  const editable = useRef(ctx.editable.ok);
  editable.current = ctx.editable.ok;
  const edit = useCallback((input: ChangeInput | ChangeInput[], label?: string) => {
    if (Array.isArray(input) && !input.length) return;
    if (editable.current) {
      // The same values edited together again (scrubbing "All 3", moving the same screens once more)
      // continue the changes they made before, as a repeated edit of one value does in the store.
      if (Array.isArray(input) && input.length > 1) {
        const working = getState().projects[projectId]?.workspaces[wsId]?.working ?? [];
        const tail = working.slice(-input.length);
        const mine = tail.length === input.length && tail.every((c, i) => pathKey(c.path) === pathKey(input[i].path) && c.by.kind === 'person' && c.at === tail[0].at);
        if (mine) actions.discardChanges(projectId, wsId, tail.map((c) => c.id));
      }
      return void rawEdit(input, label ? { label } : undefined);
    }
    if (asking.current) return;
    asking.current = true;
    void rawEdit(input, label ? { label } : undefined).finally(() => {
      asking.current = false;
    });
  }, [rawEdit, projectId, wsId]);
  /** What a value was before the unsaved change that an edit of it would continue: titles describe the whole change. */
  const startOf = useCallback(<T,>(path: Path, current: T): T => {
    const last = ctxRef.current.workspace.working.at(-1);
    return last && pathKey(last.path) === pathKey(path) ? (last.before as T) : current;
  }, []);

  // An edit to several elements at once ("All 3 plan cards") is drawn at once and written when the
  // hand stops, so scrubbing a value does not leave a trail of changes for every element.
  const [pending, setPending] = useState<ChangeInput[] | null>(null);
  const pendingTimer = useRef<{ t: number; run: () => void } | null>(null);
  const editLive = useCallback((input: ChangeInput | ChangeInput[], label?: string) => {
    const list = Array.isArray(input) ? input : [input];
    if (list.length < 2 || !editable.current) return edit(input, label);
    if (pendingTimer.current) clearTimeout(pendingTimer.current.t);
    const run = () => {
      pendingTimer.current = null;
      setPending(null);
      edit(list, label);
    };
    setPending(list);
    pendingTimer.current = { t: window.setTimeout(run, 320), run };
  }, [edit]);
  useEffect(() => () => {
    if (!pendingTimer.current) return;
    clearTimeout(pendingTimer.current.t);
    pendingTimer.current.run();
  }, []);
  const shown = useMemo<AppSpec>(() => (pending ? applyChanges(spec, pending.map((c) => ({ path: c.path, after: c.value }))) : spec), [spec, pending]);

  // ── selection
  const sel = useMemo<Sel>(() => {
    const s = view.sel;
    const ok = s.frames.filter((id) => frames.some((f) => f.id === id));
    return ok.length === s.frames.length ? s : { ...s, frames: ok, node: ok[0] === s.frames[0] ? s.node : undefined };
  }, [view.sel, frames]);
  const setSel = useCallback((next: Sel) => setView((v) => ({ ...v, sel: next })), [setView]);
  const screen = frames.find((f) => f.id === sel.frames[0]);
  const active = useMemo(() => {
    if (!screen) return undefined;
    const [f, st, vp] = (sel.cell ?? '').split('|');
    const state: StateId = f === screen.id && screen.states.includes(st) ? st : (screen.states[0] ?? 'default');
    const viewport: Viewport = f === screen.id && screen.viewports.includes(vp as Viewport) ? (vp as Viewport) : screen.viewports.includes('desktop') ? 'desktop' : (sortViewports(screen.viewports)[0] ?? 'desktop');
    return { state, viewport };
  }, [screen, sel.cell]);

  // The layers follow the frame: its state, and where clicking through has taken it.
  const [tick, setTick] = useState(0);
  const activeFrame = useRef<string | undefined>(undefined);
  activeFrame.current = screen?.id;
  useEffect(() => {
    reg.onMoment = (key: string, _m: Moment) => {
      if (key.split('|')[0] === activeFrame.current) setTick((t) => t + 1);
    };
    return () => {
      reg.onMoment = undefined;
    };
  }, [reg]);
  // The layers are those of the frame you picked: main's when it is drawn from main.
  const fromMain = !!before && (view.compare === 'before' || (view.compare === 'split' && (sel.cell ?? '').split('|')[3] === 'before'));
  const tree = useMemo<LayerNode[]>(() => {
    if (!screen || !active) return [];
    const world = fromMain && before ? before : { spec, rows };
    if (!(screen.route in world.spec.routes)) return [];
    const app = { spec: world.spec, rows: world.rows as never, viewport: active.viewport };
    const moment = reg.moments.get(cellKey(screen.id, active.state, active.viewport, fromMain ? 'before' : 'after')) ?? initialMoment(app, screen.route, active.state);
    return layers(app, moment);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [spec, rows, before, fromMain, screen?.id, screen?.route, active?.state, active?.viewport, tick, reg]);
  const parents = useMemo(() => {
    const map = new Map<NodeId, NodeId>();
    const walk = (list: LayerNode[], parent?: NodeId) => {
      for (const l of list) {
        if (parent) map.set(l.id, parent);
        walk(l.children, l.id);
      }
    };
    walk(tree);
    return map;
  }, [tree]);
  const parentOf = useCallback((id: NodeId) => parents.get(id), [parents]);
  const [hoverNode, setHoverNode] = useState<NodeId | null>(null);

  useEffect(() => {
    if (sel.node) setSelection({ node: sel.node, route: screen?.route, label: nodeLabel(sel.node) });
    else if (screen) setSelection({ route: screen.route, label: spec.routes[screen.route]?.title ?? screen.route });
    else setSelection(null);
  }, [sel.node, screen?.route, spec.routes]);
  // Leaving Design keeps the selection: Build's composer and Cmd K start from it. The shell drops it when the
  // workspace changes or the element is gone (shell/selection.ts).

  // ── the page file
  const setExtra = useCallback((fn: (list: ScreenFrame[]) => ScreenFrame[]) => {
    const id = pageRef.current?.id;
    if (id) setView((v) => ({ ...v, extra: { ...v.extra, [id]: fn(v.extra[id] ?? []) } }));
  }, [setView]);
  const patchFrame = useCallback((id: string, patch: Partial<ScreenFrame>) => {
    const pg = pageRef.current;
    if (!pg) return;
    const i = pg.frames.findIndex((f) => f.id === id);
    if (i < 0) return setExtra((list) => list.map((f) => (f.id === id ? { ...f, ...patch } : f)));
    const keys = Object.keys(patch) as (keyof ScreenFrame)[];
    const at = ['studio', 'pages', pg.id, 'frames', i];
    const s = ctxRef.current.spec;
    const name = s.routes[pg.frames[i].route]?.title ?? pg.frames[i].route;
    if (keys.length === 1 && keys[0] === 'viewports') {
      // "Show Pricing at tablet size": what the change adds up to, said plainly.
      const path = [...at, 'viewports'];
      const was = startOf<Viewport[]>(path, pg.frames[i].viewports) ?? [];
      const next = patch.viewports ?? [];
      const added = next.filter((v) => !was.includes(v)).map((v) => VIEWPORTS[v].label.toLowerCase());
      const gone = was.filter((v) => !next.includes(v)).map((v) => VIEWPORTS[v].label.toLowerCase());
      const title = added.length && !gone.length ? `Show ${name} at ${listed(added)} size${added.length > 1 ? 's' : ''}` : gone.length && !added.length ? `Hide the ${listed(gone)} size${gone.length > 1 ? 's' : ''} of ${name}` : undefined;
      edit({ path, value: json(next), title }, 'Canvas layout');
    } else if (keys.length === 1 && keys[0] === 'states') {
      const path = [...at, 'states'];
      const was = startOf<StateId[]>(path, pg.frames[i].states) ?? [];
      const next = patch.states ?? [];
      const nameOf = (id: StateId) => s.studio.states[id]?.name ?? id;
      const added = next.filter((v) => !was.includes(v)).map(nameOf);
      const gone = was.filter((v) => !next.includes(v)).map(nameOf);
      const title = added.length && !gone.length ? `Show ${name} in the ${listed(added)} state${added.length > 1 ? 's' : ''}`
        : gone.length && !added.length ? `Hide the ${listed(gone)} state${gone.length > 1 ? 's' : ''} of ${name}`
        : added.length === 1 && gone.length === 1 ? `Show ${name} in the ${added[0]} state instead of ${gone[0]}` : undefined;
      edit({ path, value: json(next), title }, 'Canvas layout');
    } else edit({ path: at, value: json({ ...pg.frames[i], ...patch }) }, 'Canvas layout');
  }, [edit, setExtra, startOf]);
  /** One edit of the page's links, titled by what it adds up to. */
  const writeLinks = useCallback((next: FrameLink[]) => {
    const pg = pageRef.current;
    if (!pg) return;
    const path = ['studio', 'pages', pg.id, 'links'];
    const was = startOf<FrameLink[]>(path, pg.links) ?? [];
    const s = ctxRef.current.spec;
    const screenOf = (frameId: string) => {
      const route = pg.frames.find((f) => f.id === frameId)?.route ?? '';
      return s.routes[route]?.title ?? (route || 'a screen');
    };
    const ends = (l: FrameLink) => `${l.from.node ? `${nodeLabel(l.from.node)} on ` : ''}${screenOf(l.from.frame)} to ${screenOf(l.to.frame)}`;
    const added = next.filter((l) => !was.some((w) => w.id === l.id));
    const gone = was.filter((w) => !next.some((l) => l.id === w.id));
    const relabelled = next.filter((l) => was.some((w) => w.id === l.id && (w.label ?? '') !== (l.label ?? '')));
    const title = added.length === 1 && !gone.length && !relabelled.length ? `Link ${ends(added[0])}`
      : gone.length === 1 && !added.length && !relabelled.length ? `Remove the link from ${ends(gone[0])}`
      : relabelled.length === 1 && !added.length && !gone.length ? `Label the link from ${ends(relabelled[0])}`
      : added.length > 1 && !gone.length && !relabelled.length ? `Add ${added.length} links to the canvas`
      : gone.length > 1 && !added.length && !relabelled.length ? `Remove ${gone.length} links from the canvas`
      : undefined;
    edit({ path, value: json(next), title }, 'Canvas links');
  }, [edit, startOf]);
  const ops = useMemo<PageOps>(() => ({
    patchFrame,
    moveFrames(moves) {
      const pg = pageRef.current;
      if (!pg) return;
      const inputs: ChangeInput[] = [];
      pg.frames.forEach((f, i) => {
        const to = moves[f.id];
        if (to && (to.x !== f.x || to.y !== f.y)) inputs.push({ path: ['studio', 'pages', pg.id, 'frames', i], value: json({ ...f, x: to.x, y: to.y }) });
      });
      edit(inputs, 'Canvas layout');
      setExtra((list) => (list.some((f) => moves[f.id]) ? list.map((f) => (moves[f.id] ? { ...f, ...moves[f.id] } : f)) : list));
    },
    addFrames(list) {
      const pg = pageRef.current;
      if (pg) edit(list.map((f, k) => ({ path: ['studio', 'pages', pg.id, 'frames', pg.frames.length + k], value: json(f) })), 'Canvas layout');
    },
    removeFrames(ids) {
      const pg = pageRef.current;
      if (!pg) return;
      const inputs: ChangeInput[] = [];
      const links = pg.links.filter((l) => !ids.includes(l.from.frame) && !ids.includes(l.to.frame));
      if (links.length !== pg.links.length) inputs.push({ path: ['studio', 'pages', pg.id, 'links'], value: json(links) });
      // From the end, so the positions of the ones still to remove do not move.
      for (let i = pg.frames.length - 1; i >= 0; i--) if (ids.includes(pg.frames[i].id)) inputs.push({ path: ['studio', 'pages', pg.id, 'frames', i], value: undefined });
      edit(inputs, 'Canvas layout');
      setExtra((list) => list.filter((f) => !ids.includes(f.id)));
    },
    setNotes(notes: StickyNote[], title?: string) {
      const pg = pageRef.current;
      if (!pg) return;
      const path = ['studio', 'pages', pg.id, 'notes'];
      // A title names one step. When the edit continues the one before it, the store's own words cover both.
      const continues = startOf(path, pg.notes) !== pg.notes;
      edit({ path, value: json(notes), title: continues ? undefined : title }, 'Canvas notes');
    },
    addLink(link) {
      const pg = pageRef.current;
      if (pg) writeLinks([...pg.links, link]);
    },
    labelLink(id, label) {
      const pg = pageRef.current;
      if (pg) writeLinks(pg.links.map((l) => (l.id === id ? { ...l, label: label || undefined } : l)));
    },
    removeLink(id) {
      const pg = pageRef.current;
      if (pg) writeLinks(pg.links.filter((l) => l.id !== id));
    },
    keepFrame(id) {
      const pg = pageRef.current;
      const f = viewRef.current.extra[pg?.id ?? '']?.find((x) => x.id === id);
      if (pg && f) edit({ path: ['studio', 'pages', pg.id, 'frames', pg.frames.length], value: json(f) }, 'Canvas layout');
    },
    newState: (frameId) => setNewStateFor(frameId),
    editText: (node, text) => edit({ path: ['nodes', node, 'text'], value: text }, `${nodeMeta(node).label} text`),
  }), [edit, patchFrame, setExtra, startOf, writeLinks]);
  const [newStateFor, setNewStateFor] = useState<string | null>(null);
  const stateScreen = frames.find((f) => f.id === newStateFor);

  // ── pages
  const openPage = useCallback((id: string) => {
    setView((v) => ({ ...v, page: id, sel: { frames: [] } }));
    setParams({ page: id, screen: undefined, node: undefined });
  }, [setView]);
  const addPage = () => {
    let n = pages.length + 1;
    while (spec.studio.pages[`page-${n}`]) n++;
    const id = `page-${n}`;
    edit({ path: ['studio', 'pages', id], value: json({ id, name: `Page ${n}`, frames: [], links: [], notes: [] }) }, 'New canvas page');
    setView((v) => ({ ...v, page: id, sel: { frames: [] } }));
  };
  const duplicatePage = (id: string) => {
    const src = spec.studio.pages[id];
    if (!src) return;
    const ids = new Map(src.frames.map((f) => [f.id, newId('f')]));
    const copyId = newId('page');
    const copy: CanvasPage = {
      id: copyId,
      name: `${src.name} copy`,
      frames: src.frames.map((f) => ({ ...f, id: ids.get(f.id)! })),
      links: src.links.map((l) => ({ ...l, id: newId('l'), from: { ...l.from, frame: ids.get(l.from.frame) ?? l.from.frame }, to: { ...l.to, frame: ids.get(l.to.frame) ?? l.to.frame } })),
      notes: src.notes.map((n) => ({ ...n, id: newId('n') })),
    };
    edit({ path: ['studio', 'pages', copyId], value: json(copy) }, 'New canvas page');
    setView((v) => ({ ...v, page: copyId, sel: { frames: [] } }));
  };
  const removePage = async (id: string) => {
    const pg = spec.studio.pages[id];
    if (!pg || pages.length < 2) return;
    if (!(await confirm({ title: `Delete the page "${pg.name}"?`, body: 'The page is removed from this branch. The screens themselves are not touched.', confirmLabel: 'Delete page', tone: 'danger' }))) return;
    edit({ path: ['studio', 'pages', id], value: undefined }, 'Canvas pages');
  };

  // ── the address: page, screen, node
  const [focus, setFocus] = useState<{ frame: string; n: number } | null>(null);
  const params = here.route.params;
  const consumed = useRef('');
  useEffect(() => {
    const sig = `${params.page ?? ''}|${params.screen ?? ''}|${params.node ?? ''}`;
    if (sig === consumed.current) return;
    consumed.current = sig;
    if (sig === '||') return;
    let route: string | undefined = params.screen;
    const node = params.node || undefined;
    if (node && !route) {
      const m = nodeMeta(node);
      route = m.route !== '*' ? m.route : m.example;
    }
    if (route && !spec.routes[route]) route = undefined;
    const cur = viewRef.current;
    const curPage = (cur.page ? spec.studio.pages[cur.page] : undefined) ?? pages[0];
    const has = (pg: CanvasPage | undefined) => !!route && !!pg && (pg.frames.some((f) => f.route === route) || (cur.extra[pg.id] ?? []).some((f) => f.route === route));
    // The page the address names; else one that already has the screen; else the page you are on.
    const target = (params.page && spec.studio.pages[params.page]) || (has(curPage) ? curPage : pages.find((pg) => has(pg))) || curPage;
    if (!target) return;
    let frameId: string | undefined;
    let added: ScreenFrame | undefined;
    if (route) {
      const there = target.frames.find((f) => f.route === route) ?? (cur.extra[target.id] ?? []).find((f) => f.route === route);
      if (there) frameId = there.id;
      else {
        // Not on the page: it is shown next to the others without being saved there ("Add to page" keeps it).
        const all = [...target.frames, ...(cur.extra[target.id] ?? [])];
        added = { id: `view-${route.replace(/[^a-z0-9]+/gi, '-')}`, route, x: all.length ? Math.max(...all.map((f) => f.x)) + 1500 : 0, y: all.length ? Math.min(...all.map((f) => f.y)) : 0, viewports: ['desktop'], states: ['default'] };
        frameId = added.id;
      }
    }
    setView((v) => ({
      ...v,
      page: target.id,
      extra: added ? { ...v.extra, [target.id]: [...(v.extra[target.id] ?? []), added] } : v.extra,
      sel: frameId ? { frames: [frameId], node } : v.sel,
      tab: node || frameId ? 'design' : v.tab,
    }));
    if (frameId) setFocus({ frame: frameId, n: Date.now() });
  }, [params.page, params.screen, params.node, pages, spec.routes, spec.studio.pages, setView]);

  // ── comments: the store's actions when they exist
  const commentApi = useMemo<CommentApi | null>(() => {
    const a = actions as unknown as Record<string, ((...args: unknown[]) => unknown) | undefined>;
    if (typeof a.addComment !== 'function' || typeof a.replyComment !== 'function' || typeof a.resolveComment !== 'function' || typeof a.deleteComment !== 'function') return null;
    return {
      add: (c) => void a.addComment!(projectId, wsId, c),
      reply: (id, text) => void a.replyComment!(projectId, wsId, id, text),
      resolve: (id, resolved) => void a.resolveComment!(projectId, wsId, id, resolved),
      remove: (id) => void a.deleteComment!(projectId, wsId, id),
    };
  }, [projectId, wsId]);

  // ── variants: made from the selection, drawn beside what they vary (inside a variant: the original beside it)
  const groups = useVariantGroups(here);
  const marks = useUi<boolean>('design.variants.marks', false);
  const target = useMemo(() => targetOf(sel, frames, spec), [sel, frames, spec]);
  // Variants are made off the work they vary; inside a variant, from its parent's canvas.
  const canVary = ctx.workspace.kind !== 'variant';
  const [making, setMaking] = useState<VariantTarget | null>(null);
  const [showGroup, setShowGroup] = useState<{ id: string; n: number } | null>(null);
  const offerVariant = useMemo(() => (target && canVary ? { label: target.label, run: () => setMaking(target) } : undefined), [target, canVary]);
  // design/variants, the address of the Variants tab that was: the canvas, on a page with the variants, them in view.
  const fromVariants = here.route.sub[0] === 'variants';
  useEffect(() => {
    if (!fromVariants) return;
    const asked = (here.route.params.v ?? '').split(',')[0];
    const first = groups.find((g) => g.id === asked) ?? groups[0];
    const pg = first ? pages.find((x) => x.frames.some((f) => first.routes.includes(f.route))) : undefined;
    if (pg && pg.id !== pageRef.current?.id) setView((v) => ({ ...v, page: pg.id, sel: { frames: [] } }));
    if (first) setShowGroup({ id: first.id, n: Date.now() });
    const { v: _v, layout: _l, size: _s, ...rest } = here.route.params;
    go({ mode: 'design', sub: [], params: rest }, { replace: true });
    // Once, when the old address is opened.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fromVariants]);

  const setTool = useCallback((tool: Tool) => setView((v) => ({ ...v, tool })), [setView]);
  const setTab = useCallback((tab: RightTab) => setView((v) => ({ ...v, tab })), [setView]);
  // Split shows one screen twice: with nothing selected it takes the first one.
  const setCompare = useCallback((compare: CompareView) => setView((v) => ({ ...v, compare, sel: compare === 'split' && !v.sel.frames.length && pageRef.current?.frames[0] ? { frames: [pageRef.current.frames[0].id] } : v.sel })), [setView]);
  const onCamera = useCallback((cam: Camera) => {
    const id = pageRef.current?.id;
    if (id) setView((v) => ({ ...v, cams: { ...v.cams, [id]: cam } }));
  }, [setView]);
  const selectNode = useCallback((id: NodeId) => setView((v) => ({ ...v, sel: { ...v.sel, node: id }, tab: v.tab === 'tokens' ? 'design' : v.tab })), [setView]);

  const createState = (def: StateDef) => {
    const pg = pageRef.current;
    const inputs: ChangeInput[] = [{ path: ['studio', 'states', def.id], value: json(def) }];
    const i = pg && stateScreen ? pg.frames.findIndex((f) => f.id === stateScreen.id) : -1;
    if (pg && stateScreen && i >= 0) inputs.push({ path: ['studio', 'pages', pg.id, 'frames', i, 'states'], value: json([...stateScreen.states, def.id]), title: `Show ${spec.routes[stateScreen.route]?.title ?? stateScreen.route} in the ${def.name} state` });
    else if (stateScreen) setExtra((list) => list.map((f) => (f.id === stateScreen.id ? { ...f, states: [...f.states, def.id] } : f)));
    edit(inputs, `State ${def.name}`);
    setNewStateFor(null);
  };

  // ── the selected link, for the inspector
  const link = useMemo(() => {
    const l = page?.links.find((x) => x.id === sel.link);
    if (!l) return undefined;
    const title = (frameId: string) => {
      const route = frames.find((f) => f.id === frameId)?.route ?? '';
      return spec.routes[route]?.title ?? (route || 'a screen');
    };
    return { id: l.id, label: l.label ?? '', from: title(l.from.frame), to: title(l.to.frame), node: l.from.node };
  }, [page?.links, sel.link, frames, spec.routes]);

  // ── Cmd K
  const variantLabel = offerVariant?.label;
  const offerRef = useRef(offerVariant);
  offerRef.current = offerVariant;
  const screenTitle = screen ? (spec.routes[screen.route]?.title ?? screen.route) : undefined;
  const hasComments = !!commentApi;
  useSpotlightSource('design.canvas', () => {
    const ic = 'size-3.5';
    // Cmd K closes first; then the canvas does it.
    const later = (fn: () => void) => () => void window.setTimeout(fn, 60);
    const items: SpotlightItem[] = [
      { id: 'canvas-fit', group: 'Actions', title: 'Fit the canvas', hint: 'Every screen of this page in view', icon: <Maximize className={ic} aria-hidden />, keywords: 'fit zoom all screens canvas design', run: later(() => stageApi.current?.fit()) },
      { id: 'canvas-100', group: 'Actions', title: 'Zoom to 100%', hint: 'Canvas', icon: <ZoomIn className={ic} aria-hidden />, keywords: 'zoom actual size 100 canvas design', run: later(() => stageApi.current?.zoomTo(1)) },
      { id: 'canvas-add-screen', group: 'Actions', title: 'Add screen', hint: `To the page ${page?.name ?? ''}`.trim(), icon: <Plus className={ic} aria-hidden />, keywords: 'add screen frame route canvas design', run: later(() => stageApi.current?.openAddScreen()) },
      {
        id: 'canvas-add-state', group: 'Actions', title: screenTitle ? `Add state to ${screenTitle}` : 'Add state', hint: screenTitle ? 'A new situation the screen can be in' : 'Select a screen first', icon: <Plus className={ic} aria-hidden />, keywords: 'add new state row canvas design',
        run: later(() => (screen ? setNewStateFor(screen.id) : void toast('Select a screen first, then add a state to it.'))),
      },
      { id: 'canvas-tool-select', group: 'Actions', title: 'Select tool', hint: 'Canvas · V', icon: <MousePointer2 className={ic} aria-hidden />, keywords: 'tool select pointer canvas design', run: () => setTool('select') },
      { id: 'canvas-tool-hand', group: 'Actions', title: 'Hand tool', hint: 'Canvas · H', icon: <Hand className={ic} aria-hidden />, keywords: 'tool hand pan move canvas design', run: () => setTool('hand') },
      ...(hasComments ? [{ id: 'canvas-tool-comment', group: 'Actions', title: 'Comment tool', hint: 'Canvas · C', icon: <MessageCircle className={ic} aria-hidden />, keywords: 'tool comment pin note canvas design', run: () => setTool('comment') } satisfies SpotlightItem] : []),
      { id: 'canvas-tool-interact', group: 'Actions', title: 'Interact tool', hint: 'Click through the screens · I', icon: <Play className={ic} aria-hidden />, keywords: 'tool interact click through play canvas design', run: () => setTool('interact') },
      { id: 'canvas-tokens', group: 'Actions', title: 'Open tokens', hint: 'Colours, type, spacing and radius of the theme', icon: <Palette className={ic} aria-hidden />, keywords: 'tokens theme colours colors radius design', run: () => setTab('tokens') },
      { id: 'canvas-inspector', group: 'Actions', title: 'Open the Design inspector', hint: 'The selected element or screen', icon: <Brush className={ic} aria-hidden />, keywords: 'inspector design properties canvas', run: () => setTab('design') },
    ];
    if (canVary) {
      items.push(variantLabel
        ? { id: 'canvas-variant', group: 'Actions', title: `Make a variant of the selection: ${variantLabel}`, hint: `A branch off ${ctx.workspace.branch}, beside the originals`, icon: <GitFork className={ic} aria-hidden />, keywords: 'make variant alternative try compare fork option version selection', run: later(() => offerRef.current?.run()) }
        : { id: 'canvas-variant', group: 'Actions', title: 'Make a variant of the selection', hint: 'Select an element or a screen first', icon: <GitFork className={ic} aria-hidden />, keywords: 'make variant alternative try compare fork option version selection', run: () => void toast('Select an element or a screen on the canvas first, then make a variant of it.') });
    }
    const base = ctx.project.baseBranch;
    if (before) {
      items.push(
        { id: 'canvas-compare-split', group: 'Actions', title: `Compare with ${base}`, hint: 'The selected screen on both, side by side', icon: <GitCompareArrows className={ic} aria-hidden />, keywords: 'compare split before after main branch canvas design', run: () => setCompare('split') },
        { id: 'canvas-compare-before', group: 'Actions', title: `Show the canvas as ${base} has it`, hint: 'Before', icon: <GitCompareArrows className={ic} aria-hidden />, keywords: 'compare before main canvas design', run: () => setCompare('before') },
        { id: 'canvas-compare-after', group: 'Actions', title: 'Show the canvas as this branch has it', hint: 'After', icon: <GitCompareArrows className={ic} aria-hidden />, keywords: 'compare after branch stop comparing canvas design', run: () => setCompare('after') },
      );
    } else {
      items.push({ id: 'canvas-compare-none', group: 'Actions', title: `Compare with ${base}`, hint: `Nothing here differs from ${base} yet`, icon: <GitCompareArrows className={ic} aria-hidden />, keywords: 'compare split before after main branch canvas design', run: () => void toast(`Nothing in this workspace differs from ${base} yet.`) });
    }
    return items;
  }, [screen?.id, screenTitle, before, hasComments, page?.name, ctx.project.baseBranch, setTool, setTab, setCompare, canVary, variantLabel, ctx.workspace.branch]);

  return (
    <div className="flex min-h-0 flex-1" data-design-canvas="">
      <Left
        spec={spec}
        pages={pages}
        pageId={pageId}
        onPage={openPage}
        onAddPage={addPage}
        onRenamePage={(id, name) => edit({ path: ['studio', 'pages', id, 'name'], value: name }, 'Canvas pages')}
        onDuplicatePage={duplicatePage}
        onRemovePage={removePage}
        screen={screen}
        cell={active}
        tree={tree}
        node={sel.node}
        onNode={selectNode}
        onHover={setHoverNode}
        onStates={(states) => screen && states.length > 0 && patchFrame(screen.id, { states })}
        onNewState={() => screen && setNewStateFor(screen.id)}
      />
      <Stage
        key={pageId ?? 'none'}
        spec={shown}
        rows={rows}
        before={before}
        baseName={ctx.project.baseBranch}
        branchName={ctx.workspace.branch}
        page={page}
        empty={empty}
        frames={frames}
        unsaved={unsaved}
        compare={view.compare}
        onCompare={setCompare}
        api={stageApi}
        sel={sel}
        onSel={setSel}
        tool={view.tool}
        onTool={setTool}
        camera={pageId ? view.cams[pageId] : undefined}
        onCamera={onCamera}
        hoverNode={hoverNode}
        parentOf={parentOf}
        ops={ops}
        reg={reg}
        comments={ctx.workspace.comments}
        commentApi={commentApi}
        people={ctx.project.people}
        focus={focus}
        groups={groups}
        marks={marks}
        onMarks={(on) => setUi('design.variants.marks', on)}
        variantOf={offerVariant}
        showGroup={showGroup}
      />
      <Right
        here={here}
        spec={shown}
        rows={rows}
        tab={view.tab}
        onTab={setTab}
        edit={editLive}
        screen={screen}
        measureOn={screen ?? frames[0]}
        node={sel.node}
        tree={tree}
        pageName={page?.name}
        screenCount={frames.length}
        onFrame={(patch) => screen && patchFrame(screen.id, patch)}
        link={link}
        onLinkLabel={(label) => link && ops.labelLink(link.id, label)}
        onRemoveLink={() => {
          if (!link) return;
          ops.removeLink(link.id);
          setSel({ frames: [] });
        }}
        comparing={before ? view.compare : null}
        variant={offerVariant}
      />
      {stateScreen && <NewStateDialog spec={spec} rows={rows} route={stateScreen.route} onClose={() => setNewStateFor(null)} onCreate={createState} />}
      {making && (
        <MakeVariantDialog
          here={here}
          target={making}
          onClose={() => setMaking(null)}
          onMade={(id) => {
            setMaking(null);
            setShowGroup({ id, n: Date.now() });
          }}
        />
      )}
    </div>
  );
}

const NONE: ScreenFrame[] = [];
