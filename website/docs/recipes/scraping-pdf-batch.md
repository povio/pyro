# A batch of URLs to PDF

Render a list of URLs to A4 PDFs in parallel with `@media print` styles, embedded web fonts, HTTP 200 checks, and `pdftotext` verification.

Requires `poppler` (`brew install poppler` on macOS, `apt-get install poppler-utils` on Ubuntu) for `pdftotext` verification.

## Batch printer (`batch.ts`)

```ts
// batch.ts: bun batch.ts urls.txt out
import { Pyro, css, goto } from '@povio/pyro';
import { execFile } from 'node:child_process';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { promisify } from 'node:util';

const [list = 'urls.txt', outDir = 'out'] = process.argv.slice(2);
const CONCURRENCY = Number(process.env.CONCURRENCY ?? 4);
const urls = (await readFile(list, 'utf8')).split('\n').map((l) => l.trim()).filter(Boolean);
await mkdir(outDir, { recursive: true });

// Each connection runs its own browser thread for parallel layout & PDF printing
const pyro = await Pyro.launch({ connections: CONCURRENCY });
const pdfText = async (path: string) => (await promisify(execFile)('pdftotext', ['-layout', path, '-'])).stdout;

async function printOne(url: string, index: number) {
  await using page = await pyro.page();
  await page.send('Emulation.setEmulatedMedia', { media: 'print' });
  const nav = await page.run([goto(url)], { timeout: 15_000 });
  const status = nav.requests.find((q) => q.url === url)?.status;
  if (status !== 200) throw new Error(`HTTP ${status}`);

  const r = await page.run([css('h1').read('title')], { timeout: 15_000 });
  const { data } = await page.send('Page.printToPDF', {
    paperWidth: 8.27, // A4 in inches
    paperHeight: 11.69,
    marginTop: 0.4,
    marginBottom: 0.4,
    marginLeft: 0.4,
    marginRight: 0.4,
    printBackground: true,
  });
  const path = `${outDir}/${String(index + 1).padStart(3, '0')}.pdf`;
  await writeFile(path, Buffer.from(data, 'base64'));

  const text = await pdfText(path);
  const title = r.values.title as string;
  if (!text.includes(title)) throw new Error(`${path}: missing title "${title}"`);
  if (text.includes('not for print')) throw new Error(`${path}: screen-only content printed`);
  return { url, path, pages: (text.match(/\f/g) ?? []).length };
}

const queue = urls.map((url, i) => ({ url, i }));
const done: Awaited<ReturnType<typeof printOne>>[] = [];
const failed: { url: string; error: string }[] = [];
try {
  await Promise.all(
    Array.from({ length: CONCURRENCY }, async () => {
      for (let job; (job = queue.shift()); ) {
        try { done.push(await printOne(job.url, job.i)); } catch (e) { failed.push({ url: job.url, error: (e as Error).message }); }
      }
    }),
  );
} finally {
  pyro.close();
}
console.table(done.sort((a, b) => a.path.localeCompare(b.path)));
for (const f of failed) console.error('failed', f.url, f.error);
process.exitCode = failed.length ? 1 : 0;
```

## Key details and tuning

| Aspect | Behavior |
| --- | --- |
| Paper size & margins | `Page.printToPDF` uses **inches** (`8.27 × 11.69` for A4). In `@povio/pyro/wright`, `page.pdf()` passes options directly to CDP, so Playwright's `format: 'A4'` and `margin` are ignored; pass `paperWidth`/`paperHeight`/`marginTop` etc. ([Parameters](/scraping/pdf#parameters)). |
| Print media | Defaults to `screen`; call `Emulation.setEmulatedMedia { media: 'print' }` so `@media print` rules apply. |
| Fonts | Waits up to 10 s for `@font-face` fonts and embeds subsets (verify with `pdffonts`). On Linux, install `fonts-dejavu-core` / `fonts-liberation` for fallback system fonts. |
| Dynamic content & errors | `goto` resolves at `load`; wait on a target selector (`css('h1').read(...)`) before printing and check `nav.requests` for HTTP `200`. |
| Verification | `pdftotext -layout` preserves column/hyphen layout better than plain `pdftotext`. Keep checks async—synchronous `execFileSync` blocks the event loop. |
| Local HTML | Skip the server with `page.setContent(html)` + `page.pdf(...)` using absolute or `data:` URLs ([PDFs from your own HTML](/scraping/pdf#pdfs-from-your-own-html)). |

Benchmark for 40 test PDFs on Apple M1 Max (10 cores): `CONCURRENCY=1` → `1213 ms`, `4` → `400 ms`, `8` → `288 ms`. Scaling `connections` past CPU core count yields no further gain.

## Next

- [Screenshots and PDFs](/scraping/pdf) — page breaks, headers/footers, and all PDF options.
- [Running as a service](/scraping/service) — headless Linux font and daemon setup.
