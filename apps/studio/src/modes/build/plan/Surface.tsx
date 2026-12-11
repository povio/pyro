/**
 * One pan and zoom surface for every diagram here (data model, sitemap, user flow, whiteboard).
 * Drag the background to move, use the buttons (or the wheel) to zoom, Fit shows everything.
 * Children are laid out in the content's own pixels; the surface scales them.
 */
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { PointerEvent as ReactPointerEvent, ReactNode } from 'react';
import { Maximize, Minus, Plus } from 'lucide-react';
import { IconButton, cn } from '@/ui';

interface View {
  x: number;
  y: number;
  k: number;
}
export interface SurfaceApi {
  /** Current zoom: content px × k = screen px. */
  k: number;
  /** A point of the window in the content's coordinates. */
  toContent(clientX: number, clientY: number): { x: number; y: number };
  /** The middle of what is visible now, in the content's coordinates. */
  center(): { x: number; y: number };
}
const SurfaceContext = createContext<SurfaceApi>({ k: 1, toContent: (x, y) => ({ x, y }), center: () => ({ x: 0, y: 0 }) });
export const useSurface = (): SurfaceApi => useContext(SurfaceContext);

const MIN = 0.15;
const MAX = 2;
const clampK = (k: number) => Math.min(MAX, Math.max(MIN, k));

export interface SurfaceProps {
  /** Size of the content in its own pixels. */
  width: number;
  height: number;
  /** What the surface shows, for assistive tech: "Data model". */
  label: string;
  /** Change it to fit again (another diagram, another mode). */
  fitKey?: string | number;
  /** Largest zoom Fit may choose. Default 1. */
  maxFit?: number;
  /** The plain wheel zooms. Off for a surface inside a scrolling page, where Ctrl or Cmd + wheel zooms. */
  wheelZoom?: boolean;
  /** Shown top left over the surface: a legend, a note. */
  overlay?: ReactNode;
  /** Called on a click on the empty background. */
  onBackground?: () => void;
  children: ReactNode;
  className?: string;
}

export function Surface({ width, height, label, fitKey, maxFit = 1, wheelZoom, overlay, onBackground, children, className }: SurfaceProps) {
  const root = useRef<HTMLDivElement>(null);
  const [view, setView] = useState<View>({ x: 0, y: 0, k: 1 });
  const live = useRef(view);
  live.current = view;
  /** True once the user moved or zoomed: a resize then leaves the view alone. */
  const touched = useRef(false);
  const dragged = useRef(false);
  const hasOverlay = !!overlay;

  const fit = useCallback(() => {
    const el = root.current;
    if (!el) return false;
    const box = el.getBoundingClientRect();
    if (box.width < 40 || box.height < 40) return false;
    const pad = 28;
    // Room for what lies over the surface: the legend or the tools at the top, the zoom buttons at the bottom.
    const top = hasOverlay ? 52 : 0;
    const high = box.height - top - 34;
    const k = clampK(Math.min((box.width - pad * 2) / Math.max(width, 1), (high - pad) / Math.max(height, 1), maxFit));
    setView({ k, x: Math.round((box.width - width * k) / 2), y: Math.round(top + Math.max(pad / 2, (high - height * k) / 2)) });
    return true;
  }, [width, height, maxFit, hasOverlay]);

  useLayoutEffect(() => {
    touched.current = false;
    if (fit()) return;
    // Not laid out yet (a tab that just opened): try again on the next frames.
    let tries = 0;
    let raf = requestAnimationFrame(function again() {
      if (!fit() && tries++ < 20) raf = requestAnimationFrame(again);
    });
    return () => cancelAnimationFrame(raf);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fitKey, fit]);
  useEffect(() => {
    const onResize = () => {
      if (!touched.current) fit();
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [fit]);

  const zoomAt = useCallback((factor: number, clientX?: number, clientY?: number) => {
    const el = root.current;
    if (!el) return;
    const box = el.getBoundingClientRect();
    const px = (clientX ?? box.left + box.width / 2) - box.left;
    const py = (clientY ?? box.top + box.height / 2) - box.top;
    touched.current = true;
    setView((v) => {
      const k = clampK(v.k * factor);
      const r = k / v.k;
      return { k, x: px - (px - v.x) * r, y: py - (py - v.y) * r };
    });
  }, []);

  // A wheel listener that may call preventDefault has to be a native one.
  useEffect(() => {
    const el = root.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      if (!wheelZoom && !e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      zoomAt(Math.exp(-e.deltaY * 0.0022), e.clientX, e.clientY);
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [wheelZoom, zoomAt]);

  // Pointer events: they are what a drag is made of in Pyro and in every browser.
  const onPointerDown = (e: ReactPointerEvent) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest('[data-nopan]')) return;
    const start = { x: e.clientX, y: e.clientY, vx: live.current.x, vy: live.current.y };
    dragged.current = false;
    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - start.x;
      const dy = ev.clientY - start.y;
      if (!dragged.current && Math.abs(dx) + Math.abs(dy) < 4) return;
      dragged.current = true;
      touched.current = true;
      setView((v) => ({ ...v, x: start.vx + dx, y: start.vy + dy }));
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };

  const api = useMemo<SurfaceApi>(
    () => ({
      k: view.k,
      toContent: (cx, cy) => {
        const box = root.current?.getBoundingClientRect();
        const v = live.current;
        return { x: (cx - (box?.left ?? 0) - v.x) / v.k, y: (cy - (box?.top ?? 0) - v.y) / v.k };
      },
      center: () => {
        const box = root.current?.getBoundingClientRect();
        const v = live.current;
        return { x: ((box?.width ?? 0) / 2 - v.x) / v.k, y: ((box?.height ?? 0) / 2 - v.y) / v.k };
      },
    }),
    [view.k],
  );

  return (
    <div
      ref={root}
      role="group"
      aria-label={label}
      className={cn('relative min-h-0 cursor-grab select-none overflow-hidden bg-canvas active:cursor-grabbing', className)}
      onPointerDown={onPointerDown}
      // A drag that started on a card must not count as a click on it.
      onClickCapture={(e) => {
        if (dragged.current) {
          dragged.current = false;
          e.preventDefault();
          e.stopPropagation();
        } else if (e.target === e.currentTarget || (e.target as HTMLElement).dataset.surfaceContent !== undefined) onBackground?.();
      }}
    >
      <div data-surface-content="" style={{ position: 'absolute', left: 0, top: 0, width, height, transform: `translate(${view.x}px, ${view.y}px) scale(${view.k})`, transformOrigin: '0 0' }}>
        <SurfaceContext.Provider value={api}>{children}</SurfaceContext.Provider>
      </div>
      {overlay && <div data-nopan="" className="absolute left-2 top-2 flex max-w-[calc(100%-1rem)] cursor-default flex-wrap items-center gap-1.5">{overlay}</div>}
      <div data-nopan="" className="absolute bottom-2 right-2 flex cursor-default items-center gap-0.5 rounded-md border border-line bg-panel p-0.5 shadow-raise">
        <IconButton size="sm" variant="ghost" label="Zoom out" icon={Minus} onClick={() => zoomAt(1 / 1.25)} />
        <span className="w-10 text-center text-2xs tabular-nums text-muted" aria-label="Zoom">{Math.round(view.k * 100)}%</span>
        <IconButton size="sm" variant="ghost" label="Zoom in" icon={Plus} onClick={() => zoomAt(1.25)} />
        <IconButton size="sm" variant="ghost" label="Fit to view" icon={Maximize} onClick={() => { touched.current = false; fit(); }} />
      </div>
    </div>
  );
}

export { arrowHead } from './route';
