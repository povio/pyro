import { describe, expect, test } from 'bun:test';
import { getAt, setAt } from '@/model/spec';
import type { AppSpec, Change, Conflict, Json, Path } from '@/model/types';
import { DB_FILE, DEMO_FILE, FE, FEATURES, MAIN_SPEC, PAGE_FILE, PLAN_FILE, STATE_FILE, step, TEST_FILE, TOKEN_FILE } from '@/sim/world/base';
import { conflictWords, describeChange, fileDiffs, fileOfNode, fileText, lineOfNode, nodeLabel, repoFiles } from './files';
import { composeEdits, diffLines } from './files/diff';

const PLAN_CARD = FE + 'routes/pricing/PlanCard.tsx';
const TOGGLE = FE + 'routes/pricing/BillingToggle.tsx';
const PLANS_API = 'apps/robodev-be/src/api/plans/list.ts';

/** Describes an edit of `spec`; `before` is read from the spec. */
const edit = (spec: AppSpec, path: Path, after: Json | undefined) => describeChange(spec, path, getAt(spec, path), after);
const title = (path: Path, after: Json | undefined, spec: AppSpec = MAIN_SPEC) => edit(spec, path, after).title;
let n = 0;
/** Applies edits one after the other, as the store does, and returns them as changes. */
function changes(spec: AppSpec, edits: [Path, Json | undefined][]): Change[] {
  return edits.map(([path, after]) => {
    const before = getAt(spec, path);
    const c: Change = { id: `c${++n}`, path, before, after, ...describeChange(spec, path, before, after), by: { kind: 'person', id: 'u-urban' }, at: n };
    spec = setAt(spec, path, after);
    return c;
  });
}
const INVITES = { columns: { id: { type: 'uuid', pk: true }, team_id: { type: 'uuid', ref: { table: 'teams', column: 'id', onDelete: 'cascade' } }, email: { type: 'text' } } };
const withInvites = setAt(MAIN_SPEC, ['data', 'tables', 'invites'], INVITES);
/** Step 3 of the Upgrade test, clicking a button by name. */
const TESTS_STEP = (text: string, name: string): Json => step(text, { kind: 'click', role: 'button', name, within: 'Pro' }, 'click-upgrade-on-the-pro-card') as unknown as Json;

describe('titles', () => {
  test('say what a designer would say', () => {
    expect(title(['nodes', 'pricing.card.pro', 'padding'], 16)).toBe('Pro card padding 24 → 16');
    expect(title(['nodes', 'pricing.card.pro.cta', 'text'], 'Get Pro')).toBe('Pro button text "Upgrade to Pro" → "Get Pro"');
    expect(title(['tokens', '--color-primary'], '#7c3aed')).toBe('Primary colour #2f6bff → #7c3aed');
    expect(title(['data', 'tables', 'invites', 'columns', 'expires_at'], { type: 'timestamp' }, withInvites)).toBe('Add column expires_at (timestamp) to invites');
    expect(title(['data', 'tables', 'invites'], INVITES)).toBe('Add table invites');
    expect(title(['features', 'annualBilling'], true)).toBe('Turn on: Monthly/Yearly switch on pricing');
    expect(title(['tests', 'yearly-billing'], { id: 'yearly-billing', title: 'Yearly billing shows the saving', file: TEST_FILE('yearly-billing'), steps: [] })).toBe('Add test "Yearly billing shows the saving"');
    const fixed = step('Click Upgrade to Pro on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }) as unknown as Json;
    expect(title(['tests', 'upgrade-to-pro', 'steps', 2], fixed)).toBe('Change step 3 of "Upgrade to Pro from pricing"');
    const noPlans = MAIN_SPEC.studio.states['no-plans'] as unknown as Json;
    expect(title(['studio', 'states', 'no-plans'], noPlans, setAt(MAIN_SPEC, ['studio', 'states', 'no-plans'], undefined))).toBe('Add state "No plans"');
    expect(title(['studio', 'pages', 'pricing', 'frames', 0, 'x'], 240)).toBe('Move Pricing on the canvas');
    const planned = setAt(MAIN_SPEC, ['studio', 'plans', 'ACME-151'], { ticket: 'ACME-151', status: 'draft', items: [] });
    expect(title(['studio', 'plans', 'ACME-151', 'items', 0], { id: 'i1', layer: 'data', op: 'add', target: 'invites', title: 'Invites table', effects: [] }, planned)).toBe('Plan: add "Invites table"');
  });
  test('cover the other edits people make', () => {
    expect(title(['nodes', 'team.invite.submit', 'variant'], 'primary')).toBe('Invite button variant outline → primary');
    expect(title(['nodes', 'pricing.card.pro.badge', 'hidden'], true)).toBe('Hide Pro badge');
    expect(title(['nodes', 'pricing.card.pro'], { padding: 16, highlighted: true })).toBe('Pro card padding 24 → 16');
    expect(title(['tokens', '--radius-lg'], '12px')).toBe('Large radius 14px → 12px');
    expect(title(['features', 'annualBilling'], false, setAt(MAIN_SPEC, ['features', 'annualBilling'], true))).toBe('Turn off: Monthly/Yearly switch on pricing');
    expect(title(['features', 'denseCards'], true)).toBe('Turn on: Tighter plan cards');
    expect(title(['data', 'tables', 'invites', 'columns', 'email'], undefined, withInvites)).toBe('Remove column email from invites');
    expect(title(['data', 'tables', 'invites'], undefined, withInvites)).toBe('Remove table invites');
    expect(title(['api', 'GET /api/plans', 'flags', 'handlesEmpty'], true)).toBe('GET /api/plans returns an empty list when there are no rows');
    expect(title(['tests', 'upgrade-to-pro'], undefined)).toBe('Remove test "Upgrade to Pro from pricing"');
    const frame = MAIN_SPEC.studio.pages.pricing!.frames[0]!;
    expect(title(['studio', 'pages', 'pricing', 'frames', 0], { ...frame, x: 300, y: 40 } as unknown as Json)).toBe('Move Pricing on the canvas');
    expect(title(['routes', '/usage'], { title: 'Usage', file: FE + 'routes/usage.tsx', auth: 'signed-in', nav: true })).toBe('Add screen Usage (/usage)');
  });
  test('element names come from their ids', () => {
    expect(nodeLabel('pricing.card.pro.cta')).toBe('Pro button');
    expect(nodeLabel('team.invite.submit')).toBe('Invite button');
    expect(nodeLabel('pricing.card.pro')).toBe('Pro card');
    expect(nodeLabel('pricing.card.pro.badge')).toBe('Pro badge');
    expect(nodeLabel('checkout.pay')).toBe('Pay button');
    expect(nodeLabel('pricing.title')).toBe('Pricing title');
  });
  test('the layer follows the part of the app', () => {
    expect(edit(MAIN_SPEC, ['nodes', 'pricing.title', 'text'], 'Plans').layer).toBe('screen');
    expect(edit(MAIN_SPEC, ['features', 'denseCards'], true).layer).toBe('screen');
    expect(edit(MAIN_SPEC, ['tokens', '--spacing'], '5px').layer).toBe('tokens');
    expect(edit(MAIN_SPEC, ['data', 'tables', 'invites'], INVITES).layer).toBe('data');
    expect(edit(MAIN_SPEC, ['studio', 'pages', 'pricing', 'frames', 0, 'x'], 10).layer).toBe('canvas');
    expect(edit(MAIN_SPEC, ['studio', 'states', 'x'], { id: 'x', name: 'X', color: '#000000' }).layer).toBe('state');
  });
});

describe('diffs', () => {
  test('a padding edit replaces exactly one line of PlanCard.tsx', () => {
    const { files } = edit(MAIN_SPEC, ['nodes', 'pricing.card.pro', 'padding'], 16);
    expect(files).toHaveLength(1);
    expect(files[0]!.file).toBe(PLAN_CARD);
    expect(files[0]!.isNew ?? files[0]!.isDeleted).toBeUndefined();
    expect(files[0]!.hunks).toHaveLength(1);
    const hunk = files[0]!.hunks[0]!;
    expect(hunk.del).toEqual(['      <Card aria-label="Pro" className="p-6 ring-2 ring-primary">']);
    expect(hunk.add).toEqual(['      <Card aria-label="Pro" className="p-4 ring-2 ring-primary">']);
    expect(hunk.line).toBe(lineOfNode(MAIN_SPEC, 'pricing.card.pro')!);
    expect(fileText(MAIN_SPEC, PLAN_CARD)[hunk.line - 1]).toBe(hunk.del[0]!);
  });
  test('turning annual billing on creates BillingToggle.tsx and edits PlanCard.tsx', () => {
    const { files } = edit(MAIN_SPEC, ['features', 'annualBilling'], true);
    const toggle = files.find((f) => f.file === TOGGLE)!;
    expect(toggle.isNew).toBe(true);
    expect(toggle.hunks).toHaveLength(1);
    expect(toggle.hunks[0]!.add).toEqual(fileText(setAt(MAIN_SPEC, ['features', 'annualBilling'], true), TOGGLE));
    const card = files.find((f) => f.file === PLAN_CARD)!;
    expect(card.isNew).toBeUndefined();
    expect(card.hunks.flatMap((h) => h.del)).toEqual([]);
    expect(card.hunks.flatMap((h) => h.add)).toContain("import { BillingToggle, useBillingInterval } from './BillingToggle';");
    expect(files.map((f) => f.file).sort()).toEqual([...FEATURES.annualBilling.files].sort());
    expect(repoFiles(MAIN_SPEC)).not.toContain(TOGGLE);
    // Turning it off again deletes the file.
    const on = setAt(MAIN_SPEC, ['features', 'annualBilling'], true);
    expect(edit(on, ['features', 'annualBilling'], false).files.find((f) => f.file === TOGGLE)).toMatchObject({ isDeleted: true });
  });
  test('a token edit touches only theme.css, a new column only database.ts', () => {
    const token = edit(MAIN_SPEC, ['tokens', '--color-primary'], '#7c3aed').files;
    expect(token).toEqual([{ file: TOKEN_FILE, hunks: [{ line: 4, del: ['  --color-primary: #2f6bff;'], add: ['  --color-primary: #7c3aed;'] }] }]);
    const column = edit(withInvites, ['data', 'tables', 'invites', 'columns', 'expires_at'], { type: 'timestamp', nullable: true }).files;
    expect(column.map((f) => f.file)).toEqual([DB_FILE]);
    expect(column[0]!.hunks).toHaveLength(1);
    expect(column[0]!.hunks[0]).toMatchObject({ del: [], add: ['  expires_at: timestamp().nullable(),'] });
    const table = edit(MAIN_SPEC, ['data', 'tables', 'invites'], INVITES).files;
    expect(table.map((f) => f.file)).toEqual([DB_FILE]);
    expect(table[0]!.hunks[0]!.add).toContain("  team_id: uuid().references(() => teams.id, { onDelete: 'cascade' }),");
  });
  test('the plans handler shows its bug, and the guard once it is fixed', () => {
    const lines = fileText(MAIN_SPEC, PLANS_API);
    // The crash in the log points at this line: plans/list.ts:14:28.
    expect(lines[13]).toBe('  const cheapest = rows[0].price_monthly;');
    expect(lines[13]!.indexOf('price_monthly') + 1).toBe(28);
    expect(lines.join('\n')).not.toContain('rows.length === 0');
    const fix = edit(MAIN_SPEC, ['api', 'GET /api/plans', 'flags', 'handlesEmpty'], true).files;
    expect(fix).toEqual([{ file: PLANS_API, hunks: [{ line: 10, del: [], add: ['  if (rows.length === 0) return [];'] }] }]);
  });
  test('tests, states, canvas pages and plans are files too', () => {
    const fixed = step('Click Upgrade to Pro on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }) as unknown as Json;
    const stepEdit = edit(MAIN_SPEC, ['tests', 'upgrade-to-pro', 'steps', 2], fixed).files;
    expect(stepEdit.map((f) => f.file)).toEqual([TEST_FILE('upgrade-to-pro')]);
    expect(stepEdit[0]!.hunks).toEqual([{ line: 8, del: ['  // Click Upgrade on the Pro card', "  await page.getByRole('region', { name: 'Pro' }).getByRole('button', { name: 'Upgrade' }).click();"], add: ['  // Click Upgrade to Pro on the Pro card', "  await page.getByRole('region', { name: 'Pro' }).getByRole('button', { name: 'Upgrade to Pro' }).click();"] }]);
    expect(fileText(MAIN_SPEC, TEST_FILE('upgrade-to-pro')).slice(0, 5)).toEqual(["import { test, expect } from '@povio/pyro/test';", '', "test('Upgrade to Pro from pricing', async ({ page }) => {", '  // Open the pricing page', "  await page.goto('/pricing');"]);
    expect(edit(MAIN_SPEC, ['studio', 'pages', 'pricing', 'frames', 0, 'x'], 240).files.map((f) => f.file)).toEqual([PAGE_FILE('pricing')]);
    const state = edit(MAIN_SPEC, ['studio', 'states', 'slow'], { id: 'slow', name: 'Slow network', color: '#b7791f' }).files;
    expect(state).toMatchObject([{ file: STATE_FILE('slow'), isNew: true }]);
    expect(state[0]!.hunks[0]!.add.slice(0, 3)).toEqual(["import { defineState } from '@povio/pyro/studio';", '', 'export default defineState({']);
    expect(edit(MAIN_SPEC, ['studio', 'plans', 'ACME-151'], { ticket: 'ACME-151', status: 'draft', items: [] }).files).toMatchObject([{ file: PLAN_FILE('ACME-151'), isNew: true }]);
    expect(edit(MAIN_SPEC, ['tests', 'pricing-empty'], undefined).files).toMatchObject([{ file: TEST_FILE('pricing-empty'), isDeleted: true }]);
  });
});

describe('fileDiffs', () => {
  test('merges two changes to one file and puts Studio files last', () => {
    const list = changes(MAIN_SPEC, [
      [['nodes', 'pricing.card.pro', 'padding'], 16],
      [['studio', 'pages', 'pricing', 'frames', 0, 'x'], 240],
      [['nodes', 'pricing.card.starter', 'padding'], 16],
      [['tokens', '--color-primary'], '#7c3aed'],
    ]);
    const diffs = fileDiffs(list);
    expect(diffs.map((d) => d.file)).toEqual([PLAN_CARD, TOKEN_FILE, PAGE_FILE('pricing')]);
    const card = diffs[0]!;
    expect(card).toMatchObject({ added: 2, removed: 2, isNew: false, isDeleted: false, changeIds: [list[0]!.id, list[2]!.id] });
    expect(card.hunks).toHaveLength(2);
    expect(card.hunks[0]!.line).toBeLessThan(card.hunks[1]!.line);
    expect(card.hunks.map((h) => h.line)).toEqual([lineOfNode(MAIN_SPEC, 'pricing.card.starter')!, lineOfNode(MAIN_SPEC, 'pricing.card.pro')!]);
    // Worked out from the specs it is the same.
    expect(fileDiffs(list, MAIN_SPEC)).toEqual(diffs);
  });
  test('edits on top of each other show once, against the start', () => {
    const list = changes(MAIN_SPEC, [
      [['features', 'annualBilling'], true],
      [['nodes', 'pricing.card.pro', 'padding'], 20],
      [['nodes', 'pricing.card.pro', 'padding'], 16],
      [['nodes', 'pricing.card.team.cta', 'text'], 'Contact us'],
      [['nodes', 'pricing.card.team.cta', 'text'], 'Talk to sales'],
    ]);
    const end = list.reduce((spec, c) => setAt(spec, c.path, c.after), MAIN_SPEC);
    const diffs = fileDiffs(list);
    expect(diffs).toEqual(fileDiffs(list, MAIN_SPEC));
    const card = diffs.find((d) => d.file === PLAN_CARD)!;
    expect(card.hunks.flatMap((h) => h.del)).toEqual(['      <Card aria-label="Pro" className="p-6 ring-2 ring-primary">']);
    expect(card.hunks.flatMap((h) => h.add)).toContain('      <Card aria-label="Pro" className="p-4 ring-2 ring-primary">');
    expect(card.changeIds).toHaveLength(5);
    // Every hunk sits where the final file has those lines.
    const text = fileText(end, PLAN_CARD);
    for (const h of card.hunks) expect(text.slice(h.line - 1, h.line - 1 + h.add.length)).toEqual(h.add);
    const toggle = diffs.find((d) => d.file === TOGGLE)!;
    expect(toggle).toMatchObject({ isNew: true, removed: 0, added: fileText(end, TOGGLE).length });
    // A file that is created and removed again is not in the list.
    const back = changes(MAIN_SPEC, [[['features', 'pendingInvites'], true], [['features', 'pendingInvites'], false]]);
    expect(fileDiffs(back)).toEqual([]);
  });
  test('any run of edits merges into a diff that turns the first text into the last', () => {
    let seed = 20261204;
    const rnd = (k: number) => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) >> 8) % k;
    const pick = <T,>(xs: T[]): T => xs[rnd(xs.length)]!;
    const ids = Object.keys(MAIN_SPEC.nodes);
    const random = (): [Path, Json | undefined] => {
      switch (rnd(7)) {
        case 0: return [['features', pick(Object.keys(FEATURES))], rnd(2) === 0];
        case 1: return [['nodes', pick(ids), pick(['padding', 'gap', 'radius'])], pick([8, 12, 16, 20, 24])];
        case 2: return [['nodes', pick(ids), 'hidden'], rnd(2) === 0];
        case 3: return [['nodes', pick(ids), 'text'], pick(['A', 'B', 'Get Pro'])];
        case 4: return [['nodes', pick(ids)], rnd(2) === 0 ? undefined : { text: 'New', variant: 'ghost' }];
        case 5: return [['data', 'tables', pick(['plans', 'extra']), 'columns', pick(['a', 'b'])], rnd(3) === 0 ? undefined : { type: 'text' }];
        default: return [['tokens', pick(Object.keys(MAIN_SPEC.tokens))], pick(['#111111', '8px'])];
      }
    };
    for (let trial = 0; trial < 150; trial++) {
      const edits = Array.from({ length: 1 + rnd(10) }, random);
      const list = changes(MAIN_SPEC, edits);
      const end = list.reduce((spec, c) => setAt(spec, c.path, c.after), MAIN_SPEC);
      const diffs = fileDiffs(list);
      expect(diffs.map((d) => [d.file, d.isNew, d.isDeleted, d.changeIds])).toEqual(fileDiffs(list, MAIN_SPEC).map((d) => [d.file, d.isNew, d.isDeleted, d.changeIds]));
      for (const d of diffs) {
        // Apply the hunks to the first text: copy up to each hunk, drop its `del`, write its `add`.
        const first = fileText(MAIN_SPEC, d.file);
        const out: string[] = [];
        let i = 0;
        for (const h of d.hunks) {
          while (out.length < h.line - 1) out.push(first[i++]!);
          expect(first.slice(i, i + h.del.length)).toEqual(h.del);
          i += h.del.length;
          out.push(...h.add);
        }
        expect([...out, ...first.slice(i)]).toEqual(fileText(end, d.file));
      }
    }
  });
  test('line diffs', () => {
    expect(diffLines(['a', 'b', 'c'], ['a', 'x', 'c'])).toEqual([{ line: 2, del: ['b'], add: ['x'] }]);
    expect(diffLines(['a', 'b', 'c', 'd'], ['a', 'c', 'd', 'e'])).toEqual([{ line: 2, del: ['b'], add: [] }, { line: 4, del: [], add: ['e'] }]);
    expect(diffLines(['a'], ['a'])).toEqual([]);
    expect(composeEdits([{ file: 'f', hunks: [{ line: 2, del: ['b'], add: ['x', 'y'] }] }, { file: 'f', hunks: [{ line: 1, del: ['a'], add: [] }, { line: 2, del: ['y'], add: ['z'] }] }])).toEqual({ isNew: false, isDeleted: false, hunks: [{ line: 1, del: ['a', 'b'], add: ['x', 'z'] }] });
  });
});

describe('the repo', () => {
  const everything = Object.keys(FEATURES).reduce((spec, f) => setAt(spec, ['features', f], true), setAt(withInvites, ['routes', '/usage'], { title: 'Usage', file: FE + 'routes/usage.tsx', auth: 'signed-in', nav: true }));
  test('every file has text, and the same spec gives the same lines', () => {
    for (const spec of [MAIN_SPEC, everything]) {
      const files = repoFiles(spec);
      expect(files).toEqual([...files].sort());
      expect(new Set(files).size).toBe(files.length);
      for (const file of files) {
        const text = fileText(spec, file);
        expect(text.length).toBeGreaterThan(0);
        expect(fileText(JSON.parse(JSON.stringify(spec)), file)).toEqual(text);
      }
    }
    expect(fileText(MAIN_SPEC, 'nope.ts')).toEqual([]);
  });
  test('has the files the demo repo has', () => {
    const files = repoFiles(MAIN_SPEC);
    for (const file of ['package.json', 'README.md', 'apps/fe/src/main.tsx', 'apps/fe/vite.config.ts', TOKEN_FILE, DB_FILE, PLAN_CARD, FE + 'routes/pricing/index.tsx', FE + 'routes/checkout/OrderSummary.tsx', PLANS_API, TEST_FILE('sign-in'), STATE_FILE('no-plans'), PAGE_FILE('app'), '.pyro-studio/demos/first-day.ts']) expect(files).toContain(file);
    expect(files).not.toContain(FE + 'routes/usage.tsx');
    expect(repoFiles(everything)).toContain(FE + 'routes/usage.tsx');
    expect(repoFiles(everything)).toContain(FE + 'routes/settings/PendingInvites.tsx');
    expect(fileText(MAIN_SPEC, TOKEN_FILE).slice(2, 4)).toEqual(['@theme {', '  --color-primary: #2f6bff;']);
    expect(fileText(MAIN_SPEC, DB_FILE)).toContain('  seats_limit: integer().default(5),');
    expect(fileText(MAIN_SPEC, DB_FILE)).toContain("  role: text().enum(['admin', 'member']),");
    expect(fileText(MAIN_SPEC, DB_FILE)).toContain('  email: text().unique(),');
  });
  test('elements know their file and line', () => {
    expect(fileOfNode('pricing.card.pro.cta')).toBe(PLAN_CARD);
    expect(fileOfNode('pricing.title')).toBe(FE + 'routes/pricing/index.tsx');
    expect(fileOfNode('team.invite.submit')).toBe(FE + 'routes/settings/InviteForm.tsx');
    expect(fileOfNode('nowhere')).toBeUndefined();
    const line = lineOfNode(MAIN_SPEC, 'pricing.card.pro.cta')!;
    expect(fileText(MAIN_SPEC, PLAN_CARD)[line - 1]).toBe('        <Button variant="primary">Upgrade to Pro</Button>');
    for (const id of Object.keys(MAIN_SPEC.nodes)) {
      const at = lineOfNode(everything, id);
      if (at !== undefined) expect(fileText(everything, fileOfNode(id)!)[at - 1]).toMatch(/^\s*</);
    }
    // A hidden element is not in the code.
    const hidden = setAt(MAIN_SPEC, ['nodes', 'pricing.card.pro.badge', 'hidden'], true);
    expect(lineOfNode(hidden, 'pricing.card.pro.badge')).toBeUndefined();
    const hide = edit(MAIN_SPEC, ['nodes', 'pricing.card.pro.badge', 'hidden'], true).files[0]!.hunks;
    expect(hide.at(-1)).toEqual({ line: lineOfNode(MAIN_SPEC, 'pricing.card.pro.badge')!, del: ['        <Badge>Most popular</Badge>'], add: [] });
    // Hiding the only badge of the file also drops it from the import: nothing uses it any more.
    expect(hide.slice(0, -1).every((h) => h.line === 1 && h.del.join().includes('Badge') && !h.add.join().includes('Badge'))).toBe(true);
    expect(edit(MAIN_SPEC, ['nodes', 'pricing.card.pro', 'highlighted'], false).files[0]!.hunks[0]!.add).toEqual(['      <Card aria-label="Pro" className="p-6">']);
  });
});

describe('card radius in the code (fix round)', () => {
  test('a card has a radius class only when it has a radius of its own', () => {
    expect(repoFiles(MAIN_SPEC).flatMap((f) => fileText(MAIN_SPEC, f)).some((line) => line.includes('rounded-['))).toBe(false);
    const own = edit(MAIN_SPEC, ['nodes', 'pricing.card.pro', 'radius'], 8);
    expect(own.title).toBe('Pro card radius from the theme → 8');
    expect(own.files[0]!.hunks).toEqual([{ line: lineOfNode(MAIN_SPEC, 'pricing.card.pro')!, del: ['      <Card aria-label="Pro" className="p-6 ring-2 ring-primary">'], add: ['      <Card aria-label="Pro" className="p-6 ring-2 ring-primary rounded-[8px]">'] }]);
    const set = setAt(MAIN_SPEC, ['nodes', 'pricing.card.pro', 'radius'], 8);
    expect(title(['nodes', 'pricing.card.pro', 'radius'], 12, set)).toBe('Pro card radius 8 → 12');
    expect(title(['nodes', 'pricing.card.pro', 'radius'], undefined, set)).toBe('Pro card radius 8 → from the theme');
    // The theme's own radius is one line of theme.css, as before.
    expect(edit(MAIN_SPEC, ['tokens', '--radius-lg'], '20px').files).toEqual([{ file: TOKEN_FILE, hunks: [{ line: 15, del: ['  --radius-lg: 14px;'], add: ['  --radius-lg: 20px;'] }] }]);
  });
  test('the Vite config has the Pyro plugin that "Add Pyro Studio" puts in', () => {
    const lines = fileText(MAIN_SPEC, 'apps/fe/vite.config.ts');
    expect(lines).toContain("import { pyroStudio } from '@povio/pyro/vite';");
    expect(lines.some((l) => l.includes('pyroStudio()'))).toBe(true);
  });
});

describe('a conflict in plain words', () => {
  const conflict = (path: Path, base: Json | undefined, theirs: Json | undefined, mine: Json | undefined, name?: string): Conflict => ({ path, title: title(path, mine), file: '', ...(name ? { name } : {}), base, theirs, mine });
  test('names the thing and shows both values when they are short, as model.md says it', () => {
    expect(conflictWords(conflict(['nodes', 'pricing.card.pro', 'padding'], 24, 16, 12), 'main')).toBe('Both changed the Pro card padding: main has 16, yours 12.');
    expect(conflictWords(conflict(['nodes', 'pricing.card.pro.cta', 'text'], 'Upgrade to Pro', 'Go Pro', 'Upgrade now'), 'main')).toBe('Both changed the Pro button text: main has "Go Pro", yours "Upgrade now".');
    expect(conflictWords(conflict(['tokens', '--radius-lg'], '14px', '16px', '12px'), 'main')).toBe('Both changed the large radius: main has 16px, yours 12px.');
    expect(conflictWords(conflict(['data', 'tables', 'subscriptions', 'columns', 'interval', 'default'], 'month', 'year', 'week'), 'main')).toBe('Both changed column interval of subscriptions: main has year, yours week.');
  });
  test('a test step reads as its words, under the test it belongs to, with no quotes inside quotes', () => {
    const step3 = TESTS_STEP('Click Upgrade on the Pro card', 'Upgrade');
    const words = conflictWords(conflict(['tests', 'upgrade-to-pro', 'steps', 2], step3, TESTS_STEP('Click Upgrade to Pro on the Pro card', 'Upgrade to Pro'), TESTS_STEP('Click Upgrade now on the Pro card', 'Upgrade now'), 'Upgrade to Pro from pricing'), 'main');
    expect(words).toBe('Both changed step 3 of Upgrade to Pro from pricing: main has "Click Upgrade to Pro on the Pro card", yours "Click Upgrade now on the Pro card".');
    expect(words.match(/"/g)).toHaveLength(4);
  });
  test('for structured values it says what each side did, never "a different value"', () => {
    const plan = { ticket: 'ACME-142', status: 'approved', items: [{ id: 'a' }] };
    const words = conflictWords(conflict(['studio', 'plans', 'ACME-142'], plan, { ...plan, status: 'draft' }, { ...plan, items: [{ id: 'a' }, { id: 'b' }] }), 'main');
    expect(words).toBe('Both changed the plan for ACME-142: main changed its status, yours changed its items.');
    expect(conflictWords(conflict(['nodes', 'pricing.card.pro', 'padding'], 24, undefined, 12), 'main')).toBe('Both changed the Pro card padding: main removed it, yours set it to 12.');
    expect(conflictWords(conflict(['nodes', 'pricing.card.pro.badge', 'hidden'], false, true, false), 'main')).toBe('Both changed the Pro badge: main hid it, yours showed it.');
    expect(conflictWords(conflict(['features', 'annualBilling'], false, true, false), 'The pushed change')).toBe('Both changed the feature annual billing: the pushed change turned it on, yours turned it off.');
    for (const w of [words]) expect(w).not.toContain('a different value');
  });
});

describe('demos', () => {
  test('a demo is a file in .pyro-studio/demos, and its edits are named after the demo', () => {
    const narration = edit(MAIN_SPEC, ['studio', 'demos', 'upgrade-to-pro', 'steps', 1, 'narration'], 'Choose Pro. It is billed yearly by default.');
    expect(narration).toMatchObject({ title: 'Change step 2 of demo "Upgrade to Pro"', layer: 'demo' });
    expect(narration.files.map((f) => f.file)).toEqual([DEMO_FILE('upgrade-to-pro')]);
    expect(fileText(MAIN_SPEC, DEMO_FILE('upgrade-to-pro')).slice(0, 3)).toEqual(["import { defineDemo } from '@povio/pyro/studio';", '', 'export default defineDemo({']);
    expect(title(['studio', 'demos', 'upgrade-to-pro', 'name'], 'Go Pro')).toBe('Rename demo "Upgrade to Pro" → "Go Pro"');
    expect(title(['studio', 'demos', 'first-day', 'status'], 'ready')).toBe('Mark demo "Your first day" as ready');
  });
});
