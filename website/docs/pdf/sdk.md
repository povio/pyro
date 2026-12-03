# SDK & Print Options

Pyro exposes PDF generation through both the Playwright module (`@povio/pyro/wright`) and the native SDK (`@povio/pyro`) via CDP `Page.printToPDF`.

## With `@povio/pyro/wright`

```ts
import { chromium } from '@povio/pyro/wright';

const browser = await chromium.launch();
const page = await browser.newPage();
await page.goto('http://127.0.0.1:4500/report');
await page.emulateMedia({ media: 'print' });

const pdf = await page.pdf({
  path: 'out/report.pdf',
  paperWidth: 8.27,
  paperHeight: 11.69,
  marginTop: 0.4,
  marginBottom: 0.4,
  marginLeft: 0.4,
  marginRight: 0.4,
  printBackground: true,
});

await browser.close();
```

::: tip Use CDP parameter names (inches)
`page.pdf()` forwards options directly to `Page.printToPDF`. Pass `paperWidth` and `paperHeight` in **inches** (not Playwright's `format: 'A4'` or `'20mm'` strings).
:::

## With the native SDK (`@povio/pyro`)

Use `page.send('Page.printToPDF', params)` directly on a native page — useful when you already use `page.run([...])` or fork-mode profiles:

```ts
import { writeFileSync } from 'node:fs';
import { Pyro } from '@povio/pyro';

const pyro = await Pyro.launch();
await using page = await pyro.page();
await page.run([{ goto: { url: 'http://127.0.0.1:4500/report' } }]);

const { data } = await page.send('Page.printToPDF', {
  paperWidth: 8.27,
  paperHeight: 11.69,
  printBackground: true,
});
writeFileSync('out/report.pdf', Buffer.from(data, 'base64'));
await pyro.close();
```

## `Page.printToPDF` options

| Option | Type | Default | Description |
| --- | --- | --- | --- |
| `paperWidth` | `number` (inches) | `8.5` | Page width in inches (Letter: `8.5`, A4: `8.27`). |
| `paperHeight` | `number` (inches) | `11` | Page height in inches (Letter: `11`, A4: `11.69`). |
| `landscape` | `boolean` | `false` | Swap width and height for landscape orientation. |
| `marginTop` / `Bottom` / `Left` / `Right` | `number` (inches) | `0.4` | Page margins in inches. |
| `scale` | `number` | `1` | Scale factor (`0.1` to `2.0`). |
| `printBackground` | `boolean` | `false` | Paint CSS background colors and images. Set `true` for styled reports and Tailwind layouts. |
| `pageRanges` | `string` | all | Page subset to emit, e.g. `"1-3, 5"`. |

### Common paper sizes (in inches)

| Format | `paperWidth` | `paperHeight` |
| --- | --- | --- |
| **A4** | `8.27` | `11.69` |
| **US Letter** | `8.5` | `11` |
| **Legal** | `8.5` | `14` |
| **A3** | `11.69` | `16.54` |
| **A5** | `5.83` | `8.27` |

## Rendering HTML strings directly

You do not need an HTTP server to render a template:

```ts
await page.setContent(`
  <!doctype html>
  <html>
    <head>
      <style>
        body { font-family: system-ui, sans-serif; padding: 24px; }
        .grid { display: grid; grid-template-columns: 1fr 1fr; gap: 16px; }
      </style>
    </head>
    <body>
      <h1>Monthly Statement</h1>
      <div class="grid"><div>Total</div><div>$1,240.00</div></div>
    </body>
  </html>
`);
const bytes = await page.pdf({ paperWidth: 8.27, paperHeight: 11.69, printBackground: true });
```
