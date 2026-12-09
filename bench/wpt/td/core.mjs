// The commands testdriver-vendor.js has always had: coordinates arrive in the calling frame's viewport (or, for an
// element origin, in the viewport of the frame the element is in, named by `at.frame`) and are mapped to the page's
// viewport here, through the frame elements around the frame (`ctx.off()`, `frameMap`). They carry their fields at the
// top level of the message (`{cmd:'click', at}`), so a handler receives that whole message as `args`.

// WebDriver's key codes (the Private Use Area values testdriver.js and test pages send) as Playwright key names. The
// right-hand modifiers and the numpad keys keep their location (Playwright's `ShiftRight`, `Numpad7`: location 2 and 3).
const KEYS = {
  '': 'Unidentified', '': 'Cancel', '': 'Help', '': 'Backspace', '': 'Tab', '': 'Clear',
  '': 'Enter', '': 'NumpadEnter', '': 'Shift', '': 'Control', '': 'Alt', '': 'Pause',
  '': 'Escape', '': ' ', '': 'PageUp', '': 'PageDown', '': 'End', '': 'Home',
  '': 'ArrowLeft', '': 'ArrowUp', '': 'ArrowRight', '': 'ArrowDown', '': 'Insert',
  '': 'Delete', '': ';', '': '=',
  '': 'F1', '': 'F2', '': 'F3', '': 'F4', '': 'F5',
  '': 'F6', '': 'F7', '': 'F8', '': 'F9', '': 'F10', '': 'F11', '': 'F12',
  '': 'Meta', '': 'ZenkakuHankaku', '': 'ShiftRight', '': 'ControlRight', '': 'AltRight',
  '': 'MetaRight',
  // The numpad's navigation keys (NumLock off, which is how Playwright's layout has them: key PageUp, code Numpad9).
  '': 'Numpad9', '': 'Numpad3', '': 'Numpad1', '': 'Numpad7', '': 'Numpad4',
  '': 'Numpad8', '': 'Numpad6', '': 'Numpad2', '': 'Numpad0',
};
// The keys Playwright's layout cannot say as WebDriver means them, sent as the key events they are: the numpad with
// NumLock on (key "0", code Numpad0, location 3, keypad) and the numpad's Delete (its layout gives "\0").
const RAW_KEYS = {
  '': ['0', 'Numpad0', 96], '': ['1', 'Numpad1', 97], '': ['2', 'Numpad2', 98], '': ['3', 'Numpad3', 99],
  '': ['4', 'Numpad4', 100], '': ['5', 'Numpad5', 101], '': ['6', 'Numpad6', 102], '': ['7', 'Numpad7', 103],
  '': ['8', 'Numpad8', 104], '': ['9', 'Numpad9', 105], '': ['*', 'NumpadMultiply', 106],
  '': ['+', 'NumpadAdd', 107], '': [',', 'NumpadComma', 108], '': ['-', 'NumpadSubtract', 109],
  '': ['.', 'NumpadDecimal', 110], '': ['/', 'NumpadDivide', 111],
  '': ['Delete', 'NumpadDecimal', 46, false],
};
const MODIFIER = /^(Shift|Control|Alt|Meta)(Left|Right)?$/;
const MODIFIER_BIT = { Alt: 1, Control: 2, Meta: 4, Shift: 8 };
// Playwright's name for a WebDriver key value (a character stays itself).
const keyName = (v) => KEYS[v] ?? v;
const modifierOf = (name) => MODIFIER.exec(name)?.[1];
const BUTTONS = ['left', 'middle', 'right'];
// WebDriver's pointer buttons (0 left, 1 middle, 2 right, 3 back, 4 forward) as CDP names and `buttons` bits.
const CDP_BUTTONS = ['left', 'middle', 'right', 'back', 'forward'];
const BUTTON_BITS = [1, 4, 2, 8, 16];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// The keyboard of a page for the key actions: Playwright's keyboard, plus the keys it cannot say (RAW_KEYS) over CDP.
// `held` (the page's, it outlives a call) is the set of modifiers down, which the pointer events sent over CDP carry.
function keyboard(page, session, held) {
  const mask = () => [...held].reduce((m, k) => m | MODIFIER_BIT[modifierOf(k)], 0);
  const raw = async (type, v) => {
    const [key, code, vk, text = true] = RAW_KEYS[v];
    await (await session()).send('Input.dispatchKeyEvent', {
      type: type === 'keyDown' && text ? 'keyDown' : type === 'keyDown' ? 'rawKeyDown' : 'keyUp', key, code, location: 3, isKeypad: true,
      windowsVirtualKeyCode: vk, modifiers: mask(), ...(type === 'keyDown' && text ? { text: key } : {}),
    });
  };
  return {
    mask,
    async down(v) {
      if (RAW_KEYS[v]) return raw('keyDown', v);
      const k = keyName(v);
      if (modifierOf(k)) held.add(k);
      await page.keyboard.down(k);
    },
    async up(v) {
      if (RAW_KEYS[v]) return raw('keyUp', v);
      const k = keyName(v);
      held.delete(k);
      await page.keyboard.up(k);
    },
    async press(v) { await this.down(v); await this.up(v); },
    async type(text) { await page.keyboard.type(text); },
  };
}

// The affine map (x' = a x + c y + e, y' = b x + d y + f) from a frame's viewport to the page's viewport.
const IDENTITY = { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };
const apply = (m, x, y) => ({ x: m.a * x + m.c * y + m.e, y: m.b * x + m.d * y + m.f });
// `p` after `l`.
const compose = (p, l) => ({
  a: p.a * l.a + p.c * l.b, b: p.b * l.a + p.d * l.b, c: p.a * l.c + p.c * l.d, d: p.b * l.c + p.d * l.d,
  e: p.a * l.e + p.c * l.f + p.e, f: p.b * l.e + p.d * l.f + p.f,
});

// The map of a frame element's content box into its own document's viewport (runs in that document): the content box's
// origin (border plus padding), through the CSS transforms of the element and its ancestors. A transform changes the
// element's box into a parallelogram whose center is the center of its client rect; its linear part is the product of
// the transforms of the element and its ancestors (an ancestor's transform-origin only moves the box).
function measureFrameElement(e) {
  const s = getComputedStyle(e), r = e.getBoundingClientRect();
  const ix = e.clientLeft + parseFloat(s.paddingLeft), iy = e.clientTop + parseFloat(s.paddingTop);
  let m = null;
  try {
    for (let n = e; n && n.nodeType === 1; n = n.parentElement) {
      const t = getComputedStyle(n).transform;
      if (t && t !== 'none') m = new DOMMatrix(t).multiply(m ?? new DOMMatrix());
    }
  } catch { m = null; }
  if (!m || (m.a === 1 && m.b === 0 && m.c === 0 && m.d === 1)) return { a: 1, b: 0, c: 0, d: 1, e: r.left + ix, f: r.top + iy };
  const cx = r.left + r.width / 2, cy = r.top + r.height / 2, hx = e.offsetWidth / 2, hy = e.offsetHeight / 2;
  return { a: m.a, b: m.b, c: m.c, d: m.d, e: cx + m.a * (ix - hx) + m.c * (iy - hy), f: cy + m.b * (ix - hx) + m.d * (iy - hy) };
}

// A frame's viewport in the page's: its frame elements' maps composed, outermost last.
export async function frameMap(frame) {
  const parent = frame.parentFrame();
  if (!parent) return IDENTITY;
  const el = await frame.frameElement();
  const local = await el.evaluate(measureFrameElement);
  return compose(await frameMap(parent), local);
}
// What the call's `ctx.off()` is: the calling frame's map, with its origin as `x`, `y` (the offset of old).
export async function frameOffset(frame) {
  const m = await frameMap(frame);
  return { ...m, x: m.e, y: m.f };
}

// The frame the page marked with `data-pyro-td-frame` (testdriver-vendor.js: the frame element of an action's element
// origin that is in another frame than the caller's), found in whichever frame holds the marked element.
async function markedFrame(page, id) {
  if (id === 'main') return page.mainFrame();
  for (const f of page.frames()) {
    const handle = await f.$(`[data-pyro-td-frame="${id}"]`).catch(() => null);
    const inner = await handle?.contentFrame();
    if (inner) return inner;
  }
  throw new Error('testdriver: the frame of the element is gone');
}

// Element Send Keys: modifiers held until the end (or a second press), the rest typed key by key.
async function sendKeys(kbd, keys) {
  const held = [];
  for (const ch of keys) {
    if (modifierOf(keyName(ch))) {
      const i = held.indexOf(ch);
      if (i >= 0) { held.splice(i, 1); await kbd.up(ch); } else { held.push(ch); await kbd.down(ch); }
    } else if (KEYS[ch] || RAW_KEYS[ch]) await kbd.press(ch);
    else await kbd.type(ch);
  }
  for (const k of held.reverse()) await kbd.up(k);
}

// A pen's tilt (degrees, as CDP takes it) from altitude and azimuth angles (radians), as Pointer Events converts them.
function tiltOf(altitude, azimuth) {
  const t = Math.tan(altitude);
  const f = (v) => (Math.abs(t) < 1e-12 ? (Math.abs(v) < 1e-12 ? 0 : Math.sign(v) * 90) : (Math.atan(v / t) * 180) / Math.PI);
  return { tiltX: Math.round(f(Math.cos(azimuth))), tiltY: Math.round(f(Math.sin(azimuth))) };
}

// Key of the mouse's last position in `devices` (not a source id: ids are strings the page chooses).
const MOUSE_AT = Symbol('mouse position');

// Perform Actions: tick by tick across the sources, each tick as long as its longest pause or move.
//
// A pointer source with `parameters.pointerType: 'touch'` plays as touch through Input.dispatchTouchEvent (`touch`: the
// page's CDP session): its own position, one stable touch id, and every active touch in each message, so several touch
// sources are one multi-touch gesture. Moves of down touches in one tick are interpolated together, in real time (the
// engine's gesture velocity reads the event times). A mouse source plays through Playwright's mouse (its back and
// forward buttons, which Playwright's mouse has not, over CDP). A pen source plays as pen over CDP
// (Input.dispatchMouseEvent with `pointerType: 'pen'`: the action's pressure, tangential pressure, tilt and twist, and
// the cumulative `buttons`). Pointer positions and pressed buttons outlive the call (`devices`), as WebDriver's input
// state does. Wheel sources send the wheel event at the point without moving the pointer.
async function actions(env, sources) {
  const { page, frame, off, touch, touchState, devices, kbd, session, frameOf } = env;
  const ticks = Math.max(0, ...sources.map((s) => s.actions.length));
  const frameMaps = new Map();
  // A frame's viewport in the page's, per call (an element origin names its frame by the page's marker).
  const mapOf = async (id) => {
    if (id === undefined) return off;
    if (!frameMaps.has(id)) frameMaps.set(id, frameMap(await frameOf(id)));
    return frameMaps.get(id);
  };
  // Touch state outlives the call (a gesture may continue in the next one): per source id, one stable touch id.
  const touches = new Map(), pointers = new Map();
  for (const s of sources) {
    if (s.type !== 'pointer') continue;
    if (s.parameters?.pointerType === 'touch') {
      if (!touchState.has(s.id)) touchState.set(s.id, { id: touchState.size, x: 0, y: 0, down: false, radiusX: 1, radiusY: 1, force: 0.5 });
      touches.set(s, touchState.get(s.id));
    } else {
      // Click count, as Chrome's WebDriver counts it: a press of the same button at the same spot within 500 ms of the
      // last one counts one more (a double click's second press carries detail 2).
      // A mouse source the page has not named before starts where the mouse is: there is one mouse, and an action
      // sequence with a new source id (each `new test_driver.Actions()` makes one) that only releases the button
      // releases it where the last sequence left the pointer, as in Chrome (`MOUSE_AT` below keeps that point).
      if (!devices.has(s.id)) {
        const at = s.parameters?.pointerType === 'pen' ? undefined : devices.get(MOUSE_AT);
        devices.set(s.id, { x: at?.x ?? 0, y: at?.y ?? 0, buttons: new Set(), button: 'none', last: null, clicks: 1, mouse: s.parameters?.pointerType !== 'pen' });
      }
      pointers.set(s, devices.get(s.id));
    }
  }
  const points = () => [...touchState.values()].filter((t) => t.down).map((t) => ({
    x: t.x, y: t.y, id: t.id, radiusX: t.radiusX, radiusY: t.radiusY, force: t.force,
  }));
  // A pointer event over CDP (a pen, or a mouse button Playwright's mouse has not).
  const cdp = async (dev, pen, type, a, x, y, button, extra = {}) => {
    const buttons = [...dev.buttons].reduce((m, b) => m | (BUTTON_BITS[b] ?? 0), 0);
    const p = { type, x, y, button, buttons, modifiers: kbd.mask(), ...extra };
    if (pen) {
      let { tiltX, tiltY } = a;
      if (tiltX === undefined && tiltY === undefined && (a.altitudeAngle !== undefined || a.azimuthAngle !== undefined)) {
        ({ tiltX, tiltY } = tiltOf(a.altitudeAngle ?? Math.PI / 2, a.azimuthAngle ?? 0));
      }
      Object.assign(p, {
        pointerType: 'pen', force: a.pressure ?? (buttons ? 0.5 : 0), tangentialPressure: a.tangentialPressure ?? 0,
        tiltX: tiltX ?? 0, tiltY: tiltY ?? 0, twist: a.twist ?? 0,
      });
    } else p.force = buttons ? 0.5 : 0;
    await (await session()).send('Input.dispatchMouseEvent', p);
  };
  for (let i = 0; i < ticks; i++) {
    let wait = 0;
    const moves = [];
    let hasDown = false;
    const ups = [];
    for (const s of sources) {
      const a = s.actions[i];
      if (!a) continue;
      const tp = touches.get(s), dev = pointers.get(s);
      const pen = s.parameters?.pointerType === 'pen';
      const target = async () => {
        const x = a.x ?? 0, y = a.y ?? 0;
        if (a.origin === 'pointer') {
          const from = tp ?? dev ?? { x: 0, y: 0 };
          return { x: from.x + x, y: from.y + y };
        }
        if (a.origin === 'element') {
          // The element's center now (WebDriver measures an origin as the action is performed), asked of the
          // frame that sent the sequence; the point sent with it when the element is gone.
          const now = a.ref === undefined || !frame ? null : await frame.evaluate((ref) => window.__pyroTdMeasure?.(ref) ?? null, a.ref).catch(() => null);
          const at = apply(await mapOf(a.at.frame), now?.x ?? a.at.x, now?.y ?? a.at.y);
          return { x: at.x + x, y: at.y + y };
        }
        const at = apply(off, x, y);
        return { x: at.x, y: at.y };
      };
      if (tp && (a.type === 'pointerMove' || a.type === 'pointerDown' || a.type === 'pointerUp' || a.type === 'pointerCancel')) {
        if (a.width !== undefined) tp.radiusX = a.width / 2;
        if (a.height !== undefined) tp.radiusY = a.height / 2;
        if (a.pressure !== undefined) tp.force = a.pressure;
        if (a.type === 'pointerMove') {
          const t = await target(), d = a.duration ?? 0;
          if (tp.down) moves.push({ tp, from: { x: tp.x, y: tp.y }, to: t, d });
          else { tp.x = t.x; tp.y = t.y; }
          wait = Math.max(wait, d);
        } else if (a.type === 'pointerDown') {
          if (!tp.down) { tp.down = true; hasDown = true; }
        } else if (a.type === 'pointerUp') {
          if (tp.down) {
            ups.push({ x: tp.x, y: tp.y, id: tp.id, radiusX: tp.radiusX, radiusY: tp.radiusY, force: tp.force });
            tp.down = false;
          }
        } else if (points().length) {
          await touch('touchCancel', []);
          for (const t of touchState.values()) t.down = false;
        }
        continue;
      }
      switch (a.type) {
        case 'pause': wait = Math.max(wait, a.duration ?? 0); break;
        case 'pointerMove': {
          const t = await target();
          const d = a.duration ?? 0;
          const steps = Math.max(1, Math.round(d / 16));
          if (pen) {
            const from = { x: dev.x, y: dev.y };
            for (let k = 1; k <= steps; k++) await cdp(dev, true, 'mouseMoved', a, from.x + ((t.x - from.x) * k) / steps, from.y + ((t.y - from.y) * k) / steps, dev.button);
          } else if (dev.buttons.size) {
            // A move with a button held is plain Input.dispatchMouseEvent, as chromedriver sends it: Playwright's
            // mouse would turn on Input.setInterceptDrags for it and drive a drag itself (client-dispatched drag
            // events), where the browser starts and drives the drag from plain mouse events. (Playwright's mouse
            // also does not know the back and forward buttons it would have to report as held.)
            const from = { x: dev.x, y: dev.y };
            for (let k = 1; k <= steps; k++) await cdp(dev, false, 'mouseMoved', a, from.x + ((t.x - from.x) * k) / steps, from.y + ((t.y - from.y) * k) / steps, dev.button);
          } else await page.mouse.move(t.x, t.y, { steps });
          dev.x = t.x; dev.y = t.y;
          if (dev.mouse) devices.set(MOUSE_AT, { x: t.x, y: t.y });
          wait = Math.max(wait, d);
          break;
        }
        case 'pointerDown': {
          const b = a.button ?? 0, now = Date.now();
          dev.clicks = dev.last && dev.last.b === b && dev.last.x === dev.x && dev.last.y === dev.y && now - dev.last.t < 500 ? dev.clicks + 1 : 1;
          dev.last = { b, x: dev.x, y: dev.y, t: now };
          dev.buttons.add(b);
          dev.button = CDP_BUTTONS[b] ?? 'left';
          // Presses and releases are plain Input.dispatchMouseEvent too, like the moves made while a button is held
          // (above): Playwright's mouse would not know the button it was left holding, nor where the pointer is.
          await cdp(dev, pen, 'mousePressed', a, dev.x, dev.y, dev.button, { clickCount: dev.clicks });
          break;
        }
        case 'pointerUp': {
          const b = a.button ?? 0;
          dev.buttons.delete(b);
          const name = CDP_BUTTONS[b] ?? 'left';
          await cdp(dev, pen, 'mouseReleased', a, dev.x, dev.y, name, { clickCount: dev.clicks });
          dev.button = 'none';
          break;
        }
        case 'keyDown': await kbd.down(a.value); break;
        case 'keyUp': await kbd.up(a.value); break;
        case 'scroll': {
          // A wheel does not move the pointer: the event goes to the point, to the innermost frame under it.
          const t = await target();
          await (await session()).send('Input.dispatchMouseEvent', {
            type: 'mouseWheel', x: t.x, y: t.y, deltaX: a.deltaX ?? 0, deltaY: a.deltaY ?? 0, modifiers: kbd.mask(), pointerType: 'mouse',
          });
          wait = Math.max(wait, a.duration ?? 0);
          break;
        }
        default:
          if (a.type === 'pointerCancel') throw new Error('testdriver: pointerCancel is only supported for touch pointers (Input.dispatchMouseEvent cannot cancel a mouse or pen pointer)');
          throw new Error(`testdriver: action ${a.type} is not supported`);
      }
    }
    if (hasDown) await touch('touchStart', points());
    if (moves.length) {
      const d = Math.max(...moves.map((m) => m.d));
      const steps = Math.max(1, Math.round(d / 16));
      for (let k = 1; k <= steps; k++) {
        for (const m of moves) {
          const f = m.d ? Math.min(1, (k * d) / steps / m.d) : 1;
          m.tp.x = m.from.x + (m.to.x - m.from.x) * f;
          m.tp.y = m.from.y + (m.to.y - m.from.y) * f;
        }
        await touch('touchMove', points());
        if (k < steps) await sleep(d / steps);
      }
      wait = Math.max(0, wait - (d - d / steps));
    }
    if (ups.length) {
      const rest = points();
      await touch('touchEnd', rest.length ? ups : []);
    }
    if (wait) await sleep(wait);
  }
}

// WebDriver queues a session's input commands: Perform Actions, Element Send Keys and Element Click of one page run
// one after the other, so a sequence the test did not await (`sendPasteShortcutKey()` is called without `await`, and
// the page goes on once its event has come) finishes its key-ups before the next sequence presses its keys. Without
// the queue those stale `Meta` and `v` releases landed between the next sequence's key-downs and its paste never
// happened (WPT clipboard-apis clipboard-copy-selection-line-break). Per page; a failed command does not stop it.
// `page`: the page the command runs in (the caller's, or the popup of `Actions.setContext`).
function serial(ctx, run, page = ctx.page) {
  const queues = ctx.shared('input-queues', () => new WeakMap());
  if (!queues.has(page)) queues.set(page, { tail: Promise.resolve() });
  const q = queues.get(page);
  const mine = q.tail.then(run);
  q.tail = mine.catch(() => {});
  return mine;
}

async function findPopupFrame(ctx, href, token) {
  const flatFrames = (node, out = []) => {
    out.push(node.frame);
    for (const c of node.childFrames ?? []) flatFrames(c, out);
    return out;
  };
  for (const p of ctx.context.pages()) {
    if (p === ctx.page) continue;
    const session = await ctx.sessionOf(p).catch(() => null);
    if (!session) continue;
    const ft = await session.send('Page.getFrameTree').catch(() => null);
    if (!ft?.frameTree) continue;
    const frames = flatFrames(ft.frameTree);
    const matches = frames.filter((f) => f.parentId && f.url === href);
    if (!matches.length) continue;
    let target = matches[0];
    if (matches.length > 1 && token) {
      const ctxs = [];
      const onCtx = (e) => ctxs.push(e.context);
      session.on('Runtime.executionContextCreated', onCtx);
      await session.send('Runtime.disable').catch(() => {});
      await session.send('Runtime.enable').catch(() => {});
      await sleep(10);
      session.off('Runtime.executionContextCreated', onCtx);
      for (const m of matches) {
        const dc = ctxs.find((c) => c.auxData?.isDefault && c.auxData?.frameId === m.id);
        if (!dc) continue;
        const r = await session.send('Runtime.evaluate', { contextId: dc.id, expression: 'window.__pyroTdPopupToken ?? null', returnByValue: true }).catch(() => null);
        if (r?.result?.value === token) { target = m; break; }
      }
    }
    const byId = new Map(frames.map((f) => [f.id, f]));
    let map = IDENTITY;
    for (let cur = target; cur?.parentId; cur = byId.get(cur.parentId)) {
      const owner = await session.send('DOM.getFrameOwner', { frameId: cur.id }).catch(() => null);
      if (!owner?.backendNodeId) break;
      const resolved = await session.send('DOM.resolveNode', { backendNodeId: owner.backendNodeId }).catch(() => null);
      if (!resolved?.object?.objectId) break;
      const res = await session.send('Runtime.callFunctionOn', {
        objectId: resolved.object.objectId,
        functionDeclaration: `function () { return (${measureFrameElement.toString()})(this); }`,
        returnByValue: true,
      }).catch(() => null);
      if (res?.result?.value) map = compose(res.result.value, map);
    }
    return { session, map };
  }
  return null;
}

const keyboardOf = (ctx) => keyboard(ctx.page, ctx.session, ctx.shared('kbd-held', () => new Set()));

export const commands = {
  click: (ctx, c) => serial(ctx, async () => {
    if (c.popupFrameHref) {
      const target = await findPopupFrame(ctx, c.popupFrameHref, c.popupFrameToken);
      if (!target) throw new Error('no such popup frame');
      const at = apply(target.map, c.at.x, c.at.y);
      await target.session.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: at.x, y: at.y, button: 'left', clickCount: 1 });
      await target.session.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: at.x, y: at.y, button: 'left', clickCount: 1 });
      return;
    }
    const page = c.at.window ? await ctx.windowPage({ window: c.at.window }) : ctx.page;
    if (!page) throw new Error('no such window');
    if (c.at.frame === undefined) {
      let at = { x: c.at.x, y: c.at.y };
      if (!c.at.window && ctx.frame && ctx.frame !== page.mainFrame()) {
        at = apply(await ctx.off(), at.x, at.y);
      }
      await page.mouse.click(at.x, at.y);
      return;
    }
    const m = await frameMap(await markedFrame(page, c.at.frame));
    const at = apply(m, c.at.x, c.at.y);
    await page.mouse.click(at.x, at.y);
  }),
  set_files: (ctx, c) => serial(ctx, async () => {
    const id = String(c.id).replace(/[^\w-]/g, '');
    const session = await ctx.session();
    const found = await session.send('Runtime.evaluate', {
      expression: `(() => {
        const sel = '[data-pyro-td-file="${id}"]';
        const search = (doc) => {
          const el = doc.querySelector(sel);
          if (el) return el;
          for (const f of doc.querySelectorAll('iframe, frame')) {
            let d = null;
            try { d = f.contentDocument; } catch {}
            const found = d && search(d);
            if (found) return found;
          }
          return null;
        };
        return search(document);
      })()`,
    });
    const objectId = found.result?.objectId;
    if (!objectId) throw new Error('testdriver: no such file input');
    try {
      await session.send('DOM.setFileInputFiles', { objectId, files: c.files });
    } finally {
      await session.send('Runtime.releaseObject', { objectId }).catch(() => {});
    }
  }),
  send_keys: (ctx, c) => serial(ctx, async () => {
    await ctx.off();
    await sendKeys(keyboardOf(ctx), c.keys);
  }),
  actions: async (ctx, c) => {
    // `Actions.setContext(popup)`: the sequence is performed in that window's page (its main frame, its own pointer and
    // touch state: input state belongs to a window), not in the page that sent it, and queues behind that page's input.
    if (c.context) {
      const page = await ctx.windowPage(c.context);
      if (!page) throw new Error('no such window');
      return serial(ctx, async () => {
        const windows = ctx.shared('window-input-state', () => new WeakMap());
        const state = (key, init) => {
          if (!windows.has(page)) windows.set(page, new Map());
          const m = windows.get(page);
          return m.has(key) ? m.get(key) : m.set(key, init()).get(key);
        };
        const session = () => ctx.sessionOf(page);
        const touch = async (type, touchPoints) => (await session()).send('Input.dispatchTouchEvent', { type, touchPoints });
        await actions({
          page, frame: page.mainFrame(), off: { ...IDENTITY, x: 0, y: 0 }, touch, session,
          kbd: keyboard(page, session, state('kbd-held', () => new Set())), frameOf: (id) => markedFrame(page, id),
          touchState: state('touch', () => new Map()), devices: state('pointers', () => new Map()),
        }, c.sources);
      }, page);
    }
    return serial(ctx, async () => {
    const off = await ctx.off();
    const touch = async (type, touchPoints) => (await ctx.session()).send('Input.dispatchTouchEvent', { type, touchPoints });
    await actions({
      page: ctx.page, frame: ctx.frame, off, touch, session: ctx.session, kbd: keyboardOf(ctx), frameOf: (id) => markedFrame(ctx.page, id),
      touchState: ctx.state('touch', () => new Map()), devices: ctx.state('pointers', () => new Map()),
    }, c.sources);
    });
  },
  async delete_all_cookies(ctx) {
    await ctx.off();
    await ctx.context.clearCookies();
  },
  async set_permission(ctx, c) {
    await ctx.off();
    // Browser.setPermission on the page's session applies to the page's browser context.
    // `topLevel`: the command's context is the page's top-level document, not the calling frame (td vendor `set_test_context`).
    const origin = c.topLevel ? new URL(ctx.page.url()).origin : c.origin;
    await (await ctx.session()).send('Browser.setPermission', { permission: c.descriptor, setting: c.state, origin });
  },
};
