/**
 * The right pane: the open run of the plan as stills, one per step, each drawn again from the
 * step's recorded moment with the app that ran and the rows of the run's target.
 * A large still of the selected step, the strip below, a scrubber, and arrow keys.
 *
 * A step that did something to the screen (a click, a field filled in) has two stills: Before, with
 * the element it acted on outlined, and After. Play walks the run: before, after, next step.
 */
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { RefObject } from 'react';
import { ChevronLeft, ChevronRight, Pause, Play } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { Moment, StepAction, StepResult } from '@/model/types';
import { isPending, settle } from '@/sim/app';
import { AppFrame } from '@/sim/app/view';
import { Button, EmptyState, IconButton, Segmented, Slider, Spinner, cn, useHotkey } from '@/ui';
import { StatusIcon } from './bits';
import { ago, byOf, ms, rowsOfRun, sizeLabel, stampOf } from './data';
import type { Model } from './model';

const tight = (s: string | null | undefined): string => (s ?? '').replace(/\s+/g, '');
const accName = (el: Element): string => tight(el.getAttribute('aria-label') ?? el.textContent);

/** The element a step acted on or looked for, found in a drawn still by role and name. */
function findTarget(root: Element, a: StepAction, other?: string): Element | null {
  if (a.kind === 'goto' || a.kind === 'expectUrl' || a.kind === 'expectNoText') return null;
  let scope = root;
  if ('within' in a && a.within) {
    const region = Array.from(root.querySelectorAll('[role="region"]')).find((el) => accName(el) === tight(a.within));
    if (!region) return null;
    scope = region;
  }
  if (a.kind === 'click' || a.kind === 'expectVisible') return Array.from(scope.querySelectorAll(`[role="${a.role}"]`)).find((el) => accName(el) === tight(other ?? a.name)) ?? null;
  if (a.kind === 'fill') return Array.from(root.querySelectorAll('[role="textbox"]')).find((el) => accName(el) === tight(other ?? a.label)) ?? null;
  const want = tight(other ?? a.text);
  if (!want || !tight(scope.textContent).includes(want)) return null;
  let cur = scope;
  for (;;) {
    const next: Element | undefined = Array.from(cur.children).find((c) => tight(c.textContent).includes(want));
    if (!next) break;
    cur = next;
  }
  return cur === root ? null : cur;
}

function useWidth(ref: RefObject<HTMLElement | null>): number {
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setWidth(el.clientWidth);
    measure();
    if (typeof ResizeObserver !== 'undefined') {
      const ro = new ResizeObserver(measure);
      ro.observe(el);
      return () => ro.disconnect();
    }
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, [ref]);
  return width;
}

interface Outline {
  x: number;
  y: number;
  w: number;
  h: number;
  label: string;
  bad: boolean;
}
const VERB: Record<StepAction['kind'], string> = { goto: '', click: 'Clicked', fill: 'Filled in', expectText: 'Seen', expectNoText: '', expectVisible: 'Seen', expectUrl: '' };
/** In the Before still: what the step is about to do to the outlined element. */
const ABOUT_TO: Partial<Record<StepAction['kind'], string>> = { click: 'Clicks here', fill: 'Types here' };
type Side = 'before' | 'after';
/** How long Play stays on one still. */
const BEAT_MS = 950;
const sameMoment = (a: Moment, b: Moment): boolean => JSON.stringify(a) === JSON.stringify(b);

export function Film({ m }: { m: Model }) {
  const { plan, outcome, result, here } = m;
  const { project } = here;
  const pane = useRef<HTMLElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const strip = useRef<HTMLDivElement>(null);
  const width = useWidth(pane);
  const [outline, setOutline] = useState<Outline | null>(null);

  const run = outcome.run;
  const spec = m.ran?.spec;
  const steps: StepResult[] = result?.steps ?? [];
  const n = steps.length;
  const i = Math.min(m.step, Math.max(0, n - 1));
  const cur = steps[i];
  const ranPlan = m.ran?.plan ?? plan;
  const action = ranPlan?.steps[i]?.do;
  // The run's own database; when that is gone (parked, merged), sample data fitted to the app that ran.
  const rows = run && spec ? rowsOfRun(project, run, spec) : undefined;
  const viewport = result?.viewport ?? 'desktop';
  const vp = VIEWPORTS[viewport];
  const room = Math.max(160, width - 32);
  const scale = Math.min(room / vp.width, viewport === 'desktop' ? 1 : viewport === 'tablet' ? 0.62 : 0.85);
  const thumb = 64 / vp.height;

  /**
   * The screen each step started from, for the steps that changed it: the moment the step before left,
   * with anything in flight finished (a click waits for that, as the runner does). Undefined for a step
   * that only looked, opened a screen, failed or was not reached.
   */
  const befores = useMemo<(Moment | undefined)[]>(() => {
    if (!spec || !rows) return [];
    const app = { spec, rows, viewport };
    return steps.map((s, k) => {
      const kind = ranPlan?.steps[k]?.do.kind;
      const prev = steps[k - 1]?.moment;
      if (!prev || s.status !== 'pass' || (kind !== 'click' && kind !== 'fill')) return undefined;
      const before = isPending(prev) ? settle(app, prev) : prev;
      return sameMoment(before, s.moment) ? undefined : before;
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [result, spec, rows, viewport, ranPlan]);
  const before = befores[i];
  // Which of the two stills is up, remembered for the step it was chosen on. A step opens on Before: that is where the action is.
  const [pick, setPick] = useState<{ step: number; side: Side } | null>(null);
  const side: Side = before ? (pick?.step === i ? pick.side : 'before') : 'after';
  const shown: Moment | undefined = side === 'before' && before ? before : cur?.moment;

  // Play: every still of the run in order, up to the step that failed.
  const beats = useMemo(() => {
    const out: { step: number; side: Side }[] = [];
    steps.forEach((s, k) => {
      if (s.status === 'skipped') return;
      if (befores[k]) out.push({ step: k, side: 'before' });
      out.push({ step: k, side: 'after' });
    });
    return out;
  }, [steps, befores]);
  const [playing, setPlaying] = useState(false);
  const at = beats.findIndex((b) => b.step === i && b.side === side);
  const show = (b: { step: number; side: Side }) => {
    setPick(b);
    if (b.step !== i) m.openStep(b.step);
  };
  useEffect(() => {
    if (!playing) return;
    const next = beats[at + 1];
    if (!next) return setPlaying(false);
    const t = window.setTimeout(() => show(next), BEAT_MS);
    return () => window.clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [playing, at, beats]);
  // Another plan, run or size: the film stops.
  useEffect(() => setPlaying(false), [result]);
  const play = () => {
    if (playing) return setPlaying(false);
    // From the end, Play starts over.
    if (at < 0 || at >= beats.length - 1) show(beats[0] ?? { step: 0, side: 'after' });
    setPlaying(beats.length > 1);
  };

  const stepTo = (k: number) => {
    setPlaying(false);
    if (n > 0) m.openStep(Math.min(Math.max(k, 0), n - 1));
  };
  useHotkey(['arrowleft', 'arrowright'], (e) => {
    const t = e.target as HTMLElement | null;
    if (!n || t?.closest?.('[role="tablist"],[role="radiogroup"],[role="slider"],[role="menu"],[role="listbox"],[role="dialog"]')) return;
    e.preventDefault();
    stepTo(i + (e.key === 'ArrowRight' ? 1 : -1));
  }, { preventDefault: false, enabled: n > 0 });

  // Outline the element the step acts on (Before), acted on or looked for (After); on a failed step, what was there instead.
  useLayoutEffect(() => {
    const root = wrap.current?.querySelector('[data-app-frame]');
    if (!root || !cur || !action || cur.status === 'skipped') return setOutline(null);
    const failed = cur.status === 'fail';
    const el = failed ? (cur.found !== undefined ? findTarget(root, action, cur.found) : null) : findTarget(root, action);
    const a = root.getBoundingClientRect();
    const b = el?.getBoundingClientRect();
    if (!b || !b.width || !b.height) return setOutline(null);
    const label = failed ? `This is there: "${cur.found}"` : side === 'before' && before ? (ABOUT_TO[action.kind] ?? '') : VERB[action.kind];
    const next: Outline = { x: b.left - a.left, y: b.top - a.top, w: b.width, h: b.height, bad: failed, label };
    setOutline((prev) => (prev && prev.x === next.x && prev.y === next.y && prev.w === next.w && prev.h === next.h && prev.label === next.label && prev.bad === next.bad ? prev : next));
    const box = scroller.current;
    if (box && (next.y + next.h > box.scrollTop + box.clientHeight - 24 || next.y < box.scrollTop)) box.scrollTop = Math.max(0, next.y - 80);
  }, [cur, action, spec, rows, scale, viewport, shown, side, before]);
  // Keep the selected still of the strip in view.
  useLayoutEffect(() => {
    const box = strip.current;
    const el = box?.querySelector<HTMLElement>(`[data-still="${i}"]`);
    if (!el || !box) return;
    const a = box.getBoundingClientRect();
    const b = el.getBoundingClientRect();
    if (b.left < a.left + 8) box.scrollLeft += b.left - a.left - 12;
    else if (b.right > a.right - 8) box.scrollLeft += b.right - a.right + 12;
  }, [i, n, result]);

  let body;
  if (!plan) body = null;
  else if (!run || !result || !cur || !spec || !rows || !shown) {
    const busy = outcome.status === 'running' || outcome.status === 'queued';
    body = busy ? (
      <div className="grid flex-1 place-items-center">
        <div className="flex items-center gap-2 text-muted"><Spinner /> {outcome.status === 'running' ? 'Running this test' : 'Waiting to run'}</div>
      </div>
    ) : (
      <EmptyState
        icon={Play}
        title={m.lens ? 'Not part of this run' : 'No run to show yet'}
        text={m.lens ? 'This run did not include this test.' : `Run this test on ${here.ctx.workspace.branch} to see it step by step.`}
        action={<Button variant="primary" icon={Play} onClick={() => m.run([plan.id])}>{plan.draft ? 'Try this draft' : 'Run this test'}</Button>}
      />
    );
  } else {
    const failed = cur.status === 'fail';
    const state = shown.state && shown.state !== 'default' ? spec.studio.states[shown.state]?.name : undefined;
    const did = action?.kind === 'fill' ? 'typing' : 'the click';
    body = (
      <>
        <div className="flex shrink-0 items-center gap-2 border-b border-line bg-panel px-3 py-2">
          <IconButton size="sm" label="Previous step" icon={ChevronLeft} disabled={i === 0} onClick={() => stepTo(i - 1)} />
          <IconButton size="sm" label="Next step" icon={ChevronRight} disabled={i >= n - 1} onClick={() => stepTo(i + 1)} className="-ml-1.5" />
          <Button size="sm" icon={playing ? Pause : Play} aria-label={playing ? 'Pause the run' : 'Play the run, still by still'} title={playing ? 'Pause' : 'Play the run, still by still'} disabled={beats.length < 2} onClick={play} className="w-[68px] justify-start">{playing ? 'Pause' : 'Play'}</Button>
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 text-sm">
              <StatusIcon status={cur.status} stale={!!outcome.stale} className="size-3.5" />
              <span className="shrink-0 font-medium tnum">Step {i + 1} of {n}</span>
              <span className="truncate text-muted">{ranPlan?.steps[i]?.text}</span>
            </div>
          </div>
          {outcome.results.length > 1 && (
            <Segmented size="sm" aria-label="Size" value={viewport} onChange={m.setSize} options={outcome.results.map((r) => ({ value: r.viewport, label: VIEWPORTS[r.viewport].label }))} />
          )}
        </div>

        <div ref={scroller} className="min-h-0 flex-1 overflow-auto p-4 scroll-thin">
          <div className={cn('mx-auto w-fit', outcome.stale && 'opacity-60 saturate-0')}>
            <div className="mb-1.5 flex h-6 items-center gap-2 text-xs text-muted">
              {before && (
                <Segmented<Side> size="sm" aria-label="Still of this step" value={side} onChange={(v) => { setPlaying(false); setPick({ step: i, side: v }); }} options={[{ value: 'before', label: 'Before' }, { value: 'after', label: 'After' }]} />
              )}
              <span className="truncate font-mono text-[11.5px]">{shown.route}</span>
              {state && <span className="truncate">state: {state}</span>}
              <span className="ml-auto shrink-0">{cur.status === 'skipped' ? 'not reached' : side === 'before' && before ? `before ${did}` : `after ${ms(cur.ms)}`}</span>
            </div>
            <div ref={wrap} data-still-side={before ? side : undefined} className={cn('relative overflow-hidden rounded-md border bg-white shadow-sm', failed ? 'border-bad' : 'border-line-strong')} style={{ width: vp.width * scale + 2 }}>
              <AppFrame spec={spec} rows={rows} route={shown.route} state={shown.state} moment={shown} viewport={viewport} interactive={false} scale={scale} fit="content" />
              {outline && (
                <div
                  data-outline={outline.bad ? 'found' : 'target'}
                  className={cn('pointer-events-none absolute rounded-sm ring-2 ring-offset-1', outline.bad ? 'ring-bad' : 'ring-blue')}
                  style={{ left: outline.x, top: outline.y, width: outline.w, height: outline.h }}
                >
                  {outline.label && (
                    <span className={cn('absolute left-0 top-full mt-1.5 whitespace-nowrap rounded-sm px-1.5 py-0.5 text-2xs font-medium text-on-solid shadow-sm', outline.bad ? 'bg-bad' : 'bg-blue')}>{outline.label}</span>
                  )}
                </div>
              )}
            </div>
            {failed && <p className="mt-2 text-sm text-bad-ink" style={{ maxWidth: vp.width * scale }}>{cur.message}</p>}
          </div>
        </div>

        <div className="shrink-0 border-t border-line bg-panel">
          <div ref={strip} className={cn('flex gap-1.5 overflow-x-auto px-3 pb-1 pt-2.5 scroll-thin', outcome.stale && 'opacity-60 saturate-0')} aria-label="Stills">
            {steps.map((s, k) => (
              <div key={k} data-still={k} className={cn('relative shrink-0 rounded-sm p-0.5 ring-2 ring-inset', k === i ? 'ring-blue' : s.status === 'fail' ? 'ring-bad' : 'ring-transparent hover:ring-line-strong')}>
                <div className={cn('overflow-hidden rounded-[3px] border border-line bg-white', s.status === 'skipped' && 'opacity-40')}>
                  <AppFrame spec={spec} rows={rows} route={s.moment.route} state={s.moment.state} moment={s.moment} viewport={viewport} interactive={false} scale={thumb} />
                </div>
                <div className="flex items-center justify-between gap-1 px-0.5 pt-1 text-2xs text-muted">
                  <span className={cn('tnum', k === i && 'font-semibold text-ink')}>{k + 1}</span>
                  <span className={cn('tnum', s.status === 'fail' && 'font-medium text-bad-ink')}>{s.status === 'skipped' ? '' : s.status === 'fail' ? 'failed' : ms(s.ms)}</span>
                </div>
                {/* The click target lies over the still: the app's own buttons are inside it and cannot be nested in one. */}
                <button type="button" onClick={() => stepTo(k)} aria-label={`Still of step ${k + 1}`} aria-current={k === i ? 'step' : undefined} className="absolute inset-0 rounded-sm focus-ring-inset" />
              </div>
            ))}
          </div>
          <div className="flex items-center gap-3 px-3 pb-2 pt-1">
            <Slider className="flex-1" min={1} max={Math.max(2, n)} step={1} value={i + 1} disabled={n < 2} onChange={(v) => stepTo(Math.round(v) - 1)} aria-label="Scrub through the run" valueText={`Step ${i + 1} of ${n}`} />
          </div>
          <div className="truncate border-t border-line px-3 py-1.5 text-xs text-muted">
            Ran {stampOf(project, run)} · {sizeLabel(viewport)} · by {byOf(project, run)}, {ago(run.endedAt ?? run.startedAt)}
          </div>
        </div>
      </>
    );
  }

  return (
    <aside ref={pane} className="flex w-[40%] shrink-0 flex-col border-l border-line bg-panel-2" aria-label="Run, step by step">
      {body}
    </aside>
  );
}
