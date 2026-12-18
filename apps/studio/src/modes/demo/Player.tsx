/**
 * Playing a demo: the stage alone, clean enough to present from. The app in the frame is live:
 * a step's action is really performed (the same reducer a click goes through), and the presenter
 * can click in the app too. Next continues from wherever the app is.
 *
 *   Space, Right, Enter   next        Left   previous        Escape   leave
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, Maximize2, Minimize2, Pause, Play, RotateCcw, X } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, Moment, NodeId, Demo } from '@/model/types';
import { settle } from '@/sim/app';
import type { Rows } from '@/sim/app';
import type { AppFrameHandle } from '@/sim/app/view';
import { Button, IconButton, Kbd, Segmented, cn, useHotkey } from '@/ui';
import { CAPTION_HEIGHT, Caption, FocusLayer, Marker, Screen, fitScale, useBox, useNodeRects } from './frame';
import { OVERLAYS, appOf, holdSeconds, perform, startOf, stateOf, stepPlace, viewportOf, walkDemo } from './model';
import type { Overlay } from './model';

const PAD = 28;
const GAP = 16;
/** How long the mark stays on the element before the click lands, and how long its result shows before the next step. */
const BEFORE_CLICK = 520;
const AFTER_CLICK = 720;

export function Player({ demo, spec, rows, startAt, onExit }: { demo: Demo; spec: AppSpec; rows: Rows; startAt: number; onExit: (stepId: string | undefined) => void }) {
  const steps = demo.steps;
  const [index, setIndex] = useState(() => Math.min(Math.max(0, startAt), steps.length - 1));
  const [live, setLive] = useState<Moment>(() => walkDemo(spec, rows, steps)[Math.min(Math.max(0, startAt), steps.length - 1)].start);
  /** The step's action has been done in this visit. */
  const [acted, setActed] = useState(false);
  /** An action is being shown: the mark on its element, then its result. */
  const [acting, setActing] = useState<{ target?: NodeId } | null>(null);
  const [overlay, setOverlay] = useState<Overlay>(demo.overlay);
  const [auto, setAuto] = useState(false);
  const [elapsed, setElapsed] = useState(0);
  const [wide, setWide] = useState(false);

  const root = useRef<HTMLDivElement>(null);
  const frame = useRef<AppFrameHandle>(null);
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);
  const clearTimers = () => {
    timers.current.forEach(clearTimeout);
    timers.current = [];
  };
  useEffect(() => clearTimers, []);
  useEffect(() => root.current?.focus({ preventScroll: true }), []);

  const safe = Math.min(index, steps.length - 1);
  const step = steps[safe];
  const vp = viewportOf(step);
  const last = safe === steps.length - 1;

  const jump = useCallback(
    (to: number) => {
      clearTimers();
      const k = Math.min(Math.max(0, to), steps.length - 1);
      setActing(null);
      setActed(false);
      setElapsed(0);
      setIndex(k);
      setLive(walkDemo(spec, rows, steps)[k].start);
    },
    [spec, rows, steps],
  );

  const next = useCallback(() => {
    if (acting) return;
    const app = appOf(spec, rows, step);
    const proceed = (from: Moment) => {
      setActing(null);
      if (last) {
        setActed(true);
        setAuto(false);
        return;
      }
      const to = steps[safe + 1];
      const toApp = appOf(spec, rows, to);
      setLive(startOf(toApp, settle(toApp, from), to));
      setActed(false);
      setElapsed(0);
      setIndex(safe + 1);
    };
    if (step.do && !acted) {
      const res = perform(app, live, step.do);
      if (res.ok) {
        // Show where the click lands, do it, let its result be seen, then move on.
        setActing({ target: res.target });
        timers.current.push(setTimeout(() => {
          setLive(res.moment);
          setActed(true);
          setActing({});
          timers.current.push(setTimeout(() => proceed(res.moment), AFTER_CLICK));
        }, BEFORE_CLICK));
        return;
      }
    }
    proceed(live);
  }, [acting, acted, live, step, steps, safe, last, spec, rows]);

  const prev = useCallback(() => jump(acted && !acting && step.do ? safe : safe - 1), [jump, acted, acting, step, safe]);
  const exit = useCallback(() => onExit(steps[safe]?.id), [onExit, steps, safe]);

  useHotkey(['space', 'arrowright', 'enter'], () => (last && (acted || !step.do) ? undefined : next()));
  useHotkey('arrowleft', () => prev());
  useHotkey('escape', () => exit());

  // Moving on by itself: after the time it takes to say the narration.
  const hold = holdSeconds(step);
  const tick = useRef(next);
  tick.current = next;
  useEffect(() => {
    if (!auto || acting) return;
    const started = Date.now() - elapsed * 1000;
    const t = setInterval(() => {
      const s = (Date.now() - started) / 1000;
      if (s >= hold) {
        clearInterval(t);
        setElapsed(hold);
        tick.current();
      } else setElapsed(s);
    }, 100);
    return () => clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [auto, acting, safe, hold]);

  const [areaRef, area] = useBox();
  const scale = fitScale({ width: area.width - 2 * PAD, height: area.height - 2 * PAD - CAPTION_HEIGHT.player - GAP }, vp);
  const width = VIEWPORTS[vp].width * scale;
  const onStep = live.route === step.route;
  const focus = onStep && !acted ? (step.focus ?? []) : [];
  const deps = [live, scale, vp, spec, wide];
  const focusRects = useNodeRects(frame, focus, deps);
  const markRects = useNodeRects(frame, acting?.target ? [acting.target] : [], deps);

  const refocus = () => root.current?.focus({ preventScroll: true });
  const atEnd = last && (acted || !step.do);
  return (
    <div
      ref={root}
      tabIndex={-1}
      role="region"
      aria-label={`Playing ${demo.name}`}
      data-demo-player=""
      className={cn('flex min-h-0 flex-col bg-canvas outline-none', wide ? 'fixed inset-0 z-30' : 'flex-1')}
      onClick={(e) => {
        // Keep Space on "next" after a control was clicked. Typing in the app keeps its focus.
        const t = e.target as HTMLElement;
        if (t.closest('button') && !t.closest('[data-app-frame]')) refocus();
      }}
    >
      <div className="flex h-11 shrink-0 items-center gap-3 border-b border-line bg-panel px-3">
        <span className="min-w-0 truncate text-sm font-semibold">{demo.name}</span>
        <span className="min-w-0 truncate text-xs text-muted">{stepPlace(spec, step)}</span>
        <span className="flex-1" />
        <span className="shrink-0 text-xs text-muted">Overlay</span>
        <Segmented size="sm" aria-label="Overlay while playing" value={overlay} onChange={(v: Overlay) => setOverlay(v)} options={OVERLAYS} />
        <IconButton label={wide ? 'Leave full window' : 'Full window'} icon={wide ? Minimize2 : Maximize2} variant="ghost" onClick={() => setWide((w) => !w)} />
        <Button icon={X} aria-label="Exit" onClick={exit}>
          Exit
          <Kbd>Esc</Kbd>
        </Button>
      </div>

      <div ref={areaRef} className="relative min-h-0 flex-1 overflow-hidden">
        {scale > 0 && (
          <div className="absolute inset-0 flex flex-col items-center justify-center" style={{ gap: GAP }}>
            <Screen frame={frame} spec={spec} rows={rows} route={step.route} state={stateOf(step)} viewport={vp} moment={live} onMoment={setLive} scale={scale} reveal={step.focus} revealKey={safe} className="rounded-md bg-panel shadow-pop">
              <FocusLayer rects={focusRects} mode={overlay} />
              {markRects.map((r, i) => <Marker key={i} rect={r} tone="accent" solid />)}
            </Screen>
            <Caption large number={safe + 1} title={step.title} narration={step.narration} width={Math.min(Math.max(width, 520), Math.max(280, area.width - 2 * PAD), 860)} height={CAPTION_HEIGHT.player} />
          </div>
        )}
      </div>

      <div className="flex h-12 shrink-0 items-center gap-3 border-t border-line bg-panel px-3">
        <IconButton label={auto ? 'Pause' : 'Play by itself'} icon={auto ? Pause : Play} pressed={auto} onClick={() => setAuto((a) => !a)} disabled={atEnd} />
        <ol className="flex min-w-0 flex-1 items-center gap-1" aria-label={`Step ${safe + 1} of ${steps.length}`}>
          {steps.map((s, i) => (
            <li key={s.id} className="min-w-0 flex-1">
              <button type="button" aria-label={`Go to step ${i + 1}: ${s.title || 'Untitled'}`} aria-current={i === safe ? 'step' : undefined} title={`${i + 1} · ${s.title}`} onClick={() => jump(i)} className="group flex h-6 w-full items-center">
                <span className={cn('relative block h-1.5 w-full overflow-hidden rounded-full', i < safe ? 'bg-accent' : 'bg-panel-3 group-hover:bg-line-strong')}>
                  {i === safe && <span className="absolute inset-y-0 left-0 rounded-full bg-accent" style={{ width: auto || elapsed > 0 ? `${Math.max(6, Math.min(100, (elapsed / hold) * 100))}%` : '100%' }} />}
                </span>
              </button>
            </li>
          ))}
        </ol>
        <span className="shrink-0 text-sm tabular-nums text-muted" data-demo-progress="">{safe + 1} / {steps.length}</span>
        <Button icon={ChevronLeft} onClick={prev} disabled={safe === 0 && !acted}>Previous</Button>
        {atEnd ? (
          <Button variant="primary" icon={RotateCcw} className="min-w-[112px]" onClick={() => jump(0)}>Replay</Button>
        ) : (
          <Button variant="primary" iconRight={ChevronRight} aria-label="Next" className="min-w-[112px]" onClick={next} loading={!!acting}>
            Next
            <Kbd>Space</Kbd>
          </Button>
        )}
      </div>
    </div>
  );
}
