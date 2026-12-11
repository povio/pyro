/**
 * Dev gallery of the simulated app (dev/sim.html): feature switches, one large frame to click
 * through, and every screen in every state at the three sizes. For checking this layer in Pyro.
 */
import { StrictMode, useMemo, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import '@/index.css';
import { VIEWPORTS } from '@/model/types';
import type { FeatureId, Moment, Viewport } from '@/model/types';
import { FEATURES, FIXTURE_ROWS } from '@/sim/world/base';
import { statesFor } from './core';
import { devWorld, previewRows, starterSpec } from './fixtures';
import { AppFrame, SHADOW_MIN_SCALE, layers, linksOf, nodeAt, nodeRect } from './view';
import type { AppFrameHandle, LayerNode } from './view';

const VPS = Object.keys(VIEWPORTS) as Viewport[];
/** Token changes to try: each must visibly restyle every screen ("rebrand with tokens"). */
const THEMES: Record<string, Record<string, string>> = {
  'radius-lg 2px': { '--radius-lg': '2px' },
  'radius-lg 28px': { '--radius-lg': '28px' },
  'radius-md 0px': { '--radius-md': '0px' },
  'primary violet': { '--color-primary': '#7c3aed' },
  'text-base 18px': { '--text-base': '18px' },
  'size-control 56px': { '--size-control': '56px' },
};
/** Scales to check small frames at: the shadows go below SHADOW_MIN_SCALE. */
const SCALES = [0.1, 0.2, 0.3, 1];
const chip = (on: boolean) => `rounded-md border px-2.5 py-1 text-xs font-medium ${on ? 'border-zinc-900 bg-zinc-900 text-white' : 'border-zinc-300 bg-white text-zinc-700 hover:bg-zinc-50'}`;

function LayerTree({ nodes, depth = 0 }: { nodes: LayerNode[]; depth?: number }) {
  return (
    <>
      {nodes.map((n, i) => (
        <div key={`${n.id}-${i}`}>
          <div className={`truncate font-mono text-[11px] ${n.hidden ? 'text-zinc-400 line-through' : 'text-zinc-700'}`} style={{ paddingLeft: depth * 12 }}>{n.label} <span className="text-zinc-400">{n.kind}</span></div>
          <LayerTree nodes={n.children} depth={depth + 1} />
        </div>
      ))}
    </>
  );
}

function Gallery() {
  const [features, setFeatures] = useState<FeatureId[]>([]);
  const [preview, setPreview] = useState(false);
  const [starter, setStarter] = useState(false);
  const [vp, setVp] = useState<Viewport>('desktop');
  const [route, setRoute] = useState('/pricing');
  const [state, setState] = useState('default');
  const [moment, setMoment] = useState<Moment | null>(null);
  const [picked, setPicked] = useState<{ id: string; box: string; rect: DOMRect } | null>(null);
  const [pick, setPick] = useState(false);
  const [themes, setThemes] = useState<string[]>([]);
  const [forceShadows, setForceShadows] = useState(false);
  const frame = useRef<AppFrameHandle>(null);

  const world = useMemo(() => {
    const w = devWorld(features, starter ? { spec: starterSpec() } : {});
    const tokens = themes.reduce((t, name) => ({ ...t, ...THEMES[name] }), w.spec.tokens);
    return { spec: themes.length ? { ...w.spec, tokens } : w.spec, rows: preview ? previewRows(w.rows) : w.rows };
  }, [features, preview, starter, themes]);
  const routes = Object.keys(world.spec.routes);
  const shown = routes.includes(route) ? route : routes[0];
  const states = statesFor(world.spec, shown);
  const shownState = states.includes(state) ? state : 'default';
  const now = moment ?? { route: shown, vars: {} };
  const links = useMemo(() => linksOf(world.spec, { rows: world.rows }), [world]);
  const tree = useMemo(() => (moment ? layers({ ...world, viewport: vp }, moment) : []), [world, vp, moment]);

  return (
    <div className="min-h-screen bg-zinc-100 font-sans text-[13px] text-zinc-900">
      <div className="border-b border-zinc-200 bg-white px-6 py-3">
        <div className="flex flex-wrap items-center gap-2">
          <h1 className="mr-2 text-sm font-semibold">Simulated app</h1>
          {(Object.keys(FEATURES) as FeatureId[]).map((f) => (
            <button key={f} type="button" role="switch" aria-checked={features.includes(f)} aria-label={f} className={chip(features.includes(f))}
              onClick={() => setFeatures(features.includes(f) ? features.filter((x) => x !== f) : [...features, f])}>{f}</button>
          ))}
          <span className="mx-1 h-5 w-px bg-zinc-300" />
          <button type="button" role="switch" aria-checked={preview} aria-label="Preview database" className={chip(preview)} onClick={() => setPreview(!preview)}>Preview database</button>
          <button type="button" role="switch" aria-checked={starter} aria-label="Starter project" className={chip(starter)} onClick={() => setStarter(!starter)}>Starter project</button>
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <h2 className="mr-2 text-xs font-semibold text-zinc-600">Theme</h2>
          {Object.keys(THEMES).map((t) => (
            <button key={t} type="button" role="switch" aria-checked={themes.includes(t)} aria-label={`Theme ${t}`} className={chip(themes.includes(t))}
              onClick={() => setThemes(themes.includes(t) ? themes.filter((x) => x !== t) : [...themes, t])}>{t}</button>
          ))}
        </div>
      </div>

      <section className="px-6 py-5" aria-label="Click through">
        <div className="mb-3 flex flex-wrap items-center gap-2">
          <h2 className="mr-2 text-sm font-semibold">Click through</h2>
          {VPS.map((v) => <button key={v} type="button" aria-pressed={vp === v} aria-label={`Size ${VIEWPORTS[v].label}`} className={chip(vp === v)} onClick={() => setVp(v)}>{VIEWPORTS[v].label}</button>)}
          <span className="mx-1 h-5 w-px bg-zinc-300" />
          {routes.map((r) => <button key={r} type="button" aria-pressed={shown === r} aria-label={`Open ${r}`} className={chip(shown === r)} onClick={() => { setRoute(r); setState('default'); setPicked(null); }}>{r}</button>)}
          <span className="mx-1 h-5 w-px bg-zinc-300" />
          {states.map((s) => <button key={s} type="button" aria-pressed={shownState === s} aria-label={`State ${s}`} className={chip(shownState === s)} onClick={() => setState(s)}>{s}</button>)}
          <button type="button" aria-label="Reset frame" className={chip(false)} onClick={() => frame.current?.reset()}>Reset</button>
          <button type="button" role="switch" aria-checked={pick} aria-label="Pick elements" className={chip(pick)} onClick={() => { setPick(!pick); setPicked(null); }}>Pick elements</button>
        </div>
        <div className="flex items-start gap-4">
          <div
            className="shrink-0 overflow-hidden rounded-lg border border-zinc-300 bg-white shadow-sm"
            onClick={(e) => {
              if (!pick) return;
              const el = frame.current?.el;
              const id = el ? nodeAt(el, e.clientX, e.clientY) : null;
              const r = el && id ? nodeRect(el, id) : null;
              setPicked(id && r ? { id, rect: r, box: `${Math.round(r.left)},${Math.round(r.top)} ${Math.round(r.width)}x${Math.round(r.height)}` } : null);
            }}
          >
            {/* Pick mode shows the frame as Design mode does: a scaled still, hit-tested with nodeAt and nodeRect. */}
            <AppFrame ref={frame} spec={world.spec} rows={world.rows} route={shown} state={shownState} viewport={vp} onMoment={setMoment} interactive={!pick} scale={pick ? 0.8 : 1} />
            {pick && picked && <div style={{ position: 'fixed', left: picked.rect.left, top: picked.rect.top, width: picked.rect.width, height: picked.rect.height, outline: '2px solid #ff5a1f', pointerEvents: 'none' }} />}
          </div>
          <div className="w-[300px] shrink-0 space-y-3">
            <div className="rounded-lg border border-zinc-200 bg-white p-3">
              <div className="text-xs font-semibold">Moment</div>
              <div id="moment-route" className="mt-1 font-mono text-xs">{now.route}{now.state ? ` · ${now.state}` : ''}</div>
              <pre id="moment-vars" className="mt-1 overflow-hidden font-mono text-[11px] whitespace-pre-wrap text-zinc-600">{JSON.stringify(now.vars, null, 1)}</pre>
            </div>
            <div className="rounded-lg border border-zinc-200 bg-white p-3">
              <div className="text-xs font-semibold">Picked element (turn on Pick elements, then click the frame)</div>
              <div id="picked" className="mt-1 font-mono text-xs text-zinc-600">{picked ? `${picked.id} @ ${picked.box}` : 'none'}</div>
            </div>
            <div className="rounded-lg border border-zinc-200 bg-white p-3">
              <div className="mb-1 text-xs font-semibold">Layers</div>
              <LayerTree nodes={tree} />
            </div>
            <div className="rounded-lg border border-zinc-200 bg-white p-3">
              <div className="mb-1 text-xs font-semibold">Links ({links.length})</div>
              {links.map((l, i) => <div key={i} className="truncate font-mono text-[11px] text-zinc-600">{l.from} → {l.to} · {l.label}</div>)}
            </div>
          </div>
        </div>
      </section>

      <section className="px-6 pb-8" aria-label="Small frames">
        <div className="mb-3 flex flex-wrap items-center gap-2">
          <h2 className="mr-2 text-sm font-semibold">Small frames</h2>
          <span className="text-xs text-zinc-600">Below a scale of {SHADOW_MIN_SCALE} a frame is drawn without shadows.</span>
          <button type="button" role="switch" aria-checked={forceShadows} aria-label="Force shadows on" className={chip(forceShadows)} onClick={() => setForceShadows(!forceShadows)}>Force shadows on</button>
        </div>
        <div className="flex flex-wrap items-start gap-4">
          {SCALES.map((s) => (
            <div key={s} data-scale={s}>
              <div className="overflow-hidden rounded-md border border-zinc-300 bg-white">
                <AppFrame spec={world.spec} rows={world.rows} route={shown} state={shownState} viewport="desktop" interactive={false} scale={s} shadows={forceShadows ? true : undefined} />
              </div>
              <div className="mt-1 text-[11px] text-zinc-500">scale {s}</div>
            </div>
          ))}
        </div>
      </section>

      <section className="px-6 pb-16" aria-label="All screens">
        <h2 className="mb-3 text-sm font-semibold">Every screen, state and size</h2>
        {[...routes, '/nowhere'].map((r) => statesFor(world.spec, r).map((s) => (
          <div key={`${r} ${s}`} className="mb-8" data-row={`${r} ${s}`}>
            <div className="mb-2 font-mono text-xs text-zinc-600">{r} · {s}</div>
            <div className="flex items-start gap-4">
              {VPS.map((v) => (
                <div key={v}>
                  <div className="overflow-hidden rounded-md border border-zinc-300 bg-white">
                    <AppFrame spec={world.spec} rows={world.rows} route={r} state={s} viewport={v} interactive={false} scale={v === 'phone' ? 0.6 : 0.45} fit="content" />
                  </div>
                  <div className="mt-1 text-[11px] text-zinc-500">{VIEWPORTS[v].label} {VIEWPORTS[v].width}</div>
                </div>
              ))}
            </div>
          </div>
        )))}
      </section>
    </div>
  );
}

createRoot(document.getElementById('root')!).render(<StrictMode><Gallery /></StrictMode>);
