// Regression tests for Playwright compatibility fixes:
// - getByTestId(RegExp)
// - page.request sharing BrowserContext's cookie jar (including HttpOnly)
// - page.touchscreen.tap(x, y)
// - page.addStyleTag(...) / page.addScriptTag(...) returning ElementHandle
// - locator.click() on <form method="post"> waiting for 303 redirect completion
// - locator.click() inside Radix-style dialogs / sheets / portals
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test } from './fixtures';
import { chromium } from '../../src/wright/index';

let server: Server;
let SITE = '';

test.beforeAll(async () => {
  server = createServer((req, res) => {
    const url = new URL(req.url!, 'http://site');
    const path = url.pathname;
    if (path === '/set-httponly') {
      res.writeHead(200, {
        'content-type': 'text/html',
        'set-cookie': 'session=secret123; Path=/; HttpOnly; SameSite=Lax',
      });
      res.end('<!doctype html><html><body>signed in</body></html>');
      return;
    }
    if (path === '/echo-cookie') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ cookie: req.headers.cookie ?? '' }));
      return;
    }
    if (path === '/api-login' && req.method === 'POST') {
      res.writeHead(303, {
        'set-cookie': 'api_session=from_redirect; Path=/; HttpOnly',
        location: '/echo-cookie',
      });
      res.end();
      return;
    }
    if (path === '/gate') {
      res.writeHead(200, { 'content-type': 'text/html' });
      res.end(`<!doctype html><html><body>
        <form method="post" action="/gate-submit">
          <input name="code" value="ok" />
          <button type="submit">Enter</button>
        </form>
      </body></html>`);
      return;
    }
    if (path === '/gate-submit' && req.method === 'POST') {
      // Delay > SETTLE_MAX (1000ms) to verify click waits for the 303 redirect, not just 1s settle.
      setTimeout(() => {
        res.writeHead(303, {
          'set-cookie': 'gate=passed; Path=/; HttpOnly',
          location: '/gate-done',
        });
        res.end();
      }, 1200);
      return;
    }
    if (path === '/gate-done') {
      const hasCookie = (req.headers.cookie ?? '').includes('gate=passed');
      res.writeHead(200, { 'content-type': 'text/html' });
      res.end(`<!doctype html><html><body><h1>${hasCookie ? 'Welcome' : 'Denied'}</h1></body></html>`);
      return;
    }
    if (path === '/gated-app' || path === '/gated-app/sub') {
      if (!(req.headers.cookie ?? '').includes('rb_gate=ok')) {
        res.writeHead(307, { location: '/gate' });
        res.end();
        return;
      }
      res.writeHead(200, { 'content-type': 'text/html' });
      res.end(`<!doctype html><html><body><h1>Gated Shell</h1><div id="path"></div><script>
        const render = () => (document.getElementById('path').textContent = location.pathname);
        addEventListener('popstate', render);
        render();
      </script></body></html>`);
      return;
    }
    res.writeHead(404).end('not found');
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  SITE = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

test.afterAll(() => {
  server.closeAllConnections();
  server.close();
});

test('getByTestId supports RegExp patterns and exact strings', async ({ page }) => {
  await page.setContent(`
    <div data-testid="admin-nav-users">Users</div>
    <div data-testid="admin-nav-billing">Billing</div>
    <div data-testid="user-card">Card</div>
    <div data-testid="ADMIN-footer">Footer</div>
    <iframe srcdoc='<button data-testid="frame-btn-1">Inside</button>'></iframe>
  `);
  await expect(page.getByTestId(/^admin-nav-/)).toHaveCount(2);
  await expect(page.getByTestId(/^admin-/i)).toHaveCount(3);
  await expect(page.getByTestId('admin-nav-users')).toHaveCount(1);
  // String match stays exact (not substring).
  await expect(page.getByTestId('admin-nav')).toHaveCount(0);
  // FrameLocator also accepts RegExp.
  await expect(page.frameLocator('iframe').getByTestId(/^frame-btn-\d+$/)).toHaveText('Inside');
});

test('page.request shares BrowserContext cookie jar including HttpOnly cookies', async ({ page, context }) => {
  // 1. HttpOnly cookie set during page navigation is sent by page.request.
  await page.goto(`${SITE}/set-httponly`);
  expect(await page.evaluate(() => document.cookie)).toBe('');
  const r1 = await page.request.get(`${SITE}/echo-cookie`);
  expect(await r1.json()).toEqual({ cookie: 'session=secret123' });

  // 2. HttpOnly cookie added via context.addCookies is sent by page.request.
  await context.addCookies([{ name: 'extra', value: 'v2', url: SITE, httpOnly: true }]);
  const r2 = await page.request.get(`${SITE}/echo-cookie`);
  const body2 = await r2.json();
  expect(body2.cookie).toContain('session=secret123');
  expect(body2.cookie).toContain('extra=v2');

  // 3. Set-Cookie returned on a 303 redirect from page.request.post is stored back in context and sent on the redirected GET.
  const r3 = await page.request.post(`${SITE}/api-login`);
  expect(r3.status()).toBe(200);
  const body3 = await r3.json();
  expect(body3.cookie).toContain('api_session=from_redirect');
  const jar = await context.cookies(SITE);
  expect(jar.some((c) => c.name === 'api_session' && c.value === 'from_redirect' && c.httpOnly)).toBe(true);
});

test('page.touchscreen.tap dispatches touch and click when hasTouch is enabled', async ({ browser }) => {
  const ctx = await browser.newContext({ hasTouch: true });
  const page = await ctx.newPage();
  await page.setContent(`
    <button id="btn" style="position:fixed;left:20px;top:20px;width:120px;height:60px">Tap me</button>
    <script>
      window.events = [];
      const btn = document.getElementById('btn');
      for (const t of ['touchstart', 'touchend', 'click']) {
        btn.addEventListener(t, () => window.events.push(t));
      }
    </script>
  `);
  await page.touchscreen.tap(60, 50);
  const events = await page.evaluate(() => (window as any).events);
  expect(events).toEqual(['touchstart', 'touchend', 'click']);
  await ctx.close();
});

test('page.addStyleTag and page.addScriptTag return an ElementHandle', async ({ page }) => {
  await page.setContent('<div id="box">Hello</div>');
  const styleTag = await page.addStyleTag({ content: '#box { color: rgb(255, 0, 0); }' });
  expect(styleTag).not.toBeNull();
  expect(await page.locator('#box').evaluate((el) => getComputedStyle(el).color)).toBe('rgb(255, 0, 0)');
  await styleTag.evaluate((el) => el.remove());
  expect(await page.locator('#box').evaluate((el) => getComputedStyle(el).color)).not.toBe('rgb(255, 0, 0)');

  const scriptTag = await page.addScriptTag({ content: 'window.__added = 42;' });
  expect(scriptTag).not.toBeNull();
  expect(await page.evaluate(() => (window as any).__added)).toBe(42);
  await scriptTag.evaluate((el) => el.remove());
});

test('locator.click on classic <form method="post"> waits for 303 redirect completion', async ({ page }) => {
  await page.goto(`${SITE}/gate`);
  await page.getByRole('button', { name: 'Enter' }).click();
  expect(page.url()).toBe(`${SITE}/gate-done`);
  await expect(page.getByRole('heading', { name: 'Welcome' })).toBeVisible();
});

test('locator.click works on Radix-style dialogs, sheets, and portals', async ({ page }) => {
  await page.setContent(`
    <style>
      body { margin: 0; min-height: 2500px; }
      @keyframes slideIn {
        from { transform: translateX(100%); }
        to { transform: translateX(0); }
      }
      .overlay {
        position: fixed;
        inset: 0;
        z-index: 50;
        background: rgba(0, 0, 0, 0.5);
        backdrop-filter: blur(4px);
      }
      .dialog-transform {
        position: fixed;
        left: 50%;
        top: 50%;
        transform: translate(-50%, -50%);
        z-index: 50;
        background: white;
        padding: 24px;
        width: 360px;
      }
      .dialog-translate {
        position: fixed;
        left: 50%;
        top: 50%;
        translate: -50% -50%;
        z-index: 50;
        background: white;
        padding: 24px;
        width: 360px;
      }
      .sheet {
        position: fixed;
        top: 0;
        bottom: 0;
        right: 0;
        width: 320px;
        z-index: 50;
        background: white;
        padding: 24px;
        animation: slideIn 150ms ease-out;
      }
    </style>
    <div id="app">
      <div style="height: 1200px"></div>
      <button id="open-dialog">Open Dialog</button>
      <button id="open-tw4">Open TW4 Dialog</button>
      <button id="open-sheet">Open Sheet</button>
      <div id="result">none</div>
    </div>
    <script>
      function openPortal(cls, label) {
        document.body.style.pointerEvents = 'none';
        document.body.style.overflow = 'hidden';
        document.getElementById('app').setAttribute('aria-hidden', 'true');
        const overlay = document.createElement('div');
        overlay.className = 'overlay';
        overlay.style.pointerEvents = 'auto';
        overlay.setAttribute('aria-hidden', 'true');
        const dialog = document.createElement('div');
        dialog.setAttribute('role', 'dialog');
        dialog.className = cls;
        dialog.style.pointerEvents = 'auto';
        const btn = document.createElement('button');
        btn.textContent = label;
        btn.onclick = () => {
          document.getElementById('result').textContent = label + ' clicked';
          overlay.remove();
          dialog.remove();
          document.body.style.pointerEvents = '';
          document.body.style.overflow = '';
          document.getElementById('app').removeAttribute('aria-hidden');
        };
        dialog.appendChild(btn);
        document.body.appendChild(overlay);
        document.body.appendChild(dialog);
      }
      document.getElementById('open-dialog').onclick = () => openPortal('dialog-transform', 'Confirm Dialog');
      document.getElementById('open-tw4').onclick = () => openPortal('dialog-translate', 'Confirm TW4');
      document.getElementById('open-sheet').onclick = () => openPortal('sheet', 'Confirm Sheet');
    </script>
  `);

  // Scroll down first, then open and click inside transform dialog.
  await page.locator('#open-dialog').click();
  await page.getByRole('button', { name: 'Confirm Dialog' }).click();
  await expect(page.locator('#result')).toHaveText('Confirm Dialog clicked');

  // Open and click inside Tailwind v4 individual `translate:` dialog.
  await page.locator('#open-tw4').click();
  await page.getByRole('button', { name: 'Confirm TW4' }).click();
  await expect(page.locator('#result')).toHaveText('Confirm TW4 clicked');

  // Open and click inside animated Sheet.
  await page.locator('#open-sheet').click();
  await page.getByRole('button', { name: 'Confirm Sheet' }).click();
  await expect(page.locator('#result')).toHaveText('Confirm Sheet clicked');
});

test('locator.click works inside scrollable/animated Radix dialog with body[data-scroll-locked]', async ({ page }) => {
  await page.setContent(`
    <style>
      body { margin: 0; min-height: 2000px; }
      body[data-scroll-locked] { overflow: hidden !important; pointer-events: none !important; }
      @keyframes zoomIn {
        from { opacity: 0; transform: translate(-50%, -50%) scale(0.95); }
        to { opacity: 1; transform: translate(-50%, -50%) scale(1); }
      }
      .overlay {
        position: fixed;
        inset: 0;
        z-index: 50;
        background: rgba(0, 0, 0, 0.5);
        pointer-events: auto;
      }
      .dialog {
        position: fixed;
        left: 50%;
        top: 50%;
        transform: translate(-50%, -50%);
        z-index: 50;
        width: 360px;
        max-height: 220px;
        overflow-y: auto;
        background: white;
        padding: 16px;
        pointer-events: auto;
        animation: zoomIn 150ms ease-out;
      }
    </style>
    <div id="out">idle</div>
    <div class="overlay" aria-hidden="true"></div>
    <div role="dialog" class="dialog">
      <div style="height: 400px">Tall form content</div>
      <button id="submit-bottom" type="button">Submit Request</button>
    </div>
    <script>
      window.scrollTo(0, 800);
      document.body.setAttribute('data-scroll-locked', '1');
      document.getElementById('submit-bottom').onclick = () => {
        document.getElementById('out').textContent = 'submitted';
      };
    </script>
  `);
  await page.getByRole('button', { name: 'Submit Request' }).click({ timeout: 5000 });
  await expect(page.locator('#out')).toHaveText('submitted');
});

test('locator.click works inside Radix popper portal wrapper with transform translate when body has pointer-events: none', async ({ page }) => {
  await page.setContent(`
    <style>
      body { margin: 0; min-height: 2000px; }
      body[data-scroll-locked] { overflow: hidden !important; pointer-events: none !important; }
      .overlay { position: fixed; inset: 0; z-index: 50; background: rgba(0,0,0,0.4); pointer-events: auto; }
      .popper-wrapper { position: fixed; left: 0; top: 0; transform: translate(180px, 160px); z-index: 50; min-width: max-content; }
      .menu { background: white; border: 1px solid #ccc; padding: 8px; pointer-events: auto; }
    </style>
    <div id="picked">none</div>
    <div class="overlay" aria-hidden="true"></div>
    <div data-radix-popper-content-wrapper class="popper-wrapper">
      <div role="menu" class="menu">
        <div role="menuitem" id="item1">Delete</div>
      </div>
    </div>
    <script>
      window.scrollTo(0, 600);
      document.body.setAttribute('data-scroll-locked', '1');
      document.getElementById('item1').onclick = () => {
        document.getElementById('picked').textContent = 'deleted';
      };
    </script>
  `);
  await page.getByRole('menuitem', { name: 'Delete' }).click({ timeout: 5000 });
  await expect(page.locator('#picked')).toHaveText('deleted');
});

test('locator.scrollIntoViewIfNeeded centers offscreen elements instead of pinning to bottom edge', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.setContent(`
    <div style="height: 2000px"></div>
    <button id="target" style="height: 40px">Target</button>
    <div style="height: 2000px"></div>
  `);
  await page.locator('#target').scrollIntoViewIfNeeded();
  const box = await page.locator('#target').boundingBox();
  expect(box).not.toBeNull();
  // Centered in an 800px viewport (~380px), not pinned to the bottom edge (~760px).
  expect(box!.y).toBeGreaterThan(250);
  expect(box!.y).toBeLessThan(500);
});

test('BootSpec cookies pre-boot gated pages and stay pooled when test adds matching cookie', async () => {
  const gateCookie = { name: 'rb_gate', value: 'ok', domain: '127.0.0.1', path: '/', httpOnly: true, sameSite: 'Lax' as const };
  const b = await chromium.launch({
    boot: [{ url: `${SITE}/gated-app`, routes: `${SITE}/gated-app/**`, pool: 1, cookies: [gateCookie] }],
  });
  try {
    // 1. Direct goto uses pre-booted page behind the HttpOnly gate.
    const ctx1 = await b.newContext();
    const p1 = await ctx1.newPage();
    await p1.goto(`${SITE}/gated-app/sub`);
    await expect(p1.getByRole('heading', { name: 'Gated Shell' })).toBeVisible();
    await expect(p1.locator('#path')).toHaveText('/gated-app/sub');
    expect((b as any)._stats.pooled).toBe(1);
    await ctx1.close();

    // 2. Context that also calls addCookies with the same gate cookie (e.g. passGate helper) still hits the pool.
    const ctx2 = await b.newContext();
    await ctx2.addCookies([gateCookie]);
    const p2 = await ctx2.newPage();
    await p2.goto(`${SITE}/gated-app/sub`);
    await expect(p2.getByRole('heading', { name: 'Gated Shell' })).toBeVisible();
    expect((b as any)._stats.pooled).toBe(2);
    await ctx2.close();
  } finally {
    await b.close();
  }
});
