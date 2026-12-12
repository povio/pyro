// Playwright's Browser and BrowserContext on pyro: one connection, and one
// more per time zone that contexts ask for (`timezoneId`).
import { Clock } from './clock.js';
import { EventEmitter } from 'node:events';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Pyro, type ConnectOptions } from '../index.js';
import { Cdp, CdpError } from '../cdp.js';
import { localeScript } from '../locale.js';
import { writeFileMakingDirs } from './files.js';
import { urlMatches, resolveUrl, type UrlMatch } from './match.js';
import { Download, type PageFunction } from './handles.js';
import { APIRequestContext } from './request.js';
import { HarRecorder } from './har.js';
import { CDPSession } from './cdp-session.js';
import { VideoRecorder, type RecordVideoOptions } from './video.js';
import {
  Frame,
  type ConsoleMessage,
  type Request,
  type Response,
  bindingName,
  bindingScript,
  harHandler,
  initScriptSource,
  Page,
  TimeoutError,
  limit,
  callOwner,
  sameRoute,
  WORKER_AUTO_ATTACH,
  type Attachment,
  type HarOptions,
  type RouteEntry,
  type RouteHandler,
} from './page.js';

type Cookie = {
  name: string;
  value: string;
  url?: string;
  domain?: string;
  path?: string;
  expires?: number;
  httpOnly?: boolean;
  secure?: boolean;
  sameSite?: 'Strict' | 'Lax' | 'None';
};
type StorageState = { cookies?: Cookie[]; origins?: { origin: string; localStorage: { name: string; value: string }[] }[] };
/** What `storageState()` returns: both lists, always. */
type SavedState = { cookies: Cookie[]; origins: { origin: string; localStorage: { name: string; value: string }[] }[] };

/**
 * `browser.newContext()` options: Playwright's, with Playwright's meaning
 * (see the README, "Context options"). `forcedColors` and `strictSelectors` are
 * accepted and have no effect.
 */
export type BrowserContextOptions = {
  baseURL?: string;
  viewport?: { width: number; height: number } | null;
  screen?: { width: number; height: number };
  storageState?: string | StorageState;
  extraHTTPHeaders?: { [key: string]: string };
  userAgent?: string;
  colorScheme?: 'light' | 'dark' | 'no-preference' | null;
  reducedMotion?: 'reduce' | 'no-preference' | null;
  forcedColors?: 'active' | 'none' | null;
  acceptDownloads?: boolean;
  bypassCSP?: boolean;
  deviceScaleFactor?: number;
  geolocation?: { latitude: number; longitude: number; accuracy?: number };
  hasTouch?: boolean;
  httpCredentials?: { username: string; password: string; origin?: string; send?: 'unauthorized' | 'always' };
  ignoreHTTPSErrors?: boolean;
  isMobile?: boolean;
  javaScriptEnabled?: boolean;
  locale?: string;
  offline?: boolean;
  permissions?: string[];
  proxy?: { server: string; bypass?: string; username?: string; password?: string };
  serviceWorkers?: 'allow' | 'block';
  strictSelectors?: boolean;
  timezoneId?: string;
  /** A video of each page, written when it closes (ffmpeg encodes it: see video.ts). */
  recordVideo?: RecordVideoOptions;
  /** Recorded as `routeFromHAR(path, { update: true })` does. */
  recordHar?: { path: string; content?: 'omit' | 'embed' | 'attach'; mode?: 'full' | 'minimal'; urlFilter?: string | RegExp; omitContent?: boolean };
  /** Playwright's deprecated logger sink (its tracing replaced it); accepted and unused. */
  logger?: Logger;
};
/** Playwright's deprecated `Logger`. */
export type Logger = {
  isEnabled(name: string, severity: 'verbose' | 'info' | 'warning' | 'error'): boolean;
  log(name: string, severity: 'verbose' | 'info' | 'warning' | 'error', message: string | Error, args: ReadonlyArray<object>, hints: { color?: string }): void;
};
/** @internal */
export type ContextOptions = BrowserContextOptions;

const DEFAULT_VIEWPORT = { width: 1280, height: 720 };

export interface BrowserEvents {
  disconnected: Browser;
}
export interface BrowserContextEvents {
  close: BrowserContext;
  console: ConsoleMessage;
  page: Page;
  request: Request;
  requestfailed: Request;
  requestfinished: Request;
  response: Response;
}

/**
 * Pages booted ahead (`use: { pyro: { boot: [...] } }`): a test
 * whose page's first `goto` is `url`, or matches `routes` on the same origin,
 * gets a page that already loaded `url` with the context's init scripts,
 * storage and viewport, and the goto becomes a same-document route change
 * (`pushState` + `popstate`, settled). Booted before the test runs: the
 * app's shell and boot requests come from before the test seeded anything.
 */
export type BootSpec = { url: string; routes?: UrlMatch | UrlMatch[]; pool?: number; cookies?: Cookie[] };

/** Contexts not closed yet, of every browser of this process. */
const openContextSet = new Set<BrowserContext>();
/** Every open context (Playwright's `_allContexts()`), oldest first. */
export function openContexts(): BrowserContext[] {
  return [...openContextSet];
}
const closingHooks = new Set<(context: BrowserContext) => Promise<void>>();
/** Calls `fn` when a context starts closing, before its pages close (`pyro run`: their screenshots); returns the unsubscribe. */
export function beforeContextClose(fn: (context: BrowserContext) => Promise<void>): () => void {
  closingHooks.add(fn);
  return () => void closingHooks.delete(fn);
}

type TestDefaults = { options: ContextOptions; timeout?: number; navigationTimeout?: number; testIdAttribute: string };
let testDefaults: TestDefaults | undefined;
/** The running test's `use` options (`@povio/pyro/test`): `browser.newContext()` starts from them. */
export function setTestDefaults(d: TestDefaults | undefined) {
  testDefaults = d;
}

export class Browser {
  private _contexts = new Set<BrowserContext>();
  private _events = new EventEmitter();
  get _defaults(): ContextOptions {
    return testDefaults?.options ?? {};
  }
  get _defaultTimeout(): number | undefined {
    return testDefaults?.timeout;
  }
  get _defaultNavigationTimeout(): number | undefined {
    return testDefaults?.navigationTimeout;
  }
  get _testIdAttribute(): string {
    return testDefaults?.testIdAttribute ?? 'data-testid';
  }

  /** Booted-ahead page profiles on this connection, by profile key. */
  private _profiles = new Map<string, Promise<number>>();
  /** Pages taken from a pool and pages created fresh (`browser._stats`). */
  readonly _stats = { pooled: 0, fresh: 0 };

  /** Where downloads land (named by guid) until `saveAs` copies them; removed on close. */
  private _downloadDir = mkdtempSync(join(tmpdir(), 'pyro-downloads-'));
  /**
   * A connection of its own per time zone contexts ask for: the zone is the
   * JavaScript VM's, and each connection has its own (on its own browser
   * thread). Contexts without `timezoneId` stay on the first connection, which
   * never gets one, so they keep the host's zone. A zone's connection closes
   * with its last context (opening one takes a few milliseconds).
   */
  private _zones = new Map<string, { conn: Promise<Cdp>; contexts: number }>();

  constructor(
    readonly _lp: Pyro,
    private _owned = true,
    readonly _boot: BootSpec[] = [],
    /** `use.pyroProfile`: this connection was opened as `?profile=<id>`; its contexts take that profile's page. */
    readonly _forkProfile?: number,
  ) {
    _lp.cdp.onClose(() => this._events.emit('disconnected', this));
    this._wire(_lp.cdp);
  }

  /**
   * Pages, popups and downloads of the contexts on `cdp`. Every page target
   * is attached as it is created, as Playwright asks Chromium to: a popup
   * (`window.open`, a `target=_blank` link) starts paused, so its context
   * configures it (`BrowserContext._adoptPopup`) before its first document
   * loads, and only then lets it navigate.
   */
  private _wire(cdp: Cdp): void {
    const contexts = () => [...this._contexts].filter((c) => c._cdp === cdp);
    const sessions = new Map<string, string>();
    this._autoSessions.set(cdp, sessions);
    cdp.on('Target.attachedToTarget', (p, parent) => {
      const info = p.targetInfo;
      if (parent || info?.type !== 'page') return;
      if (info.openerId) {
        for (const context of contexts()) {
          const opener = context.pages().find((page) => page._targetId === info.openerId);
          if (opener) return void context._adoptPopup(info.targetId, p.sessionId, opener, !!p.waitingForDebugger);
        }
      }
      // Not a popup of these contexts: it goes on as it is.
      if (p.waitingForDebugger) cdp.post('Runtime.runIfWaitingForDebugger', {}, p.sessionId);
      // A page `Target.createTarget` made: `_takeAutoSession` claims it.
      else sessions.set(info.targetId, p.sessionId);
    });
    cdp.on('Target.detachedFromTarget', (p) => {
      if (p.targetId && sessions.get(p.targetId) === p.sessionId) sessions.delete(p.targetId);
    });
    const downloads = new Map<string, Download>();
    cdp.on('Browser.downloadWillBegin', (p) => {
      for (const context of contexts()) {
        const from = context.pages().find((page) => page._hasFrame(p.frameId)) ?? (p.frameId ? undefined : context.pages()[0]);
        if (!from) continue;
        // A popup whose navigation became the download (a `target=_blank`
        // link or `window.open` answered with an attachment) has no document
        // of its own: as in Playwright the download is its opener's (the
        // browser closes the popup, as Chrome closes the tab it opened).
        const opener = from._opener;
        const page = opener && !from._committed && !opener.isClosed() ? opener : from;
        const download = new Download(page, p.url, p.suggestedFilename, context._options.acceptDownloads === false);
        downloads.set(p.guid, download);
        page._emit('download', download);
        return;
      }
    });
    cdp.on('Browser.downloadProgress', (p) => {
      const download = downloads.get(p.guid);
      if (!download || p.state === 'inProgress') return;
      downloads.delete(p.guid);
      download._finish(p.state === 'completed' ? { path: p.filePath ?? join(this._downloadDir, p.guid), failure: null } : { path: null, failure: 'canceled' });
    });
    cdp.post('Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: true, flatten: true });
    cdp.post('Browser.setDownloadBehavior', { behavior: 'allowAndName', downloadPath: this._downloadDir, eventsEnabled: true });
  }

  /** Sessions `cdp` attached to its new page targets, by target id, until claimed. */
  private _autoSessions = new Map<Cdp, Map<string, string>>();
  /** The session the connection attached to the page `targetId` when it was created (and forgets it). */
  _takeAutoSession(cdp: Cdp, targetId: string): string | undefined {
    const sessions = this._autoSessions.get(cdp);
    const sessionId = sessions?.get(targetId);
    sessions?.delete(targetId);
    return sessionId;
  }

  /** The connection for a new context: the first one, or its time zone's (`_release` it on close). */
  _connection(timezoneId?: string): Promise<Cdp> {
    if (!timezoneId) return Promise.resolve(this._lp.cdp);
    let zone = this._zones.get(timezoneId);
    if (!zone) {
      const conn = Cdp.open(this._lp.wsEndpoint).then((cdp) => {
        this._wire(cdp);
        return cdp;
      });
      zone = { conn, contexts: 0 };
      this._zones.set(timezoneId, zone);
      conn.catch(() => this._zones.get(timezoneId) === zone && this._zones.delete(timezoneId));
    }
    zone.contexts++;
    return zone.conn;
  }
  /** A context of `timezoneId` closed: its zone's connection closes with the last one. */
  _release(timezoneId?: string): void {
    const zone = timezoneId === undefined ? undefined : this._zones.get(timezoneId);
    if (!zone || --zone.contexts > 0) return;
    this._zones.delete(timezoneId!);
    zone.conn.then((cdp) => cdp.close(), () => {});
  }

  /** The boot spec covering a first navigation to `target`, and its boot URL. */
  async _bootFor(target: string, baseURL?: string): Promise<{ spec: BootSpec; url: string } | undefined> {
    for (const spec of this._boot) {
      const url = resolveUrl(baseURL, spec.url);
      if (url === target) return { spec, url };
      if (!spec.routes || new URL(url).origin !== new URL(target).origin) continue;
      for (const r of Array.isArray(spec.routes) ? spec.routes : [spec.routes]) {
        if (await urlMatches(baseURL, target, r)) return { spec, url };
      }
    }
    return undefined;
  }

  /** The prepared-page profile for these settings, registered on first use. */
  _profile(
    url: string,
    initScripts: string[],
    viewport: { width: number; height: number } | null,
    pool: number,
    cookies: Record<string, unknown>[] = [],
  ): Promise<number> {
    const key = JSON.stringify([url, initScripts, viewport, pool, cookies]);
    let id = this._profiles.get(key);
    if (!id) {
      id = this._lp.cdp
        .send('Pyro.registerPreparedPage', { url, initScripts, ...(cookies.length ? { cookies } : {}), ...(viewport ? { viewport } : {}), pool })
        .then((r: { profileId: number }) => r.profileId);
      id.catch(() => this._profiles.delete(key));
      this._profiles.set(key, id);
    }
    return id;
  }

  async newContext(options: ContextOptions = {}): Promise<BrowserContext> {
    const merged: ContextOptions = { ...this._defaults, ...options };
    const context = new BrowserContext(this, merged);
    await context._init();
    this._contexts.add(context);
    openContextSet.add(context);
    return context;
  }
  /** A page in a context of its own, closed with the page. */
  async newPage(options: ContextOptions = {}): Promise<Page> {
    const context = await this.newContext(options);
    const page = await context.newPage();
    context._ownedBy = page;
    return page;
  }
  contexts(): BrowserContext[] {
    return [...this._contexts];
  }
  _contextClosed(context: BrowserContext) {
    this._contexts.delete(context);
  }
  isConnected(): boolean {
    return !this._lp.cdp.isClosed;
  }
  version(): string {
    return 'pyro';
  }
  browserType() {
    return { name: () => 'chromium' };
  }
  on<K extends keyof BrowserEvents>(event: K, listener: (arg: BrowserEvents[K]) => unknown): this {
    this._events.on(event, listener as (...args: any[]) => void);
    return this;
  }
  once<K extends keyof BrowserEvents>(event: K, listener: (arg: BrowserEvents[K]) => unknown): this {
    this._events.once(event, listener as (...args: any[]) => void);
    return this;
  }
  off<K extends keyof BrowserEvents>(event: K, listener: (arg: BrowserEvents[K]) => unknown): this {
    this._events.off(event, listener as (...args: any[]) => void);
    return this;
  }
  async close(): Promise<void> {
    for (const c of [...this._contexts]) await c.close();
    for (const zone of this._zones.values()) zone.conn.then((cdp) => cdp.close(), () => {});
    this._zones.clear();
    if (this._owned) this._lp.close();
    rmSync(this._downloadDir, { recursive: true, force: true });
  }
}

export class BrowserContext {
  /** The fake clock this context's pages share (`page.clock` too). */
  readonly clock: Clock = new Clock(this);
  _routes: RouteEntry[] = [];
  /** `routeFromHAR(…, { update: true })` recorders: written when the context closes. */
  _har: HarRecorder[] = [];
  /** `exposeBinding` callbacks of every page of this context, by binding name. */
  _bindings = new Map<string, { name: string; callback: (source: any, ...args: any[]) => unknown; script: string }>();
  /** The browser context id: made on the first page that needs one, or a booted page's. */
  private _idPromise?: Promise<string>;
  private _id?: string;
  private _pages = new Set<Page>();
  private _initScripts: string[] = [];
  private _cookies: Cookie[] = [];
  private _closed = false;
  private _events = new EventEmitter();
  /** The connection its pages are on: the browser's first, or its time zone's (`Browser._connection`). */
  _cdp!: Cdp;
  /** Granted permissions by origin (`*`: every origin). As in Playwright, a grant adds to its origin's list. */
  private _permissions = new Map<string, string[]>();
  _defaultTimeout?: number;
  _defaultNavigationTimeout?: number;
  _testIdAttribute: string;
  /** `browser.newPage()`: the page whose close closes this context. */
  _ownedBy?: Page;
  /** Who made it (`setCallOwner`; `pyro run`: the test running then). */
  readonly _owner = callOwner();
  /** `recordVideo`: its pages' videos. */
  _recorder?: VideoRecorder;

  constructor(
    private _browser: Browser,
    /** Read by `expect(page).toHaveURL()` for `baseURL`. */
    readonly _options: ContextOptions,
  ) {
    this._defaultTimeout = _browser._defaultTimeout;
    this._defaultNavigationTimeout = _browser._defaultNavigationTimeout;
    this._testIdAttribute = _browser._testIdAttribute;
  }

  async _init(): Promise<void> {
    const o = this._options;
    // Playwright's checks, with its messages.
    if (o.viewport === null && o.deviceScaleFactor !== undefined) throw new Error(`"deviceScaleFactor" option is not supported with null "viewport"`);
    if (o.viewport === null && o.isMobile) throw new Error(`"isMobile" option is not supported with null "viewport"`);
    if (o.geolocation) o.geolocation = verifyGeolocation(o.geolocation);
    if (o.proxy) proxyParams(o.proxy);
    if (o.recordVideo) this._recorder = VideoRecorder.create(o.recordVideo, o.viewport === null ? null : (o.viewport ?? DEFAULT_VIEWPORT));
    if (o.permissions?.length) this.addPermissions(o.permissions, '*');
    // First, so it is the first script of every document (see `localeScript`).
    if (o.locale) this._initScripts.push(localeScript(o.locale));
    const har = o.recordHar;
    if (har) {
      const content = har.omitContent ? 'omit' : (har.content ?? (har.path.endsWith('.zip') ? 'attach' : 'embed'));
      await this._recordHar(har.path, { update: true, updateContent: content, updateMode: har.mode, ...(har.urlFilter ? { url: har.urlFilter } : {}) });
    }
    const state = o.storageState;
    if (state) {
      const s: StorageState = typeof state === 'string' ? JSON.parse(readFileSync(state, 'utf8')) : state;
      if (s.cookies?.length) this._cookies.push(...s.cookies);
      const origins = (s.origins ?? []).filter((o) => o.localStorage?.length);
      if (origins.length) {
        // Once per context, as Playwright seeds storage: a marker keeps later
        // documents from writing the entries again over the app's changes.
        const entries = Object.fromEntries(origins.map((o) => [o.origin, o.localStorage.map((e) => [e.name, e.value])]));
        this._initScripts.push(
          `(() => { try { const e = ${JSON.stringify(entries)}[location.origin]; if (!e || localStorage.getItem('__pyroStorageState')) return; for (const [k, v] of e) localStorage.setItem(k, v); localStorage.setItem('__pyroStorageState', '1'); } catch {} })();`,
        );
      }
    }
    if (this._browser._forkProfile !== undefined) {
      // A taken page has its browser context (and connection) already: what makes a new one cannot apply.
      for (const [name, given] of [['proxy', o.proxy], ['timezoneId', o.timezoneId], ['serviceWorkers: "block"', o.serviceWorkers === 'block']] as const) {
        if (given) throw new Error(`"${name}" option is not supported with "pyroProfile": the profile's page already has its browser context`);
      }
    }
    // Last: nothing above may fail once the context holds a connection.
    this._cdp = await this._browser._connection(o.timezoneId);
  }

  private get cdp(): Cdp {
    return this._cdp;
  }

  async newPage(): Promise<Page> {
    if (this._closed) throw new Error('browserContext.newPage: Target page, context or browser has been closed');
    const o = this._options;
    const viewport = o.viewport === null ? null : (o.viewport ?? DEFAULT_VIEWPORT);
    // No target yet: the page's first command decides which (see `_attachPage`).
    const page = new Page(this, this.cdp, viewport);
    page._video = this._recorder?.add();
    this._pages.add(page);
    this._events.emit('page', page);
    return page;
  }

  private contextId(): Promise<string> {
    return (this._idPromise ??= this.createContext());
  }
  /**
   * The browser context, with what belongs to it rather than to its pages:
   * the proxy, the service worker block, the download behavior and the
   * permissions.
   */
  private async createContext(): Promise<string> {
    const o = this._options;
    const params = { ...proxyParams(o.proxy), ...(o.serviceWorkers === 'block' ? { serviceWorkers: 'block' } : {}) };
    const { browserContextId } = await this.cdp.send<{ browserContextId: string }>('Target.createBrowserContext', params);
    this._id = browserContextId;
    await this.configureContext(browserContextId);
    return browserContextId;
  }
  /** What belongs to the browser context itself, for a new one and for a profile's. */
  private async configureContext(browserContextId: string): Promise<void> {
    // As Playwright's Chromium contexts: denied downloads are still announced (the `download` event).
    if (this._options.acceptDownloads === false) await this.cdp.send('Browser.setDownloadBehavior', { behavior: 'deny', browserContextId, eventsEnabled: true });
    for (const [origin, list] of this._permissions) await this.sendGrant(browserContextId, origin, list);
  }
  /** The context's id once it has one (`undefined`: no page needed one yet). */
  private async existingId(): Promise<string | undefined> {
    return this._id ?? (this._idPromise ? await this._idPromise : undefined);
  }

  /** A target for `page`: a booted-ahead one for a covered first `goto`, else a new one. */
  async _attachPage(page: Page, gotoUrl?: string): Promise<Attachment> {
    const o = this._options;
    const viewport = page.viewportSize();
    const scripts = [...this._initScripts, ...page._pendingScripts];
    // A booted page brings its own browser context: only the context's first page can take one,
    // and only when nothing would have changed how it loaded. Context cookies already baked into
    // `boot.spec.cookies` (e.g. a gate/auth cookie also set by `addCookies` in a test helper) keep
    // the context eligible for the booted/forked page.
    if (this._browser._forkProfile !== undefined && !this._idPromise) {
      const taken = await this._takeProfilePage(page, scripts);
      if (taken) return taken;
    }
    const candidateBoot = !this._idPromise && gotoUrl ? await this._browser._bootFor(gotoUrl, o.baseURL) : undefined;
    const bootCookies = candidateBoot?.spec.cookies?.map((c) => cdpCookie(c, candidateBoot.url)) ?? [];
    const plain =
      !this._idPromise &&
      cookiesCoveredByBoot(this._cookies, bootCookies, candidateBoot?.url) &&
      !o.extraHTTPHeaders &&
      !o.userAgent &&
      !media(o) &&
      !emulates(o) &&
      !this._permissions.size;
    const boot = plain ? candidateBoot : undefined;
    if (boot && !this._idPromise) {
      let acquired: { sessionId: string; targetId: string; browserContextId: string; ready: boolean } | undefined;
      const taking = (async () => {
        const profileId = await this._browser._profile(boot.url, scripts, viewport, boot.spec.pool ?? 2, bootCookies);
        try {
          acquired = await this.cdp.send('Pyro.acquirePreparedPage', { profileId, attach: true });
          return acquired!.browserContextId;
        } catch (e) {
          if (!(e instanceof CdpError)) throw e;
          return null;
        }
      })();
      this._idPromise = taking.then((id) => id ?? this.createContext());
      this._id = await this._idPromise;
      if (acquired) {
        this._browser._stats.pooled++;
        this._browser._takeAutoSession(this.cdp, acquired.targetId); // the reply's own
        const { frameTree } = await this.cdp.send('Page.getFrameTree', {}, acquired.sessionId);
        page._bind(acquired.sessionId, acquired.targetId, frameTree.frame.id, frameTree.frame.url);
        page._seedFrames(frameTree);
        await this.setUp(page, false);
        return { pooled: true, ready: acquired.ready, url: boot.url };
      }
    }
    const browserContextId = await this.contextId();
    const { targetId } = await this.cdp.send('Target.createTarget', { url: 'about:blank', browserContextId });
    // Attached as it was created, before the reply (`Browser._wire`).
    const sessionId =
      this._browser._takeAutoSession(this.cdp, targetId) ??
      (await this.cdp.send<{ sessionId: string }>('Target.attachToTarget', { targetId, flatten: true })).sessionId;
    page._bind(sessionId, targetId);
    this._browser._stats.fresh++;
    await this.setUp(page, true, scripts);
    return { pooled: false, ready: true };
  }

  /**
   * `use.pyroProfile`: the first page of the context is a fork of the profile's page (this connection
   * was opened for it). Its viewport and emulation are the test's, applied to the taken page, and the
   * context's cookies and init scripts are added on top. Nothing is navigated: a `goto` is a real one.
   */
  private async _takeProfilePage(page: Page, scripts: string[]): Promise<Attachment> {
    const profileId = this._browser._forkProfile!;
    const taking: Promise<{ sessionId: string; targetId: string; browserContextId: string; ready: boolean }> = this.cdp
      .send('Pyro.acquirePreparedPage', { profileId, attach: true })
      .catch((e: unknown) => {
        throw e instanceof CdpError ? new Error(`pyroProfile ${profileId}: ${e.message}`) : e;
      });
    this._idPromise = taking.then((a) => a.browserContextId);
    this._idPromise.catch(() => {}); // `taking`'s own await reports it
    const acquired = await taking;
    this._id = acquired.browserContextId;
    this._browser._stats.pooled++;
    this._browser._takeAutoSession(this.cdp, acquired.targetId); // the reply's own
    const { frameTree } = await this.cdp.send('Page.getFrameTree', {}, acquired.sessionId);
    page._bind(acquired.sessionId, acquired.targetId, frameTree.frame.id, frameTree.frame.url);
    page._seedFrames(frameTree);
    await this.configureContext(this._id);
    await this.setUp(page, true, scripts);
    return { pooled: false, ready: acquired.ready };
  }

  /** Domains and emulation for a page's new session; pipelined, the server runs them in order. */
  private async setUp(page: Page, fresh: boolean, scripts: string[] = []): Promise<void> {
    const o = this._options;
    const send = (method: string, params: object = {}) => page._sendNow(method, params);
    const setup: Promise<unknown>[] = [send('Page.enable')];
    const viewport = page.viewportSize();
    // As Playwright's Chromium pages: the device, then the locale and zone, before the first navigation.
    if (fresh && viewport) setup.push(send('Emulation.setDeviceMetricsOverride', deviceMetrics(o, viewport)));
    if (o.hasTouch) setup.push(send('Emulation.setTouchEmulationEnabled', { enabled: true }));
    if (o.javaScriptEnabled === false) setup.push(send('Emulation.setScriptExecutionDisabled', { value: true }));
    if (o.bypassCSP) setup.push(send('Page.setBypassCSP', { enabled: true }));
    if (o.userAgent) setup.push(send('Emulation.setUserAgentOverride', { userAgent: o.userAgent }));
    if (o.locale) setup.push(send('Emulation.setLocaleOverride', { locale: o.locale }));
    if (o.timezoneId) setup.push(send('Emulation.setTimezoneOverride', { timezoneId: o.timezoneId }));
    // Held by the browser context in pyro: any of its pages sets them for all.
    if (o.geolocation) setup.push(send('Emulation.setGeolocationOverride', o.geolocation));
    if (o.offline) setup.push(send('Network.emulateNetworkConditions', networkConditions(true)));
    if (o.ignoreHTTPSErrors) setup.push(send('Security.setIgnoreCertificateErrors', { ignore: true }));
    if (this._har.some((r) => r.covers(page)) || this._wants.network) page._wants.network = true;
    if (this._wants.runtime) page._wants.runtime = true;
    if (page._wants.network || o.extraHTTPHeaders) setup.push((page._network = send('Network.enable').then(() => undefined)));
    if (o.extraHTTPHeaders) setup.push(send('Network.setExtraHTTPHeaders', { headers: o.extraHTTPHeaders }));
    if (page._wants.runtime) setup.push((page._runtime = send('Runtime.enable').then(() => undefined)));
    if (page._wants.fetch || page._routes.length || this._routes.length) {
      setup.push((page._fetch = send('Fetch.enable', page._fetchParams(true)).then(() => undefined)));
    } else if (o.httpCredentials) {
      setup.push(send('Fetch.enable', page._fetchParams(false)));
    }
    if (fresh && this._cookies.length) setup.push(send('Network.setCookies', { cookies: this._cookies.map((c) => cdpCookie(c)) }));
    for (const source of scripts) setup.push(send('Page.addScriptToEvaluateOnNewDocument', { source }));
    // The clock's init scripts only reach the next document: catch up the current one.
    const clock = this.clock._bundle();
    if (clock) setup.push(send('Runtime.evaluate', { expression: clock }).catch(() => {}));
    const m = media(o);
    if (fresh && m) setup.push(send('Pyro.run', { steps: [{ media: m }] }));
    if (page._wantsDialogs) setup.push(send('Pyro.dialogs', { block: true }));
    if (page._wants.fileChooser) setup.push(send('Page.setInterceptFileChooserDialog', { enabled: true }));
    if (page._wants.workers) setup.push(send('Target.setAutoAttach', WORKER_AUTO_ATTACH));
    for (const recorder of this._har) if (recorder.covers(page)) recorder.attach(page);
    for (const b of [...this._bindings.values(), ...page._bindings.values()]) setup.push(page._installBinding(b));
    if (page._video) setup.push(page._video._start(this.cdp, page._sessionId));
    await Promise.all(setup);
    if (fresh) this._cookies = []; // in the context's jar now
  }

  /**
   * A popup `opener` opened, attached as `sessionId`: a page of this context.
   * A popup `waiting` (for the debugger, as every new target is) has not
   * started its navigation: it gets all of the context's settings first
   * (emulation, headers, routes, init scripts and bindings), as
   * Playwright's popups on Chromium do, then goes on. As in Playwright, the
   * `popup` and `page` events come once that navigation committed (or
   * ended without a document), so `url()` is the popup's.
   */
  async _adoptPopup(targetId: string, sessionId: string, opener: Page, waiting: boolean): Promise<void> {
    const o = this._options;
    const page = new Page(this, this.cdp, o.viewport === null ? null : (o.viewport ?? DEFAULT_VIEWPORT));
    page._video = this._recorder?.add();
    this._pages.add(page);
    page._opener = opener;
    page._bind(sessionId, targetId);
    const attaching = (async (): Promise<Attachment> => {
      await this.setUp(page, true, this._initScripts);
      const { frameTree } = await page._sendNow('Page.getFrameTree');
      // ':' is the initial document of a popup that has not navigated yet.
      const initial = frameTree.frame.url === ':';
      if (!initial) page._committed = true;
      page._bind(sessionId, targetId, frameTree.frame.id, initial ? undefined : frameTree.frame.url);
      page._seedFrames(frameTree);
      if (waiting) {
        const committed = navigationEnd(this.cdp, sessionId, targetId);
        await page._sendNow('Runtime.runIfWaitingForDebugger');
        await committed;
      }
      return { pooled: false, ready: true };
    })();
    page._adopt(attaching);
    try {
      await attaching;
    } catch {
      this._pages.delete(page);
      // Not left paused for want of its settings.
      if (waiting) this.cdp.post('Runtime.runIfWaitingForDebugger', {}, sessionId);
      return;
    }
    if (page.isClosed()) return;
    this._events.emit('page', page);
    opener._emit('popup', page);
  }

  _pageClosed(page: Page) {
    this._pages.delete(page);
    if (this._ownedBy === page) void this.close();
  }
  pages(): Page[] {
    return [...this._pages];
  }
  browser(): Browser {
    return this._browser;
  }

  async addInitScript<Arg>(script: PageFunction<Arg, any> | { path?: string; content?: string }, arg?: Arg): Promise<void> {
    const source = initScriptSource(script as string | Function | { path?: string; content?: string }, arg);
    this._initScripts.push(source);
    await Promise.all(this.attached().map((p) => p._send('Page.addScriptToEvaluateOnNewDocument', { source })));
  }
  /** Pages that have a target (the others pick up context state when they get one). */
  private attached(): Page[] {
    return this.pages().filter((p) => p._isAttached);
  }
  async addCookies(cookies: Cookie[]): Promise<void> {
    const page = this.attached()[0];
    if (page) await page._send('Network.setCookies', { cookies: cookies.map((c) => cdpCookie(c)) });
    else this._cookies.push(...cookies);
  }
  async cookies(urls?: string | string[]): Promise<Cookie[]> {
    const page = this.attached()[0];
    if (!page) return [...this._cookies];
    const list = urls === undefined ? undefined : Array.isArray(urls) ? urls : [urls];
    const { cookies } = await page._send('Network.getCookies', list ? { urls: list } : {});
    return cookies.map((c: any) => ({ name: c.name, value: c.value, domain: c.domain, path: c.path, expires: c.expires ?? -1, httpOnly: !!c.httpOnly, secure: !!c.secure, sameSite: c.sameSite ?? 'Lax' }));
  }
  async clearCookies(): Promise<void> {
    this._cookies = [];
    const page = this.attached()[0];
    if (page) await page._send('Network.clearBrowserCookies');
  }
  async storageState(o: { path?: string; indexedDB?: boolean } = {}): Promise<SavedState> {
    const cookies = await this.cookies();
    const origins: NonNullable<StorageState['origins']> = [];
    for (const page of this.pages()) {
      if (!/^https?:/.test(page.url())) continue;
      const origin = new URL(page.url()).origin;
      if (origins.some((x) => x.origin === origin)) continue;
      const localStorage = await page.evaluate<{ name: string; value: string }[]>(
        `Object.keys(localStorage).filter((k) => k !== '__pyroStorageState').map((name) => ({ name, value: localStorage.getItem(name) ?? '' }))`,
      );
      origins.push({ origin, localStorage });
    }
    const state = { cookies, origins };
    if (o.path) writeFileMakingDirs(o.path, JSON.stringify(state, null, 2));
    return state;
  }
  async setExtraHTTPHeaders(headers: Record<string, string>): Promise<void> {
    this._options.extraHTTPHeaders = headers;
    await Promise.all(this.attached().map(async (p) => {
      await p._enableNetwork();
      await p._send('Network.setExtraHTTPHeaders', { headers });
    }));
  }
  setDefaultTimeout(timeout: number): void {
    this._defaultTimeout = timeout;
  }
  setDefaultNavigationTimeout(timeout: number): void {
    this._defaultNavigationTimeout = timeout;
  }
  /** Grants `permissions` (Playwright's names) to `origin`, else to every origin, on top of the ones it has. */
  async grantPermissions(permissions: readonly string[], options: { origin?: string } = {}): Promise<void> {
    const origin = options.origin ? new URL(options.origin).origin : '*';
    const list = this.addPermissions(permissions, origin);
    const id = await this.existingId();
    if (id) await this.sendGrant(id, origin, list);
  }
  async clearPermissions(): Promise<void> {
    this._permissions.clear();
    const id = await this.existingId();
    if (id) await this.cdp.send('Browser.resetPermissions', { browserContextId: id });
  }
  private addPermissions(permissions: readonly string[], origin: string): string[] {
    for (const p of permissions) if (!PERMISSIONS[p]) throw new Error(`Unknown permission: ${p}`);
    const list = [...new Set([...(this._permissions.get(origin) ?? []), ...permissions])];
    this._permissions.set(origin, list);
    return list;
  }
  /** One origin's whole list: the browser denies there what it does not list, as Chrome does. */
  private async sendGrant(browserContextId: string, origin: string, list: string[]): Promise<void> {
    const permissions = [...new Set(list.flatMap((p) => PERMISSIONS[p]))];
    await this.cdp.send('Browser.grantPermissions', { browserContextId, permissions, ...(origin === '*' ? {} : { origin }) });
  }
  /** `null`: the position becomes unavailable. */
  async setGeolocation(geolocation: { latitude: number; longitude: number; accuracy?: number } | null): Promise<void> {
    const g = geolocation ? verifyGeolocation(geolocation) : undefined;
    this._options.geolocation = g;
    await Promise.all(this.attached().map((p) => p._send('Emulation.setGeolocationOverride', g ?? {})));
  }
  async setOffline(offline: boolean): Promise<void> {
    this._options.offline = offline;
    await Promise.all(this.attached().map((p) => p._send('Network.emulateNetworkConditions', networkConditions(offline))));
  }
  async route(url: UrlMatch, handler: RouteHandler, options: { times?: number } = {}): Promise<void> {
    this._routes.unshift({ url, handler, times: options.times });
    await Promise.all(this.pages().map((p) => p._enableFetch()));
  }
  async unroute(url: UrlMatch, handler?: RouteHandler): Promise<void> {
    this._routes = this._routes.filter((r) => !sameRoute(r, url, handler));
  }
  async unrouteAll(_options: { behavior?: 'wait' | 'ignoreErrors' | 'default' } = {}): Promise<void> {
    this._routes = [];
  }
  async routeFromHAR(har: string, options: HarOptions = {}): Promise<void> {
    if (options.update) return this._recordHar(har, options);
    await this.route(options.url ?? '**/*', harHandler(har, options));
  }
  /** Records the requests of `only` (else every page of the context) into `har`, written on close. */
  async _recordHar(har: string, options: HarOptions, only?: Page): Promise<void> {
    const recorder = new HarRecorder(har, options, this._options.baseURL, only);
    this._har.push(recorder);
    for (const page of this.pages()) if (recorder.covers(page)) recorder.attach(page);
  }
  async exposeFunction(name: string, fn: (...args: any[]) => unknown): Promise<void> {
    await this.exposeBinding(name, (_source: unknown, ...args: unknown[]) => fn(...args));
  }
  async exposeBinding(name: string, callback: (source: any, ...args: any[]) => unknown): Promise<void> {
    if (this._bindings.has(bindingName(name))) throw new Error(`browserContext.exposeBinding: Function "${name}" has been already registered`);
    const entry = { name, callback, script: bindingScript(name) };
    this._bindings.set(bindingName(name), entry);
    await Promise.all(this.attached().map((p) => p._attach().then(() => p._installBinding(entry))));
  }
  get tracing() {
    const noop = async () => {};
    return { start: noop, stop: noop, startChunk: noop, stopChunk: noop, group: noop, groupEnd: noop };
  }
  async waitForEvent<K extends keyof BrowserContextEvents>(
    event: K,
    optionsOrPredicate: ((arg: BrowserContextEvents[K]) => boolean) | { timeout?: number; predicate?: (arg: BrowserContextEvents[K]) => boolean } = {},
  ): Promise<BrowserContextEvents[K]> {
    const o = typeof optionsOrPredicate === 'function' ? { predicate: optionsOrPredicate } : optionsOrPredicate;
    this.enableFor(event);
    return new Promise((resolve, reject) => {
      // The context's default timeout, as in Playwright; 0 is no limit.
      const ms = limit(o.timeout ?? this._defaultTimeout ?? 30_000);
      const timer = setTimeout(() => reject(new TimeoutError(`browserContext.waitForEvent: Timeout ${ms}ms exceeded while waiting for event "${String(event)}"`)), ms);
      const listener = (arg: any) => {
        if (o.predicate && !o.predicate(arg)) return;
        clearTimeout(timer);
        this._events.off(event, listener as (...args: any[]) => void);
        resolve(arg);
      };
      this._events.on(event, listener as (...args: any[]) => void);
    });
  }
  on<K extends keyof BrowserContextEvents>(event: K, listener: (arg: BrowserContextEvents[K]) => unknown): this {
    this.enableFor(event);
    this._events.on(event, listener as (...args: any[]) => void);
    return this;
  }
  /** Request and console events of every page, now and later. */
  private enableFor(event: string): void {
    if (['request', 'response', 'requestfinished', 'requestfailed'].includes(event)) {
      this._wants.network = true;
      for (const p of this.pages()) void p._enableNetwork();
    }
    if (event === 'console') {
      this._wants.runtime = true;
      for (const p of this.pages()) p.on('console', () => {});
    }
  }
  _wants = { network: false, runtime: false };
  /** A page's event, re-emitted by its context. */
  _emit(event: string, arg: unknown): void {
    this._events.emit(event, arg);
  }
  once<K extends keyof BrowserContextEvents>(event: K, listener: (arg: BrowserContextEvents[K]) => unknown): this {
    this.enableFor(event);
    this._events.once(event, listener as (...args: any[]) => void);
    return this;
  }
  off<K extends keyof BrowserContextEvents>(event: K, listener: (arg: BrowserContextEvents[K]) => unknown): this {
    this._events.off(event, listener as (...args: any[]) => void);
    return this;
  }
  private _request?: APIRequestContext;
  /** API requests with this context's base URL, extra headers, and shared cookie jar (`context.request`, `page.request`). */
  get request(): APIRequestContext {
    const o = this._options;
    return (this._request ??= new APIRequestContext(
      { baseURL: o.baseURL, extraHTTPHeaders: o.extraHTTPHeaders, httpCredentials: o.httpCredentials, ignoreHTTPSErrors: o.ignoreHTTPSErrors, userAgent: o.userAgent },
      {
        getCookies: (url) => this.cookies([url]),
        addCookies: (cookies) => this.addCookies(cookies),
        storageState: (opts) => this.storageState(opts),
      },
    ));
  }
  /** A raw CDP session on `page` (pyro's CDP: its commands, not all of Chrome's). */
  async newCDPSession(page: Page | Frame): Promise<CDPSession> {
    const p = page instanceof Page ? page : page.page();
    await p._attach();
    return new CDPSession(this.cdp, p._sessionId);
  }
  async close(_options: { reason?: string } = {}): Promise<void> {
    if (this._closed) return;
    this._closed = true;
    for (const hook of [...closingHooks]) await hook(this).catch(() => {});
    openContextSet.delete(this);
    for (const recorder of this._har) await recorder.save();
    for (const p of [...this._pages]) await p.close();
    // Pages that closed on their own too.
    await this._recorder?.finish();
    const id = this._id ?? (this._idPromise ? await this._idPromise.catch(() => undefined) : undefined);
    if (id) this.cdp.post('Target.disposeBrowserContext', { browserContextId: id });
    this._browser._contextClosed(this);
    this._browser._release(this._options.timezoneId);
    this._events.emit('close', this);
  }
}

/**
 * Resolves once the page `targetId` (attached as `sessionId`, Page events
 * on) committed a main-frame document, its navigation ended without one (a
 * download, a 204), or it went away.
 */
function navigationEnd(cdp: Cdp, sessionId: string, targetId: string): Promise<void> {
  return new Promise((resolve) => {
    const offs = [
      cdp.on('Page.frameNavigated', (p, sid) => sid === sessionId && !p.frame?.parentId && done()),
      cdp.on('Page.frameStoppedLoading', (p, sid) => sid === sessionId && p.frameId === targetId && done()),
      cdp.on('Target.detachedFromTarget', (p) => p.sessionId === sessionId && done()),
    ];
    function done() {
      for (const off of offs) off();
      resolve();
    }
  });
}

/** Options a booted-ahead page would not have loaded with (or whose browser context it lacks). */
function emulates(o: ContextOptions): boolean {
  return !!(
    o.proxy || o.locale || o.timezoneId || o.geolocation || o.httpCredentials || o.isMobile || o.hasTouch || o.offline ||
    o.ignoreHTTPSErrors || o.screen || o.javaScriptEnabled === false || (o.deviceScaleFactor && o.deviceScaleFactor !== 1) ||
    o.bypassCSP || o.serviceWorkers === 'block' || o.acceptDownloads === false
  );
}

/** Playwright's permission names as Chromium's `Browser.grantPermissions` types (Playwright's own table). */
const PERMISSIONS: Record<string, string[]> = {
  geolocation: ['geolocation'],
  midi: ['midi'],
  notifications: ['notifications'],
  camera: ['videoCapture'],
  microphone: ['audioCapture'],
  'background-sync': ['backgroundSync'],
  'ambient-light-sensor': ['sensors'],
  accelerometer: ['sensors'],
  gyroscope: ['sensors'],
  magnetometer: ['sensors'],
  'clipboard-read': ['clipboardReadWrite'],
  'clipboard-write': ['clipboardSanitizedWrite'],
  'payment-handler': ['paymentHandler'],
  'midi-sysex': ['midiSysex'],
  'storage-access': ['storageAccess'],
  'local-fonts': ['localFonts'],
  'local-network-access': ['localNetworkAccess'],
  'screen-wake-lock': ['wakeLockScreen'],
};

type Geolocation = { latitude: number; longitude: number; accuracy?: number };
/** Playwright's checks and messages; the accuracy defaults to 0. */
function verifyGeolocation(g: Geolocation): Required<Geolocation> {
  const out = { latitude: g.latitude, longitude: g.longitude, accuracy: g.accuracy || 0 };
  if (out.longitude < -180 || out.longitude > 180) throw new Error(`geolocation.longitude: precondition -180 <= LONGITUDE <= 180 failed.`);
  if (out.latitude < -90 || out.latitude > 90) throw new Error(`geolocation.latitude: precondition -90 <= LATITUDE <= 90 failed.`);
  if (out.accuracy < 0) throw new Error(`geolocation.accuracy: precondition 0 <= ACCURACY failed.`);
  return out;
}

/**
 * `Target.createBrowserContext` parameters for `proxy`, normalized as
 * Playwright does (`host:port` means `http://host:port`). Loopback goes
 * through the proxy too (`<-loopback>`), as with Playwright. The credentials
 * ride in the proxy URL: pyro sends them to the proxy, and only to it, from
 * the first request (Chrome would wait for a 407).
 */
function proxyParams(proxy: ContextOptions['proxy']): { proxyServer?: string; proxyBypassList?: string } {
  if (!proxy) return {};
  let url: URL;
  try {
    url = new URL(proxy.server);
    if (!url.host || !url.protocol) url = new URL(`http://${proxy.server}`);
  } catch {
    url = new URL(`http://${proxy.server}`);
  }
  if (url.protocol === 'socks4:' && (proxy.username || proxy.password)) throw new Error('Socks4 proxy protocol does not support authentication');
  if (url.protocol === 'socks5:' && (proxy.username || proxy.password)) throw new Error('Browser does not support socks5 proxy authentication');
  const credentials = proxy.username ? `${encodeURIComponent(proxy.username)}:${encodeURIComponent(proxy.password ?? '')}@` : '';
  const bypass = proxy.bypass ? proxy.bypass.split(',').map((t) => t.trim()).join(',') : '';
  return { proxyServer: `${url.protocol}//${credentials}${url.host}`, proxyBypassList: bypass ? `<-loopback>,${bypass}` : '<-loopback>' };
}

/** Playwright's `Emulation.setDeviceMetricsOverride` for a viewport: the screen is the viewport unless `screen` says otherwise. */
function deviceMetrics(o: ContextOptions, viewport: { width: number; height: number }) {
  const screen = o.screen ?? viewport;
  const landscape = screen.width > screen.height;
  return {
    width: viewport.width,
    height: viewport.height,
    deviceScaleFactor: o.deviceScaleFactor || 1,
    mobile: !!o.isMobile,
    screenWidth: screen.width,
    screenHeight: screen.height,
    screenOrientation: o.isMobile ? (landscape ? { angle: 90, type: 'landscapePrimary' } : { angle: 0, type: 'portraitPrimary' }) : { angle: 0, type: 'landscapePrimary' },
  };
}

const networkConditions = (offline: boolean) => ({ offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });

/** Media emulation the options ask for beyond the defaults (Playwright's `colorScheme: 'light'` is one). */
function media(o: ContextOptions): Record<string, string> | undefined {
  const m: Record<string, string> = {};
  if (o.colorScheme && o.colorScheme !== 'light') m.colorScheme = o.colorScheme;
  if (o.reducedMotion && o.reducedMotion !== 'no-preference') m.reducedMotion = o.reducedMotion;
  return Object.keys(m).length ? m : undefined;
}

function cdpCookie(c: Cookie, fallbackUrl?: string): Record<string, unknown> {
  const out: Record<string, unknown> = { name: c.name, value: c.value };
  for (const k of ['url', 'domain', 'path', 'httpOnly', 'secure', 'sameSite'] as const) if (c[k] !== undefined) out[k] = c[k];
  if (c.expires !== undefined && c.expires >= 0) out.expires = c.expires;
  if (!out.url && !out.domain) {
    if (fallbackUrl) out.url = fallbackUrl;
    else throw new Error(`cookie ${c.name}: give url or domain`);
  }
  return out;
}

function cookieIdentity(c: Record<string, unknown>): string {
  const domain = typeof c.domain === 'string' && c.domain
    ? c.domain.replace(/^\./, '').toLowerCase()
    : typeof c.url === 'string'
      ? new URL(c.url).hostname.toLowerCase()
      : '';
  const path = typeof c.path === 'string' && c.path ? c.path : '/';
  return `${c.name}\0${c.value}\0${domain}\0${path}`;
}

function cookiesCoveredByBoot(contextCookies: Cookie[], bootCookies: Record<string, unknown>[], bootUrl?: string): boolean {
  if (!contextCookies.length) return true;
  if (!bootCookies.length) return false;
  const covered = new Set(bootCookies.map(cookieIdentity));
  return contextCookies.every((c) => {
    try {
      return covered.has(cookieIdentity(cdpCookie(c, bootUrl)));
    } catch {
      return false;
    }
  });
}

/**
 * The `pyro serve` environment the Playwright drop-in starts the browser with: no navigation rate
 * limit (`--navigation-rate-limit off`), as Playwright's Chromium runs with
 * `--disable-ipc-flooding-protection` (stock Chrome, and WPT, keep it). The caller's environment and
 * flags win; a binary that predates the setting ignores it.
 */
export const playwrightServeEnv = (): Record<string, string> => ({
  PYRO_NAVIGATION_RATE_LIMIT: process.env.PYRO_NAVIGATION_RATE_LIMIT ?? 'off',
});

/** `chromium` for scripts that launch a browser themselves (`chromium.launch()`). */
export const chromium = {
  name: () => 'chromium',
  async launch(o: ConnectOptions & { bin?: string; args?: string[]; boot?: BootSpec[]; stderr?: 'inherit' | 'ignore'; /** Deprecated in Playwright; unused. */ logger?: Logger } = {}): Promise<Browser> {
    return new Browser(await Pyro.launch({ ...o, env: playwrightServeEnv() }), true, o.boot);
  },
  /** A running pyro's CDP endpoint (`ws://…` or `http://host:port`). */
  async connectOverCDP(endpointURL: string, _options: { timeout?: number; headers?: Record<string, string> } = {}): Promise<Browser> {
    return new Browser(await Pyro.connect(await wsUrl(endpointURL)));
  },
  async connect(wsEndpoint: string, _options: { timeout?: number; headers?: Record<string, string> } = {}): Promise<Browser> {
    return this.connectOverCDP(wsEndpoint);
  },
};

/** An `http://host:port` endpoint as its WebSocket URL. */
async function wsUrl(url: string): Promise<string> {
  if (!/^https?:/.test(url)) return url;
  const r = await fetch(new URL('/json/version', url));
  const v = (await r.json()) as { webSocketDebuggerUrl?: string };
  return v.webSocketDebuggerUrl ?? url.replace(/^http/, 'ws');
}
