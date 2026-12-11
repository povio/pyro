// "Open a State from a fork": how long from asking for a State to its pixels, when the State is
// a fork-mode profile (a snapshot of the running app, derived from a base snapshot).
//
//   bun crates/pyro-studio/bench/fork-state.ts <pyro binary with fork support> [app url]
//
// The engine spike's in-process frames cannot fork (a fork copies the whole process), so this
// measures the engine as it forks today: `pyro serve --fork`, a State as a profile with `base`,
// a frame as a connection to that profile, pixels as raw RGBA over the connection.
import { Pyro, text, check } from '../../../packages/pyro/src/index.ts';

const [bin, url = 'http://127.0.0.1:5301/'] = process.argv.slice(2);
if (!bin) throw new Error('usage: fork-state.ts <pyro binary> [url]');
const N = Number(process.env.N ?? 30);

const sizes = [
  { name: 'phone', width: 390, height: 844, deviceScaleFactor: 2, mobile: true },
  { name: 'tablet', width: 820, height: 1180, deviceScaleFactor: 2, mobile: true },
  { name: 'desktop', width: 1280, height: 900, deviceScaleFactor: 2, mobile: false },
];

function stats(name: string, v: number[]) {
  v = [...v].sort((a, b) => a - b);
  const p = (q: number) => v[Math.round((v.length - 1) * q)];
  console.log(`${name.padEnd(52)} n=${String(v.length).padEnd(3)} p50 ${p(0.5).toFixed(1).padStart(7)} ms   p95 ${p(0.95).toFixed(1).padStart(7)} ms   max ${v[v.length - 1].toFixed(1).padStart(7)} ms`);
}

/** Opens `state` in a frame of `size`; ms to the page, and to its pixels at that size. */
async function open(pyro: Pyro, state: string, size: (typeof sizes)[number] | null) {
  const t = performance.now();
  const page = await pyro.page({ as: state });
  const ready = performance.now() - t;
  if (size) {
    const { name: _, ...metrics } = size;
    await (page as any).send('Emulation.setDeviceMetricsOverride', metrics);
  }
  const frame = await page.captureFrame({ format: 'rgba' });
  const pixels = performance.now() - t;
  // The same frame again: what the first one paid for a first layout and paint.
  const t2 = performance.now();
  const again = await page.captureFrame({ format: 'rgba' });
  const second = performance.now() - t2;
  const engine = [frame.ms, again.ms];
  const shape = `${frame.width}x${frame.height}`;
  await page[Symbol.asyncDispose]();
  return { ready, pixels, shape, second, engine };
}

let t = performance.now();
const pyro = await Pyro.launch({ bin, args: ['--fork', '--cdp-max-connections', '32'], stderr: 'ignore' });
console.log(`server up${' '.repeat(44)}${(performance.now() - t).toFixed(1)} ms`);

// The base State: the app as it boots, at the desktop size.
t = performance.now();
await pyro.profile('home', { url, viewport: { width: 1280, height: 900 } });
await pyro.warm('home', 30_000);
console.log(`base State materialized (app booted once)${' '.repeat(12)}${(performance.now() - t).toFixed(1)} ms`);

// A derived State: the base with one interaction on top (a project opened).
t = performance.now();
await pyro.profile('project', { base: 'home', url, setup: [text('Acme web').first().click(), check(text('Acme web').first()).visible()] });
console.log(`derived State materialized (fork of base + its steps)${' '.repeat(0)}${(performance.now() - t).toFixed(1)} ms`);

for (const state of ['home', 'project']) {
  // The first open of a State's template pays for its first fork.
  const first = await open(pyro, state, null);
  console.log(`\n${state}: first open ${first.pixels.toFixed(1)} ms (${first.shape})`);
  const same: Awaited<ReturnType<typeof open>>[] = [];
  for (let i = 0; i < N; i++) same.push(await open(pyro, state, null));
  stats(`  ${state}: open -> page, snapshot's size`, same.map((r) => r.ready));
  stats(`  ${state}: open -> pixels, snapshot's size (1x)`, same.map((r) => r.pixels));
  stats(`  ${state}:   the same frame captured again`, same.map((r) => r.second));
  console.log(`  ${state}:   engine's own time for the two captures: ${JSON.stringify(same[same.length - 1].engine)}`);
  for (const size of sizes) {
    const runs: { ready: number; pixels: number; shape: string }[] = [];
    for (let i = 0; i < N; i++) runs.push(await open(pyro, state, size));
    stats(`  ${state}: open -> pixels, ${size.name} ${runs[0].shape}`, runs.map((r) => r.pixels));
  }
  // The canvas's case: one State opened in three frames at once.
  const all: number[] = [];
  for (let i = 0; i < N; i++) {
    const t = performance.now();
    await Promise.all(sizes.map((size) => open(pyro, state, size)));
    all.push(performance.now() - t);
    // (Lets the templates fork their spares again, as between two actions of a person.)
    await new Promise((r) => setTimeout(r, 50));
  }
  stats(`  ${state}: open -> pixels in 3 frames at once`, all);
}
await pyro.close();
