/**
 * Cmd K: one place to go anywhere, do anything and ask the assistant, from every mode.
 *
 * For the shell: mount <Spotlight /> once in the app's overlays. It opens with mod+K, and whenever
 * anything dispatches the window event `studio:spotlight` (detail `{ text?: string }`; `{ close: true }`
 * closes it). `openSpotlight(text?)` and `closeSpotlight()` below dispatch that event.
 * To make `shell.openSpotlight(text)` open it, hand the export to your one setShellHandlers call:
 *     setShellHandlers({ ...yours, openSpotlight })
 * This folder never calls setShellHandlers itself: that call replaces the whole handler set.
 * Mounting <Spotlight /> more than once is safe: only the first one mounted listens and renders.
 *
 * Addresses it links with (the modes read these):
 *   screen  → Design   ?screen=<route>            test  → Test  ?plan=<id>      run → Test ?run=<id>
 *   table   → Backend  /database?table=<name>     file  → Build ?file=<path>&details=files    chat → Build /chat
 */
import { useCallback, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { KeyboardEvent as ReactKeyboardEvent, ReactNode } from 'react';
import { ArrowDown, ArrowLeft, ArrowRight, ArrowUp, CornerDownLeft, Folder, GitBranch, Mic, MicOff, MousePointerClick, Search, X } from 'lucide-react';
import type { Json } from '@/model/types';
import { nodeLabel } from '@/sim/files';
import { setUi, useLatestRun, useMe, useStudio, useSummaries, useUi, useWaiting } from '@/store';
import * as actions from '@/store/actions';
import { Badge, Button, IconButton, Input, Kbd, Portal, cn, isMac, toast, useHotkey } from '@/ui';
import { shell, spotlightItems, useSelection } from '../api';
import { useHereMaybe } from '../here';
import type { Here } from '../here';
import { go } from '../router';
import type { To } from '../router';
import { Answer } from './Answer';
import { homeTurn, runAsk, takeOffer, undoTurn } from './ask';
import type { Turn } from './ask';
import { SEARCH_ONLY, SECTION_ORDER, askIcon, buildItems, linkTo, projectEntry, recentIcon, suggestionsFor } from './items';
import type { Item, PromptSpec, SectionName } from './items';
import { match } from './match';
import { useVoice } from './voice';

export const SPOTLIGHT_EVENT = 'studio:spotlight';
/** Opens Cmd K from anywhere, optionally with text already typed. */
export function openSpotlight(text?: string): void {
  window.dispatchEvent(new CustomEvent(SPOTLIGHT_EVENT, { detail: { text } }));
}
export function closeSpotlight(): void {
  window.dispatchEvent(new CustomEvent(SPOTLIGHT_EVENT, { detail: { close: true } }));
}

// ───────────────────────────── one live instance ─────────────────────────────

const mounted: symbol[] = [];
const mountListeners = new Set<() => void>();
const emitMounted = () => mountListeners.forEach((fn) => fn());
/** True for the first <Spotlight /> on the page. Any other one stays silent. */
function usePrimary(): boolean {
  const id = useRef<symbol | null>(null);
  if (!id.current) id.current = Symbol('spotlight');
  useEffect(() => {
    const me = id.current!;
    mounted.push(me);
    emitMounted();
    return () => {
      const at = mounted.indexOf(me);
      if (at >= 0) mounted.splice(at, 1);
      emitMounted();
    };
  }, []);
  return useSyncExternalStore(
    (fn) => (mountListeners.add(fn), () => void mountListeners.delete(fn)),
    () => mounted[0] === id.current,
    () => false,
  );
}

export function Spotlight() {
  const primary = usePrimary();
  const [session, setSession] = useState<{ key: number; text: string } | null>(null);
  const isOpen = useRef(false);
  const seq = useRef(0);
  const before = useRef<HTMLElement | null>(null);

  const open = useCallback((text = '') => {
    // Toasts sit where the panel opens. What they said belongs to the step before.
    if (!isOpen.current) toast.dismiss();
    if (!isOpen.current) before.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    isOpen.current = true;
    seq.current += 1;
    setSession({ key: seq.current, text });
  }, []);
  const close = useCallback(() => {
    if (!isOpen.current) return;
    isOpen.current = false;
    setSession(null);
    // Focus goes back to where it was before Cmd K opened.
    const el = before.current;
    before.current = null;
    if (el && el.isConnected && el !== document.body) el.focus({ preventScroll: true });
    else if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  }, []);

  useHotkey('mod+k', () => (isOpen.current ? close() : open()), { enabled: primary, allowInInputs: true });
  useEffect(() => {
    if (!primary) return;
    const onEvent = (event: Event) => {
      const detail = (event as CustomEvent<{ text?: unknown; close?: unknown } | null | undefined>).detail;
      if (detail?.close) close();
      else open(typeof detail?.text === 'string' ? detail.text : '');
    };
    window.addEventListener(SPOTLIGHT_EVENT, onEvent);
    return () => window.removeEventListener(SPOTLIGHT_EVENT, onEvent);
  }, [primary, open, close]);
  useEffect(() => {
    if (!primary && isOpen.current) close();
  }, [primary, close]);

  if (!primary || !session) return null;
  return <Panel key={session.key} seed={session.text} onClose={close} />;
}

// ───────────────────────────── recent ─────────────────────────────

/** A remembered choice or ask. Kept in the store's `ui` bag under `spotlight.recent`, newest first. */
type RecentEntry = { id: string; title: string; section: string; project: string; ask: string };
const NO_RECENT: RecentEntry[] = [];
const RECENT_KEY = 'spotlight.recent';
function remember(entry: RecentEntry, list: RecentEntry[]): void {
  const next = [entry, ...list.filter((r) => !(r.id === entry.id && r.project === entry.project))].slice(0, 12);
  setUi(RECENT_KEY, next as unknown as Json);
}

// ───────────────────────────── small parts ─────────────────────────────

function Chip({ icon, label, detail, hint, onRemove, removeLabel }: { icon: ReactNode; label: string; detail?: string; hint?: string; onRemove?: () => void; removeLabel?: string }) {
  return (
    <span className={cn('inline-flex h-[22px] max-w-full items-center gap-1.5 rounded-full border border-line bg-panel-2 pl-2 text-xs text-ink', onRemove ? 'pr-0.5' : 'pr-2')}>
      <span className="flex shrink-0 text-muted">{icon}</span>
      <span className="max-w-[168px] truncate font-medium">{label}</span>
      {detail && <span className="max-w-[216px] truncate font-mono text-[11.5px] text-muted">{detail}</span>}
      {hint && <span className="shrink-0 text-2xs text-faint">{hint}</span>}
      {onRemove && (
        <button type="button" tabIndex={-1} aria-label={removeLabel} title={removeLabel} onClick={onRemove} className="inline-flex size-[18px] shrink-0 items-center justify-center rounded-full text-faint hover:bg-hover hover:text-ink">
          <X className="size-3" aria-hidden />
        </button>
      )}
    </span>
  );
}

function Hint({ children, keys }: { children: ReactNode; keys: ReactNode }) {
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5">
      {keys}
      <span>{children}</span>
    </span>
  );
}

/** Why the workspace cannot be edited, as one or two words for its chip. */
function placeHint(here: Here): string | undefined {
  const e = here.ctx.editable;
  if (e.ok) return undefined;
  const owner = here.project.people.find((x) => x.id === here.ctx.workspace.owner)?.name.split(' ')[0] ?? 'a teammate';
  switch (e.reason) {
    case 'base': return 'read-only';
    case 'not-started': return 'not started';
    case 'preview': return `${owner}'s branch, read-only`;
    case 'cloud': return 'in the cloud, read-only';
    case 'parked': return 'parked';
    default: return e.reason;
  }
}

const FOCUSABLE = 'a[href],button:not([disabled]),input:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
const fieldClass = 'h-full min-w-0 flex-1 bg-transparent p-0 text-base text-ink outline-none placeholder:text-faint';

interface Row {
  item: Item;
  mark?: [number, number];
  /** True for the first row of a section. */
  head: boolean;
}

// ───────────────────────────── the panel ─────────────────────────────

function Panel({ seed, onClose }: { seed: string; onClose: () => void }) {
  const here = useHereMaybe();
  const projects = useStudio((s) => s.projects);
  const order = useStudio((s) => s.projectOrder);
  const me = useMe();
  const pid = here?.projectId ?? '';
  const summaries = useSummaries(pid);
  const latest = useLatestRun(pid, here?.wsId ?? '');
  const waiting = useWaiting(pid);
  const selection = useSelection();
  const recent = useUi<RecentEntry[]>(RECENT_KEY, NO_RECENT);

  const [query, setQuery] = useState(seed);
  const [view, setView] = useState<'list' | 'answer'>('list');
  const [prompt, setPrompt] = useState<PromptSpec | null>(null);
  const [promptText, setPromptText] = useState('');
  const [turns, setTurns] = useState<Turn[]>([]);
  const [pending, setPending] = useState<string | null>(null);
  const [followUp, setFollowUp] = useState('');
  const [dropped, setDropped] = useState({ ws: false, sel: false });
  // Text handed in from outside is a question: it starts on the Ask row (the last one).
  const [picked, setPicked] = useState<{ query: string; index: number } | null>(seed ? { query: seed, index: Number.MAX_SAFE_INTEGER } : null);
  const [busy, setBusy] = useState<number | null>(null);
  const voice = useVoice((text) => setQuery(text));

  const overlay = useRef<HTMLDivElement | null>(null);
  const panel = useRef<HTMLDivElement | null>(null);
  const input = useRef<HTMLInputElement | null>(null);
  const follow = useRef<HTMLInputElement | null>(null);
  const scroller = useRef<HTMLDivElement | null>(null);
  const byKeyboard = useRef(false);
  const timer = useRef<number | null>(null);
  const alive = useRef(true);
  const base = useId();
  const rowId = (index: number) => `${base}-row-${index}`;

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      if (timer.current != null) window.clearTimeout(timer.current);
    };
  }, []);

  // Escape closes Cmd K, unless something opened from it (a dialog, a menu) is on top: that goes first.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      const layers = document.querySelectorAll('[data-ui-layer]');
      if (layers[layers.length - 1] !== overlay.current) return;
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [onClose]);

  useEffect(() => {
    if (view === 'answer') follow.current?.focus({ preventScroll: true });
    else input.current?.focus({ preventScroll: true });
  }, [view, prompt]);
  useEffect(() => {
    if (view === 'answer') scroller.current?.scrollTo({ top: scroller.current.scrollHeight });
  }, [view, turns, pending]);

  const selectionLabel = selection ? (selection.label ?? (selection.node ? nodeLabel(selection.node) : selection.route)) : undefined;
  const useSelectionNow = !!selection && !dropped.ws && !dropped.sel;

  // ── what is listed
  const all = useMemo(
    () => buildItems({ here, projects, order, me, summaries, latest, selection, modeItems: spotlightItems() }),
    [here, projects, order, me, summaries, latest, selection],
  );
  const suggestions = useMemo(() => suggestionsFor(here, useSelectionNow ? selection : null, latest, waiting.length), [here, selection, useSelectionNow, latest, waiting.length]);

  const { rows, defaultActive } = useMemo((): { rows: Row[]; defaultActive: number } => {
    const q = query.trim();
    const groups: { name: SectionName; best: number; rows: Row[] }[] = [];
    const place = (name: SectionName, list: Row[], best = 0) => {
      if (list.length) groups.push({ name, best, rows: list.map((r, i) => ({ ...r, head: i === 0 })) });
    };
    if (!q) {
      place('Suggestions', suggestions.map((text) => ({ item: { id: `sug:${text}`, section: 'Suggestions', title: text, icon: askIcon, ask: text }, head: false })));
      const live = new Map(all.map((item) => [item.id, item]));
      const rec: Row[] = [];
      for (const r of recent) {
        if (rec.length >= 4) break;
        if (r.ask) {
          if (here && r.project === pid && !suggestions.includes(r.ask)) rec.push({ item: { id: `recent:${r.id}`, section: 'Recent', title: r.ask, hint: 'Asked before', icon: recentIcon, ask: r.ask }, head: false });
          continue;
        }
        const item = live.get(r.id);
        if (item && (r.project === pid || item.id.startsWith('project:') || item.id === 'go:home')) rec.push({ item: { ...item, id: `recent:${item.id}`, section: 'Recent' }, head: false });
      }
      place('Recent', rec);
      const rank = new Map(recent.filter((r) => !r.ask && r.project === pid).map((r, i) => [r.id, i]));
      for (const name of SECTION_ORDER) {
        if (SEARCH_ONLY.includes(name)) continue;
        let list = all.filter((item) => item.section === name);
        // Recent choices first, except Go to, which keeps the order people know.
        if (name !== 'Go to') list = [...list].sort((a, b) => (rank.get(a.id) ?? 99) - (rank.get(b.id) ?? 99));
        place(name, list.slice(0, name === 'Go to' ? 9 : 6).map((item) => ({ item, head: false })));
      }
      return { rows: groups.flatMap((g) => g.rows), defaultActive: 0 };
    }
    for (const name of SECTION_ORDER) {
      const scored = all
        .filter((item) => item.section === name)
        .map((item) => ({ item, m: match(q, item.title, `${item.keywords ?? ''} ${item.hint ?? ''}`) }))
        .filter((x): x is { item: Item; m: NonNullable<ReturnType<typeof match>> } => !!x.m)
        .sort((a, b) => b.m.score - a.m.score)
        .slice(0, 6);
      place(name, scored.map(({ item, m }) => ({ item, mark: m.mark, head: false })), scored[0]?.m.score ?? 0);
    }
    // The best match leads; sections with equal matches keep their usual order.
    groups.sort((a, b) => b.best - a.best || SECTION_ORDER.indexOf(a.name) - SECTION_ORDER.indexOf(b.name));
    const best = groups[0]?.best ?? 0;
    const list = groups.flatMap((g) => g.rows);
    list.push({ item: { id: 'ask', section: 'Ask', title: `Ask: "${q}"`, icon: askIcon, ask: q }, head: true });
    // A sentence that only loosely matches something is a question.
    const sentence = q.split(/\s+/).length >= 4 && best < 60;
    return { rows: list, defaultActive: sentence ? list.length - 1 : 0 };
  }, [all, query, recent, suggestions, here, pid]);

  const active = rows.length ? Math.min(picked && picked.query === query ? picked.index : defaultActive, rows.length - 1) : -1;
  useEffect(() => {
    if (byKeyboard.current && active >= 0) document.getElementById(rowId(active))?.scrollIntoView({ block: 'nearest' });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active]);

  // ── doing
  const doAsk = (text: string) => {
    const q = text.trim();
    if (!q || pending) return;
    remember({ id: `ask:${q.toLowerCase()}`, title: q, section: 'Ask', project: pid, ask: q }, recent);
    const turn = here ? runAsk(here, q, { workspace: !dropped.ws, selection: useSelectionNow ? selection : null }) : homeTurn(q);
    setView('answer');
    setPrompt(null);
    setFollowUp('');
    setPending(q);
    // The answer is ready at once; a beat before it shows lets the eye follow the question in.
    timer.current = window.setTimeout(() => {
      timer.current = null;
      setTurns((list) => [...list, turn]);
      setPending(null);
    }, 240);
  };
  const runItem = (item: Item) => {
    if (item.ask !== undefined) return doAsk(item.ask);
    remember({ id: item.id.replace(/^recent:/, ''), title: item.title, section: item.section, project: pid, ask: '' }, recent);
    if (item.prompt) {
      setPrompt(item.prompt);
      setPromptText('');
      return;
    }
    onClose();
    item.run?.();
  };
  const move = (by: 1 | -1) => {
    if (!rows.length) return;
    byKeyboard.current = true;
    setPicked({ query, index: (active + by + rows.length) % rows.length });
  };
  const jump = (by: 1 | -1) => {
    const heads = rows.map((r, i) => (r.head ? i : -1)).filter((i) => i >= 0);
    if (!heads.length) return;
    const at = heads.filter((i) => i <= active).length - 1;
    byKeyboard.current = true;
    setPicked({ query, index: heads[(at + by + heads.length) % heads.length]! });
  };
  const dropLastChip = () => {
    if (!here) return;
    if (useSelectionNow) setDropped((d) => ({ ...d, sel: true }));
    else if (!dropped.ws) setDropped((d) => ({ ...d, ws: true }));
  };

  const onListKey = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    const mod = isMac ? event.metaKey : event.ctrlKey;
    switch (event.key) {
      case 'ArrowDown': event.preventDefault(); return move(1);
      case 'ArrowUp': event.preventDefault(); return move(-1);
      case 'Tab': event.preventDefault(); return jump(event.shiftKey ? -1 : 1);
      case 'Enter': {
        event.preventDefault();
        const row = rows[active];
        if (mod) return doAsk(query.trim() || (row?.item.ask ?? ''));
        if (row) runItem(row.item);
        return;
      }
      case 'ArrowRight': {
        // A suggestion can be taken into the field to change it before asking.
        const row = rows[active];
        if (!query && row?.item.ask && row.item.section !== 'Ask') {
          event.preventDefault();
          setQuery(row.item.ask);
        }
        return;
      }
      case 'Backspace':
        if (!query) dropLastChip();
        return;
    }
  };
  const onPromptKey = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || !prompt) return;
    if (event.key === 'Enter' && promptText.trim()) {
      event.preventDefault();
      const run = prompt.run;
      onClose();
      run(promptText.trim());
    } else if (event.key === 'Backspace' && !promptText) {
      event.preventDefault();
      setPrompt(null);
    }
  };
  // In the answer, Tab stays inside the panel.
  const onPanelKey = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key !== 'Tab' || view !== 'answer' || !panel.current || !panel.current.contains(event.target as Node)) return;
    const list = Array.from(panel.current.querySelectorAll<HTMLElement>(FOCUSABLE));
    if (!list.length) return;
    const first = list[0]!;
    const last = list[list.length - 1]!;
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  // ── the answer's buttons
  const patchTurn = (id: number, patch: Partial<Turn>) => setTurns((list) => list.map((t) => (t.id === id ? { ...t, ...patch } : t)));
  const gotoOf = (turn: Turn): To | null => {
    const g = turn.result.goto;
    if (!g || !turn.where) return null;
    const w = g.workspace ?? g.ticket?.toLowerCase();
    const to: To = { project: turn.where.projectId, ...(w ? { w } : {}) };
    if (g.run) return { ...to, ...linkTo.run(g.run) };
    // A variant: the canvas with its group in view (the canvas reads design/variants?v=, then tidies the address).
    if (g.mode === 'design' && g.variant) return { ...to, mode: 'design', sub: ['variants'], params: { v: g.variant } };
    if (g.mode === 'design' && g.route) return { ...to, ...linkTo.screen(g.route) };
    if (g.mode) return { ...to, mode: g.mode, sub: [], params: {} };
    return to;
  };
  const gotoUseful = (turn: Turn): boolean => {
    const g = turn.result.goto;
    if (!g || !here) return !!g;
    const sameWs = !g.workspace || g.workspace === here.wsId;
    const sameTicket = !g.ticket || g.ticket === here.ticketKey;
    return !(sameWs && sameTicket && (!g.mode || g.mode === here.mode) && !g.run && !g.route && !g.variant);
  };
  const onGoto = (turn: Turn) => {
    const to = gotoOf(turn);
    if (!to) return;
    onClose();
    go(to);
  };
  const onOffer = async (turn: Turn) => {
    if (busy != null) return;
    setBusy(turn.id);
    const res = await takeOffer(turn);
    if (!alive.current) return;
    setBusy(null);
    if (!res) return;
    if (res === 'ask-again') return doAskAfterMove(turn.question);
    patchTurn(turn.id, { carried: res });
    follow.current?.focus({ preventScroll: true });
  };
  // After an offer moved us to a workspace that can be edited, `here` is new only on the next render.
  const [again, setAgain] = useState<string | null>(null);
  const doAskAfterMove = (text: string) => setAgain(text);
  useEffect(() => {
    if (again == null) return;
    setAgain(null);
    doAsk(again);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [again]);

  const continueInBuild = () => {
    if (!here) return;
    const last = turns[turns.length - 1];
    // What was typed goes to the workspace's chat. With nothing typed, the question does, unless it was already done here.
    const text = followUp.trim() || (last && !last.made.length && !last.created.length && !last.carried && !last.offer ? last.question : '');
    const context = useSelectionNow && selection ? [...(selection.node ? [`node:${selection.node}`] : []), ...(selection.route ? [`route:${selection.route}`] : [])] : [];
    if (text) actions.sendMessage(here.projectId, here.wsId, text, context);
    onClose();
    go(linkTo.chat());
  };

  // ── drawing
  const ws = here?.ctx.workspace;
  const chips = here && ws && (
    <div className="flex shrink-0 flex-wrap items-center gap-1.5 px-3.5 pb-2 pt-2.5">
      <span className="mr-0.5 text-2xs text-faint">Starts from</span>
      <Chip icon={<Folder className="size-3" aria-hidden />} label={here.project.name} />
      {!dropped.ws && (
        <Chip
          icon={<GitBranch className="size-3" aria-hidden />}
          label={here.ticketKey ?? (ws.kind === 'base' ? ws.branch : ws.title)}
          detail={ws.kind === 'base' && !here.ticketKey ? undefined : ws.branch}
          hint={placeHint(here)}
          removeLabel="Remove the workspace from this ask"
          onRemove={() => {
            setDropped({ ws: true, sel: true });
            (view === 'answer' ? follow : input).current?.focus();
          }}
        />
      )}
      {useSelectionNow && selectionLabel && (
        <Chip
          icon={<MousePointerClick className="size-3" aria-hidden />}
          label={selectionLabel}
          hint="selected"
          removeLabel="Remove the selection from this ask"
          onRemove={() => {
            setDropped((d) => ({ ...d, sel: true }));
            (view === 'answer' ? follow : input).current?.focus();
          }}
        />
      )}
      {dropped.ws && <span className="text-2xs text-faint">The ask is about the project as {here.project.baseBranch} has it.</span>}
    </div>
  );

  const renderRow = (row: Row, index: number, pinned = false) => {
    const { item } = row;
    const on = index === active;
    const title = row.mark ? (
      <>
        {item.title.slice(0, row.mark[0])}
        <span className="font-semibold">{item.title.slice(row.mark[0], row.mark[1])}</span>
        {item.title.slice(row.mark[1])}
      </>
    ) : item.title;
    return (
      <div key={`${item.section}:${item.id}`} role="presentation">
        {row.head && !pinned && <div role="presentation" className="px-2 pb-1 pt-2.5 text-2xs font-medium text-faint">{item.section}</div>}
        <div
          id={rowId(index)}
          role="option"
          aria-selected={on}
          aria-label={item.title}
          onPointerMove={() => {
            if (on) return;
            byKeyboard.current = false;
            setPicked({ query, index });
          }}
          onClick={() => runItem(item)}
          className={cn('flex h-8 select-none items-center gap-2.5 rounded-sm px-2 text-sm text-ink', on && 'bg-hover')}
        >
          <span className={cn('flex size-4 shrink-0 items-center justify-center', on ? 'text-ink' : 'text-muted')}>{item.icon}</span>
          <span className={cn('min-w-0 flex-1 truncate', item.titleMono && 'font-mono text-xs')}>{title}</span>
          {item.hint && <span className={cn('max-w-[46%] shrink truncate text-xs text-muted', item.hintMono && 'font-mono text-[11.5px]')}>{item.hint}</span>}
          {item.badge && <Badge tone={item.badge.tone}>{item.badge.text}</Badge>}
          {pinned ? <Kbd keys="mod+enter" /> : on && <CornerDownLeft className="size-3.5 shrink-0 text-faint" aria-hidden />}
        </div>
      </div>
    );
  };
  // Ask is always the last row, and always in view: it sits under the list, not at the end of the scroll.
  const askIndex = rows.findIndex((row) => row.item.section === 'Ask');
  const list = (
    <div id={`${base}-list`} role="listbox" aria-label="Results" className="flex min-h-0 flex-1 flex-col">
      <div ref={scroller} role="presentation" className="min-h-0 flex-1 overflow-auto px-1.5 pb-1.5 scroll-thin">
        {rows.map((row, index) => (index === askIndex ? null : renderRow(row, index)))}
      </div>
      {askIndex >= 0 && <div role="presentation" className={cn('shrink-0 px-1.5 py-1.5', rows.length > 1 && 'border-t border-line')}>{renderRow(rows[askIndex]!, askIndex, true)}</div>}
    </div>
  );

  const micButton = (
    <IconButton
      label={voice.listening ? 'Stop listening' : 'Speak'}
      icon={voice.listening ? MicOff : Mic}
      pressed={voice.listening}
      tooltip={false}
      tabIndex={-1}
      onClick={() => {
        voice.toggle();
        input.current?.focus();
      }}
      className={cn(voice.listening && 'bg-accent-soft text-accent-ink hover:bg-accent-soft')}
    />
  );

  return (
    <Portal>
      <div
        ref={overlay}
        data-ui-layer=""
        className="fixed inset-0 z-40 flex items-start justify-center bg-scrim px-4 pb-6 pt-[max(11vh,128px)]"
        onPointerDown={(event) => {
          if (event.target === event.currentTarget) onClose();
        }}
      >
        <div ref={panel} role="dialog" aria-modal="true" aria-label="Search and ask" onKeyDown={onPanelKey} className="flex max-h-[min(76vh,calc(100vh-152px))] w-[640px] max-w-full flex-col overflow-hidden rounded-lg border border-line bg-panel shadow-dialog">
          {view === 'list' && !prompt && (
            <>
              <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-line pl-3.5 pr-2.5">
                <Search className="size-4 shrink-0 text-muted" aria-hidden />
                <input
                  ref={input}
                  type="text"
                  role="combobox"
                  aria-label="Search or ask"
                  aria-expanded="true"
                  aria-controls={`${base}-list`}
                  aria-activedescendant={active >= 0 ? rowId(active) : undefined}
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={here ? 'Search screens, tests, tables, files and actions, or ask' : 'Search projects, or ask'}
                  value={query}
                  onChange={(event) => {
                    voice.clearNote();
                    setQuery(event.target.value);
                  }}
                  onKeyDown={onListKey}
                  className={fieldClass}
                />
                {voice.listening && <span className="shrink-0 text-xs text-accent-ink" role="status">Listening</span>}
                {micButton}
                <Kbd>Esc</Kbd>
              </div>
              {voice.note && (
                <div className="flex shrink-0 items-start gap-2 border-b border-line bg-panel-2 px-3.5 py-2 text-xs text-muted" role="status">
                  <MicOff className="mt-px size-3.5 shrink-0" aria-hidden />
                  <span className="min-w-0 flex-1">{voice.note}</span>
                </div>
              )}
              {chips}
              {list}
              <div className="flex h-8 shrink-0 items-center gap-3.5 border-t border-line bg-panel-2 px-3 text-2xs text-muted">
                <Hint keys={<><Kbd><ArrowUp className="size-2.5" aria-hidden /></Kbd><Kbd><ArrowDown className="size-2.5" aria-hidden /></Kbd></>}>Move</Hint>
                <Hint keys={<Kbd>Tab</Kbd>}>Next section</Hint>
                <Hint keys={<Kbd>Enter</Kbd>}>{rows[active]?.item.ask !== undefined ? 'Ask' : 'Open'}</Hint>
                <Hint keys={<Kbd keys="mod+enter" />}>Ask the assistant</Hint>
              </div>
            </>
          )}

          {view === 'list' && prompt && (
            <>
              <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-line pl-2 pr-2.5">
                <IconButton label="Back to search" icon={ArrowLeft} tooltip={false} tabIndex={-1} onClick={() => setPrompt(null)} />
                <input
                  ref={input}
                  type="text"
                  aria-label={prompt.title}
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={prompt.placeholder}
                  value={promptText}
                  onChange={(event) => setPromptText(event.target.value)}
                  onKeyDown={onPromptKey}
                  className={fieldClass}
                />
                <Kbd>Esc</Kbd>
              </div>
              <div className="flex items-center gap-3 px-3.5 py-3">
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium text-ink">{prompt.title}</div>
                  <div className="mt-0.5 truncate text-xs text-muted">{prompt.preview?.(promptText)}</div>
                </div>
                <Button
                  variant="primary"
                  disabled={!promptText.trim()}
                  onClick={() => {
                    const run = prompt.run;
                    onClose();
                    run(promptText.trim());
                  }}
                >
                  {prompt.confirmLabel}
                </Button>
              </div>
            </>
          )}

          {view === 'answer' && (
            <>
              <div className="flex h-12 shrink-0 items-center gap-2 border-b border-line pl-2 pr-2.5">
                <IconButton label="Back to search" icon={ArrowLeft} tooltip={false} onClick={() => setView('list')} />
                <span className="min-w-0 flex-1 truncate text-base font-medium text-ink">Ask</span>
                <Kbd>Esc</Kbd>
              </div>
              {chips}
              <div ref={scroller} className="min-h-0 flex-1 overflow-auto border-t border-line scroll-thin">
                <Answer
                  turns={turns}
                  pending={pending}
                  project={here?.project}
                  busy={busy}
                  gotoUseful={gotoUseful}
                  onUndo={(turn) => {
                    undoTurn(turn);
                    patchTurn(turn.id, { undone: true });
                  }}
                  onOffer={onOffer}
                  onGoto={onGoto}
                  onReview={(turn) => {
                    if (!turn.where) return;
                    const where = { ...turn.where, wsId: turn.carried?.wsId ?? turn.where.wsId };
                    onClose();
                    shell.openChanges(where);
                  }}
                  onTicket={(key) => {
                    onClose();
                    go({ w: key.toLowerCase() });
                  }}
                  onProject={(id) => {
                    const p = projects[id];
                    onClose();
                    if (p) go(projectEntry(p));
                  }}
                />
              </div>
              <div className="flex shrink-0 items-center gap-2 border-t border-line bg-panel-2 px-3 py-2">
                <Input
                  ref={follow}
                  aria-label="Ask a follow-up"
                  placeholder={here ? 'Ask a follow-up' : 'Ask something else'}
                  value={followUp}
                  onValueChange={setFollowUp}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && !event.nativeEvent.isComposing && followUp.trim()) {
                      event.preventDefault();
                      doAsk(followUp);
                    }
                  }}
                  suffix={<Kbd>Enter</Kbd>}
                  className="h-8 flex-1"
                />
                {here && (
                  <Button iconRight={ArrowRight} onClick={continueInBuild} title="Send this to the workspace's chat and go on there">
                    Continue in Build
                  </Button>
                )}
              </div>
            </>
          )}
        </div>
      </div>
    </Portal>
  );
}
