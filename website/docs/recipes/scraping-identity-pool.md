# A pool of signed-in identities

Manage a pool of accounts with on-disk `storageState` files, per-identity proxies and user agents, concurrency caps, atomic saves, and automatic single-flight re-sign-in on expiry.

## Identity files (`profiles/<name>.identity.json`)

Create `profiles/` with `mkdir -p profiles && chmod 700 profiles`. Store passwords in env vars, not here:

```json
// profiles/alice.identity.json
{ "userAgent": "Mozilla/5.0 (X11; Linux x86_64) ...", "extraHTTPHeaders": { "accept-language": "de-DE,de;q=0.9" }, "proxy": "http://127.0.0.1:4611", "proxyBypass": "<-loopback>" }
```

Only `http://` proxies are supported (`http://user:pass@host:port`); omit `proxyBypass` unless targeting `127.0.0.1`. In releases ≤0.0.33, Playwright ignores `newContext({ proxy })`, so `IdentityPool` launches one `pyro serve --proxy` server per distinct proxy ([A proxy per context](/scraping/identity#a-proxy-per-context)).

## Pool module (`identity-pool.ts`) and runner (`scrape.ts`)

```ts
// identity-pool.ts
import { chromium, type Browser, type BrowserContext, type Page } from '@povio/pyro/wright';
import { existsSync } from 'node:fs';
import { chmod, mkdir, readdir, readFile, rename, writeFile } from 'node:fs/promises';

export class SignedOut extends Error {}
export type IdentityFile = { userAgent?: string; viewport?: { width: number; height: number }; extraHTTPHeaders?: Record<string, string>; proxy?: string; proxyBypass?: string };
export type PoolOptions = { dir: string; signIn: (page: Page, name: string) => Promise<void>; perIdentity?: number; pick?: 'lru' | 'round-robin' };
type Slot = { name: string; file: IdentityFile; running: number; lastUsed: number; generation: number; signingIn?: Promise<void> };
type State = Awaited<ReturnType<BrowserContext['storageState']>>;

export class IdentityPool {
  private slots: Slot[] = []; private browsers = new Map<string, Promise<Browser>>(); private waiting: (() => void)[] = []; private turn = 0;
  private constructor(private opts: Required<PoolOptions>) {}

  static async open(opts: PoolOptions) {
    const pool = new IdentityPool({ perIdentity: 1, pick: 'lru', ...opts });
    await mkdir(opts.dir, { recursive: true, mode: 0o700 });
    for (const f of (await readdir(opts.dir)).sort()) {
      const m = /^([\w.-]+)\.identity\.json$/.exec(f);
      if (m) pool.slots.push({ name: m[1], file: JSON.parse(await readFile(`${opts.dir}/${f}`, 'utf8')), running: 0, lastUsed: 0, generation: 0 });
    }
    if (!pool.slots.length) throw new Error(`no *.identity.json in ${opts.dir}`);
    return pool;
  }

  async run<T>(job: (page: Page, identity: string) => Promise<T>): Promise<T> {
    const slot = await this.acquire();
    try {
      for (let attempt = 0; ; attempt++) {
        if (!existsSync(this.statePath(slot.name))) await this.signIn(slot, slot.generation);
        const gen = slot.generation, ctx = await this.newContext(slot, JSON.parse(await readFile(this.statePath(slot.name), 'utf8')));
        try { const res = await job(await ctx.newPage(), slot.name); await this.save(slot.name, ctx); return res; }
        catch (e) { if (!(e instanceof SignedOut) || attempt > 0) throw e; await this.signIn(slot, gen); }
        finally { await ctx.close(); }
      }
    } finally { slot.running--; this.waiting.shift()?.(); }
  }

  async close() { for (const b of this.browsers.values()) await (await b).close(); }
  private statePath(name: string) { return `${this.opts.dir}/${name}.json`; }

  private async acquire(): Promise<Slot> {
    for (;;) {
      const free = this.slots.filter((s) => s.running < this.opts.perIdentity);
      if (free.length) {
        const slot = this.opts.pick === 'round-robin'
          ? [...this.slots.slice(this.turn), ...this.slots.slice(0, this.turn)].find((s) => free.includes(s))!
          : free.reduce((a, b) => (b.lastUsed < a.lastUsed ? b : a));
        if (this.opts.pick === 'round-robin') this.turn = (this.slots.indexOf(slot) + 1) % this.slots.length;
        slot.running++; slot.lastUsed = performance.now(); return slot;
      }
      await new Promise<void>((r) => this.waiting.push(r));
    }
  }

  private async signIn(slot: Slot, seen: number) {
    if (slot.generation !== seen) return;
    slot.signingIn ??= (async () => {
      const ctx = await this.newContext(slot);
      try { await this.opts.signIn(await ctx.newPage(), slot.name); await this.save(slot.name, ctx, true); slot.generation++; }
      finally { await ctx.close(); slot.signingIn = undefined; }
    })();
    await slot.signingIn;
  }

  private async newContext(slot: Slot, storageState?: State) {
    const { proxy, proxyBypass, ...options } = slot.file;
    const key = `${proxy ?? ''}|${proxyBypass ?? ''}`;
    let b = this.browsers.get(key);
    if (!b) this.browsers.set(key, (b = chromium.launch({ args: proxy ? ['--proxy', proxy, ...(proxyBypass ? ['--proxy-bypass', proxyBypass] : [])] : [] })));
    return (await b).newContext({ ...options, ...(storageState ? { storageState } : {}) });
  }

  private async save(name: string, ctx: BrowserContext, replace = false) {
    const state = await ctx.storageState(), path = this.statePath(name);
    if (!replace && existsSync(path)) {
      const old = JSON.parse(await readFile(path, 'utf8')) as State, seen = new Set(state.origins.map((x) => x.origin));
      state.origins.push(...old.origins.filter((x) => !seen.has(x.origin))); // keep localStorage from other origins
    }
    const tmp = `${path}.${process.pid}.${crypto.randomUUID()}.tmp`;
    await writeFile(tmp, JSON.stringify(state, null, 2), { mode: 0o600 }); await chmod(tmp, 0o600); await rename(tmp, path);
  }
}
```

```ts
// scrape.ts (excerpt)
const pool = await IdentityPool.open({ dir: 'profiles', perIdentity: 2, async signIn(page, name) { /* fill login form, wait for post-login element */ } });
const results = await Promise.all(jobs.map(() => pool.run(async (page, identity) => {
  const api = page.waitForResponse((r) => r.url().endsWith('/api/orders')).catch(() => null);
  await page.goto(`${BASE}/account`);
  if (page.url().startsWith(`${BASE}/login`) || (await api)?.status() === 401) throw new SignedOut();
  await page.locator('.order').first().waitFor();
  return { identity, orders: await page.locator('.order').allTextContents() };
})));
```

## How the parts work

| Session expiry signal | Check in job before throwing `SignedOut` |
| --- | --- |
| Redirect to login URL | `page.url().startsWith(...)` after `goto`. |
| API returns `401` / `403` | Start `page.waitForResponse(...)` before `goto`, then check `.status()`. |
| Login form on same URL | `await page.getByRole('button', { name: 'Sign in' }).count() > 0`. |
| Empty data after timeout | Wait for expected selector with timeout; treat timeout as signed out. |

- **Single-flight re-sign-in & state preservation:** `generation` + `signingIn` ensures concurrent expired jobs sign in once; `save()` preserves `localStorage` from unvisited origins and writes atomically (`mode 600`).
- **Scaling & security:** Each server opens one CDP connection (one CPU core; see [Concurrency at scale](/scraping/concurrency)). Keep proxies consistent per identity across runs, and use [Moving profiles between machines](/recipes/scraping-move-profiles-securely) to encrypt files at rest.

Next: [Fork-mode signed-in jobs](/recipes/scraping-fork-signed-in-jobs) · [Data from single-page apps](/recipes/scraping-spa-data)
