// WebDriver BiDi commands that Pyro's CDP really carries out: log.entryAdded (Runtime.consoleAPICalled and
// exceptionThrown), permissions.setPermission (Browser.setPermission), and the
// emulation overrides with a CDP method behind them that the engine evaluates: geolocation
// (Emulation.setGeolocationOverride), locale (setLocaleOverride), touch (setTouchEmulationEnabled) and the media
// features the engine's media evaluation has (setEmulatedMedia: prefers-color-scheme, prefers-reduced-motion), and the
// screen orientation (Emulation.setDeviceMetricsOverride's screenOrientation, which `screen.orientation` reports). The
// other emulation overrides (scrollbar type, viewport meta, client hints) and speculation are not
// registered: the engine has nothing behind them.

// The pages a command's `contexts` names: none/null is the calling page.
async function targets(ctx, params) {
  const list = params?.contexts;
  if (list == null) return [ctx.page];
  if (!Array.isArray(list) || !list.length) throw new Error('invalid argument: contexts must be a non-empty array');
  const pages = [];
  for (const w of list) {
    if (!w || typeof w !== 'object' || !w.window) throw new Error('invalid argument: a context must be a window');
    const page = await ctx.windowPage(w);
    if (!page) throw new Error('no such frame');
    pages.push(page);
  }
  return pages;
}

// ---- log.entryAdded

// BiDi's console formatter (the console spec's Formatter on a first string argument with %-specifiers) over the
// arguments as CDP describes them: `%s %d %i %f %o %O %c %%`.
function formatText(args) {
  const text = (a) => (a.type === 'string' ? a.value : a.unserializableValue ?? (a.value !== undefined ? String(a.value) : a.description ?? a.type));
  const [first, ...rest] = args;
  if (!first || first.type !== 'string' || !first.value.includes('%')) return args.map(text).join(' ');
  let i = 0;
  // `%d`, `%i`, `%f` of a symbol (and of an object) are NaN, of a bigint its value.
  const num = (a) => (a.type === 'number' ? Number(a.unserializableValue ?? a.value) : a.type === 'boolean' || a.type === 'string' ? Number(a.value) : NaN);
  const out = first.value.replace(/%([sdifoOc%])/g, (m, f) => {
    if (f === '%') return '%';
    if (i >= rest.length) return m;
    const a = rest[i++];
    switch (f) {
      case 'd': return a.type === 'bigint' ? text(a) : String(num(a));
      case 'i': return a.type === 'bigint' ? text(a) : String(Math.trunc(num(a)));
      case 'f': return a.type === 'bigint' ? text(a) : String(num(a));
      case 'c': return '';
      default: return text(a);
    }
  });
  return [out, ...rest.slice(i).map(text)].join(' ');
}

// A CDP RemoteObject as a BiDi remote value (`script.RemoteValue`, the part tests read: type and primitive value).
function remoteValue(a) {
  switch (a.type) {
    case 'string': return { type: 'string', value: a.value };
    case 'number': return { type: 'number', value: a.unserializableValue ?? a.value };
    case 'boolean': return { type: 'boolean', value: a.value };
    case 'bigint': return { type: 'bigint', value: String(a.unserializableValue ?? a.description).replace(/n$/, '') };
    case 'undefined': return { type: 'undefined' };
    case 'symbol': return { type: 'symbol' };
    case 'function': return { type: 'function' };
    default: return a.subtype === 'null' ? { type: 'null' } : { type: a.subtype === 'array' ? 'array' : 'object' };
  }
}

const METHOD = { warning: 'warn', startGroup: 'group', startGroupCollapsed: 'groupCollapsed', endGroup: 'groupEnd' };
const LEVEL = { error: 'error', assert: 'error', warning: 'warn', debug: 'debug' };

// Subscriptions of a browser context: `{ id, frame, pages: Set | null }` (null: every page), and the pages whose CDP
// session already feeds the table. The console is read from each page's own session (Runtime.consoleAPICalled and
// exceptionThrown): it works for popups, where Playwright's console events never arrive.
function table(ctx) {
  return ctx.shared('bidi.log', () => {
    const t = { subs: new Map(), next: 1, chain: Promise.resolve(), seq: 0, attached: new Set(), ctxId: new Map() };
    const where = (page, executionContextId) => ({ realm: String(executionContextId ?? ''), context: String(t.ctxId.get(page)) });
    const deliver = (page, entry) => {
      // Entries are delivered in order, one at a time.
      t.chain = t.chain.then(async () => {
        const subs = [...t.subs.values()].filter((s) => !s.pages || s.pages.has(page));
        const id = ++t.seq;
        for (const s of subs) await ctx.emit(s.frame, 'log.entry_added', { id, entry });
      }).catch(() => {});
    };
    t.attach = async (page) => {
      if (t.attached.has(page)) return;
      t.attached.add(page);
      t.ctxId.set(page, t.ctxId.size + 1);
      const s = await ctx.sessionOf(page);
      s.on('Runtime.consoleAPICalled', (e) => {
        const args = e.args ?? [];
        deliver(page, {
          type: 'console', method: METHOD[e.type] ?? e.type, level: LEVEL[e.type] ?? 'info', source: where(page, e.executionContextId),
          text: formatText(args), timestamp: Math.round(e.timestamp), args: args.map(remoteValue),
        });
      });
      s.on('Runtime.exceptionThrown', (e) => {
        const d = e.exceptionDetails;
        deliver(page, {
          type: 'javascript', level: 'error', source: where(page, d.executionContextId), timestamp: Math.round(e.timestamp),
          text: d.exception?.description ?? d.text, stackTrace: { callFrames: [] },
        });
      });
      await s.send('Runtime.enable');
    };
    // A global subscription (`contexts: null`) also covers the pages opened later.
    ctx.context.on('page', (page) => { if ([...t.subs.values()].some((x) => !x.pages)) t.attach(page).catch(() => {}); });
    return t;
  });
}

const logCommands = {
  async 'bidi.log.entry_added.subscribe'(ctx, [params]) {
    const t = table(ctx);
    // `contexts` omitted: the calling window only. null: every window.
    const pages = params && params.contexts === null ? null : new Set(await targets(ctx, params));
    // Every window: a popup the page opened a moment ago reaches Playwright's page list asynchronously; let the list settle.
    if (!pages) for (let n = -1, stable = 0; stable < 4;) { const now = ctx.context.pages().length; stable = now === n ? stable + 1 : 0; n = now; await new Promise((r) => setTimeout(r, 25)); }
    const id = t.next++;
    t.subs.set(id, { id, frame: ctx.frame, pages });
    // A popup that was closed may still be listed and never answer: give each page a second.
    await Promise.all([...(pages ?? ctx.context.pages())].map((page) => Promise.race([t.attach(page), new Promise((r) => setTimeout(r, 1000))]).catch(() => {})));
    return { id };
  },
  async 'bidi.log.entry_added.unsubscribe'(ctx, [id]) {
    table(ctx).subs.delete(id);
  },
};

// ---- permissions.setPermission

const permissionCommands = {
  async 'bidi.permissions.set_permission'(ctx, [p]) {
    // The permission is Browser.setPermission's, for the top-level origin (the calling window's by default). An embedded
    // origin of its own has no CDP counterpart: refuse it instead of setting the top-level one.
    if (p.embeddedOrigin && p.embeddedOrigin !== (p.origin ?? new URL(ctx.page.url()).origin)) throw new Error('unsupported operation: embeddedOrigin');
    const origin = p.origin ?? new URL(ctx.page.url()).origin;
    await (await ctx.session()).send('Browser.setPermission', { permission: p.descriptor, setting: p.state, origin });
  },
};

// ---- emulation

// Sends `method` to each target page's session (a CDP override of a page, or of its whole context).
async function eachPage(ctx, params, fn) {
  for (const page of await targets(ctx, params)) {
    const session = page === ctx.page ? await ctx.session() : await ctx.context.newCDPSession(page);
    try { await fn(session, page); } finally { if (page !== ctx.page) await session.detach().catch(() => {}); }
  }
}

const emulationCommands = {
  async 'bidi.emulation.set_geolocation_override'(ctx, [p]) {
    const c = p.coordinates;
    await eachPage(ctx, p, async (s) => {
      if (c) {
        await s.send('Emulation.setGeolocationOverride', {
          latitude: c.latitude, longitude: c.longitude, accuracy: c.accuracy ?? 1,
          ...(c.altitude != null ? { altitude: c.altitude } : {}), ...(c.altitudeAccuracy != null ? { altitudeAccuracy: c.altitudeAccuracy } : {}),
          ...(c.heading != null ? { heading: c.heading } : {}), ...(c.speed != null ? { speed: c.speed } : {}),
        });
      } else if (p.error) await s.send('Emulation.setGeolocationOverride', {}); // no position: unavailable
      else await s.send('Emulation.clearGeolocationOverride');
    });
  },
  async 'bidi.emulation.set_locale_override'(ctx, [p]) {
    await eachPage(ctx, p, (s) => s.send('Emulation.setLocaleOverride', p.locale ? { locale: p.locale } : {}));
  },
  // emulation.setScreenOrientationOverride: BiDi's {natural, type} is the screen's natural orientation and the
  // current one; the Web API reports {type, angle}, and the angle is the type's place in the natural orientation's
  // list (Screen Orientation "screen orientation values lists": for a natural portrait screen portrait-primary is
  // 0, landscape-primary 90, portrait-secondary 180, landscape-secondary 270; for a landscape one landscape-primary
  // 0, portrait-primary 90, landscape-secondary 180, portrait-secondary 270). No orientation clears the override.
  async 'bidi.emulation.set_screen_orientation_override'(ctx, [p]) {
    const o = p.screenOrientation;
    const lists = {
      portrait: ['portrait-primary', 'landscape-primary', 'portrait-secondary', 'landscape-secondary'],
      landscape: ['landscape-primary', 'portrait-primary', 'landscape-secondary', 'portrait-secondary'],
    };
    let angle = 0, type = '';
    if (o != null) {
      const at = lists[o.natural]?.indexOf(o.type) ?? -1;
      if (at < 0) throw new Error(`invalid argument: screenOrientation ${JSON.stringify(o)}`);
      angle = at * 90;
      type = o.type.replace(/-(\w)/, (_, c) => c.toUpperCase());
    }
    await eachPage(ctx, p, (s) => o != null
      // Zero sizes and scale keep the page's own: only the orientation is overridden.
      ? s.send('Emulation.setDeviceMetricsOverride', { width: 0, height: 0, deviceScaleFactor: 0, mobile: false, screenOrientation: { type, angle } })
      : s.send('Emulation.clearDeviceMetricsOverride'));
  },
  async 'bidi.emulation.set_scrollbar_type_override'(ctx, [p]) {
    await eachPage(ctx, p, (s) => s.send('Emulation.setScrollbarTypeOverride', p.scrollbarType != null ? { scrollbarType: p.scrollbarType } : {}));
  },
  async 'bidi.emulation.set_touch_override'(ctx, [p]) {
    await eachPage(ctx, p, (s) => s.send('Emulation.setTouchEmulationEnabled', p.maxTouchPoints != null ? { enabled: true, maxTouchPoints: p.maxTouchPoints } : { enabled: false }));
  },
  async 'bidi.emulation.set_viewport_meta_override'(ctx, [p]) {
    await eachPage(ctx, p, (s) => s.send('Emulation.setViewportMetaOverride', p.viewportMeta != null ? { viewportMeta: p.viewportMeta } : {}));
  },
  async 'bidi.emulation.set_media_features_override'(ctx, [p]) {
    const evaluated = { 'prefers-color-scheme': ['light', 'dark'], 'prefers-reduced-motion': ['reduce', 'no-preference'] };
    for (const [name, value] of Object.entries(p.features ?? {})) {
      if (value === null) continue;
      if (!evaluated[name]) throw new Error(`unsupported operation: the media feature ${name} is not evaluated`);
      if (!evaluated[name].includes(value)) throw new Error(`invalid argument: ${name}: ${value}`);
    }
    await eachPage(ctx, p, async (s, page) => {
      // Emulation.setEmulatedMedia replaces the page's whole emulation: keep what each feature was set to.
      const state = ctx.shared('media', () => new Map());
      const now = p.features == null ? new Map() : new Map(state.get(page) ?? []);
      for (const [name, value] of Object.entries(p.features ?? {})) { if (value === null) now.delete(name); else now.set(name, value); }
      state.set(page, now);
      await s.send('Emulation.setEmulatedMedia', { features: [...now].map(([name, value]) => ({ name, value })) });
    });
  },
};

// ---- bluetooth

const BT_EVENTS = [
  ['request_device_prompt_updated', 'BluetoothEmulation.requestDevicePromptUpdated'],
  ['gatt_connection_attempted', 'BluetoothEmulation.gattConnectionAttempted'],
  ['characteristic_event_generated', 'BluetoothEmulation.characteristicEventGenerated'],
  ['descriptor_event_generated', 'BluetoothEmulation.descriptorEventGenerated'],
];

function btTable(ctx) {
  return ctx.shared('bidi.bluetooth', () => {
    const t = { subs: new Map(), next: 1, seq: 0, attached: new Set(), ctxId: new Map(), chain: Promise.resolve() };
    const deliver = (eventName, page, raw) => {
      const { pageId: _ignored, ...rest } = raw ?? {};
      const payload = { context: String(t.ctxId.get(page) ?? ''), ...rest };
      t.chain = t.chain.then(async () => {
        const subs = [...t.subs.values()].filter((s) => s.eventName === eventName && (!s.pages || s.pages.has(page)));
        const id = ++t.seq;
        for (const s of subs) await ctx.emit(s.frame, `bidi.bluetooth.${eventName}`, { id, payload });
      }).catch(() => {});
    };
    t.attach = async (page) => {
      if (t.attached.has(page)) return;
      t.attached.add(page);
      t.ctxId.set(page, t.ctxId.size + 1);
      const s = await ctx.sessionOf(page);
      for (const [bidiName, cdpName] of BT_EVENTS) {
        s.on(cdpName, (e) => deliver(bidiName, page, e));
      }
      await s.send('BluetoothEmulation.enableEvents');
    };
    ctx.context.on('page', (page) => {
      if ([...t.subs.values()].some((x) => !x.pages)) t.attach(page).catch(() => {});
    });
    return t;
  });
}

async function btSend(ctx, method, params = {}) {
  const { context, ...rest } = params ?? {};
  const [page] = await targets(ctx, context != null ? { contexts: [context] } : {});
  const s = page === ctx.page ? await ctx.session() : await ctx.context.newCDPSession(page);
  try {
    return await s.send(`BluetoothEmulation.${method}`, rest);
  } finally {
    if (page !== ctx.page) await s.detach().catch(() => {});
  }
}

const bluetoothCommands = {
  'bidi.bluetooth.handle_request_device_prompt': (ctx, [p]) => btSend(ctx, 'handleRequestDevicePrompt', p),
  'bidi.bluetooth.simulate_adapter': (ctx, [p]) => btSend(ctx, 'simulateAdapter', p),
  'bidi.bluetooth.disable_simulation': (ctx, [p]) => btSend(ctx, 'disableSimulation', p),
  'bidi.bluetooth.simulate_preconnected_peripheral': (ctx, [p]) => btSend(ctx, 'simulatePreconnectedPeripheral', p),
  'bidi.bluetooth.simulate_gatt_connection_response': (ctx, [p]) => btSend(ctx, 'simulateGattConnectionResponse', p),
  'bidi.bluetooth.simulate_gatt_disconnection': (ctx, [p]) => btSend(ctx, 'simulateGattDisconnection', p),
  'bidi.bluetooth.simulate_service': (ctx, [p]) => btSend(ctx, 'simulateService', p),
  'bidi.bluetooth.simulate_characteristic': (ctx, [p]) => btSend(ctx, 'simulateCharacteristic', p),
  'bidi.bluetooth.simulate_characteristic_response': (ctx, [p]) => btSend(ctx, 'simulateCharacteristicResponse', p),
  'bidi.bluetooth.simulate_descriptor': (ctx, [p]) => btSend(ctx, 'simulateDescriptor', p),
  'bidi.bluetooth.simulate_descriptor_response': (ctx, [p]) => btSend(ctx, 'simulateDescriptorResponse', p),
};

for (const [ev] of BT_EVENTS) {
  bluetoothCommands[`bidi.bluetooth.${ev}.subscribe`] = async (ctx, [params]) => {
    const t = btTable(ctx);
    const pages = params && params.contexts === null ? null : new Set(await targets(ctx, params));
    const id = t.next++;
    t.subs.set(id, { id, eventName: ev, frame: ctx.frame, pages });
    await Promise.all([...(pages ?? ctx.context.pages())].map((page) => t.attach(page).catch(() => {})));
    return { id };
  };
  bluetoothCommands[`bidi.bluetooth.${ev}.unsubscribe`] = async (ctx, [id]) => {
    btTable(ctx).subs.delete(id);
  };
}

const userAgentClientHintsCommands = {
  async 'bidi.user_agent_client_hints.set_client_hints_override'(ctx, [p]) {
    await eachPage(ctx, p, async (s) => {
      if (p.clientHints == null) {
        await s.send('Emulation.setUserAgentOverride', { userAgent: '' });
        return;
      }
      const ua = await s.send('Runtime.evaluate', { expression: 'navigator.userAgent', returnByValue: true }).then((r) => r.result.value, () => '');
      const c = p.clientHints;
      await s.send('Emulation.setUserAgentOverride', {
        userAgent: ua || 'Mozilla/5.0',
        userAgentMetadata: {
          brands: c.brands,
          fullVersionList: c.fullVersionList,
          platform: c.platform ?? '',
          platformVersion: c.platformVersion ?? '',
          architecture: c.architecture ?? '',
          model: c.model ?? '',
          mobile: Boolean(c.mobile),
          bitness: c.bitness,
          wow64: Boolean(c.wow64),
          formFactors: c.formFactors,
        },
      });
    });
  },
};

const preloadCommands = (() => {
  function preloadTable(ctx) {
    return ctx.shared('bidi.speculation', () => {
      const t = { subs: new Map(), next: 1, seq: 0, attached: new Set(), ctxId: new Map(), chain: Promise.resolve() };
      const deliver = (page, payload) => {
        t.chain = t.chain.then(async () => {
          const subs = [...t.subs.values()].filter((s) => !s.pages || s.pages.has(page));
          const id = ++t.seq;
          for (const s of subs) await ctx.emit(s.frame, 'bidi.speculation.prefetch_status_updated', { id, payload });
        }).catch(() => {});
      };
      t.attach = async (page) => {
        if (t.attached.has(page)) return;
        t.attached.add(page);
        t.ctxId.set(page, t.ctxId.size + 1);
        const s = await ctx.sessionOf(page);
        s.on('Preload.prefetchStatusUpdated', (e) => {
          deliver(page, { context: String(t.ctxId.get(page)), url: e.url, status: e.status });
        });
        await s.send('Preload.enable').catch(() => {});
      };
      return t;
    });
  }
  return {
    async 'bidi.speculation.prefetch_status_updated.subscribe'(ctx, [params]) {
      const t = preloadTable(ctx);
      const pages = params && params.contexts === null ? null : new Set(await targets(ctx, params));
      const id = t.next++;
      t.subs.set(id, { id, frame: ctx.frame, pages });
      await Promise.all([...(pages ?? ctx.context.pages())].map((page) => t.attach(page).catch(() => {})));
      return { id };
    },
    async 'bidi.speculation.prefetch_status_updated.unsubscribe'(ctx, [id]) {
      preloadTable(ctx).subs.delete(id);
    },
  };
})();

export const commands = { ...logCommands, ...permissionCommands, ...emulationCommands, ...userAgentClientHintsCommands, ...bluetoothCommands, ...preloadCommands };
