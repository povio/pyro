# Moving profiles between machines securely

Encrypt `storageState` files at rest with AES-256-GCM (`node:crypto`), decrypt only in memory via `PROFILE_KEYS`, rotate keys without downtime, and revoke leaked sessions.

## Key format and encryption (`sealed.ts`)

Generate a 32-byte key (`bun -e "console.log(require('crypto').randomBytes(32).toString('base64'))"`) and pass `PROFILE_KEYS="k1:<base64>[,k2:<base64>...]"`. The **first** key encrypts; **all** listed keys decrypt. Each `profiles/<name>.json.sealed` file (mode `600`) binds its AAD to `<name>` so swapping `alice` and `bob` files fails decryption:

```ts
// sealed.ts
import { createCipheriv, createDecipheriv, randomBytes } from 'node:crypto';
import { chmod, readFile, rename, writeFile } from 'node:fs/promises';
type Envelope = { v: 1; kid: string; iv: string; tag: string; data: string };

function keys() {
  const raw = process.env.PROFILE_KEYS;
  if (!raw) throw new Error('set PROFILE_KEYS=id:base64key[,id:base64key...]');
  return raw.split(',').map((entry) => {
    const [kid, b64] = entry.split(':');
    const key = Buffer.from(b64 ?? '', 'base64');
    if (!kid || key.length !== 32) throw new Error(`PROFILE_KEYS: key "${kid}" must be 32 bytes, base64`);
    return { kid, key };
  });
}

export function seal(plaintext: string, name: string): string {
  const { kid, key } = keys()[0], iv = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', key, iv).setAAD(Buffer.from(name));
  const data = Buffer.concat([cipher.update(plaintext, 'utf8'), cipher.final()]);
  return JSON.stringify({ v: 1, kid, iv: iv.toString('base64'), tag: cipher.getAuthTag().toString('base64'), data: data.toString('base64') } satisfies Envelope);
}

export function open(sealed: string, name: string): string {
  const env = JSON.parse(sealed) as Envelope;
  const k = keys().find((x) => x.kid === env.kid);
  if (!k) throw new Error(`${name}: sealed with key "${env.kid}", not in PROFILE_KEYS`);
  const decipher = createDecipheriv('aes-256-gcm', k.key, Buffer.from(env.iv, 'base64')).setAAD(Buffer.from(name)).setAuthTag(Buffer.from(env.tag, 'base64'));
  return Buffer.concat([decipher.update(Buffer.from(env.data, 'base64')), decipher.final()]).toString('utf8');
}

export const loadState = async (dir: string, name: string) => JSON.parse(open(await readFile(`${dir}/${name}.json.sealed`, 'utf8'), name));
export async function saveState(dir: string, name: string, state: unknown) {
  const path = `${dir}/${name}.json.sealed`, tmp = `${path}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`;
  await writeFile(tmp, seal(JSON.stringify(state), name), { mode: 0o600 });
  await chmod(tmp, 0o600);
  await rename(tmp, path);
}
```

## Sign in and run in memory (`sign-in.ts`, `use.ts`)

Plaintext state never touches disk—`context.storageState()` is sealed directly and decrypted in memory into `newContext({ storageState })`:

```ts
// sign-in.ts: PASSWORD=... bun sign-in.ts alice
import { chromium } from '@povio/pyro/wright';
import { mkdir } from 'node:fs/promises';
import { saveState } from './sealed';

const [BASE, DIR, name, password] = [process.env.BASE ?? 'http://127.0.0.1:4601', process.env.PROFILE_DIR ?? 'profiles', process.argv[2], process.env.PASSWORD];
if (!name || !password) throw new Error('usage: PASSWORD=... bun sign-in.ts <name>');
await mkdir(DIR, { recursive: true, mode: 0o700 });
const browser = await chromium.launch();
try {
  const context = await browser.newContext(), page = await context.newPage();
  await page.goto(`${BASE}/login`);
  await page.getByLabel('User').fill(name);
  await page.getByLabel('Password').fill(password);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await page.waitForURL(`${BASE}/account`);
  await page.locator('.order').first().waitFor();
  await saveState(DIR, name, await context.storageState());
} finally { await browser.close(); }
```

```ts
// use.ts: bun use.ts alice (on target machine with PROFILE_KEYS)
import { chromium } from '@povio/pyro/wright';
import { loadState, saveState } from './sealed';

const [BASE, DIR, name] = [process.env.BASE ?? 'http://127.0.0.1:4601', process.env.PROFILE_DIR ?? 'profiles', process.argv[2] ?? 'alice'];
const browser = await chromium.launch();
try {
  const context = await browser.newContext({ storageState: await loadState(DIR, name) }), page = await context.newPage();
  await page.goto(`${BASE}/account`);
  if (page.url().startsWith(`${BASE}/login`)) { process.exitCode = 1; } else {
    await page.locator('.order').first().waitFor();
    await saveState(DIR, name, await context.storageState()); // persists rolling cookies
  }
} finally { await browser.close(); }
```

::: warning Keep the proxy consistent across machines
Many sites end sessions when the client IP changes. Keep each identity on the same proxy via a sidecar file ([Stored profiles](/scraping/profiles#directory-layout)) and seal it if it holds proxy credentials.
:::

## Key rotation and revocation (`profiles-cli.ts`)

```ts
// profiles-cli.ts: bun profiles-cli.ts seal|rotate|list [dir]
import { readdir, readFile, unlink } from 'node:fs/promises';
import { open, saveState } from './sealed';
const [command, dir = 'profiles'] = process.argv.slice(2);
for (const f of (await readdir(dir)).sort()) {
  if (command === 'seal' && /^([\w.-]+)\.json$/.test(f) && !f.endsWith('.identity.json')) {
    await saveState(dir, f.slice(0, -5), JSON.parse(await readFile(`${dir}/${f}`, 'utf8'))); await unlink(`${dir}/${f}`);
  } else if (command === 'rotate' && f.endsWith('.json.sealed')) {
    const name = f.slice(0, -12); await saveState(dir, name, JSON.parse(open(await readFile(`${dir}/${f}`, 'utf8'), name)));
  } else if (command === 'list' && f.endsWith('.json.sealed')) {
    const name = f.slice(0, -12), sealed = await readFile(`${dir}/${f}`, 'utf8');
    const ends = (JSON.parse(open(sealed, name)) as { cookies: { expires: number }[] }).cookies.map((c) => c.expires).filter((e) => e > 0);
    console.log(`${name}\tkey ${JSON.parse(sealed).kid}\texpires ${ends.length ? new Date(Math.min(...ends) * 1000).toISOString() : 'session'}`);
  }
}
```

| Task | Action |
| --- | --- |
| Rotate keys | Set `PROFILE_KEYS="k2:$NEW,k1:$OLD"`, run `bun profiles-cli.ts rotate profiles`, then drop `k1` on all hosts (`PROFILE_KEYS="k2:$NEW"`). |
| Revoke leaked profile | Key rotation only protects future files. End the session **at the site** (sign out all sessions / reset password / revoke token), then delete `.sealed`. |
| Alternatives | Decrypt `age`/`sops` output into memory for `newContext({ storageState })`, use an encrypted volume, or keep sessions in memory via [Fork-mode signed-in jobs](/recipes/scraping-fork-signed-in-jobs). |

Next: [A pool of signed-in identities](/recipes/scraping-identity-pool) · [Stored profiles](/scraping/profiles#what-a-profile-file-holds)
