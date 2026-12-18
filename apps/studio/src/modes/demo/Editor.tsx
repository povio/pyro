/**
 * One demo open: its steps on the left, the stage in the middle, the selected step's properties
 * on the right. The step is in the address (?step=<id>), and so is playing (?play=1).
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft, Clapperboard, Copy, Crosshair, Ellipsis, EyeOff, FileCode2, Footprints, GripVertical, Monitor, MousePointerClick, Play, Plus,
  Smartphone, StickyNote, Tablet, Trash2, TriangleAlert, X,
} from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, NodeId, StepAction, Demo, DemoStep, Viewport } from '@/model/types';
import { useSpotlightSource } from '@/shell/api';
import { useHere } from '@/shell/here';
import { A, go, setParams, useRoute } from '@/shell/router';
import { useWorld } from '@/shell/world';
import { render, statesFor, walk } from '@/sim/app';
import type { Rows } from '@/sim/app';
import { nodeMeta } from '@/sim/app/nodes';
import { nodeAt } from '@/sim/app/view';
import type { AppFrameHandle } from '@/sim/app/view';
import { nodeLabel } from '@/sim/files';
import { DEMO_FILE } from '@/sim/world/base';
import { setUi, useUi } from '@/store';
import { Banner, Button, Dialog, Divider, EmptyState, Field, IconButton, Input, Menu, Segmented, Select, SectionTitle, SplitPane, Textarea, Tooltip, cn } from '@/ui';
import { DemoDialogs, StatusMenu, demoMenu, useDemoActions, useGuardedEdit } from './edits';
import type { DemoDialog } from './edits';
import { ExportDialog } from './ExportDialog';
import { CAPTION_HEIGHT, Caption, FocusLayer, Marker, Screen, Still, fitScale, useAppSpec, useBox, useNodeRects } from './frame';
import {
  OVERLAYS, actionText, appOf, asJson, clickKey, clickTargets, fieldLabels, newStepId, screenTitle, speakingSeconds, stateName, stateOf, stepPlace,
  tidyStep, demoChange, demoPath, viewportOf, walkKey, walkDemo,
} from './model';
import type { ClickAction, Overlay, Walked } from './model';
import { Player } from './Player';

const SIZES: { value: Viewport; label: string; icon: typeof Monitor }[] = [
  { value: 'phone', label: 'Phone', icon: Smartphone },
  { value: 'tablet', label: 'Tablet', icon: Tablet },
  { value: 'desktop', label: 'Desktop', icon: Monitor },
];

export function Editor({ demoId }: { demoId: string }) {
  const { ctx } = useHere();
  const route = useRoute();
  const world = useWorld('built');
  const spec = useAppSpec(world.spec);
  const rows = world.rows;
  const actions = useDemoActions();
  const edit = useGuardedEdit();
  const demo = ctx.spec.studio.demos[demoId] as Demo | undefined;
  const demos = useMemo(() => Object.values(ctx.spec.studio.demos), [ctx.spec.studio.demos]);

  const [dialog, setDialog] = useState<DemoDialog>(null);
  const [adding, setAdding] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [picking, setPicking] = useState(false);
  const [hot, setHot] = useState<NodeId | null>(null);
  const left = useUi('demo.steps', 272);
  const right = useUi('demo.props', 316);

  const steps = demo?.steps ?? [];
  const key = walkKey(steps);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const walked = useMemo(() => walkDemo(spec, rows, steps), [spec, rows, key]);
  const index = Math.max(0, steps.findIndex((s) => s.id === route.params.step));
  const step = steps[index] as DemoStep | undefined;
  const now = walked[index] as Walked | undefined;

  // Picking belongs to one step.
  useEffect(() => setPicking(false), [step?.id, demoId]);

  // Cmd K while a demo is open.
  useSpotlightSource('demo.open', () => (demo && steps.length ? [
    { id: 'demo-play', group: 'Actions', title: `Play demo: ${demo.name}`, hint: steps.length === 1 ? '1 step' : `${steps.length} steps`, icon: <Play className="size-3.5" aria-hidden />, keywords: 'play demo tour walkthrough present', run: () => setParams({ play: '1' }) },
    { id: 'demo-export', group: 'Actions', title: `Export video: ${demo.name}`, hint: 'For feature-video', icon: <Clapperboard className="size-3.5" aria-hidden />, keywords: 'export video demo tour mp4', run: () => setExporting(true) },
  ] : []), [demo?.id, demo?.name, steps.length]);

  if (!demo) {
    return (
      <div className="flex min-h-0 flex-1 flex-col bg-panel">
        <EmptyState
          className="flex-1"
          icon={Footprints}
          title="This demo is not on this branch"
          text={<>There is no <span className="font-mono text-xs">{DEMO_FILE(demoId)}</span> on <span className="font-mono text-xs">{ctx.workspace.branch}</span>. It may live on another branch, or it was deleted here.</>}
          action={<Button onClick={() => go({ sub: [], params: {} })}>All demos</Button>}
        />
      </div>
    );
  }

  const label = `${demo.name} demo`;
  const select = (id: string | undefined) => setParams({ step: id });
  const setSteps = (next: DemoStep[]) => edit({ path: demoPath(demo.id, 'steps'), value: asJson(next.map(tidyStep)) }, label);
  const setField = (key: keyof DemoStep, value: unknown) => edit({ path: demoPath(demo.id, 'steps', index, key), value: value === undefined ? undefined : asJson(value) }, label);
  const setStep = (next: DemoStep) => edit({ path: demoPath(demo.id, 'steps', index), value: asJson(tidyStep(next)) }, label);

  const addStep = async (input: Pick<DemoStep, 'route' | 'state' | 'viewport'>) => {
    const added = tidyStep({ id: newStepId(steps), ...input, title: stateOf(input) ? stateName(spec, input.state) : screenTitle(spec, input.route), narration: '' });
    const at = steps.length ? index + 1 : 0;
    if (await setSteps([...steps.slice(0, at), added, ...steps.slice(at)])) select(added.id);
  };
  const duplicateStep = async (i: number) => {
    const copy = { ...steps[i], id: newStepId(steps) };
    if (await setSteps([...steps.slice(0, i + 1), copy, ...steps.slice(i + 1)])) select(copy.id);
  };
  const deleteStep = async (i: number) => {
    const next = steps.filter((_, k) => k !== i);
    if (await setSteps(next)) select(next[Math.min(i, next.length - 1)]?.id);
  };
  const moveStep = async (from: number, to: number) => {
    if (from === to || to < 0 || to >= steps.length) return;
    const next = [...steps];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    if (await setSteps(next)) select(moved.id);
  };
  const toggleFocus = (id: NodeId) => {
    if (!step) return;
    const cur = step.focus ?? [];
    const next = cur.includes(id) ? cur.filter((x) => x !== id) : [...cur, id];
    void setField('focus', next.length ? next : undefined);
  };

  if (route.params.play && steps.length) {
    return <Player demo={demo} spec={spec} rows={rows} startAt={Math.max(0, steps.findIndex((s) => s.id === route.params.step))} onExit={(stepId) => setParams({ play: undefined, step: stepId })} />;
  }

  const change = demoChange(ctx, demo.id);
  return (
    <>
      <SplitPane className="min-h-0 flex-1" size={left} onResize={(n) => setUi('demo.steps', n)} defaultSize={272} min={232} max={380} label="Resize the steps pane">
        <aside className="flex min-h-0 flex-col bg-panel" aria-label="Demo steps">
          <div className="shrink-0 border-b border-line px-2 pb-2.5 pt-1.5">
            <div className="flex items-center gap-1">
              <A to={{ sub: [], params: {} }} className="inline-flex h-6 items-center gap-1 rounded-sm px-1.5 text-xs text-muted hover:bg-hover hover:text-ink">
                <ArrowLeft className="size-3.5" aria-hidden />
                All demos
              </A>
              <span className="min-w-0 flex-1 truncate text-xs text-faint">{demo.folder}</span>
              <Menu aria-label="Demo actions" placement="bottom-end" trigger={<IconButton label="Demo actions" icon={Ellipsis} variant="ghost" size="sm" tooltip={false} />} items={demoMenu(demo, demos, actions, setDialog, { inEditor: true })} />
            </div>
            <div className="mt-1 flex items-center gap-2 px-1.5">
              <h2 className="min-w-0 truncate text-base font-semibold" title={demo.name}>{demo.name}</h2>
              <StatusMenu demo={demo} actions={actions} />
            </div>
            <div className="mt-1 flex items-center gap-1.5 px-1.5 text-2xs text-faint">
              <FileCode2 className="size-3 shrink-0" aria-hidden />
              <span className="min-w-0 truncate font-mono" title={DEMO_FILE(demo.id)}>{DEMO_FILE(demo.id)}</span>
            </div>
            {change && <p className="mt-0.5 px-1.5 text-2xs text-warn-ink" data-demo-changed="">{change === 'new' ? `New on this branch: ${ctx.project.baseBranch} does not have this demo.` : `Changed on this branch: ${ctx.project.baseBranch} still has the demo as it was.`}</p>}
          </div>
          <StepList spec={spec} rows={rows} steps={steps} walked={walked} index={index} onSelect={select} onMove={moveStep} onDuplicate={duplicateStep} onDelete={deleteStep} onAdd={() => setAdding(true)} />
        </aside>

        <SplitPane fixed="second" size={right} onResize={(n) => setUi('demo.props', n)} defaultSize={316} min={280} max={440} minOther={360} label="Resize the step pane">
          <section className="flex min-h-0 flex-col" aria-label="Stage">
            <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line bg-panel px-3">
              {step ? (
                <>
                  <span className="shrink-0 text-sm font-medium">Step {index + 1} of {steps.length}</span>
                  <span className="min-w-0 truncate text-xs text-muted">{stepPlace(spec, step)} · {VIEWPORTS[viewportOf(step)].width} × {VIEWPORTS[viewportOf(step)].height}</span>
                </>
              ) : (
                <span className="text-sm text-muted">No steps yet</span>
              )}
              <span className="flex-1" />
              <Tooltip content="What is drawn over the focus when the demo plays and in videos. It is usually off when you present live.">
                <span className="shrink-0 text-xs text-muted">Overlay</span>
              </Tooltip>
              <Segmented size="sm" aria-label="Overlay" value={demo.overlay} onChange={(v: Overlay) => void edit({ path: demoPath(demo.id, 'overlay'), value: v }, label)} options={OVERLAYS} />
              <Divider vertical className="mx-1 h-5" />
              <Button icon={Clapperboard} disabled={!steps.length} onClick={() => setExporting(true)}>Export video</Button>
              <Button variant="primary" icon={Play} disabled={!steps.length} onClick={() => setParams({ play: '1' })}>Play</Button>
            </div>
            {step && now ? (
              <Stage spec={spec} rows={rows} step={step} number={index + 1} walked={now} overlay={demo.overlay} picking={picking} hot={hot} onToggle={toggleFocus} onDone={() => setPicking(false)} />
            ) : (
              <EmptyState className="flex-1 bg-canvas" icon={Footprints} title="This demo has no steps" text="A step is one screen in one state at one size, with what to say about it." action={<Button variant="primary" icon={Plus} onClick={() => setAdding(true)}>Add the first step</Button>} />
            )}
          </section>

          <aside className="flex min-h-0 flex-col bg-panel" aria-label="Step properties">
            {step && now ? (
              <StepPanel
                key={step.id}
                spec={spec}
                rows={rows}
                demo={demo}
                step={step}
                number={index + 1}
                walked={now}
                next={steps[index + 1]}
                picking={picking}
                onPicking={setPicking}
                onHot={setHot}
                setField={setField}
                setStep={setStep}
                toggleFocus={toggleFocus}
                setDescription={(v) => void edit({ path: demoPath(demo.id, 'description'), value: v || undefined }, label)}
              />
            ) : (
              <EmptyState className="flex-1" compact title="No step selected" text="Add a step to set its screen, focus and narration." />
            )}
          </aside>
        </SplitPane>
      </SplitPane>

      {adding && <AddStepDialog spec={spec} rows={rows} after={step} onClose={() => setAdding(false)} onAdd={(input) => void addStep(input)} />}
      {exporting && <ExportDialog demo={demo} spec={spec} rows={rows} walked={walked} onClose={() => setExporting(false)} onOpenStep={(id) => select(id)} />}
      <DemoDialogs dialog={dialog} onClose={() => setDialog(null)} demos={demos} actions={actions} />
    </>
  );
}

// ───────────────────────────── the steps ─────────────────────────────

function StepList({ spec, rows, steps, walked, index, onSelect, onMove, onDuplicate, onDelete, onAdd }: {
  spec: AppSpec; rows: Rows; steps: DemoStep[]; walked: Walked[]; index: number;
  onSelect: (id: string) => void; onMove: (from: number, to: number) => void; onDuplicate: (i: number) => void; onDelete: (i: number) => void; onAdd: () => void;
}) {
  const rowEls = useRef<(HTMLLIElement | null)[]>([]);
  // `to` is the gap the step would be dropped into: 0 is before the first row, n after the last.
  const [drag, setDrag] = useState<{ from: number; to: number } | null>(null);
  const live = useRef({ drag, onMove });
  live.current = { drag, onMove };
  const dragging = drag !== null;

  useEffect(() => {
    if (!dragging) return;
    const gapAt = (y: number) => {
      const els = rowEls.current.slice(0, steps.length);
      for (let i = 0; i < els.length; i++) {
        const r = els[i]?.getBoundingClientRect();
        if (r && y < r.top + r.height / 2) return i;
      }
      return els.length;
    };
    const onMoveEvent = (e: PointerEvent) => {
      const to = gapAt(e.clientY);
      setDrag((d) => (d && d.to !== to ? { ...d, to } : d));
    };
    const onUp = () => {
      const d = live.current.drag;
      setDrag(null);
      if (!d) return;
      const dest = d.to > d.from ? d.to - 1 : d.to;
      if (dest !== d.from) live.current.onMove(d.from, dest);
    };
    window.addEventListener('pointermove', onMoveEvent);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);
    const cursor = document.body.style.cursor;
    document.body.style.cursor = 'grabbing';
    document.body.style.userSelect = 'none';
    return () => {
      window.removeEventListener('pointermove', onMoveEvent);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      document.body.style.cursor = cursor;
      document.body.style.userSelect = '';
    };
  }, [dragging, steps.length]);

  const line = <div aria-hidden className="pointer-events-none absolute inset-x-1 z-10 h-0.5 rounded-full bg-blue" />;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <SectionTitle className="shrink-0 px-3.5 pt-2" meta={steps.length || undefined}>Steps</SectionTitle>
      <div className="min-h-0 flex-1 overflow-auto scroll-thin px-2 pb-2">
        {steps.length === 0 && <p className="px-1.5 py-2 text-xs text-muted">No steps yet. Add the first one.</p>}
        <ol className="flex flex-col gap-0.5" aria-label="Steps">
          {steps.map((step, i) => {
            const selected = i === index;
            const w = walked[i];
            const missing = !(step.route in spec.routes);
            return (
              <li
                key={step.id}
                ref={(el) => {
                  rowEls.current[i] = el;
                }}
                className={cn('group relative flex items-stretch rounded-md border', selected ? 'border-blue-line bg-blue-soft' : 'border-transparent hover:bg-hover', drag?.from === i && 'opacity-45')}
              >
                {drag && drag.to === i && drag.to !== drag.from && drag.to !== drag.from + 1 && <div className="absolute inset-x-0 -top-[2px]">{line}</div>}
                {drag && i === steps.length - 1 && drag.to === steps.length && drag.from !== i && <div className="absolute inset-x-0 -bottom-[1px]">{line}</div>}
                <button
                  type="button"
                  aria-label={`Drag step ${i + 1} to reorder`}
                  title="Drag to reorder. Alt with the arrow keys moves it too."
                  className="flex w-5 shrink-0 cursor-grab touch-none items-center justify-center rounded-l-md text-faint hover:text-ink focus-ring-inset"
                  onPointerDown={(e) => {
                    if (e.button !== 0) return;
                    e.preventDefault();
                    setDrag({ from: i, to: i });
                  }}
                  onKeyDown={(e) => {
                    if (!e.altKey || (e.key !== 'ArrowUp' && e.key !== 'ArrowDown')) return;
                    e.preventDefault();
                    onMove(i, e.key === 'ArrowUp' ? i - 1 : i + 1);
                  }}
                >
                  <GripVertical className="size-3.5" aria-hidden />
                </button>
                {/* The still draws the app's own buttons, so the row's button lies over it instead of around it. */}
                <div className="relative flex min-w-0 flex-1 items-center gap-2.5 py-1.5 pr-1">
                  <button type="button" aria-label={`Step ${i + 1}: ${step.title || 'Untitled'}`} aria-current={selected ? 'step' : undefined} onClick={() => onSelect(step.id)} className="absolute inset-0 rounded-r-md focus-ring-inset" />
                  <Still spec={spec} rows={rows} route={step.route} state={stateOf(step)} viewport={viewportOf(step)} moment={w?.start} width={64} height={40} />
                  <span className="pointer-events-none flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="flex min-w-0 items-center gap-1.5">
                      <span className={cn('flex size-4 shrink-0 items-center justify-center rounded-full text-2xs font-semibold', selected ? 'bg-blue text-on-solid' : 'bg-panel-3 text-muted')}>{i + 1}</span>
                      <span className="truncate text-sm font-medium text-ink">{step.title || 'Untitled'}</span>
                    </span>
                    <span className={cn('truncate text-xs', missing ? 'text-bad-ink' : 'text-muted')}>{missing ? `${step.route} is not on this branch` : stepPlace(spec, step)}</span>
                    {(step.focus?.length || step.do || step.notes || !step.narration.trim()) && (
                      <span className="flex items-center gap-2 text-2xs text-faint">
                        {!!step.focus?.length && <span className="flex items-center gap-0.5" title="Elements in focus"><Crosshair className="size-3" aria-hidden />{step.focus.length}</span>}
                        {step.do && <span className={cn('flex min-w-0 items-center gap-0.5', w?.action === 'failed' && 'text-warn-ink')} title={w?.problem ?? actionText(step.do)}><MousePointerClick className="size-3 shrink-0" aria-hidden /><span className="truncate">{step.do.kind === 'fill' ? 'Fills in' : 'Clicks'}</span></span>}
                        {step.notes && <span className="flex items-center" title="Has internal notes"><StickyNote className="size-3" aria-hidden /></span>}
                        {!step.narration.trim() && <span className="text-warn-ink">No narration</span>}
                      </span>
                    )}
                  </span>
                </div>
                {selected && (
                  <span className="flex shrink-0 flex-col justify-center pr-0.5">
                    <IconButton size="sm" variant="ghost" label={`Duplicate step ${i + 1}`} icon={Copy} tooltipPlacement="right" onClick={() => onDuplicate(i)} />
                    <IconButton size="sm" variant="ghost" label={`Delete step ${i + 1}`} icon={Trash2} tooltipPlacement="right" onClick={() => onDelete(i)} />
                  </span>
                )}
              </li>
            );
          })}
        </ol>
        {steps.length > 0 && (
          <Button block variant="ghost" icon={Plus} className="mt-1.5 border border-dashed border-line-strong" onClick={onAdd}>Add step</Button>
        )}
      </div>
    </div>
  );
}

function AddStepDialog({ spec, rows, after, onClose, onAdd }: { spec: AppSpec; rows: Rows; after: DemoStep | undefined; onClose: () => void; onAdd: (step: Pick<DemoStep, 'route' | 'state' | 'viewport'>) => void }) {
  const routes = Object.keys(spec.routes);
  const [route, setRoute] = useState(after && after.route in spec.routes ? after.route : routes[0]);
  const [state, setState] = useState('default');
  const [viewport, setViewport] = useState<Viewport>(after ? viewportOf(after) : 'desktop');
  const states = statesFor(spec, route);
  return (
    <Dialog
      open
      onClose={onClose}
      size="lg"
      title="Add a step"
      description="Pick the screen, the state it is in and the size. The step is added after the selected one."
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button
            variant="primary"
            onClick={() => {
              onAdd({ route, state: state === 'default' ? undefined : state, viewport: viewport === 'desktop' ? undefined : viewport });
              onClose();
            }}
          >
            Add step
          </Button>
        </>
      }
      footerStart={`${screenTitle(spec, route)} · ${stateName(spec, state)} · ${VIEWPORTS[viewport].label}`}
    >
      <div role="radiogroup" aria-label="Screen" className="grid grid-cols-4 gap-2">
        {routes.map((r) => {
          const on = r === route;
          return (
            <div key={r} className={cn('relative flex flex-col items-stretch gap-1.5 rounded-md border p-1.5 text-left', on ? 'border-blue bg-blue-soft' : 'border-line hover:border-line-strong hover:bg-hover')}>
              <button
                type="button"
                role="radio"
                aria-checked={on}
                aria-label={`Screen ${screenTitle(spec, r)}`}
                onClick={() => {
                  setRoute(r);
                  if (!statesFor(spec, r).includes(state)) setState('default');
                }}
                className="absolute inset-0 rounded-md"
              />
              <Still spec={spec} rows={rows} route={r} state={on && state !== 'default' ? state : undefined} viewport={viewport} width={152} height={95} className="self-center" />
              <span className="pointer-events-none flex flex-col px-0.5">
                <span className="truncate text-sm font-medium text-ink">{screenTitle(spec, r)}</span>
                <span className="truncate font-mono text-2xs text-muted">{r}</span>
              </span>
            </div>
          );
        })}
      </div>
      <div className="mt-4 grid grid-cols-2 gap-3">
        <Field label="State" hint={states.length > 1 ? undefined : 'This screen has only its default state.'}>
          <Select value={state} onChange={setState} options={states.map((s) => ({ value: s, label: stateName(spec, s) }))} />
        </Field>
        <Field label="Size">
          <Segmented block aria-label="Size" value={viewport} onChange={(v: Viewport) => setViewport(v)} options={SIZES} />
        </Field>
      </div>
    </Dialog>
  );
}

// ───────────────────────────── the stage ─────────────────────────────

const STAGE_PAD = 28;
const STAGE_GAP = 14;

function Stage({ spec, rows, step, number, walked, overlay, picking, hot, onToggle, onDone }: {
  spec: AppSpec; rows: Rows; step: DemoStep; number: number; walked: Walked; overlay: Overlay; picking: boolean; hot: NodeId | null;
  onToggle: (id: NodeId) => void; onDone: () => void;
}) {
  const [areaRef, area] = useBox();
  const frame = useRef<AppFrameHandle>(null);
  const [hover, setHover] = useState<NodeId | null>(null);
  const vp = viewportOf(step);
  const missing = !(step.route in spec.routes);
  const scale = fitScale({ width: area.width - 2 * STAGE_PAD, height: area.height - 2 * STAGE_PAD - CAPTION_HEIGHT.editor - STAGE_GAP }, vp);
  const width = VIEWPORTS[vp].width * scale;
  const height = VIEWPORTS[vp].height * scale;
  const focus = step.focus ?? [];
  const deps = [walked.start, scale, vp, spec, missing];
  const focusRects = useNodeRects(frame, focus, deps);
  const hoverRects = useNodeRects(frame, picking && hover ? [hover] : [], deps);
  const hotRects = useNodeRects(frame, hot ? [hot] : [], deps);
  useEffect(() => {
    if (!picking) setHover(null);
  }, [picking]);

  const at = (e: { clientX: number; clientY: number }) => (frame.current?.el ? nodeAt(frame.current.el, e.clientX, e.clientY) : null);
  return (
    <div ref={areaRef} className="relative min-h-0 flex-1 overflow-hidden bg-canvas" data-demo-stage="">
      {picking && (
        <div className="absolute inset-x-0 top-0 z-20 flex items-center justify-center gap-3 border-b border-blue-line bg-blue-soft px-3 py-1.5 text-xs text-blue-ink">
          <Crosshair className="size-3.5 shrink-0" aria-hidden />
          <span>Click an element on the screen to put it in focus. Click it again to take it out.</span>
          <Button size="sm" onClick={onDone}>Done</Button>
        </div>
      )}
      {scale > 0 && (
        <div className="absolute inset-0 flex flex-col items-center justify-center" style={{ gap: STAGE_GAP }}>
          {missing ? (
            <div className="flex items-center justify-center rounded-md border border-dashed border-line-strong bg-panel" style={{ width, height }}>
              <EmptyState icon={TriangleAlert} title="This screen is not on this branch" text={<><span className="font-mono text-xs">{step.route}</span> does not exist here. Pick another screen for this step.</>} />
            </div>
          ) : (
            <Screen
              frame={frame}
              spec={spec}
              rows={rows}
              route={step.route}
              state={stateOf(step)}
              viewport={vp}
              moment={walked.start}
              scale={scale}
              reveal={focus}
              revealKey={step.id}
              className="rounded-md bg-panel shadow-pop"
              over={picking && (
                <div
                  data-pick-layer=""
                  className="absolute inset-0 cursor-crosshair"
                  onPointerMove={(e) => setHover(at(e))}
                  onPointerLeave={() => setHover(null)}
                  onClick={(e) => {
                    const id = at(e);
                    if (id) onToggle(id);
                  }}
                />
              )}
            >
              {!picking && <FocusLayer rects={focusRects} mode={overlay} />}
              {picking && focusRects.map((r, i) => <Marker key={i} rect={r} tone="accent" solid label={nodeLabel(focus[i] ?? '')} />)}
              {!picking && hotRects.map((r, i) => <Marker key={i} rect={r} tone="blue" solid />)}
              {picking && hoverRects.map((r, i) => <Marker key={i} rect={r} tone="blue" label={hover ? `${focus.includes(hover) ? 'Remove' : 'Add'} ${nodeLabel(hover)}` : undefined} />)}
            </Screen>
          )}
          <Caption number={number} title={step.title} narration={step.narration} width={Math.min(Math.max(width, 440), Math.max(280, area.width - 2 * STAGE_PAD), 760)} height={CAPTION_HEIGHT.editor} />
        </div>
      )}
    </div>
  );
}

// ───────────────────────────── the step's properties ─────────────────────────────

function StepPanel({ spec, rows, demo, step, number, walked, next, picking, onPicking, onHot, setField, setStep, toggleFocus, setDescription }: {
  spec: AppSpec; rows: Rows; demo: Demo; step: DemoStep; number: number; walked: Walked; next: DemoStep | undefined; picking: boolean;
  onPicking: (on: boolean) => void; onHot: (id: NodeId | null) => void;
  setField: (key: keyof DemoStep, value: unknown) => Promise<boolean>; setStep: (step: DemoStep) => Promise<boolean>; toggleFocus: (id: NodeId) => void; setDescription: (text: string) => void;
}) {
  const vp = viewportOf(step);
  const app = useMemo(() => appOf(spec, rows, step), [spec, rows, vp]); // eslint-disable-line react-hooks/exhaustive-deps
  const onScreen = useMemo(() => {
    const ids = new Set<NodeId>();
    walk(render(app, walked.start), (el, parents) => {
      if (el.node && !el.hidden && !parents.some((p) => p.hidden)) ids.add(el.node);
    });
    return ids;
  }, [app, walked.start]);
  const routes = Object.keys(spec.routes);
  const states = step.route in spec.routes ? statesFor(spec, step.route) : ['default'];
  const focus = step.focus ?? [];
  const seconds = speakingSeconds(step.narration);

  const changeScreen = (route: string) => {
    if (route === step.route) return;
    const keep = statesFor(spec, route).includes(step.state ?? 'default');
    // Focus and the action belong to the old screen.
    void setStep({ ...step, route, state: keep ? step.state : undefined, focus: focus.filter((id) => nodeMeta(id).route === '*' || nodeMeta(id).route === route), do: undefined });
  };

  return (
    <>
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3">
        <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-blue text-2xs font-semibold text-on-solid">{number}</span>
        <h3 className="min-w-0 truncate text-sm font-semibold">{step.title || 'Untitled step'}</h3>
      </div>
      <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-auto scroll-thin p-3">
        <Field label="Title">
          <Input value={step.title} onValueChange={(v) => void setField('title', v)} placeholder="What this step is called" />
        </Field>

        <div className="flex flex-col gap-2">
          <Field label="Screen" layout="row" labelWidth={56}>
            <Select
              value={step.route}
              onChange={changeScreen}
              invalid={!(step.route in spec.routes)}
              placeholder={step.route}
              options={routes.map((r) => ({ value: r, label: screenTitle(spec, r), hint: <span className="font-mono text-2xs">{r}</span> }))}
            />
          </Field>
          <Field label="State" layout="row" labelWidth={56}>
            <Select value={step.state ?? 'default'} onChange={(v) => void setField('state', v === 'default' ? undefined : v)} options={states.map((s) => ({ value: s, label: stateName(spec, s) }))} />
          </Field>
          <Field label="Size" layout="row" labelWidth={56}>
            <Segmented block aria-label="Size" value={vp} onChange={(v: Viewport) => void setField('viewport', v === 'desktop' ? undefined : v)} options={SIZES} />
          </Field>
        </div>

        <div>
          <SectionTitle actions={<Button size="sm" icon={Crosshair} pressed={picking} onClick={() => onPicking(!picking)}>Pick focus</Button>}>Focus</SectionTitle>
          {focus.length === 0 ? (
            <p className="mt-1 text-xs text-muted">Nothing in focus. Press Pick focus, then click elements on the stage.</p>
          ) : (
            <ul className="mt-1.5 flex flex-wrap gap-1.5" aria-label="Elements in focus">
              {focus.map((id) => {
                const there = onScreen.has(id);
                return (
                  <li key={id} onMouseEnter={() => onHot(id)} onMouseLeave={() => onHot(null)} className={cn('inline-flex h-6 items-center gap-1 rounded-sm border pl-1.5 pr-0.5 text-xs', there ? 'border-line bg-panel-2 text-ink' : 'border-warn-line bg-warn-soft text-warn-ink')} title={there ? id : `${id} is not on this screen in this state`}>
                    {there ? <Crosshair className="size-3 shrink-0 text-muted" aria-hidden /> : <TriangleAlert className="size-3 shrink-0" aria-hidden />}
                    <span className="truncate">{nodeLabel(id)}</span>
                    <button type="button" aria-label={`Remove ${nodeLabel(id)} from the focus`} onClick={() => { onHot(null); toggleFocus(id); }} className="inline-flex size-4 items-center justify-center rounded-xs text-faint hover:bg-hover hover:text-ink">
                      <X className="size-3" aria-hidden />
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
          {focus.length > 0 && demo.overlay === 'none' && <p className="mt-1.5 text-2xs text-muted">The overlay is off, so nothing is drawn over the focus. A video still zooms in on it.</p>}
        </div>

        <Field label="Narration" aside={<span data-narration-count="">{step.narration.length} characters · {seconds} s to say</span>} hint="What the viewer hears and reads.">
          <Textarea autoGrow minRows={3} maxRows={9} value={step.narration} onValueChange={(v) => void setField('narration', v)} placeholder="Two or three plain sentences about what is on the screen." />
        </Field>

        <Field label="Internal notes" aside={<span className="inline-flex items-center gap-1"><EyeOff className="size-3" aria-hidden />Not exported</span>} hint="For the team only. Never in the video, the captions or the script.">
          <Textarea autoGrow minRows={2} maxRows={6} value={step.notes ?? ''} onValueChange={(v) => void setField('notes', v || undefined)} placeholder="Reminders for whoever presents or records this." />
        </Field>

        <ActionEditor app={app} step={step} walked={walked} next={next} spec={spec} setField={setField} />

        <Divider />
        <Field label="About this demo" hint="Shown under the title on a video's first card.">
          <Textarea autoGrow minRows={2} maxRows={4} value={demo.description ?? ''} onValueChange={setDescription} placeholder="One line on what the demo shows." />
        </Field>
      </div>
    </>
  );
}

type ActionKind = 'none' | 'click' | 'fill';
function ActionEditor({ app, step, walked, next, spec, setField }: { app: ReturnType<typeof appOf>; step: DemoStep; walked: Walked; next: DemoStep | undefined; spec: AppSpec; setField: (key: keyof DemoStep, value: unknown) => Promise<boolean> }) {
  const saved: ActionKind = step.do?.kind === 'click' ? 'click' : step.do?.kind === 'fill' ? 'fill' : 'none';
  // "Click" chosen but nothing picked yet: nothing is written until there is something to do.
  const [draft, setDraft] = useState<ActionKind | null>(null);
  const kind = draft ?? saved;
  const targets = useMemo(() => clickTargets(app, walked.start), [app, walked.start]);
  const fields = useMemo(() => fieldLabels(app, walked.start), [app, walked.start]);
  const click = step.do?.kind === 'click' ? step.do : undefined;
  const fill = step.do?.kind === 'fill' ? step.do : undefined;
  const set = (action: StepAction | undefined) => {
    setDraft(null);
    void setField('do', action);
  };
  const choose = (k: ActionKind) => {
    if (k === saved) return setDraft(null);
    if (k === 'none') return set(undefined);
    setDraft(k);
  };
  const clickOptions = [
    ...targets.map((t) => ({ value: clickKey(t), label: t.name, hint: t.within ? `in ${t.within}` : t.role })),
    ...(click && !targets.some((t) => clickKey(t) === clickKey(click)) ? [{ value: clickKey(click), label: click.name, hint: 'not on this screen' }] : []),
  ];
  const fieldOptions = [...fields.map((f) => ({ value: f, label: f })), ...(fill && !fields.includes(fill.label) ? [{ value: fill.label, label: fill.label, hint: 'not on this screen' }] : [])];
  const pick = (key: string): ClickAction | undefined => targets.find((t) => clickKey(t) === key);

  return (
    <div className="flex flex-col gap-2">
      <SectionTitle>Action</SectionTitle>
      <Segmented block size="sm" aria-label="Action on this step" value={kind} onChange={(k: ActionKind) => choose(k)} options={[{ value: 'none', label: 'None' }, { value: 'click', label: 'Click' }, { value: 'fill', label: 'Fill in' }]} />
      {kind === 'click' && (
        <Select aria-label="What to click" value={kind === saved && click ? clickKey(click) : null} onChange={(k) => set(pick(k) ?? click)} options={clickOptions} placeholder={clickOptions.length ? 'Choose what to click' : 'Nothing to click on this screen'} disabled={!clickOptions.length} />
      )}
      {kind === 'fill' && (
        <>
          <Select aria-label="Field to fill in" value={kind === saved && fill ? fill.label : null} onChange={(l) => set({ kind: 'fill', label: l, value: fill?.value ?? '' })} options={fieldOptions} placeholder={fieldOptions.length ? 'Choose a field' : 'No fields on this screen'} disabled={!fieldOptions.length} />
          {fill && kind === saved && <Input aria-label="Text to fill in" value={fill.value} onValueChange={(v) => set({ ...fill, value: v })} placeholder="What is typed into it" />}
        </>
      )}
      {kind === 'none' ? (
        <p className="text-xs text-muted">Nothing happens on this step. Add a click or some typing, and the next step starts from what that did.</p>
      ) : walked.action === 'failed' ? (
        <Banner tone="warn">{walked.problem}</Banner>
      ) : walked.action === 'done' && kind === saved ? (
        <p className="text-xs text-muted">
          {walked.end.route !== walked.start.route ? <>When the demo plays this takes the app to <span className="font-medium text-ink">{screenTitle(spec, walked.end.route)}</span>. </> : 'Done when the demo plays. '}
          {next ? (next.route === walked.end.route ? 'The next step starts from there.' : `The next step then opens ${screenTitle(spec, next.route)}.`) : 'It is the last thing the demo does.'}
        </p>
      ) : null}
    </div>
  );
}
