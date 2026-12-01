// Playwright's APIRequestContext and APIResponse on `fetch`: the `request`
// fixture, `request.newContext()`, `context.request` and `page.request`.
import { readFileSync } from 'node:fs';
import { basename } from 'node:path';
import { writeFileMakingDirs } from './files.js';
import { resolveUrl } from './match.js';

/** Playwright's `httpCredentials`. */
export type HttpCredentials = { username: string; password: string; origin?: string; send?: 'unauthorized' | 'always' };

/** Whether credentials restricted to `origin` (none: every origin) are for `url`. */
export function credentialsApply(origin: string | undefined, url: string): boolean {
  if (!origin) return true;
  try {
    return new URL(url).origin.toLowerCase() === new URL(origin).origin.toLowerCase();
  } catch {
    return false;
  }
}

const basicAuthorization = (c: HttpCredentials) => `Basic ${Buffer.from(`${c.username}:${c.password}`).toString('base64')}`;

type Cookie = { name: string; value: string; url?: string; domain?: string; path?: string; expires?: number; httpOnly?: boolean; secure?: boolean; sameSite?: 'Strict' | 'Lax' | 'None' };
export type CookieJarAdapter = {
  getCookies(url: string): Promise<Cookie[]>;
  addCookies(cookies: Cookie[]): Promise<void>;
  storageState?(o?: { path?: string }): Promise<{ cookies: Cookie[]; origins: unknown[] }>;
};
type FilePayload = { name: string; mimeType: string; buffer: Buffer };
export type RequestOptions = {
  method?: string;
  headers?: Record<string, string>;
  params?: Record<string, string | number | boolean> | URLSearchParams | string;
  data?: unknown;
  form?: Record<string, string | number | boolean> | FormData;
  multipart?: Record<string, string | number | boolean | FilePayload | Blob> | FormData;
  timeout?: number;
  failOnStatusCode?: boolean;
  ignoreHTTPSErrors?: boolean;
  maxRedirects?: number;
  maxRetries?: number;
};
export type NewContextOptions = {
  baseURL?: string;
  extraHTTPHeaders?: Record<string, string>;
  storageState?: string | { cookies?: Partial<Cookie>[] };
  timeout?: number;
  failOnStatusCode?: boolean;
  ignoreHTTPSErrors?: boolean;
  userAgent?: string;
  /**
   * As Playwright's: sent after a 401 with a Basic challenge (`send:
   * 'always'`: with every request), only to `origin` when it is given.
   */
  httpCredentials?: HttpCredentials;
};

export class APIResponse {
  private _disposed = false;
  constructor(
    private _url: string,
    private _status: number,
    private _statusText: string,
    private _headers: [string, string][],
    private _body: Buffer,
  ) {}
  url(): string {
    return this._url;
  }
  status(): number {
    return this._status;
  }
  statusText(): string {
    return this._statusText;
  }
  ok(): boolean {
    return this._status >= 200 && this._status <= 299;
  }
  headers(): Record<string, string> {
    const out: Record<string, string> = {};
    for (const [k, v] of this._headers) out[k.toLowerCase()] = out[k.toLowerCase()] === undefined ? v : `${out[k.toLowerCase()]}, ${v}`;
    return out;
  }
  headersArray(): { name: string; value: string }[] {
    return this._headers.map(([name, value]) => ({ name, value }));
  }
  async body(): Promise<Buffer> {
    if (this._disposed) throw new Error('apiResponse.body: Response has been disposed');
    return this._body;
  }
  async text(): Promise<string> {
    return (await this.body()).toString('utf8');
  }
  async json(): Promise<any> {
    return JSON.parse(await this.text());
  }
  async dispose(): Promise<void> {
    this._disposed = true;
  }
  async [Symbol.asyncDispose](): Promise<void> {
    await this.dispose();
  }
}

export class APIRequestContext {
  private cookies: Cookie[] = [];
  private disposed = false;
  constructor(
    private o: NewContextOptions = {},
    private jar?: CookieJarAdapter,
  ) {
    const state = o.storageState;
    if (state && !jar) {
      const s = typeof state === 'string' ? JSON.parse(readFileSync(state, 'utf8')) : state;
      for (const c of s.cookies ?? []) this.cookies.push({ path: '/', expires: -1, httpOnly: false, secure: false, sameSite: 'Lax', domain: '', ...c } as Cookie);
    }
  }

  get(url: string, o: RequestOptions = {}) {
    return this.fetch(url, { ...o, method: 'GET' });
  }
  post(url: string, o: RequestOptions = {}) {
    return this.fetch(url, { ...o, method: 'POST' });
  }
  put(url: string, o: RequestOptions = {}) {
    return this.fetch(url, { ...o, method: 'PUT' });
  }
  patch(url: string, o: RequestOptions = {}) {
    return this.fetch(url, { ...o, method: 'PATCH' });
  }
  delete(url: string, o: RequestOptions = {}) {
    return this.fetch(url, { ...o, method: 'DELETE' });
  }
  head(url: string, o: RequestOptions = {}) {
    return this.fetch(url, { ...o, method: 'HEAD' });
  }

  async fetch(urlOrRequest: string | { url(): string; method(): string; headers(): Record<string, string>; postDataBuffer(): Buffer | null }, o: RequestOptions = {}): Promise<APIResponse> {
    if (this.disposed) throw new Error('apiRequestContext.fetch: Request context disposed');
    let url: string;
    let method = o.method;
    let headers: Record<string, string> = {};
    let body: BodyInit | undefined;
    if (typeof urlOrRequest !== 'string') {
      url = urlOrRequest.url();
      method ??= urlOrRequest.method();
      headers = { ...urlOrRequest.headers() };
      const b = urlOrRequest.postDataBuffer();
      if (b) body = b as unknown as BodyInit;
    } else {
      url = resolveUrl(this.o.baseURL, urlOrRequest);
    }
    method = (method ?? 'GET').toUpperCase();
    const u = new URL(url);
    if (o.params) {
      const p = typeof o.params === 'string' ? new URLSearchParams(o.params) : o.params instanceof URLSearchParams ? o.params : new URLSearchParams(Object.entries(o.params).map(([k, v]) => [k, String(v)]));
      for (const [k, v] of p) u.searchParams.append(k, v);
    }
    for (const [k, v] of Object.entries({ ...this.o.extraHTTPHeaders, ...o.headers })) headers[k.toLowerCase()] = v;
    if (this.o.userAgent && !headers['user-agent']) headers['user-agent'] = this.o.userAgent;
    const creds = this.o.httpCredentials && credentialsApply(this.o.httpCredentials.origin, u.href) ? this.o.httpCredentials : undefined;
    if (creds?.send === 'always' && !headers['authorization']) headers['authorization'] = basicAuthorization(creds);
    if (o.data !== undefined) {
      if (typeof o.data === 'string' || Buffer.isBuffer(o.data) || o.data instanceof Uint8Array) {
        body = o.data as BodyInit;
        if (typeof o.data === 'string' && !headers['content-type']) headers['content-type'] = 'text/plain';
      } else {
        body = JSON.stringify(o.data);
        headers['content-type'] ??= 'application/json';
      }
    } else if (o.form) {
      body = o.form instanceof FormData ? new URLSearchParams(o.form as any) : new URLSearchParams(Object.entries(o.form).map(([k, v]) => [k, String(v)]));
      headers['content-type'] ??= 'application/x-www-form-urlencoded';
    } else if (o.multipart) {
      const fd = o.multipart instanceof FormData ? o.multipart : new FormData();
      if (!(o.multipart instanceof FormData)) {
        for (const [k, v] of Object.entries(o.multipart)) {
          if (v && typeof v === 'object' && 'buffer' in (v as FilePayload)) {
            const f = v as FilePayload;
            fd.append(k, new Blob([new Uint8Array(f.buffer)], { type: f.mimeType }), f.name ?? basename(k));
          } else fd.append(k, v instanceof Blob ? v : String(v));
        }
      }
      body = fd;
      delete headers['content-type'];
    }
    const timeout = o.timeout ?? this.o.timeout ?? 30_000;
    const signal = timeout > 0 ? AbortSignal.timeout(timeout) : undefined;
    const maxRedirects = o.maxRedirects ?? 20;
    let currentUrl = new URL(u.href);
    let currentMethod = method;
    let currentBody = body;
    let currentHeaders: Record<string, string> = { ...headers };
    let explicitCookie = 'cookie' in headers;
    let redirects = 0;

    const send = (targetUrl: URL, reqMethod: string, reqHeaders: Record<string, string>, reqBody: BodyInit | undefined) =>
      fetch(targetUrl, {
        method: reqMethod,
        headers: reqHeaders,
        body: reqMethod === 'GET' || reqMethod === 'HEAD' ? undefined : reqBody,
        redirect: 'manual',
        signal,
        ...(o.ignoreHTTPSErrors || this.o.ignoreHTTPSErrors ? ({ tls: { rejectUnauthorized: false } } as object) : {}),
      });

    let r!: Response;
    while (true) {
      if (!explicitCookie) {
        const cookie = await this.cookieHeader(currentUrl);
        if (cookie) currentHeaders['cookie'] = cookie;
        else delete currentHeaders['cookie'];
      }
      r = await send(currentUrl, currentMethod, currentHeaders, currentBody);
      // A Basic challenge from the credentials' origin: once more with them,
      // as Playwright (a 401 after a redirect elsewhere is returned as it is).
      const hopCreds = this.o.httpCredentials && credentialsApply(this.o.httpCredentials.origin, currentUrl.href) ? this.o.httpCredentials : undefined;
      if (r.status === 401 && hopCreds && !currentHeaders['authorization'] && /^\s*basic\b/i.test(r.headers.get('www-authenticate') ?? '')) {
        await r.body?.cancel().catch(() => {});
        currentHeaders = { ...currentHeaders, authorization: basicAuthorization(hopCreds) };
        r = await send(currentUrl, currentMethod, currentHeaders, currentBody);
      }
      const setCookies: string[] = (r.headers as any).getSetCookie?.() ?? [];
      if (setCookies.length) await this.storeCookies(currentUrl, setCookies);

      const location = r.headers.get('location');
      if (maxRedirects > 0 && [301, 302, 303, 307, 308].includes(r.status) && location) {
        if (redirects >= maxRedirects) {
          await r.body?.cancel().catch(() => {});
          throw new Error(`apiRequestContext.${method.toLowerCase()}: Max redirect count exceeded`);
        }
        redirects++;
        await r.body?.cancel().catch(() => {});
        const nextUrl = new URL(location, currentUrl);
        if (r.status === 303 || ((r.status === 301 || r.status === 302) && currentMethod === 'POST')) {
          currentMethod = 'GET';
          currentBody = undefined;
          delete currentHeaders['content-type'];
          delete currentHeaders['content-length'];
        }
        if (nextUrl.origin !== currentUrl.origin) {
          delete currentHeaders['authorization'];
          if (explicitCookie) {
            delete currentHeaders['cookie'];
            explicitCookie = false;
          }
        }
        currentUrl = nextUrl;
        continue;
      }
      break;
    }

    const pairs: [string, string][] = [];
    r.headers.forEach((v, k) => pairs.push([k, v]));
    const response = new APIResponse(currentUrl.toString(), r.status, r.statusText, pairs, Buffer.from(await r.arrayBuffer()));
    if ((o.failOnStatusCode ?? this.o.failOnStatusCode) && !response.ok()) {
      throw new Error(`apiRequestContext.${method.toLowerCase()}: ${response.status()} ${response.statusText()}\nCall log:\n  - → ${method} ${u}`);
    }
    return response;
  }

  private async cookieHeader(u: URL): Promise<string> {
    const raw = this.jar ? await this.jar.getCookies(u.href) : this.cookies;
    const dedup = new Map<string, Cookie>();
    for (const c of raw) {
      const domain = (c.domain || (c.url ? safeHostname(c.url) : '')).toLowerCase();
      const path = c.path || '/';
      dedup.set(`${c.name}\0${domain}\0${path}`, c);
    }
    const now = Date.now() / 1000;
    const host = u.hostname.toLowerCase();
    return [...dedup.values()]
      .filter((c) => {
        if (c.expires !== undefined && c.expires >= 0 && c.expires <= now) return false;
        const domain = (c.domain || (c.url ? safeHostname(c.url) : '')).toLowerCase();
        if (domain) {
          const bare = domain.replace(/^\./, '');
          if (host !== bare && !host.endsWith(`.${bare}`)) return false;
        }
        const path = c.path || '/';
        if (path !== '/' && u.pathname !== path && !u.pathname.startsWith(path.endsWith('/') ? path : `${path}/`)) return false;
        if (c.secure && u.protocol !== 'https:') return false;
        return true;
      })
      .map((c) => `${c.name}=${c.value}`)
      .join('; ');
  }
  private parseSetCookie(u: URL, header: string): Cookie | null {
    const [pair, ...attrs] = header.split(';').map((s) => s.trim());
    const eq = pair.indexOf('=');
    if (eq < 0) return null;
    const c: Cookie = { name: pair.slice(0, eq), value: pair.slice(eq + 1), domain: u.hostname, path: '/', expires: -1, httpOnly: false, secure: false, sameSite: 'Lax' };
    for (const a of attrs) {
      const [k, v = ''] = a.split('=');
      const key = k.toLowerCase();
      if (key === 'domain') c.domain = v;
      else if (key === 'path') c.path = v || '/';
      else if (key === 'expires') c.expires = Date.parse(v) / 1000;
      else if (key === 'max-age') c.expires = Date.now() / 1000 + Number(v);
      else if (key === 'httponly') c.httpOnly = true;
      else if (key === 'secure') c.secure = true;
      else if (key === 'samesite' && v) c.sameSite = (v[0].toUpperCase() + v.slice(1).toLowerCase()) as Cookie['sameSite'];
    }
    return c;
  }
  private async storeCookies(u: URL, headers: string[]): Promise<void> {
    const parsed: Cookie[] = [];
    for (const h of headers) {
      const c = this.parseSetCookie(u, h);
      if (c) parsed.push(c);
    }
    if (!parsed.length) return;
    if (this.jar) {
      await this.jar.addCookies(parsed);
      return;
    }
    const now = Date.now() / 1000;
    for (const c of parsed) {
      this.cookies = this.cookies.filter((x) => !(x.name === c.name && x.domain === c.domain && x.path === c.path));
      if (c.expires === undefined || c.expires < 0 || c.expires > now) this.cookies.push(c);
    }
  }

  async storageState(o: { path?: string } = {}): Promise<{ cookies: Cookie[]; origins: unknown[] }> {
    if (this.jar?.storageState) return this.jar.storageState(o);
    const state = { cookies: [...this.cookies], origins: [] as never[] };
    if (o.path) writeFileMakingDirs(o.path, JSON.stringify(state, null, 2));
    return state;
  }
  async dispose(): Promise<void> {
    this.disposed = true;
  }
  async [Symbol.asyncDispose](): Promise<void> {
    await this.dispose();
  }
}

function safeHostname(url: string): string {
  try {
    return new URL(url).hostname;
  } catch {
    return '';
  }
}

/** Playwright's `request` (`playwright.request`). */
export const request = {
  async newContext(o: NewContextOptions = {}): Promise<APIRequestContext> {
    return new APIRequestContext(o);
  },
};
