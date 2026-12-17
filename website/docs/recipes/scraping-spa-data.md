# Data from single-page apps

Wait for post-`load` data in single-page apps, read JSON responses directly, paginate client-side buttons, and scrape infinite-scroll feeds.

`page.goto()` and `pyro fetch` (without `--wait-ms`) return at `load`, before client scripts `fetch` API data. On CLI, `pyro fetch --wait-ms N` waits for pending tasks, timers, and requests up to `N` ms (releases ≤0.0.33 did not wait for requests; see [One-off fetches](/scraping/fetch#wait-ms)).

## Five patterns (Playwright library)

| Pattern | When to use |
| --- | --- |
| 1. `locator.waitFor()` | You need rendered DOM text (`goto(..., { waitUntil: 'networkidle' })` misses timer-delayed fetches). |
| 2. `waitForResponse()` before `goto` | API JSON has fields the DOM omits; start listening before navigating. |
| 3. `page.evaluate(() => fetch(...))` | Fastest way across pages; sends page cookies, avoids CORS, and surfaces `401` status. |
| 4. Click-through pager | Wait for proof of the new page (e.g. page-numbered heading), not just existing item selectors. |
| 5. Infinite scroll | Wheel + `waitForLoadState('networkidle')` until row count stops growing (cap iterations). |

```ts
// spa.ts
import { chromium } from '@povio/pyro/wright';
const BASE = process.env.BASE ?? 'http://127.0.0.1:4602';
type Product = { id: number; name: string; price: number };

const browser = await chromium.launch();
try {
  const page = await browser.newPage();

  await page.goto(`${BASE}/products`);
  await page.locator('.product').first().waitFor(); // 1. Wait for rendered DOM

  const response = page.waitForResponse((r) => r.url().includes('/api/products') && r.ok());
  await page.goto(`${BASE}/products`);
  const first = (await (await response).json()) as { pages: number; items: Product[] }; // 2. API JSON

  const all: Product[] = [...first.items];
  for (let p = 2; p <= first.pages; p++) { // 3. Direct in-page fetch loop
    const body = await page.evaluate((u) => fetch(u).then((r) => r.json()), `/api/products?page=${p}`);
    all.push(...body.items);
  }

  await page.goto(`${BASE}/products`);
  for (let n = 1; ; n++) { // 4. Client-side pager
    await page.getByRole('heading', { name: new RegExp(`^Products, page ${n} of`) }).waitFor();
    const next = page.getByRole('button', { name: 'Next' });
    if (!(await next.count())) break;
    await next.click();
  }

  await page.goto(`${BASE}/feed`);
  await page.locator('.row').first().waitFor();
  for (let i = 0, before = 0; i < 50; i++) { // 5. Capped infinite scroll
    const count = await page.locator('.row').count();
    if (count === before) break;
    before = count;
    await page.mouse.wheel(0, 5000);
    await page.waitForLoadState('networkidle');
  }
} finally {
  await browser.close();
}
```

## Native SDK (`@povio/pyro`)

In `page.run([...])`, `read` and `check` auto-wait for their target, `click()` settles on triggered requests, and `idle()` waits for zero in-flight requests:

```ts
// native.ts
import { Pyro, button, check, css, evaluate, goto, heading, idle, mouse } from '@povio/pyro';

const BASE = process.env.BASE ?? 'http://127.0.0.1:4602';
const pyro = await Pyro.launch();
try {
  await using page = await pyro.page();
  let r = await page.run([
    goto(`${BASE}/products`),
    heading(/^Products, page 1 of/).read('title'),
    evaluate(`[...document.querySelectorAll('.product .name')].map((e) => e.textContent)`, 'names'),
  ]);

  const steps = [goto(`${BASE}/products`), heading(/^Products, page 1 of/).read('p1')];
  for (let n = 2; n <= 5; n++) steps.push(button('Next').click(), check(heading(new RegExp(`^Products, page ${n} of`))).visible());
  r = await page.run([...steps, css('.product').read('lastPageCount', 'count')]);

  r = await page.run([goto(`${BASE}/feed`), idle(), css('.row').read('rows', 'count')]);
  for (let rows = r.values.rows as number; ; ) {
    r = await page.run([...Array.from({ length: 3 }, () => mouse('wheel', { x: 100, y: 100, deltaY: 5000 })), idle(), css('.row').read('rows', 'count')]);
    if (r.values.rows === rows) break;
    rows = r.values.rows as number;
  }
} finally {
  pyro.close();
}
```

Cap pagination/scroll loops and rate-limit requests against external sites ([Scraping responsibly](/scraping/overview#scraping-responsibly)).

Next: [Extracting data](/scraping/extracting) · [Settling and auto-waiting](/guide/settling)
