// Headless measurement of studio-daemon -> browser canvas. `bun harness/run.ts` (after `bun run build`).
// env: SPIKE_GL=gpu|swiftshader  N=samples (200)  QUICK=1 (fewer cells)  CONFIGS="raw/gl/main,rle/gl/worker"  SKIP="matrix,edits,hover,sustained,panzoom"
import { chromium } from "playwright-core";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdirSync, writeFileSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { createServer } from "node:net";

const ROOT = resolve(import.meta.dir, "../../..");
const DIST = resolve(import.meta.dir, "../dist");
const GL = process.env.SPIKE_GL ?? "gpu";
const N = Number(process.env.N ?? 200);
const SKIP = (process.env.SKIP ?? "").split(",");
const CHROME = process.env.CHROME ?? `${homedir()}/Library/Caches/ms-playwright/chromium-1217/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing`;
const OUT = process.env.OUT ?? `/tmp/spike-results-${GL}.json`;
const SHOTS = `/tmp/spike-shots-${GL}`;
mkdirSync(SHOTS, { recursive: true });

const freePort = () => new Promise<number>((res) => { const s = createServer(); s.listen(0, "127.0.0.1", () => { const p = (s.address() as any).port; s.close(() => res(p)); }); });
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const procs: ChildProcess[] = [];
function pct(a: number[], p: number) { const s = a.filter((x) => Number.isFinite(x)).sort((x, y) => x - y); return s.length ? s[Math.min(s.length - 1, Math.floor((s.length * p) / 100))] : NaN; }
const stat = (a: number[]) => ({ n: a.length, p50: +pct(a, 50).toFixed(2), p95: +pct(a, 95).toFixed(2), max: +Math.max(...a).toFixed(2) });
const results: Record<string, any> = { gl: GL, n: N, when: new Date().toISOString() };

async function cleanup() {
  for (const p of procs) { try { process.kill(-p.pid!, "SIGTERM"); } catch {} try { p.kill("SIGKILL"); } catch {} }
}
process.on("uncaughtException", async (e) => { console.error(e); await cleanup(); process.exit(1); });
process.on("SIGINT", async () => { await cleanup(); process.exit(1); });

// 1. fixture dev server (the prototype app --selftest uses), 2. daemon, 3. static server for the client.
const devPort = await freePort();
const dev = spawn("bunx", ["--bun", "vite", "--port", String(devPort), "--strictPort", "--host", "127.0.0.1"], { cwd: join(ROOT, "apps/studio"), stdio: "ignore", detached: true });
procs.push(dev);
for (let i = 0; i < 100; i++) { try { if ((await fetch(`http://127.0.0.1:${devPort}/`)).ok) break; } catch {} await sleep(300); }
const dataDir = mkdtempSync(join(tmpdir(), "spike-daemon-"));
const daemonPort = await freePort();
const daemon = spawn(join(ROOT, "target/test-fast/studio-daemon"), ["--port", String(daemonPort), "--data-dir", dataDir], { stdio: "ignore", detached: true });
procs.push(daemon);
let token = "";
for (let i = 0; i < 100 && !token; i++) { await sleep(200); try { token = JSON.parse(readFileSync(join(dataDir, "daemon.json"), "utf8")).token; } catch {} }
if (!token) { await cleanup(); throw new Error("daemon did not start"); }
const staticPort = await freePort();
const server = Bun.serve({
  hostname: "127.0.0.1", port: staticPort,
  fetch(req) {
    const p = new URL(req.url).pathname;
    if (p === "/anim.html") return new Response(Bun.file(resolve(import.meta.dir, "anim.html")));
    const f = p === "/" ? "index.html" : p.slice(1);
    const file = f === "index.html" ? Bun.file(resolve(import.meta.dir, "../index.html")) : Bun.file(join(DIST, f));
    return new Response(file);
  },
});
const FIXTURE = `http://127.0.0.1:${devPort}/`;
const ANIM = `http://127.0.0.1:${staticPort}/anim.html`;
const STILL = `${ANIM}?still`;

const args = ["--headless=new", "--disable-renderer-backgrounding", "--disable-background-timer-throttling", "--disable-backgrounding-occluded-windows", "--no-first-run", "--ignore-gpu-blocklist", "--enable-gpu-rasterization", "--enable-zero-copy"];
if (GL === "swiftshader") args.push("--use-angle=swiftshader", "--enable-unsafe-swiftshader");
else args.push("--use-angle=metal");
const browser = await chromium.launch({ executablePath: CHROME, headless: false, args, ignoreDefaultArgs: ["--headless"] });
results.chrome = browser.version();

async function newPage(dpr: number) {
  const ctx = await browser.newContext({ viewport: { width: 2000, height: 1100 }, deviceScaleFactor: dpr });
  const page = await ctx.newPage();
  page.on("console", (m) => { if (m.type() === "error") console.error("[page]", m.text()); });
  page.on("pageerror", (e) => console.error("[pageerror]", e.message));
  await page.goto(`http://127.0.0.1:${staticPort}/`);
  await page.waitForFunction(() => (window as any).spike);
  await page.evaluate(([p, t]) => (window as any).spike.connect(p, t), [daemonPort, token] as const);
  return { ctx, page };
}
const ev = <T>(page: any, fn: string, arg?: any): Promise<T> => page.evaluate(`(async()=>{const s=window.spike;return await (${fn})(s,${JSON.stringify(arg ?? null)})})()`);

const VIEWPORTS: [number, number][] = [[390, 844], [768, 1024], [1280, 900]];

async function setup(page: any, cfg: string, dpr: number, nFrames: number, url = FIXTURE, sizes = VIEWPORTS) {
  const [enc, paint, dec] = cfg.split("/");
  await ev(page, `async (s,a)=>{await s.closeAll(); await s.config({encoding:a.enc,maxUnacked:a.mu||2,tile:0}); s.setPaint(a.paint); s.setDecode(a.dec); s.setSync(true);}`, { enc, paint, dec, mu: Number(process.env.MAXUNACKED ?? 2) });
  const ids: number[] = [];
  for (const [w, h] of sizes.slice(0, nFrames)) {
    const m: any = await ev(page, `async (s,a)=>s.openFrame(a.url,a.w,a.h,a.dpr)`, { url, w, h, dpr });
    ids.push(m.frame);
  }
  await sleep(2500); // load + first frames
  return ids;
}

// Pick the elements to edit: a small leaf and a wrapper whose background repaints most of the frame.
async function pickTargets(page: any, id: number, w: number, h: number) {
  const hits: any[] = [];
  for (let gx = 0; gx < 12; gx++) for (let gy = 0; gy < 12; gy++) {
    const m: any = await ev(page, `async (s,a)=>s.ask({type:"hitTest",frame:a.id,x:a.x,y:a.y})`, { id, x: Math.round(((gx + 0.5) * w) / 12), y: Math.round(((gy + 0.5) * h) / 12) });
    if (m.hit) hits.push(m.hit);
  }
  const area = (r: number[]) => r[2] * r[3];
  const small = hits.filter((x) => area(x.rect) >= 400 && area(x.rect) <= 0.02 * w * h && x.rect[0] >= 0 && x.rect[1] >= 0 && x.rect[0] + x.rect[2] <= w && x.rect[1] + x.rect[3] <= h).sort((a, b) => area(b.rect) - area(a.rect))[0];
  const deepest = hits.sort((a, b) => b.path.length - a.path.length)[0];
  return { small, deepestPath: deepest?.path ?? [1], hits };
}

// A small element whose edit really repaints only a dirty tile in every frame.
async function smallTarget(page: any, ids: number[], hits: any[], w: number, h: number) {
  const f: any[] = await ev(page, `async (s)=>s.frames()`);
  const total = ids.reduce((a, id) => { const fr = f.find((x) => x[0] === id)[1]; return a + fr.w * fr.h; }, 0);
  const area = (r: number[]) => r[2] * r[3];
  const seen = new Set<string>();
  const cands = hits.filter((x) => area(x.rect) >= 300 && area(x.rect) <= 0.02 * w * h).sort((a, b) => area(b.rect) - area(a.rect));
  for (const c of cands) {
    const k = c.path.join(".");
    if (seen.has(k)) continue;
    seen.add(k);
    const r: any[] = await ev(page, `async (s,a)=>s.measureEdits({n:3,targetPath:a.path,property:"background-color",values:["rgb(255, 0, 80)","rgb(0, 160, 255)"],ids:a.ids})`, { path: c.path, ids });
    const ok = r.filter((x) => !x.error);
    if (ok.length >= 2 && ok.every((x) => !x.full && x.area < 0.05 * total)) return c.path as number[];
  }
  return cands[0]?.path ?? [1];
}

async function bigTarget(page: any, ids: number[], deepest: number[]) {
  for (let len = 1; len <= Math.min(deepest.length, 6); len++) {
    const path = deepest.slice(0, len);
    for (const [prop, vals] of [["background-color", ["rgb(250, 235, 215)", "rgb(215, 235, 250)"]], ["opacity", ["0.85", "1"]]] as const) {
      const r: any[] = await ev(page, `async (s,a)=>s.measureEdits({n:2,targetPath:a.path,property:a.prop,values:a.vals,ids:a.ids})`, { path, prop, vals, ids: [ids[0]] });
      const f: any[] = await ev(page, `async (s)=>s.frames()`);
      const fr = f.find((x) => x[0] === ids[0])[1];
      const ok = r.filter((x) => !x.error);
      if (ok.length && ok.every((x) => x.area >= 0.7 * fr.w * fr.h)) return { path, prop, vals };
    }
  }
  return { path: [1], prop: "background-color", vals: ["rgb(250, 235, 215)", "rgb(215, 235, 250)"] };
}

if (process.env.PROBE === "anim") {
  const { page } = await newPage(1);
  for (const [name, url, driver] of [["anim", ANIM, "none"], ["scroll", STILL, "wheel"]] as const) {
    const ids = await setup(page, "raw/gl/main", 1, 1, url, [[800, 600]]);
    const r: any = await ev(page, `async (s,a)=>s.measureSustained(a)`, { seconds: 3, driver, frame: ids[0] });
    console.log("probe-anim", name, JSON.stringify({ msgs: r.msgs, server: r.server, perFrame: r.perFrame }));
  }
  await cleanup(); process.exit(0);
}
if (process.env.PROBE) {
  const { page } = await newPage(1);
  const ids = await setup(page, "raw/gl/main", 1, 1, FIXTURE, [[1280, 900]]);
  const t = await pickTargets(page, ids[0], 1280, 900);
  const seen = new Set<string>();
  for (const h of t.hits) {
    const k = h.path.join(".");
    if (seen.has(k) || seen.size > 14) continue;
    seen.add(k);
    const r: any[] = await ev(page, `async (s,a)=>s.measureEdits({n:3,targetPath:a.path,property:"background-color",values:["rgb(255, 0, 80)","rgb(0, 160, 255)"],ids:a.ids})`, { path: h.path, ids });
    console.log("probe", h.tag, JSON.stringify(h.classes).slice(0, 50), h.rect.map(Math.round).join(","), r.map((x) => (x.error ? "ERR" : (x.full ? "F" : "t") + Math.round((100 * x.area) / (1280 * 900)) + "%/" + x.painted?.toFixed?.(0))).join(" "));
  }
  await cleanup(); process.exit(0);
}
const DPRS = process.env.QUICK ? [2] : [1, 2];
const CONFIGS = (process.env.CONFIGS ?? "raw/gl/main,rle/gl/main,raw/put/main").split(",");
let page1: any;
try {
  // ---- A. every encoding x paint path x decode place at 2560x1800 (one frame, whole-frame repaint)
  if (!SKIP.includes("matrix")) {
    const { ctx, page } = await newPage(1);
    results.matrix = {};
    for (const enc of ["raw", "rle", "deflate", "png"]) for (const paint of ["put", "bitmap", "gl"]) for (const dec of enc === "raw" ? ["main"] : ["main", "worker"]) {
      const cfg = `${enc}/${paint}/${dec}`;
      const ids = await setup(page, cfg, 1, 1, FIXTURE, [[2560, 1800]]);
      const t = await pickTargets(page, ids[0], 2560, 1800);
      const big = await bigTarget(page, ids, t.deepestPath);
      const r: any[] = await ev(page, `async (s,a)=>s.measureEdits({n:a.n,targetPath:a.path,property:a.prop,values:a.vals,ids:a.ids})`, { n: 25, path: big.path, prop: big.prop, vals: big.vals, ids });
      const ok = r.filter((x) => !x.error);
      results.matrix[cfg] = { errors: r.length - ok.length, bytes: stat(ok.map((x) => x.bytes)), encodeMs: stat(ok.map((x) => x.encodeMs)), decodeMs: stat(ok.map((x) => x.decodeMs)), paintMs: stat(ok.map((x) => x.paintMs)), paintedMs: stat(ok.map((x) => x.paintedMs)), presentedMs: stat(ok.map((x) => x.presentedMs)), area: stat(ok.map((x) => x.area)), target: big.path.join(".") + " " + big.prop };
      console.log("matrix", cfg, JSON.stringify({ bytes: results.matrix[cfg].bytes.p50, enc: results.matrix[cfg].encodeMs.p50, dec: results.matrix[cfg].decodeMs.p50, paint: results.matrix[cfg].paintMs.p50, painted: results.matrix[cfg].paintedMs.p50, err: results.matrix[cfg].errors }));
    }
    await ev(page, `async (s)=>s.closeAll()`);
    await ctx.close();
  }

  // ---- B. edit -> pixels
  results.edits = {};
  for (const dpr of DPRS) {
    const { ctx, page } = await newPage(dpr);
    page1 = page;
    if (!SKIP.includes("edits")) for (const cfg of CONFIGS) {
      for (const nFrames of [1, 3]) {
        const ids = await setup(page, cfg, dpr, nFrames);
        if (cfg === CONFIGS[0] && nFrames === 3) {
          // Screenshots to check correctness.
          await page.screenshot({ path: `${SHOTS}/board-${cfg.replace(/\//g, "_")}-dpr${dpr}.png` });
          if (cfg.includes("/put/")) for (const id of ids) { const url: string = await ev(page, `async (s,a)=>s.canvasPng(a)`, id); writeFileSync(`${SHOTS}/frame${id}-dpr${dpr}.png`, Buffer.from(url.split(",")[1], "base64")); }
        }
        const t = await pickTargets(page, ids[0], 390, 844);
        const big = await bigTarget(page, ids, t.deepestPath);
        const smallT = { path: await smallTarget(page, ids, t.hits, 390, 844), prop: "background-color", vals: ["rgb(255, 0, 80)", "rgb(0, 160, 255)"] };
        for (const [kind, tg] of [["small", smallT], ["big", big]] as const) {
          const r: any[] = await ev(page, `async (s,a)=>s.measureEdits({n:a.n,targetPath:a.path,property:a.prop,values:a.vals,ids:a.ids})`, { n: N, path: tg.path, prop: (tg as any).prop, vals: (tg as any).vals, ids });
          const ok = r.filter((x) => !x.error);
          const key = `${cfg} dpr${dpr} frames${nFrames} ${kind}`;
          results.edits[key] = { errors: r.length - ok.length, target: tg.path.join("."), presented: stat(ok.map((x) => x.presentedMs)), painted: stat(ok.map((x) => x.paintedMs)), daemon: stat(ok.map((x) => x.daemonMs)), engineCause: stat(ok.map((x) => x.engineCauseMs)), encode: stat(ok.map((x) => x.encodeMs)), transit: stat(ok.map((x) => x.transitMs)), decode: stat(ok.map((x) => x.decodeMs)), paint: stat(ok.map((x) => x.paintMs)), present: stat(ok.map((x) => x.presentMs)), bytes: stat(ok.map((x) => x.bytes)), area: stat(ok.map((x) => x.area)), full: ok.filter((x) => x.full).length };
          console.log("edit", key, JSON.stringify({ presented: results.edits[key].presented, painted: results.edits[key].painted, err: results.edits[key].errors }));
        }
      }
    }
    // ---- C. hover
    if (!SKIP.includes("hover")) {
      const ids = await setup(page, "raw/gl/main", dpr, 1);
      const t = await pickTargets(page, ids[0], 390, 844);
      const pts = t.hits.slice(0, 40).map((h) => [Math.round(h.rect[0] + h.rect[2] / 2), Math.round(h.rect[1] + h.rect[3] / 2)]);
      const r: any[] = await ev(page, `async (s,a)=>s.measureHover(a)`, { frame: ids[0], points: pts, n: N });
      results.hover ??= {};
      results.hover[`dpr${dpr}`] = { reply: stat(r.map((x) => x.replyMs)), drawn: stat(r.map((x) => x.drawnMs)), presented: stat(r.map((x) => x.presentedMs)), server: stat(r.map((x) => x.serverMs)) };
      console.log("hover", dpr, JSON.stringify(results.hover[`dpr${dpr}`]));
    }
    // ---- D. sustained
    if (!SKIP.includes("sustained") && dpr === 2) {
      results.sustained = {};
      for (const cfg of ["raw/gl/main", "rle/gl/worker"]) for (const [name, url, nFrames, driver] of [["anim x1", ANIM, 1, "none"], ["anim x3", ANIM, 3, "none"], ["scroll x1", STILL, 1, "wheel"]] as const) {
        const ids = await setup(page, cfg, dpr, nFrames, url);
        const r: any = await ev(page, `async (s,a)=>s.measureSustained(a)`, { seconds: 10, driver, frame: ids[0] });
        results.sustained[`${cfg} ${name}`] = r;
        console.log("sustained", cfg, name, JSON.stringify({ fps: r.perFrame, srv: r.server, q: r.maxClientQueue, busy: r.mainBusyPct.toFixed(1), rafP95: r.rafP95, block: r.maxMainBlockMs }));
      }
    }
    // ---- E. pan / zoom (3 frames, WebGL, no daemon)
    if (!SKIP.includes("panzoom")) {
      await setup(page, "raw/gl/main", dpr, 3);
      results.glRenderer = await ev(page, `async (s)=>s.glRenderer()`);
      const r: any = await ev(page, `async (s)=>s.measurePanZoom({seconds:5})`);
      (results.panzoom ??= {})[`dpr${dpr}`] = r;
      console.log("panzoom", dpr, JSON.stringify(r));
    }
    await ev(page, `async (s)=>s.closeAll()`);
    await ctx.close();
  }
} finally {
  writeFileSync(OUT, JSON.stringify(results, null, 1));
  await browser.close().catch(() => {});
  server.stop(true);
  await cleanup();
  await sleep(500);
}
console.log("wrote", OUT);
process.exit(0);
