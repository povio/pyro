import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { resolveBinary } from '../binary.js';
import { Pyro, evaluate, goto } from '../index.js';
import { imageSize } from './media.js';
import { synthesizeScenes, type SrtCue } from './tts.js';
import {
  parseVideoScript,
  type ChapterInfo,
  type RenderVideoOptions,
  type RenderVideoResult,
  type ResolutionPreset,
  type VideoSceneInput,
} from './types.js';

const FPS_DEFAULT = 30;
const SP = 1.1;
const LEAD = 0.55;
const TAIL = 0.5;
const XF = 0.45;
const DRIFT = 0.06;
const MIN_CHUNK_FRAMES = 45;

const FALLBACK_MASCOT_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="256" height="256">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#ff5a36"/><stop offset="100%" stop-color="#dc1f26"/></linearGradient></defs>
  <rect width="128" height="128" rx="30" fill="#162238" stroke="#3b82f6" stroke-width="4"/>
  <path d="M64 20c14 18 28 31 28 50a28 28 0 1 1-56 0c0-19 14-32 28-50z" fill="url(#g)"/>
  <path d="M64 49c8 10 14 17 14 27a14 14 0 1 1-28 0c0-10 6-17 14-27z" fill="#ffd166"/>
</svg>`;

interface Geom {
  iw: number;
  ih: number;
  x0: number;
  y0: number;
  x1: number;
  y1: number;
  cw: number;
}

interface PreparedScene {
  index: number;
  id: string;
  input: VideoSceneInput;
  cues: SrtCue[];
  audioPath: string;
  durationSec: number;
  leadSec: number;
  nFrames: number;
  geom?: Geom;
  from?: Geom;
  radius: number;
  htmlUrl: string;
}

interface RenderChunk {
  sceneIndex: number;
  chunkIndex: number;
  startFrame: number;
  endFrame: number;
  outPath: string;
}

function duplicateLastFrame(filePath: string, frameBytes: number): void {
  const fd = fs.openSync(filePath, 'r+');
  try {
    const stat = fs.fstatSync(fd);
    if (stat.size < frameBytes) {
      throw new Error(`Cannot duplicate frame from ${filePath}: size ${stat.size} < ${frameBytes}`);
    }
    const buf = Buffer.allocUnsafe(frameBytes);
    fs.readSync(fd, buf, 0, frameBytes, stat.size - frameBytes);
    fs.writeSync(fd, buf, 0, frameBytes, stat.size);
  } finally {
    fs.closeSync(fd);
  }
}

function resolutionMetrics(preset: ResolutionPreset): { w: number; h: number; dsf: number } {
  if (preset === '4k') return { w: 1920, h: 1080, dsf: 2 };
  if (preset === 'qhd' || preset === '1440p') return { w: 1280, h: 720, dsf: 2 };
  return { w: 1920, h: 1080, dsf: 1 };
}

function esc(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

const clamp = (v: number) => Math.max(0, Math.min(1, v));
const ease = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);
const span = (t: number, a: number, b: number) => ease(clamp((t - a) / (b - a)));

function buildCss(w: number, h: number): string {
  const k = w / 1920;
  const px = (v: number) => `${(v * k).toFixed(2)}px`;
  const stage = { x: 60 * k, y: 36 * k, w: 1800 * k, h: 850 * k };
  return `*{margin:0;box-sizing:border-box}
body{width:${w}px;height:${h}px;overflow:hidden;position:relative;font-family:"Avenir Next","Helvetica Neue",sans-serif;color:#f3f6fb;
background:radial-gradient(ellipse at 50% 0%,#1d2c47 0%,#0c1422 75%)}
#stage{position:absolute;left:${stage.x}px;top:${stage.y}px;width:${stage.w}px;height:${stage.h}px;overflow:hidden;border-radius:${px(14)}}
#box{position:absolute;left:0;top:0;transform-origin:0 0;will-change:transform}
#box img{position:absolute;display:block}
#spot{position:absolute;display:none}
#crisp{position:absolute;display:none}
#step{position:absolute;left:${px(64)};top:${(stage.y + stage.h + 18 * k).toFixed(2)}px;font-size:${px(24)};font-weight:600;letter-spacing:${px(0.6)};color:#8fb0e6;text-transform:uppercase}
#cap{position:absolute;left:${px(150)};right:${px(150)};top:${(stage.y + stage.h + 52 * k).toFixed(2)}px;height:${px(130)};display:flex;align-items:flex-start;justify-content:center;text-align:center;
font-size:${px(40)};line-height:1.3;font-weight:500;text-shadow:0 2px 8px rgba(0,0,0,.6)}
#card{position:absolute;inset:0 0 ${px(200)} 0;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:${px(24)}}
#card h1{font-size:${px(84)};font-weight:600}#card p{font-size:${px(40)};color:#8fb0e6}
#mascot{height:${px(330)};filter:drop-shadow(0 18px 30px rgba(0,0,0,.45))}`;
}

function closeUpScale(g: Geom, stageW: number, stageH: number, dsf: number): number {
  return Math.min(
    (stageW * 0.9) / (g.x1 - g.x0),
    (stageH * 0.82) / (g.y1 - g.y0),
    (g.cw / (g.x1 - g.x0) / dsf / 1.06) * 1.1,
  );
}

function computeShotFrame(
  geom: Geom,
  from: Geom | undefined,
  t: number,
  L: number,
  stageW: number,
  stageH: number,
  dsf: number,
  drift: number,
): [number, number, number, number, number, number, number, number, number, number] {
  const { iw, ih, x0, y0, x1, y1 } = geom;
  const tv = t * SP;
  const s0 = from ? closeUpScale(from, stageW, stageH, dsf) * (1 + drift) : Math.min(stageW / iw, stageH / ih);
  const s1 = closeUpScale(geom, stageW, stageH, dsf);
  const [cx0, cy0] = from ? [(from.x0 + from.x1) / 2, (from.y0 + from.y1) / 2] : [iw / 2, ih / 2];
  const z = span(tv, 0.35, 2.0);
  const s = s0 * Math.pow(s1 / s0, z) * (1 + drift * clamp((tv - 2.0) / (L * SP - 2.0)));
  const w = Math.abs(s1 - s0) < 1e-6 ? z : (1 - 1 / Math.pow(s1 / s0, z)) / (1 - s0 / s1);
  const fx = cx0 + ((x0 + x1) / 2 - cx0) * w;
  const fy = cy0 + ((y0 + y1) / 2 - cy0) * w;
  const sx0 = from ? from.x0 + (x0 - from.x0) * z : x0;
  const sy0 = from ? from.y0 + (y0 - from.y0) * z : y0;
  const sx1 = from ? from.x1 + (x1 - from.x1) * z : x1;
  const sy1 = from ? from.y1 + (y1 - from.y1) * z : y1;
  const spot = from ? 0.9 : span(tv, 0.9, 1.9) * 0.9;
  const step = from ? 1 : span(tv, 0.3, 0.9);
  return [stageW / 2 - fx * s, stageH / 2 - fy * s, s, span(tv, 1.75, 2.15), spot, step, sx0, sy0, sx1, sy1];
}

function buildSceneHtml(
  sc: VideoSceneInput,
  css: string,
  mascotUrl: string,
  fullUrl?: string,
  zoomUrl?: string,
  geom?: Geom,
  radius = 6,
): string {
  const stepperScript = `<script>
(() => {
  const box = document.getElementById('box');
  const crisp = document.getElementById('crisp');
  const spot = document.getElementById('spot');
  const step = document.getElementById('step');
  const card = document.getElementById('card');
  const mascot = document.getElementById('mascot');
  const cap = document.getElementById('cap');
  let lastTxt = null, lastCrispVis = false, lastSpotVis = false;
  window.__step = (isCard, v, txt, capOp) => {
    if (isCard) {
      const e = v[0], p = v[1];
      card.style.opacity = e;
      card.style.transform = 'scale(' + (0.96 + 0.04 * e + 0.01 * p) + ')';
      if (mascot) mascot.style.transform = 'translateY(' + ((1 - e) * 30) + 'px)';
    } else {
      const tx = v[0], ty = v[1], s = v[2], crispOp = v[3], spotOp = v[4], stepOp = v[5];
      box.style.transform = 'translate(' + tx + 'px,' + ty + 'px) scale(' + s + ')';
      const crispVis = crispOp > 0;
      if (crispVis !== lastCrispVis) { crisp.style.display = crispVis ? 'block' : 'none'; lastCrispVis = crispVis; }
      if (crispVis) crisp.style.opacity = crispOp;
      const spotVis = spotOp > 0;
      if (spotVis !== lastSpotVis) { spot.style.display = spotVis ? 'block' : 'none'; lastSpotVis = spotVis; }
      if (spotVis) {
        spot.style.opacity = spotOp;
        spot.style.left = v[6] + 'px';
        spot.style.top = v[7] + 'px';
        spot.style.width = (v[8] - v[6]) + 'px';
        spot.style.height = (v[9] - v[7]) + 'px';
      }
      step.style.opacity = stepOp;
    }
    if (lastTxt !== txt) { cap.textContent = txt; lastTxt = txt; }
    cap.style.opacity = capOp;
  };
})();
</script>`;

  if (sc.card) {
    return `<!doctype html><html><head><meta charset="utf-8"><style>${css}</style></head><body><div id="card"><img id="mascot" src="${mascotUrl}"><h1>${esc(sc.card)}</h1>${sc.sub ? `<p>${esc(sc.sub)}</p>` : ''}</div><div id="cap"></div>${stepperScript}</body></html>`;
  }

  const g = geom!;
  const shadowSpread = Math.max(g.iw, g.ih);
  const boxStyle = `left:${g.x0}px;top:${g.y0}px;width:${g.x1 - g.x0}px;height:${g.y1 - g.y0}px;border-radius:${radius}px;opacity:0`;
  const spotStyle = `${boxStyle};box-shadow:0 0 0 ${shadowSpread}px rgba(9,15,27,.62)`;
  return `<!doctype html><html><head><meta charset="utf-8"><style>${css}</style></head><body><div id="stage"><div id="box" style="width:${g.iw}px;height:${g.ih}px">
    <img src="${fullUrl}" style="left:0;top:0;width:${g.iw}px;height:${g.ih}px">
    <img id="crisp" src="${zoomUrl}" style="${boxStyle}"><div id="spot" style="${spotStyle}"></div>
  </div></div><div id="step">${esc(sc.step ?? '')}</div><div id="cap"></div>${stepperScript}</body></html>`;
}

function resolveShotFile(shotsDir: string, shotName: string, kind: 'full' | 'zoom'): string {
  const candidates =
    kind === 'full'
      ? [`${shotName}-full.jpg`, `${shotName}-full.jpeg`, `${shotName}-full.png`]
      : [`${shotName}-zoom.png`, `${shotName}-zoom.jpg`];
  for (const name of candidates) {
    const p = path.join(shotsDir, name);
    if (fs.existsSync(p)) return p;
  }
  throw new Error(`Missing shot asset in ${shotsDir}: expected ${candidates.join(' or ')}`);
}

function resolveMascotPath(workDir: string, custom?: string): string | null {
  const candidates = [
    ...(custom ? [path.resolve(workDir, custom)] : []),
    path.join(workDir, 'assets', 'mascot.png'),
    path.join(workDir, 'mascot.png'),
  ];
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  return null;
}

const MIME_BY_EXT: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
};

function startAssetServer(routes: Map<string, { body?: Buffer; filePath?: string; mime: string }>): Promise<{ url: string; close: () => Promise<void> }> {
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const reqPath = (req.url ?? '/').split('?')[0];
      const entry = routes.get(reqPath);
      if (!entry) {
        res.writeHead(404);
        res.end('Not found');
        return;
      }
      res.writeHead(200, { 'Content-Type': entry.mime, 'Cache-Control': 'public, max-age=3600' });
      if (entry.body) {
        res.end(entry.body);
        return;
      }
      fs.createReadStream(entry.filePath!).pipe(res);
    });
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address() as { port: number };
      resolve({
        url: `http://127.0.0.1:${addr.port}`,
        close: () => new Promise<void>((r) => server.close(() => r())),
      });
    });
  });
}

async function captureLiveShots(
  pyro: Pyro,
  scenes: VideoSceneInput[],
  shotsDir: string,
  log: (m: string) => void,
): Promise<void> {
  const liveScenes = scenes.map((sc, idx) => ({ sc, idx })).filter((x) => Boolean(x.sc.url));
  if (liveScenes.length === 0) return;

  await using page = await pyro.page();
  for (const { sc, idx } of liveScenes) {
    const captureDsf = sc.captureDsf ?? 4;
    const fullDsf = Math.min(captureDsf, 2);
    const vp = sc.viewport ?? { width: 1512, height: 882 };
    const shotName = sc.shot ?? `live-${String(idx).padStart(2, '0')}`;
    sc.shot = shotName;

    await page.send('Emulation.setDeviceMetricsOverride', {
      width: vp.width,
      height: vp.height,
      deviceScaleFactor: fullDsf,
      mobile: false,
    });
    await page.run([goto(sc.url!)]);
    if (sc.waitMs && sc.waitMs > 0) {
      await new Promise((r) => setTimeout(r, sc.waitMs));
    }

    if (sc.selector && !sc.region) {
      const r = await page.run([
        evaluate(
          `(() => {
            const el = document.querySelector(${JSON.stringify(sc.selector)});
            if (!el) return null;
            el.scrollIntoView({ block: 'center', inline: 'center' });
            const rect = el.getBoundingClientRect();
            const cs = getComputedStyle(el);
            return {
              x: rect.left,
              y: rect.top,
              w: rect.width,
              h: rect.height,
              radius: parseFloat(cs.borderTopLeftRadius) || 0,
            };
          })()`,
          'box',
        ),
      ]);
      const box = r.values.box as { x: number; y: number; w: number; h: number; radius: number } | null;
      if (!box || box.w <= 0 || box.h <= 0) {
        throw new Error(`Live capture selector "${sc.selector}" matched no visible element on ${sc.url}`);
      }
      sc.region = [
        Math.round(box.x * fullDsf),
        Math.round(box.y * fullDsf),
        Math.round((box.x + box.w) * fullDsf),
        Math.round((box.y + box.h) * fullDsf),
      ];
      if (sc.radius === undefined) {
        sc.radius = Math.round(box.radius * fullDsf);
      }
    }

    if (!sc.region) {
      throw new Error(`Scene ${idx} (${sc.url}) needs either "selector" or "region"`);
    }

    const fullPath = path.join(shotsDir, `${shotName}-full.jpg`);
    const fullShot = await page.send('Page.captureScreenshot', { format: 'jpeg', quality: 95 });
    fs.writeFileSync(fullPath, Buffer.from(fullShot.data, 'base64'));

    // Capture the close-up at full 6K DSF (`captureDsf`) while keeping the background 2K (`fullDsf`).
    if (captureDsf !== fullDsf) {
      await page.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: captureDsf,
        mobile: false,
      });
    }
    const [x0, y0, x1, y1] = sc.region;
    const zoomPath = path.join(shotsDir, `${shotName}-zoom.png`);
    const zoomShot = await page.send('Page.captureScreenshot', {
      format: 'png',
      clip: {
        x: x0 / fullDsf,
        y: y0 / fullDsf,
        width: (x1 - x0) / fullDsf,
        height: (y1 - y0) / fullDsf,
        scale: 1,
      },
    });
    fs.writeFileSync(zoomPath, Buffer.from(zoomShot.data, 'base64'));
    log(`Captured ${shotName} (bg=${vp.width * fullDsf}x${vp.height * fullDsf}, zoom=${Math.round(((x1 - x0) / fullDsf) * captureDsf)}x${Math.round(((y1 - y0) / fullDsf) * captureDsf)}, radius=${sc.radius ?? 6})`);
  }
}

/**
 * Renders a narrated walkthrough MP4 from a JSON script or working directory.
 * Zero external ffmpeg/ffprobe dependencies: renders raw `yuv420p` chunks across parallel
 * Pyro connections and encodes/muxes H.264 + Opus into MP4 using `pyro mux-mp4`.
 */
export async function renderVideo(opts: RenderVideoOptions): Promise<RenderVideoResult> {
  const totalT0 = performance.now();
  const log = opts.log ?? ((m: string) => console.log(m));
  const pyroBin = opts.bin ?? resolveBinary();

  const resolvedInput = path.resolve(opts.input);
  const stat = fs.statSync(resolvedInput);
  const scriptPath = stat.isDirectory() ? path.join(resolvedInput, 'script.json') : resolvedInput;
  const workDir = path.dirname(scriptPath);
  const script = parseVideoScript(JSON.parse(fs.readFileSync(scriptPath, 'utf8')));

  const name = opts.name ?? script.name ?? 'walkthrough';
  const resolution = opts.resolution ?? script.resolution ?? 'fhd';
  const fps = opts.fps ?? script.fps ?? FPS_DEFAULT;
  const drift = opts.drift ?? script.drift ?? DRIFT;
  const { w: W, h: H, dsf: DSF } = resolutionMetrics(resolution);
  const outW = W * DSF;
  const outH = H * DSF;
  const scaleFactor = W / 1920;
  const stageW = 1800 * scaleFactor;
  const stageH = 850 * scaleFactor;

  const cpuCount = Math.max(1, os.cpus().length);
  const defaultWorkers = Math.min(8, cpuCount);
  const workers = Math.max(1, opts.workers ?? script.workers ?? defaultWorkers);

  const outDir = path.join(workDir, 'build');
  const shotsDir = path.join(workDir, 'shots');
  fs.mkdirSync(outDir, { recursive: true });
  fs.mkdirSync(shotsDir, { recursive: true });

  // 1. Synthesize or reuse cached TTS narration & SRT cues.
  const ttsT0 = performance.now();
  const mergedTts = { ...(script.tts ?? {}), ...(opts.tts ?? {}) };
  const synthesized = await synthesizeScenes(script.scenes, mergedTts, outDir, workDir, pyroBin, log);
  const ttsSec = (performance.now() - ttsT0) / 1000;
  log(`TTS ready in ${ttsSec.toFixed(2)}s (${synthesized.filter((s) => s.cached).length}/${synthesized.length} scene(s) cached)`);

  // 2. Launch Pyro with N independent browser+render connections and PYRO_RASTER_THREADS=0.
  const pyro = await Pyro.launch({
    bin: pyroBin,
    connections: workers,
    env: {
      PYRO_RASTER_THREADS: '0',
      ...(process.env.PYRO_BYTECODE_CACHE ? {} : { PYRO_BYTECODE_CACHE: '0' }),
    },
    stderr: 'ignore',
  });

  const routes = new Map<string, { body?: Buffer; filePath?: string; mime: string }>();
  let assetServer: { url: string; close: () => Promise<void> } | undefined;
  const tempChunkFiles: string[] = [];

  try {
    const capT0 = performance.now();
    await captureLiveShots(pyro, script.scenes, shotsDir, log);
    const captureSec = (performance.now() - capT0) / 1000;

    // 3. Prepare scene metadata, panning geometry, and localhost HTTP asset routes.
    const css = buildCss(W, H);
    const prepared: PreparedScene[] = [];
    const pageOf = (sc: VideoSceneInput) => (sc.card ? null : (sc.page ?? sc.shot));

    for (let k = 0; k < script.scenes.length; k++) {
      const sc = script.scenes[k];
      const id = String(k).padStart(2, '0');
      const syn = synthesized[k];
      const L = sc.card ? Math.max(3.2, LEAD + syn.durationSec + TAIL - 0.3) : Math.max(4, LEAD + syn.durationSec + TAIL);
      const leadSec = sc.card ? 0.6 : LEAD;
      const nFrames = Math.max(1, Math.round(L * fps));

      let geom: Geom | undefined;
      let from: Geom | undefined;
      let fullUrl: string | undefined;
      let zoomUrl: string | undefined;
      let mascotUrl = '/__mascot_default.svg';

      if (sc.card) {
        const mascotFile = resolveMascotPath(workDir, sc.mascot);
        if (mascotFile) {
          const ext = path.extname(mascotFile).toLowerCase() || '.png';
          const routePath = `/__mascot_${id}${ext}`;
          routes.set(routePath, { filePath: mascotFile, mime: MIME_BY_EXT[ext] ?? 'image/png' });
          mascotUrl = routePath;
        } else {
          routes.set('/__mascot_default.svg', { body: Buffer.from(FALLBACK_MASCOT_SVG), mime: 'image/svg+xml' });
        }
      } else {
        const fullPath = resolveShotFile(shotsDir, sc.shot!, 'full');
        const zoomPath = resolveShotFile(shotsDir, sc.shot!, 'zoom');
        const [iw, ih] = imageSize(fullPath);
        const [cw] = imageSize(zoomPath);
        const [x0, y0, x1, y1] = sc.region!;
        geom = { iw, ih, x0, y0, x1, y1, cw };
        if (k > 0 && prepared[k - 1].geom && pageOf(script.scenes[k - 1]) === pageOf(sc)) {
          from = prepared[k - 1].geom;
        }
        const fullExt = path.extname(fullPath).toLowerCase();
        const zoomExt = path.extname(zoomPath).toLowerCase();
        fullUrl = `/shots/${id}-full${fullExt}`;
        zoomUrl = `/shots/${id}-zoom${zoomExt}`;
        routes.set(fullUrl, { filePath: fullPath, mime: MIME_BY_EXT[fullExt] ?? 'image/jpeg' });
        routes.set(zoomUrl, { filePath: zoomPath, mime: MIME_BY_EXT[zoomExt] ?? 'image/png' });
      }

      const radius = sc.radius ?? 6;
      const html = buildSceneHtml(sc, css, mascotUrl, fullUrl, zoomUrl, geom, radius);
      const htmlRoute = `/scene-${id}.html`;
      routes.set(htmlRoute, { body: Buffer.from(html), mime: 'text/html; charset=utf-8' });

      prepared.push({
        index: k,
        id,
        input: sc,
        cues: syn.cues,
        audioPath: syn.audioPath,
        durationSec: L,
        leadSec,
        nFrames,
        geom,
        from,
        radius,
        htmlUrl: htmlRoute,
      });
    }

    assetServer = await startAssetServer(routes);

    // 4. Split scenes into contiguous raw YUV frame chunks and render across all workers in parallel.
    const totalFrames = prepared.reduce((sum, s) => sum + s.nFrames, 0);
    const targetChunks = Math.max(prepared.length, workers);
    const frameBytes = (outW * outH * 3) / 2;
    const chunks: RenderChunk[] = [];
    const sceneChunkFiles: string[][] = prepared.map(() => []);

    for (const sc of prepared) {
      const ideal = Math.max(1, Math.round((sc.nFrames / totalFrames) * targetChunks));
      const count = Math.max(1, Math.min(ideal, Math.floor(sc.nFrames / MIN_CHUNK_FRAMES) || 1));
      for (let c = 0; c < count; c++) {
        const startFrame = Math.floor((c * sc.nFrames) / count);
        const endFrame = Math.floor(((c + 1) * sc.nFrames) / count);
        if (endFrame <= startFrame) continue;
        const outPath = path.join(outDir, `v${sc.id}_c${String(c).padStart(2, '0')}.yuv`);
        try { fs.unlinkSync(outPath); } catch {}
        tempChunkFiles.push(outPath);
        sceneChunkFiles[sc.index].push(outPath);
        chunks.push({ sceneIndex: sc.index, chunkIndex: c, startFrame, endFrame, outPath });
      }
    }

    const renderT0 = performance.now();
    const pages = await Promise.all(
      Array.from({ length: Math.min(workers, chunks.length) }, async () => {
        const p = await pyro.page();
        await p.send('Emulation.setDeviceMetricsOverride', {
          width: W,
          height: H,
          deviceScaleFactor: DSF,
          mobile: false,
        });
        return p;
      }),
    );

    let nextChunkIdx = 0;
    let uniqueFrames = 0;
    try {
      await Promise.all(
        pages.map(async (page) => {
          let loadedSceneIdx = -1;
          for (;;) {
            const idx = nextChunkIdx++;
            if (idx >= chunks.length) break;
            const chunk = chunks[idx];
            const sc = prepared[chunk.sceneIndex];
            if (loadedSceneIdx !== sc.index) {
              await page.run([goto(`${assetServer!.url}${sc.htmlUrl}`)]);
              loadedSceneIdx = sc.index;
            }

            const L = sc.nFrames / fps;
            const isCard = Boolean(sc.input.card);
            let lastKey = '';
            for (let f = chunk.startFrame; f < chunk.endFrame; f++) {
              const t = f / fps;
              const ta = t - sc.leadSec;
              let ci = sc.cues.findIndex((_, i) => ta < (sc.cues[i + 1] ? sc.cues[i + 1].start : Infinity));
              if (ta < 0) ci = 0;
              const cue = sc.cues[Math.max(0, ci)] ?? { start: 0, end: L, text: sc.input.text };
              const nextCue = sc.cues[ci + 1];
              const capOp = Math.min(
                clamp((ta - cue.start + 0.25) / 0.25),
                nextCue ? clamp((nextCue.start - ta) / 0.2) : 1,
                span(t, isCard ? 0.4 : 0.3, isCard ? 1.0 : 0.9),
              );
              const visual = isCard
                ? [span(t, 0, 1.2), t / L]
                : computeShotFrame(sc.geom!, sc.from, t, L, stageW, stageH, DSF, drift);

              const vRounded = visual.map((x) => Math.round(x * 1e4) / 1e4);
              const capRounded = Math.round(capOp * 1e4) / 1e4;
              const frameKey = JSON.stringify([vRounded, cue.text, capRounded]);

              if (frameKey === lastKey) {
                duplicateLastFrame(chunk.outPath, frameBytes);
                continue;
              }
              lastKey = frameKey;
              uniqueFrames++;

              await page.run([
                evaluate(`window.__step(${isCard},${JSON.stringify(visual)},${JSON.stringify(cue.text)},${capOp})`),
              ]);
              await page.captureFrame({ format: 'yuv420p', path: chunk.outPath });
            }
          }
        }),
      );
    } finally {
      for (const p of pages) p.close();
    }

    const renderSec = (performance.now() - renderT0) / 1000;
    log(`Rendered ${uniqueFrames}/${totalFrames} unique ${outW}x${outH} frames across ${workers} worker(s) (${chunks.length} chunk(s)) in ${renderSec.toFixed(2)}s (${((renderSec * 1000) / totalFrames).toFixed(1)} ms/frame)`);

    // 5. Native Rust H.264 + Opus MP4 encode & mux (`pyro mux-mp4`, zero ffmpeg).
    const muxT0 = performance.now();
    const baseXfade = Math.max(0, Math.round(XF * fps));
    const xfadeBetween = (k: number) => {
      if (k + 1 >= prepared.length || baseXfade === 0) return 0;
      const cap = Math.max(0, Math.min(prepared[k].nFrames, prepared[k + 1].nFrames) - 1);
      return Math.min(baseXfade, cap);
    };
    const starts = [0];
    for (let k = 1; k < prepared.length; k++) {
      starts.push(starts[k - 1] + prepared[k - 1].nFrames / fps - xfadeBetween(k - 1) / fps);
    }
    const totalDur = starts[prepared.length - 1] + prepared[prepared.length - 1].nFrames / fps;

    const bitrate = Math.min(14_000_000, Math.max(1_200_000, Math.round(outW * outH * 1.3)));
    const outputPath = opts.out ? path.resolve(opts.out) : path.join(workDir, `${name}.mp4`);
    fs.mkdirSync(path.dirname(outputPath), { recursive: true });
    const muxManifestPath = path.join(outDir, 'mux.json');
    fs.writeFileSync(
      muxManifestPath,
      JSON.stringify({
        width: outW,
        height: outH,
        fps,
        bitrate,
        xfadeSec: XF,
        fadeInSec: 0.6,
        fadeOutSec: 0.8,
        output: outputPath,
        scenes: prepared.map((sc) => ({
          frames: sc.nFrames,
          chunks: sceneChunkFiles[sc.index],
          audio: sc.audioPath,
          leadSec: sc.leadSec,
        })),
      }),
    );

    execFileSync(pyroBin, ['mux-mp4', muxManifestPath], { stdio: ['ignore', 'inherit', 'inherit'] });

    const chapterNames = prepared.map((sc) =>
      sc.input.card ? 'Intro' : (sc.input.step ?? `Scene ${sc.input.shot ?? sc.index + 1}`).replace(' · ', '. '),
    );
    const chapters: ChapterInfo[] = chapterNames
      .map((chapTitle, k) => ({ startMs: Math.round(starts[k] * 1000), title: chapTitle }))
      .filter((c, k) => k === 0 || c.title !== chapterNames[k - 1]);

    const muxSec = (performance.now() - muxT0) / 1000;
    log(`Encoded & muxed MP4 natively in ${muxSec.toFixed(2)}s`);
    const totalSec = (performance.now() - totalT0) / 1000;

    return {
      outputPath,
      durationSec: totalDur,
      totalFrames,
      chapters,
      timings: { ttsSec, captureSec, renderSec, muxSec, totalSec },
    };
  } finally {
    await assetServer?.close();
    pyro.close();
    for (const f of tempChunkFiles) {
      try { fs.unlinkSync(f); } catch {}
    }
  }
}
