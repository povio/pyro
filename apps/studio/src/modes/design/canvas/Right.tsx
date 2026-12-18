/**
 * The right pane: Design (the selected element or screen), Tokens (the theme, with what a change
 * touches) and Code (the element's file and this branch's changes to it).
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { ArrowRight, CircleCheck, CircleDashed, CircleX, ExternalLink, FileCode, GitFork, RotateCcw, Trash2 } from 'lucide-react';
import { workspaceChanges } from '@/model/git';
import { getAt } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, ChangeInput, Json, NodeId, ScreenFrame, StateId, Viewport } from '@/model/types';
import { nodeMeta, nodeProps, statesFor } from '@/sim/app';
import type { FieldDef, LayerNode } from '@/sim/app';
import { AppFrame } from '@/sim/app/view';
import { fileDiffs, fileOfNode, fileText, lineOfNode } from '@/sim/files';
import { plansTouching } from '@/sim/run';
import { TOKEN_FILE, TOKEN_GROUPS } from '@/sim/world/base';
import type { Here } from '@/shell/here';
import { A } from '@/shell/router';
import type { Rows } from '@/shell/world';
import { useLatestRun } from '@/store';
import * as actions from '@/store/actions';
import { Badge, Button, Checkbox, CodeBlock, ColorField, DiffView, EmptyState, Field, IconButton, Input, NumberField, ScrollArea, SectionTitle, Segmented, Select, Switch, Tabs, cn, confirm, normalizeHex } from '@/ui';
import { VIEWPORT_ORDER, sortViewports } from './geometry';
import type { CompareView, RightTab } from './view';

type Edit = (input: ChangeInput | ChangeInput[], label?: string) => void;
const short = (file: string): string => file.replace(/^apps\/fe\/src\//, '');
const tokenLabel = (name: string): string => TOKEN_GROUPS.flatMap((g) => g.tokens).find((t) => t.name === name)?.label ?? name;

export interface RightProps {
  here: Here;
  /** The app as it is drawn: the workspace's, with an edit that is still being scrubbed applied. */
  spec: AppSpec;
  rows: Rows;
  tab: RightTab;
  onTab(tab: RightTab): void;
  edit: Edit;
  screen: ScreenFrame | undefined;
  /** The screen the token numbers are measured on: the selected one, or the first of the page. */
  measureOn: ScreenFrame | undefined;
  node: NodeId | undefined;
  tree: LayerNode[];
  pageName: string | undefined;
  screenCount: number;
  onFrame(patch: Partial<ScreenFrame>): void;
  /** The selected link between two screens of the page. */
  link?: { id: string; label: string; from: string; to: string; node?: NodeId };
  onLinkLabel(label: string): void;
  onRemoveLink(): void;
  /** What the canvas switch shows, or null when nothing here differs from main. */
  comparing: CompareView | null;
  /** Make a variant of the selection. Undefined where none can be made. */
  variant?: { label: string; run(): void };
}

/** Make a variant of what is selected: a branch off this one, drawn beside the originals. */
function VariantButton({ variant }: { variant: RightProps['variant'] }) {
  if (!variant) return null;
  return (
    <div className="flex flex-col gap-1 border-t border-line pt-3">
      <Button icon={GitFork} onClick={variant.run} aria-label={`Make a variant of ${variant.label}`}>Make a variant</Button>
      <p className="text-xs text-muted">Try another version of {variant.label} on its own branch, beside the original. Nothing here changes until you keep it.</p>
    </div>
  );
}

/** What changing something on the canvas does in this workspace: a change on its branch, or the offer that makes it editable first. */
function whatAChangeDoes(ctx: RightProps['here']['ctx']): string {
  const e = ctx.editable;
  if (e.ok) return `Click a screen or an element to change it. Every change is a change on ${ctx.workspace.branch}.`;
  switch (e.reason) {
    case 'base':
    case 'not-started': return `Click a screen or an element to change it: a change here offers to start a branch for it, and ${ctx.project.baseBranch} stays as it is.`;
    case 'preview':
    case 'cloud': return `Click a screen or an element to change it: a change here offers to open ${ctx.workspace.branch} locally first.`;
    case 'parked': return 'Click a screen or an element to change it: a change here offers to resume this workspace first.';
    default: return 'Click a screen or an element to look at it. Nothing here can be changed any more.';
  }
}

export function Right(p: RightProps) {
  const { ctx } = p.here;
  const hint = ctx.editable.ok ? null
    : ctx.editable.reason === 'base' || ctx.editable.reason === 'not-started' ? `${ctx.project.baseBranch} is read-only. Your first change starts a branch.`
    : ctx.editable.reason === 'preview' || ctx.editable.reason === 'cloud' ? 'You see this branch as GitHub has it. Your first change opens it locally.'
    : ctx.editable.reason === 'parked' ? 'This workspace is parked. Your first change resumes it.'
    : 'This work is finished and can no longer be changed.';
  return (
    <aside className="flex w-[304px] shrink-0 flex-col border-l border-line bg-panel" aria-label="Inspector">
      <Tabs aria-label="Inspector" className="shrink-0 px-3" size="sm" value={p.tab} onChange={p.onTab} items={[{ value: 'design', label: 'Design' }, { value: 'tokens', label: 'Tokens' }, { value: 'code', label: 'Code' }]} />
      {hint && <p className="shrink-0 border-b border-line bg-panel-2 px-3 py-1.5 text-xs text-muted" role="note">{hint}</p>}
      <ScrollArea className="min-h-0 flex-1" data-scroll="">
        {p.tab === 'design' ? <DesignTab {...p} /> : p.tab === 'tokens' ? <TokensTab {...p} /> : <CodeTab {...p} />}
      </ScrollArea>
    </aside>
  );
}

// ───────────────────────────── Design ─────────────────────────────

const COLLECTIONS = new Set(['card', 'stat', 'link', 'meter', 'feature', 'item', 'step', 'tab']);
/** Elements that are the same thing repeated: the three plan cards, or the button of each. */
function siblingsOf(id: NodeId, tree: LayerNode[]): { ids: NodeId[]; noun: string } | null {
  const seg = id.split('.');
  const at = seg.findIndex((s, i) => i >= 1 && i < seg.length - 1 && COLLECTIONS.has(s)) + 1;
  if (at < 2) return null;
  const kind = nodeMeta(id).kind;
  const ids: NodeId[] = [];
  let group: LayerNode | undefined;
  const walk = (list: LayerNode[], parent?: LayerNode) => {
    for (const l of list) {
      const s = l.id.split('.');
      if (s.length === seg.length && l.kind === kind && s.every((x, i) => i === at || x === seg[i])) {
        ids.push(l.id);
        if (at === seg.length - 1) group = parent;
      }
      walk(l.children, l);
    }
  };
  walk(tree);
  if (ids.length < 2 || !ids.includes(id)) return null;
  const plural = kind === 'button' ? 'buttons' : `${kind}s`;
  return { ids, noun: group && (group.kind === 'grid' || group.kind === 'list') ? group.label.toLowerCase() : seg.length - 1 > at ? `${seg[at - 1]} ${plural}` : plural };
}

function Control({ def, value, onChange }: { def: FieldDef; value: Json | undefined; onChange(v: Json): void }) {
  if (def.type === 'number') return <NumberField size="sm" aria-label={def.label} value={typeof value === 'number' ? value : null} onChange={onChange} min={def.min} max={def.max} step={def.step} unit={def.unit} label={def.label.charAt(0)} scrub />;
  if (def.type === 'boolean') return <div className="flex h-6 items-center"><Switch size="sm" aria-label={def.label} checked={value === true} onChange={onChange} /></div>;
  if (def.type === 'choice' && def.options && def.options.length <= 3) return <Segmented size="sm" block aria-label={def.label} value={String(value ?? '')} onChange={onChange} options={def.options.map((o) => ({ value: o, label: o.charAt(0).toUpperCase() + o.slice(1) }))} />;
  if ((def.type === 'choice' || def.type === 'token') && def.options) return <Select size="sm" aria-label={def.label} value={String(value ?? '')} onChange={onChange} options={def.options.map((o) => ({ value: o, label: def.type === 'token' ? tokenLabel(o) : o }))} />;
  return <Input size="sm" aria-label={def.label} value={String(value ?? '')} onValueChange={onChange} />;
}

function Changed({ on, label, onReset }: { on: boolean; label: string; onReset(): void }) {
  if (!on) return <span className="w-6 shrink-0" />;
  return <IconButton size="sm" label={`Reset ${label} to main's value`} icon={RotateCcw} onClick={onReset} className="text-blue-ink" />;
}

function DesignTab(p: RightProps) {
  const { ctx, projectId, wsId } = p.here;
  const [all, setAll] = useState(false);
  const run = useLatestRun(projectId, wsId);
  if (p.link) return <LinkPanel key={p.link.id} {...p} link={p.link} />;
  if (p.node) {
    const id = p.node;
    const meta = nodeMeta(id);
    const props = nodeProps(p.spec, id);
    const was = nodeProps(ctx.now, id);
    const file = fileOfNode(id);
    const line = lineOfNode(ctx.spec, id);
    const sib = siblingsOf(id, p.tree);
    // The selected one first: its change then continues the one before it instead of starting a new one.
    const targets = all && sib ? [id, ...sib.ids.filter((x) => x !== id)] : [id];
    return (
      <div className="flex flex-col gap-3 p-3">
        <div>
          <div className="flex items-center gap-2">
            <h3 className="min-w-0 truncate text-sm font-semibold">{meta.label}</h3>
            <Badge>{meta.kind}</Badge>
          </div>
          {file && (
            <button type="button" onClick={() => p.onTab('code')} aria-label={`Open ${short(file)} in the Code tab`} className="mt-0.5 flex max-w-full items-center gap-1 truncate font-mono text-xs text-blue-ink hover:underline">
              <FileCode className="size-3 shrink-0" aria-hidden />
              <span className="truncate">{short(file)}{line ? `:${line}` : ''}</span>
            </button>
          )}
        </div>
        {sib && (
          <Segmented size="sm" block aria-label="Apply edits to" value={all ? 'all' : 'one'} onChange={(v) => setAll(v === 'all')} options={[{ value: 'one', label: 'This one' }, { value: 'all', label: `All ${sib.ids.length} ${sib.noun}` }]} />
        )}
        <div className="flex flex-col gap-1.5">
          {meta.fields.map((def) => {
            const changed = JSON.stringify(props[def.key] ?? null) !== JSON.stringify(was[def.key] ?? null);
            return (
              <Field key={def.key} layout="row" labelWidth={92} label={<span className="flex items-center gap-1">{def.label}{changed && <span className="size-1.5 rounded-full bg-blue" title="Changed on this branch" />}</span>}>
                <div className="flex items-center gap-1">
                  <div className="min-w-0 flex-1">
                    <Control def={def} value={props[def.key] ?? (def.type === 'boolean' ? false : undefined)} onChange={(v) => p.edit(targets.map((t) => ({ path: ['nodes', t, def.key], value: v })), `${meta.label} ${def.label.toLowerCase()}`)} />
                  </div>
                  <Changed on={changed} label={def.label.toLowerCase()} onReset={() => p.edit(targets.map((t) => ({ path: ['nodes', t, def.key], value: getAt(ctx.now, ['nodes', t, def.key]) })), `${meta.label} ${def.label.toLowerCase()}`)} />
                </div>
              </Field>
            );
          })}
        </div>
        {meta.state && <p className="text-xs text-muted">Shows only in the state {ctx.spec.studio.states[meta.state]?.name ?? meta.state}.</p>}
        <VariantButton variant={p.variant} />
      </div>
    );
  }
  if (p.screen) {
    const s = p.screen;
    const route = ctx.spec.routes[s.route];
    const tests = plansTouching(ctx.spec, [s.route]);
    const offered = statesFor(ctx.spec, s.route);
    return (
      <div className="flex flex-col gap-3 p-3">
        <div>
          <div className="flex items-center gap-2">
            <h3 className="min-w-0 truncate text-sm font-semibold">{route?.title ?? s.route}</h3>
            <Badge>screen</Badge>
          </div>
          <div className="mt-0.5 font-mono text-xs text-muted">{s.route}</div>
          {route && <div className="truncate font-mono text-xs text-faint">{short(route.file)}</div>}
        </div>
        <Field label="Sizes">
          <div role="group" aria-label="Sizes" className="flex gap-1">
            {VIEWPORT_ORDER.map((v) => {
              const on = s.viewports.includes(v);
              return <Button key={v} size="sm" className="min-w-0 flex-1" pressed={on} aria-label={`${VIEWPORTS[v].label} size`} onClick={() => (on ? s.viewports.length > 1 && p.onFrame({ viewports: s.viewports.filter((x) => x !== v) }) : p.onFrame({ viewports: sortViewports([...s.viewports, v]) }))}>{VIEWPORTS[v].label}</Button>;
            })}
          </div>
        </Field>
        <Field label="States">
          <div className="flex flex-col gap-1">
            {offered.map((id: StateId) => {
              const on = s.states.includes(id);
              return <Checkbox key={id} label={ctx.spec.studio.states[id]?.name ?? id} checked={on} disabled={on && s.states.length === 1} onChange={(next) => p.onFrame({ states: next ? [...s.states, id] : s.states.filter((x) => x !== id) })} />;
            })}
          </div>
        </Field>
        <A to={{ mode: 'build', params: { screen: s.route } }} className="inline-flex h-7 items-center justify-center gap-1.5 rounded-sm border border-line bg-panel px-2.5 text-sm font-medium hover:bg-panel-2">
          <ExternalLink className="size-3.5 text-muted" aria-hidden />
          Open in Build
        </A>
        <VariantButton variant={p.variant} />
        <div>
          <SectionTitle meta={tests.length || undefined}>Tests that visit it</SectionTitle>
          {!tests.length && <p className="text-xs text-muted">No test opens this screen yet.</p>}
          <div className="flex flex-col">
            {tests.map((id) => {
              const res = run?.results.filter((r) => r.plan === id) ?? [];
              const status = !res.length ? 'none' : res.some((r) => r.status === 'fail') ? 'fail' : 'pass';
              return (
                <A key={id} to={{ mode: 'test', params: { plan: id } }} className="flex min-h-7 items-center gap-2 rounded-sm px-1.5 text-sm hover:bg-hover">
                  {status === 'pass' ? <CircleCheck className="size-3.5 shrink-0 text-ok-ink" aria-hidden /> : status === 'fail' ? <CircleX className="size-3.5 shrink-0 text-bad-ink" aria-hidden /> : <CircleDashed className="size-3.5 shrink-0 text-faint" aria-hidden />}
                  <span className="min-w-0 flex-1 truncate">{ctx.spec.tests[id]?.title ?? id}</span>
                  <span className={cn('shrink-0 text-xs', status === 'fail' ? 'text-bad-ink' : 'text-muted')}>{status === 'pass' ? 'Passed' : status === 'fail' ? 'Failed' : 'Not run'}</span>
                </A>
              );
            })}
          </div>
        </div>
      </div>
    );
  }
  return (
    <div className="p-3">
      <h3 className="text-sm font-semibold">{p.pageName ?? 'No canvas page'}</h3>
      <p className="mt-1 text-xs text-muted">{p.pageName ? <>{p.screenCount} {p.screenCount === 1 ? 'screen' : 'screens'} on this page. {whatAChangeDoes(ctx)}</> : 'This branch has no canvas page yet.'}</p>
    </div>
  );
}

/** A link between two screens: where it leads, its label, and deleting it. */
function LinkPanel(p: RightProps & { link: NonNullable<RightProps['link']> }) {
  const { link } = p;
  const [text, setText] = useState(link.label);
  const saved = useRef(link.label);
  // The label follows undo and redo while it is not being typed in.
  useEffect(() => {
    if (link.label !== saved.current) {
      saved.current = link.label;
      setText(link.label);
    }
  }, [link.label]);
  const commit = () => {
    const next = text.trim();
    if (next === link.label) return;
    saved.current = next;
    p.onLinkLabel(next);
  };
  return (
    <div className="flex flex-col gap-3 p-3">
      <div>
        <div className="flex items-center gap-2">
          <h3 className="min-w-0 truncate text-sm font-semibold">Link</h3>
          <Badge>canvas</Badge>
        </div>
        <div className="mt-1 flex min-w-0 items-center gap-1.5 text-sm" aria-label={`From ${link.from} to ${link.to}`}>
          <span className="min-w-0 truncate">{link.from}</span>
          <ArrowRight className="size-3.5 shrink-0 text-muted" aria-hidden />
          <span className="min-w-0 truncate">{link.to}</span>
        </div>
        {link.node && <div className="mt-0.5 truncate text-xs text-muted">Starts at {nodeMeta(link.node).label}</div>}
      </div>
      <Field label="Label" hint="Shown on the arrow. Leave it empty for a plain arrow.">
        <Input
          value={text}
          onValueChange={setText}
          placeholder="What leads there"
          onBlur={commit}
          onKeyDown={(e) => {
            if (e.key === 'Enter') (e.target as HTMLInputElement).blur();
          }}
        />
      </Field>
      <Button icon={Trash2} className="text-bad-ink" onClick={p.onRemoveLink}>Delete link</Button>
      <p className="text-xs text-muted">Links are saved with the page, on {p.here.ctx.workspace.branch}.</p>
    </div>
  );
}

// ───────────────────────────── Tokens ─────────────────────────────

const FONTS = ['Inter', 'Georgia', 'Helvetica Neue', 'Courier New', 'system-ui'];
const PAINT = ['backgroundColor', 'borderTopColor', 'borderRightColor', 'borderBottomColor', 'borderLeftColor', 'borderTopLeftRadius', 'borderTopRightRadius', 'borderBottomLeftRadius', 'borderBottomRightRadius', 'boxShadow', 'borderTopWidth', 'outlineColor', 'fill', 'stroke'] as const;
const TEXT = ['color', 'fontFamily', 'fontSize', 'fontWeight', 'lineHeight', 'letterSpacing'] as const;

/** Share of a frame whose elements are styled differently in `b`: the area of the changed elements over the frame's. */
function affectedShare(a: Element, b: Element): number {
  const frame = a.getBoundingClientRect();
  if (!frame.width || !frame.height) return 0;
  let area = 0;
  const walk = (x: Element, y: Element) => {
    const sx = getComputedStyle(x);
    const sy = getComputedStyle(y);
    const rx = x.getBoundingClientRect();
    const ry = y.getBoundingClientRect();
    const hasText = Array.from(x.childNodes).some((n) => n.nodeType === 3 && (n.textContent ?? '').trim()) || x.tagName === 'INPUT' || x.tagName === 'TEXTAREA' || x.tagName === 'svg';
    const changed = PAINT.some((k) => sx[k] !== sy[k]) || (hasText && TEXT.some((k) => sx[k] !== sy[k])) || Math.abs(rx.width - ry.width) > 0.5 || Math.abs(rx.height - ry.height) > 0.5;
    if (changed && x !== a) {
      area += Math.min(rx.width, frame.width) * Math.min(rx.height, frame.height);
      return;
    }
    const n = Math.min(x.children.length, y.children.length);
    for (let i = 0; i < n; i++) walk(x.children[i], y.children[i]);
  };
  walk(a, b);
  return Math.min(1, area / (frame.width * frame.height));
}

function TokensTab(p: RightProps) {
  const { ctx, projectId, wsId } = p.here;
  const tokens = ctx.spec.tokens;
  const was = ctx.now.tokens;
  const changed = useMemo(() => Object.keys({ ...was, ...tokens }).filter((k) => tokens[k] !== was[k]), [tokens, was]);
  const unsaved = ctx.workspace.working.filter((c) => c.path[0] === 'tokens').map((c) => c.id);
  const set = (name: string, value: string | undefined) => p.edit({ path: ['tokens', name], value }, tokenLabel(name));

  // What each change touches: the screen drawn with and without it, off screen, and compared element by element.
  const box = useRef<HTMLDivElement>(null);
  const [share, setShare] = useState<Record<string, number>>({});
  const on = p.measureOn;
  const viewport: Viewport = on ? (on.viewports.includes('desktop') ? 'desktop' : (sortViewports(on.viewports)[0] ?? 'desktop')) : 'desktop';
  const without = useMemo(() => changed.map((name) => ({ name, spec: { ...ctx.spec, tokens: { ...tokens, [name]: was[name] } } as AppSpec })), [changed, ctx.spec, tokens, was]);
  useEffect(() => {
    if (!on || !changed.length) return setShare({});
    const t = window.setTimeout(() => {
      const root = box.current;
      const after = root?.querySelector('[data-measure="after"] [data-app-frame]');
      if (!root || !after) return;
      const next: Record<string, number> = {};
      for (const name of changed) {
        const before = root.querySelector(`[data-measure="${CSS.escape(name)}"] [data-app-frame]`);
        if (before) next[name] = affectedShare(after, before);
      }
      setShare(next);
    }, 180);
    return () => clearTimeout(t);
  }, [on?.id, on?.route, viewport, changed, ctx.spec]);

  return (
    <div className="flex flex-col gap-3 p-3">
      <div>
        <div className="font-mono text-xs text-muted">{short(TOKEN_FILE)}</div>
        <p className="mt-0.5 text-xs text-muted">A change restyles every screen at once.</p>
      </div>
      {TOKEN_GROUPS.map((g) => (
        <section key={g.group} aria-label={g.group}>
          <SectionTitle>{g.group}</SectionTitle>
          <div className="flex flex-col gap-1.5">
            {g.tokens.map((t) => {
              const value = tokens[t.name] ?? '';
              const isChanged = value !== (was[t.name] ?? '');
              let control: ReactNode;
              if (t.type === 'color') control = <ColorField size="sm" aria-label={t.label} value={normalizeHex(value) ?? '#000000'} onChange={(hex) => set(t.name, hex)} />;
              else if (t.type === 'length') control = <NumberField size="sm" aria-label={t.label} value={Number.parseFloat(value) || 0} onChange={(n) => set(t.name, `${n}px`)} min={t.min} max={t.max} step={t.step} unit="px" />;
              else if (t.type === 'font') control = <Select size="sm" aria-label={t.label} value={value} onChange={(v) => set(t.name, v)} options={[...new Set([value, ...FONTS])].filter(Boolean).map((f) => ({ value: f, label: f }))} />;
              else control = <Input size="sm" mono aria-label={t.label} value={value} onValueChange={(v) => set(t.name, v)} />;
              return (
                <Field key={t.name} layout="row" labelWidth={92} label={<span className="flex items-center gap-1" title={t.name}>{t.label}{isChanged && <span className="size-1.5 rounded-full bg-blue" />}</span>}>
                  <div className="flex items-center gap-1">
                    <div className="min-w-0 flex-1">{control}</div>
                    <Changed on={isChanged} label={t.label.toLowerCase()} onReset={() => set(t.name, was[t.name])} />
                  </div>
                </Field>
              );
            })}
          </div>
        </section>
      ))}
      <section aria-label="Token changes" className="border-t border-line pt-3">
        <SectionTitle meta={changed.length || undefined}>Changes on this branch</SectionTitle>
        {!changed.length && <p className="text-xs text-muted">No token differs from {ctx.project.baseBranch}.</p>}
        {changed.length > 0 && p.comparing && (
          <p className="mb-1.5 text-xs text-muted" data-compare-pointer="">
            To see the whole branch against {ctx.project.baseBranch}, use <span className="font-medium text-ink">Before · After · Split</span> above the canvas.
          </p>
        )}
        <div className="flex flex-col gap-1.5">
          {changed.map((name) => {
            const isColor = TOKEN_GROUPS[0].tokens.some((t) => t.name === name);
            const swatch = (v: string | undefined) => (isColor && v ? <span className="size-3 shrink-0 rounded-xs border border-line" style={{ background: v }} /> : null);
            return (
              <div key={name} className="rounded-sm border border-line bg-panel-2 px-2 py-1.5">
                <div className="flex items-center gap-1">
                  <span className="min-w-0 flex-1 truncate text-sm font-medium">{tokenLabel(name)}</span>
                  <IconButton size="sm" label={`Reset ${tokenLabel(name).toLowerCase()} to main's value`} icon={RotateCcw} onClick={() => set(name, was[name])} />
                </div>
                <div className="flex items-center gap-1.5 font-mono text-xs text-muted">
                  {swatch(was[name])}
                  <span className="truncate">{was[name] ?? 'not set'}</span>
                  <ArrowRight className="size-3 shrink-0" aria-label="to" />
                  {swatch(tokens[name])}
                  <span className="truncate text-ink">{tokens[name] ?? 'removed'}</span>
                </div>
                {on && (
                  <div className="mt-0.5 text-xs text-muted" data-affected={name}>
                    {share[name] === undefined ? 'Measuring' : `Affects ${share[name] > 0 && share[name] < 0.01 ? 'under 1' : Math.round(share[name] * 100)}% of ${ctx.spec.routes[on.route]?.title ?? on.route}`} <span className="text-faint">({VIEWPORTS[viewport].label.toLowerCase()})</span>
                  </div>
                )}
              </div>
            );
          })}
        </div>
        {changed.length > 0 && (
          <Button
            className="mt-2"
            size="sm"
            block
            disabled={!unsaved.length}
            onClick={async () => {
              if (await confirm({ title: 'Discard token changes?', body: `${unsaved.length} unsaved token ${unsaved.length === 1 ? 'change is' : 'changes are'} thrown away. Saved changes stay.`, confirmLabel: 'Discard', tone: 'danger' })) actions.discardChanges(projectId, wsId, unsaved);
            }}
          >
            Discard token changes
          </Button>
        )}
      </section>
      {on && changed.length > 0 && (
        <div ref={box} aria-hidden style={{ position: 'fixed', left: -100000, top: 0, visibility: 'hidden', pointerEvents: 'none' }}>
          <div data-measure="after"><AppFrame spec={ctx.spec} rows={p.rows as never} route={on.route} state={on.states[0]} viewport={viewport} interactive={false} fit="content" /></div>
          {without.map((w) => (
            <div key={w.name} data-measure={w.name}><AppFrame spec={w.spec} rows={p.rows as never} route={on.route} state={on.states[0]} viewport={viewport} interactive={false} fit="content" /></div>
          ))}
        </div>
      )}
    </div>
  );
}

// ───────────────────────────── Code ─────────────────────────────

function CodeTab(p: RightProps) {
  const { ctx } = p.here;
  const [diff, setDiff] = useState(false);
  const file = p.node ? fileOfNode(p.node) : p.screen ? ctx.spec.routes[p.screen.route]?.file : undefined;
  const line = p.node ? lineOfNode(ctx.spec, p.node) : undefined;
  const text = useMemo(() => (file ? fileText(ctx.spec, file) : []), [ctx.spec, file]);
  const diffs = useMemo(() => (file && diff ? fileDiffs(workspaceChanges(ctx.project, ctx.workspace), ctx.now).filter((d) => d.file === file) : []), [file, diff, ctx.project, ctx.workspace, ctx.now]);
  const holder = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = holder.current?.querySelector<HTMLElement>('pre .bg-blue-soft');
    const pre = holder.current?.querySelector<HTMLElement>('pre');
    if (el && pre) pre.scrollTop = Math.max(0, el.offsetTop - pre.clientHeight / 2);
  }, [file, line, diff]);
  if (!file) return <EmptyState compact icon={FileCode} title="No file to show" text="Select a screen or an element to see where it lives in the code." />;
  return (
    <div className="flex flex-col gap-2 p-3" ref={holder}>
      <Switch size="sm" labelFirst label="Changes on this branch" checked={diff} onChange={setDiff} />
      {diff ? (
        diffs.length ? <DiffView files={diffs} /> : <p className="text-xs text-muted">This branch does not change {short(file)}.</p>
      ) : text.length ? (
        <CodeBlock code={text.join('\n')} title={short(file) + (line ? `:${line}` : '')} lineNumbers highlight={line ? [line] : []} maxHeight={560} />
      ) : (
        <p className="text-xs text-muted">{short(file)} does not exist on this branch.</p>
      )}
    </div>
  );
}
