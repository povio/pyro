// Run by `test/wright-profile.test.ts` against a real `pyro serve --fork`: PYRO_WS is that server,
// PYRO_PROFILE the id of a profile it booted (the page, with `window.signedIn` and a stored token).
import { expect, test } from '../../src/wright/index';

const app = process.env.APP_URL!;
test.use({ pyroProfile: Number(process.env.PYRO_PROFILE), baseURL: app, viewport: { width: 700, height: 500 }, deviceScaleFactor: 2 });

test('a test starts in the profile, at its own size', async ({ page, browser }) => {
  expect(page.url()).toBe(`${app}/`);
  expect(await page.evaluate(() => (window as any).signedIn)).toBe(true);
  expect(await page.evaluate(() => localStorage.getItem('token'))).toBe('t-1');
  expect(await page.evaluate(() => [innerWidth, innerHeight, devicePixelRatio])).toEqual([700, 500, 2]);
  await expect(page.getByRole('heading', { name: 'Home' })).toBeVisible();
  expect((browser as any)._stats).toBeDefined();
});

test('what one test does stays in its fork', async ({ page }) => {
  expect(await page.evaluate(() => (window as any).dirty)).toBeUndefined();
  await page.evaluate(() => ((window as any).dirty = true));
  await page.evaluate(() => localStorage.setItem('token', 'changed'));
});

test('the next test starts from the profile again', async ({ page }) => {
  expect(await page.evaluate(() => (window as any).dirty)).toBeUndefined();
  expect(await page.evaluate(() => localStorage.getItem('token'))).toBe('t-1');
});

test('a route mock added by the test answers on top', async ({ page }) => {
  await page.route('**/api/data', (route) => route.fulfill({ json: { n: 2 } }));
  expect(await page.evaluate(() => fetch('/api/data').then((r) => r.json()))).toEqual({ n: 2 });
});

test('goto is a real navigation and the context is the profile\'s', async ({ page, context }) => {
  await page.goto('/other');
  expect(page.url()).toBe(`${app}/other`);
  await expect(page.getByRole('heading', { name: 'Other' })).toBeVisible();
  expect(await page.evaluate(() => (window as any).signedIn)).toBeUndefined();
  expect(context.pages()).toHaveLength(1);
  // The token the profile stored is the origin's: the new document has it too.
  expect(await page.evaluate(() => localStorage.getItem('token'))).toBe('t-1');
});

test('a second page of the context is a fresh page in the same browser context', async ({ page, context }) => {
  const second = await context.newPage();
  await second.goto('/other');
  expect(await second.evaluate(() => localStorage.getItem('token'))).toBe('t-1');
  expect(await second.evaluate(() => (window as any).dirty)).toBeUndefined();
  expect(await page.evaluate(() => (window as any).signedIn)).toBe(true);
});

test.describe('emulation of the test', () => {
  test.use({ colorScheme: 'dark', locale: 'de-DE', viewport: { width: 320, height: 480 } });
  test('applies to the taken page', async ({ page }) => {
    expect(await page.evaluate(() => [matchMedia('(prefers-color-scheme: dark)').matches, navigator.language, innerWidth])).toEqual([true, 'de-DE', 320]);
  });
});
