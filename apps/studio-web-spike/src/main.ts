import { decodeMessage, parseHeader, type Decoded } from "./decode";
import { Painter, type PaintMode } from "./paint";

type Json = Record<string, any>;
export interface Rec {
  frame: number; seq: number; tag: number; tArrive: number; tDecoded: number; tPainted: number; tRaf: number;
  bytes: number; tiles: number; area: number; full: boolean; causeUs: number; recvToSinkUs: number; encodeUs: number; decodeMs: number; paintMs: number; inFlight: number;
}

const painter = new Painter(document.getElementById("stage")!);
const overlay = document.createElement("canvas");
overlay.style.cssText = "position:absolute;left:0;top:0;pointer-events:none";
document.getElementById("stage")!.appendChild(overlay);

let ws: WebSocket;
let nextReq = 1;
const waiters = new Map<number, (m: Json) => void>();
const handlers: ((m: Json) => void)[] = [];
let worker: Worker | undefined;
let decodeMode: "main" | "worker" = "main";
const workerWaiters = new Map<number, (d: Decoded) => void>();
let nextWork = 1;
let recording: Rec[] | null = null;
const frames = new Map<number, { w: number; h: number; cssW: number; cssH: number; dpr: number }>();
// Main-thread time spent in our handlers (decode on main + paint + parse), for "busy per frame".
let busyMs = 0;
let rafSeen = new Map<number, ((t: number) => void)[]>();
let maxQueue = 0;
let messagesInFlight = 0;

function send(o: Json) { ws.send(JSON.stringify(o)); }
function ask(o: Json): Promise<Json> {
  const reqId = nextReq++;
  return new Promise((res, rej) => {
    waiters.set(reqId, (m) => (m.type === "error" ? rej(new Error(m.message)) : res(m)));
    send({ ...o, reqId });
    setTimeout(() => { if (waiters.delete(reqId)) rej(new Error("timeout " + o.type)); }, 20000);
  });
}

function decodeWorker(buf: ArrayBuffer): Promise<Decoded> {
  worker ??= new Worker("worker.js");
  if (!worker.onmessage) worker.onmessage = (e) => { workerWaiters.get(e.data.id)?.(e.data.d); workerWaiters.delete(e.data.id); };
  const id = nextWork++;
  return new Promise((res) => { workerWaiters.set(id, res); worker!.postMessage({ id, buf }, [buf]); });
}

// Messages of a frame are decoded and painted in order: one chain per frame.
const chains = new Map<number, Promise<void>>();

function onBinary(buf: ArrayBuffer) {
  const tArrive = performance.now();
  const hdr = parseHeader(buf);
  messagesInFlight++;
  maxQueue = Math.max(maxQueue, messagesInFlight);
  const prev = chains.get(hdr.frame) ?? Promise.resolve();
  const next = prev.then(async () => {
    let busy0 = performance.now();
    const bytes = buf.byteLength;
    let d: Decoded;
    if (decodeMode === "worker") { busyMs += performance.now() - busy0; d = await decodeWorker(buf); busy0 = performance.now(); }
    else d = await decodeMessage(buf);
    const tDecoded = performance.now();
    painter.paint(hdr.frame, d.tiles);
    await painter.settle();
    const tPainted = performance.now();
    send({ type: "ack", frame: hdr.frame, seq: hdr.seq });
    busyMs += tPainted - busy0 - (decodeMode === "worker" ? 0 : 0);
    messagesInFlight--;
    const area = d.tiles.reduce((a, t) => a + t.w * t.h, 0);
    const rec: Rec = { frame: hdr.frame, seq: hdr.seq, tag: hdr.tag, tArrive, tDecoded, tPainted, tRaf: 0, bytes, tiles: d.tiles.length, area, full: (hdr.flags & 1) === 1, causeUs: hdr.causeUs, recvToSinkUs: hdr.recvToSinkUs, encodeUs: hdr.encodeUs, decodeMs: decodeMode === "worker" ? d.tDecodeMs : tDecoded - tArrive, paintMs: tPainted - tDecoded, inFlight: messagesInFlight };
    recording?.push(rec);
    requestAnimationFrame((t) => { rec.tRaf = performance.now(); for (const cb of rafSeen.get(rec.frame) ?? []) cb(rec.tRaf); });
    for (const h of handlers) h({ type: "_pixels", rec });
  });
  chains.set(hdr.frame, next.catch((e) => console.error(e)));
}

function connect(port: number, token: string, opts: Json = {}): Promise<Json> {
  return new Promise((res, rej) => {
    ws = new WebSocket(`ws://127.0.0.1:${port}/ws?token=${token}`);
    ws.binaryType = "arraybuffer";
    ws.onmessage = (e) => {
      if (typeof e.data !== "string") return onBinary(e.data as ArrayBuffer);
      const m = JSON.parse(e.data) as Json;
      if (m.reqId !== undefined && waiters.has(m.reqId)) { const w = waiters.get(m.reqId)!; waiters.delete(m.reqId); w(m); }
      for (const h of handlers) h(m);
    };
    ws.onerror = () => rej(new Error("ws error"));
    ws.onopen = () => ask({ type: "hello", ...opts }).then(res, rej);
  });
}

async function openFrame(url: string, cssW: number, cssH: number, dpr: number) {
  const m = await ask({ type: "openFrame", url, width: cssW, height: cssH, dpr });
  const s = { w: m.width as number, h: m.height as number, cssW, cssH, dpr };
  frames.set(m.frame, s);
  painter.addFrame({ frame: m.frame, ...s });
  return m;
}

async function closeAll() {
  for (const f of [...frames.keys()]) { await ask({ type: "closeFrame", frame: f }); painter.removeFrame(f); frames.delete(f); }
  chains.clear();
}

function pct(a: number[], p: number) { const s = [...a].sort((x, y) => x - y); return s.length ? s[Math.min(s.length - 1, Math.floor((s.length * p) / 100))] : NaN; }
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Waits for a pixel message with `tag` on each of `ids`, presented (rAF after paint). */
function waitTag(tag: number, ids: number[], timeoutMs = 3000): Promise<Rec[]> {
  return new Promise((res, rej) => {
    const got = new Map<number, Rec>();
    const to = setTimeout(() => { handlers.splice(handlers.indexOf(h), 1); rej(new Error(`tag ${tag}: got ${got.size}/${ids.length}`)); }, timeoutMs);
    const h = (m: Json) => {
      if (m.type !== "_pixels" || m.rec.tag !== tag || !ids.includes(m.rec.frame) || got.has(m.rec.frame)) return;
      const rec = m.rec as Rec;
      got.set(rec.frame, rec);
      // rAF callback sets tRaf; wait for it.
      requestAnimationFrame(() => requestAnimationFrame(() => {
        if (got.size === ids.length && [...got.values()].every((r) => r.tRaf)) { clearTimeout(to); handlers.splice(handlers.indexOf(h), 1); res([...got.values()]); }
      }));
    };
    handlers.push(h);
  });
}

async function measureEdits(o: { n: number; targetPath: number[]; property: string; values: string[]; ids?: number[] }) {
  const ids = o.ids ?? [...frames.keys()];
  const loc = await ask({ type: "locate", frame: ids[0], path: o.targetPath });
  const out: Json[] = [];
  for (let i = 0; i < o.n + 5; i++) {
    const tag = 1000 + i;
    const wait = waitTag(tag, ids, 4000);
    const t0 = performance.now();
    send({ type: "edit", id: tag, intents: [{ type: "set_style", target: loc.target, property: o.property, value: o.values[i % o.values.length] }] });
    let recs: Rec[];
    try { recs = await wait; } catch (e) { out.push({ error: String(e) }); continue; }
    if (i >= 5) {
      const worst = recs.reduce((a, b) => (b.tRaf > a.tRaf ? b : a));
      const pa = recs.reduce((a, b) => (b.tPainted > a.tPainted ? b : a));
      out.push({
        presentedMs: worst.tRaf - t0, paintedMs: pa.tPainted - t0,
        // Breakdown of the frame that finished painting last.
        daemonMs: pa.recvToSinkUs / 1000, engineCauseMs: pa.causeUs / 1000, encodeMs: pa.encodeUs / 1000,
        transitMs: pa.tArrive - t0 - pa.recvToSinkUs / 1000 - pa.encodeUs / 1000,
        decodeMs: pa.decodeMs, paintMs: pa.paintMs, presentMs: worst.tRaf - pa.tPainted,
        bytes: recs.reduce((a, r) => a + r.bytes, 0), area: recs.reduce((a, r) => a + r.area, 0), tiles: recs.length, full: recs.some((r) => r.full),
      });
    }
    await sleep(40);
  }
  return out;
}

async function measureHover(o: { frame: number; points: [number, number][]; n: number }) {
  const f = frames.get(o.frame)!;
  overlay.width = f.cssW; overlay.height = f.cssH;
  const ctx = overlay.getContext("2d")!;
  const out: Json[] = [];
  for (let i = 0; i < o.n; i++) {
    const [x, y] = o.points[i % o.points.length];
    const t0 = performance.now();
    const m = await ask({ type: "hitTest", frame: o.frame, x, y });
    const tReply = performance.now();
    ctx.clearRect(0, 0, overlay.width, overlay.height);
    if (m.hit) { const r = m.hit.rect; ctx.strokeStyle = "#0af"; ctx.lineWidth = 2; ctx.strokeRect(r[0], r[1], r[2], r[3]); }
    const tDrawn = performance.now();
    await new Promise((r) => requestAnimationFrame(() => r(0)));
    const tRaf = performance.now();
    out.push({ replyMs: tReply - t0, drawnMs: tDrawn - t0, presentedMs: tRaf - t0, serverMs: m.us / 1000 });
    await sleep(20);
  }
  ctx.clearRect(0, 0, overlay.width, overlay.height);
  return out;
}

/** Runs `driver` for `seconds` with recording on: achieved fps per frame, queue depth, main-thread busy time. */
async function measureSustained(o: { seconds: number; driver?: "none" | "wheel"; frame?: number }) {
  recording = [];
  busyMs = 0; maxQueue = 0;
  const base = await ask({ type: "stats" });
  const t0 = performance.now();
  let longest = 0, ticks = 0, last = t0;
  const timer = setInterval(() => { const n = performance.now(); longest = Math.max(longest, n - last - 4); last = n; ticks++; }, 4);
  const frameTimes: number[] = [];
  let lastRaf = t0;
  let running = true;
  const rafLoop = (t: number) => { frameTimes.push(t - lastRaf); lastRaf = t; if (running) requestAnimationFrame(rafLoop); };
  requestAnimationFrame(rafLoop);
  let wheelTimer: number | undefined;
  if (o.driver === "wheel") { let k = 0; wheelTimer = window.setInterval(() => { send({ type: "input", frame: o.frame, kind: "wheel", x: 100, y: 100, dx: 0, dy: k++ % 2 ? -40 : 40 }); }, 16); }
  await sleep(o.seconds * 1000);
  running = false;
  clearInterval(timer);
  if (wheelTimer) clearInterval(wheelTimer);
  const dt = (performance.now() - t0) / 1000;
  await sleep(300);
  const st = await ask({ type: "stats" });
  const recs = recording; recording = null;
  const perFrame: Json = {};
  for (const r of recs) { const p = (perFrame[r.frame] ??= { msgs: 0, bytes: 0 }); p.msgs++; p.bytes += r.bytes; }
  const sf: Json = {};
  for (const fr of st.frames) { const b = base.frames.find((x: Json) => x.frame === fr.frame); sf[fr.frame] = { sent: fr.sent - (b?.sent ?? 0), coalesced: fr.coalesced - (b?.coalesced ?? 0), maxUnacked: fr.maxUnacked }; }
  for (const k of Object.keys(perFrame)) perFrame[k].fps = perFrame[k].msgs / dt;
  const lat = recs.map((r) => r.tPainted - r.tArrive);
  return {
    seconds: dt, perFrame, server: sf, msgs: recs.length, mainBusyPerMsgMs: busyMs / Math.max(1, recs.length), mainBusyPct: (busyMs / (dt * 1000)) * 100,
    maxClientQueue: maxQueue, maxMainBlockMs: longest, rafP50: pct(frameTimes, 50), rafP95: pct(frameTimes, 95), rafMax: Math.max(...frameTimes),
    arriveToPaintedP50: pct(lat, 50), arriveToPaintedP95: pct(lat, 95), bytesPerSec: recs.reduce((a, r) => a + r.bytes, 0) / dt, avgTileArea: recs.reduce((a, r) => a + r.area, 0) / Math.max(1, recs.length),
    serverWriteMaxMs: st.maxWriteUs / 1000, serverEncodeAvgMs: st.encodeUs / Math.max(1, st.msgs) / 1000,
  };
}

/** Pan/zoom of the 3-frame WebGL board: no daemon round trip. */
async function measurePanZoom(o: { seconds: number }) {
  const times: number[] = [], cpu: number[] = [];
  const t0 = performance.now();
  let last = t0;
  await new Promise<void>((done) => {
    const step = (t: number) => {
      const k = (t - t0) / 1000;
      painter.view.x = Math.sin(k * 2) * 200; painter.view.y = Math.cos(k * 1.3) * 100;
      painter.view.zoom = 0.7 + 0.3 * Math.sin(k * 1.7);
      const c0 = performance.now();
      painter.drawGl();
      if (painter.sync) painter.gl!.finish();
      cpu.push(performance.now() - c0);
      times.push(t - last); last = t;
      if (t - t0 < o.seconds * 1000) requestAnimationFrame(step); else done();
    };
    requestAnimationFrame(step);
  });
  times.shift();
  painter.view = { x: 0, y: 0, zoom: 0.7 };
  painter.drawGl();
  return { frames: times.length, frameP50: pct(times, 50), frameP95: pct(times, 95), frameMax: Math.max(...times), drawFinishP50: pct(cpu, 50), drawFinishP95: pct(cpu, 95), drawFinishMax: Math.max(...cpu) };
}

(window as any).spike = {
  connect, openFrame, closeAll, ask, send, measureEdits, measureHover, measureSustained, measurePanZoom,
  setPaint(m: PaintMode) { painter.setMode(m); },
  setSync(b: boolean) { painter.sync = b; },
  setDecode(m: "main" | "worker") { decodeMode = m; },
  glRenderer() { return painter.renderer; },
  async config(o: Json) { return ask({ type: "config", ...o }); },
  frames: () => [...frames.entries()],
  canvasPng: (frame: number) => painter.canvases.get(frame)?.c.toDataURL("image/png"),
  glPng: () => { painter.drawGl(); return painter.glCanvas?.toDataURL("image/png"); },
};
document.getElementById("status")!.textContent = "ready";
