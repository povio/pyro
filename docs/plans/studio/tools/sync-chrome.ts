// Copies the shared head (icon, theme script, base CSS), the nav and the footer from index.html
// into the other hand-written pages, so every page has the same header and footer.
// Run from anywhere:  bun docs/plans/studio/tools/sync-chrome.ts
// stories.html is generated and takes the same blocks through build-stories.ts.
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const dir = join(import.meta.dir, '..');
const BLOCKS = ['head', 'nav', 'foot'] as const;

export function chromeBlock(html: string, name: string): string {
  const m = html.match(new RegExp(`<!--chrome:${name}-->[\\s\\S]*?<!--/chrome:${name}-->`));
  if (!m) throw new Error(`index.html has no chrome:${name} block`);
  return m[0];
}

if (import.meta.main) {
  const index = readFileSync(join(dir, 'index.html'), 'utf8');
  for (const file of ['model.html', 'plan.html']) {
    const path = join(dir, file);
    let html = readFileSync(path, 'utf8');
    for (const name of BLOCKS) {
      const re = new RegExp(`<!--chrome:${name}-->[\\s\\S]*?<!--/chrome:${name}-->`);
      if (!re.test(html)) throw new Error(`${file} has no chrome:${name} block`);
      html = html.replace(re, () => chromeBlock(index, name));
    }
    writeFileSync(path, html);
    console.log(`synced ${file}`);
  }
}
