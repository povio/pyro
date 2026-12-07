// Run: bun run build, serve dist on a port, then from a folder whose node_modules has @povio/pyro: `bun <studio>/e2e/smoke.ts http://127.0.0.1:5251 /tmp/studio-app/polish/shots`
/**
 * Whole-app smoke check in Pyro. Starting from cleared storage, it opens every mode and sub-view of
 * every seeded workspace and ticket, the projects home and the two other projects, at 1440×900, in
 * light and in dark, and keeps a screenshot of each with the console errors and warnings it caused.
 * A last short pass lets the agents finish and looks at what they leave behind.
 *
 * Output: <out>/<theme>/<nnn>-<name>.png and <out>/report.json. Exit code 1 when anything was logged.
 * Look at the pictures too: `ffmpeg -pattern_type glob -i '*.png' -vf scale=480:-1,tile=5x4 sheet-%02d.png`.
 */
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const BASE = (process.argv[2] ?? 'http://127.0.0.1:5251').replace(/\/$/, '');
const OUT = process.argv[3] ?? join(process.cwd(), 'shots');
/** Only these addresses (a substring), for a quick second look: SMOKE_ONLY=design bun e2e/smoke.ts */
const ONLY = process.env.SMOKE_ONLY;
const THEMES = (process.env.SMOKE_THEMES ?? 'light,dark').split(',') as ('light' | 'dark')[];

// The driver is not a dependency of the app: it is resolved from where the script is run.
const { chromium } = await import(Bun.resolveSync('@povio/pyro/wright', process.cwd()));

const PROJECT = 'acme-web';
const WORKSPACES = ['main', 'acme-142', 'acme-151', 'acme-155', 'acme-160', 'acme-163', 'acme-149', 'acme-158', 'acme-166', 'acme-167', 'acme-169'];
const OTHER_PROJECTS = ['acme-dashboard', 'portfolio-site'];
const BUILD = ['chat', 'brief', 'plan', 'compare', 'map', 'map?map=flow', 'map?map=data', 'map?map=board'];
const DESIGN = ['', 'variants'];
const DEMO = ['', 'upgrade-to-pro'];
const BACKEND = ['database', 'apis', 'environments', 'logs', 'settings', 'backups'];

interface Stop {
  name: string;
  hash: string;
  /** Extra time for views that draw many frames. */
  slow?: boolean;
}
function stops(): Stop[] {
  const out: Stop[] = [{ name: 'home', hash: '#/' }];
  for (const v of ['', '/table', '/milestones']) out.push({ name: `overview${v.replace('/', '-') || '-board'}`, hash: `#/p/${PROJECT}/overview${v}` });
  out.push({ name: 'overview-ticket', hash: `#/p/${PROJECT}/overview?ticket=ACME-151` });
  for (const w of WORKSPACES) {
    const at = `#/p/${PROJECT}/w/${w}`;
    for (const t of BUILD) out.push({ name: `${w}-build-${t.replace(/[?=]/g, '-')}`, hash: `${at}/build/${t}`, slow: t === 'compare' });
    for (const d of DESIGN) out.push({ name: `${w}-design-${d.replace('/', '-') || 'canvas'}`, hash: `${at}/design${d ? `/${d}` : ''}`, slow: true });
    out.push({ name: `${w}-test`, hash: `${at}/test` });
    for (const d of DEMO) out.push({ name: `${w}-demo${d ? `-${d}` : ''}`, hash: `${at}/demo${d ? `/${d}` : ''}`, slow: true });
    for (const b of BACKEND) out.push({ name: `${w}-backend-${b}`, hash: `${at}/backend/${b}` });
  }
  for (const p of OTHER_PROJECTS) {
    out.push({ name: `${p}-overview`, hash: `#/p/${p}/overview` });
    for (const m of ['build', 'design', 'test', 'demo', 'backend']) out.push({ name: `${p}-main-${m}`, hash: `#/p/${p}/w/main/${m}`, slow: m === 'design' });
  }
  return ONLY ? out.filter((s) => s.hash.includes(ONLY) || s.name.includes(ONLY)) : out;
}

interface Finding {
  theme: string;
  name: string;
  hash: string;
  shot: string;
  logs: string[];
  /** Words on the page that usually mean something is broken. Worth a look, not a failure by itself. */
  suspect: string[];
}
const findings: Finding[] = [];
const SUSPECT = ['Something went wrong', 'could not be shown', 'undefined', 'NaN', '[object Object]'];

const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
const page = await context.newPage();
let logs: string[] = [];
page.on('console', (m: any) => {
  if (m.type() === 'error' || m.type() === 'warning') logs.push(`${m.type()}: ${m.text()}`);
});
page.on('pageerror', (e: any) => logs.push(`pageerror: ${e.message}`));

const goHash = async (hash: string, wait: number) => {
  await page.evaluate((h: string) => {
    location.hash = h;
  }, hash);
  await page.waitForTimeout(wait);
};
/** Opens the avatar menu, picks the theme and the agent speed, and closes it again. */
const settings = async (theme: 'Light' | 'Dark', speed: 'Live' | 'Fast' | 'Paused') => {
  await page.getByRole('button', { name: /you and the (demo|prototype)/ }).click();
  await page.waitForTimeout(250);
  await page.getByRole('radiogroup', { name: 'Theme' }).getByRole('radio', { name: theme }).click();
  await page.getByRole('radiogroup', { name: 'Agent speed' }).getByRole('radio', { name: speed }).click();
  await page.keyboard.press('Escape');
  await page.waitForTimeout(200);
};
const visit = async (theme: string, dir: string, index: number, stop: Stop) => {
  logs = [];
  await goHash(stop.hash, stop.slow ? 900 : 450);
  const shot = join(dir, `${String(index).padStart(3, '0')}-${stop.name}.png`);
  await page.screenshot({ path: shot });
  // The demo's own log line about the plans endpoint says "undefined": that one is the story, not a bug.
  const text: string = (await page.evaluate(() => document.body.innerText)).replaceAll("Cannot read properties of undefined (reading 'price_monthly')", '');
  const suspect = SUSPECT.filter((w) => text.includes(w));
  findings.push({ theme, name: stop.name, hash: stop.hash, shot, logs, suspect });
  if (logs.length) console.log(`  ${theme} ${stop.hash}\n    ${logs.join('\n    ')}`);
};

const list = stops();
for (const theme of THEMES) {
  const dir = join(OUT, theme);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  // Every pass starts from the seeded demo, with the agents held where the demo starts them. Storage is cleared
  // from a page of the same origin that does not run the app: the app saves itself a moment after every change,
  // and would write the old document back between a clear and a reload.
  await page.goto(`${BASE}/favicon.svg`);
  await page.evaluate(() => localStorage.clear());
  // The query makes the page itself come from the server, not from a cached copy of an earlier build.
  await page.goto(`${BASE}/index.html?t=${Date.now()}#/p/${PROJECT}/overview`);
  // The first load fetches every chunk: wait for the top bar instead of a fixed time.
  let started = false;
  for (let i = 0; i < 80 && !started; i++) {
    await page.waitForTimeout(250);
    started = (await page.getByRole('button', { name: /you and the (demo|prototype)/ }).count()) > 0;
  }
  if (!started) throw new Error(`The app did not start at ${BASE}. Is the build served there?`);
  await page.waitForTimeout(500);
  await settings(theme === 'dark' ? 'Dark' : 'Light', 'Paused');
  console.log(`${theme}: ${list.length} views`);
  for (let i = 0; i < list.length; i++) await visit(theme, dir, i + 1, list[i]!);
}

// What the agents leave behind: let them finish, answer the open question, and look again.
if (!ONLY) {
  const dir = join(OUT, 'after');
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  logs = [];
  await goHash(`#/p/${PROJECT}/w/acme-155/build/chat`, 600);
  await settings('Light', 'Fast');
  await page.getByRole('button', { name: /^Update the test/ }).first().click();
  await page.waitForTimeout(2500);
  const after: Stop[] = ['acme-155', 'acme-151', 'acme-163'].flatMap((w) => [
    { name: `${w}-build-chat`, hash: `#/p/${PROJECT}/w/${w}/build/chat` },
    { name: `${w}-build-compare`, hash: `#/p/${PROJECT}/w/${w}/build/compare`, slow: true },
    { name: `${w}-design-canvas`, hash: `#/p/${PROJECT}/w/${w}/design`, slow: true },
    { name: `${w}-test`, hash: `#/p/${PROJECT}/w/${w}/test` },
    { name: `${w}-backend-environments`, hash: `#/p/${PROJECT}/w/${w}/backend/environments` },
  ]);
  after.push({ name: 'overview-board', hash: `#/p/${PROJECT}/overview` });
  console.log(`after the agents finish: ${after.length} views`);
  for (let i = 0; i < after.length; i++) await visit('after', dir, i + 1, after[i]!);
}

await browser.close();
const noisy = findings.filter((f) => f.logs.length);
const suspect = findings.filter((f) => f.suspect.length);
writeFileSync(join(OUT, 'report.json'), JSON.stringify({ base: BASE, views: findings.length, withLogs: noisy.length, suspect: suspect.length, findings }, null, 1));
console.log(`\n${findings.length} views, ${noisy.length} with console errors or warnings, ${suspect.length} with words worth a look.`);
for (const f of suspect) console.log(`  look: ${f.theme} ${f.hash} says ${f.suspect.map((w) => `"${w}"`).join(', ')}`);
console.log(`Screenshots and report.json are in ${OUT}`);
process.exit(noisy.length ? 1 : 0);
