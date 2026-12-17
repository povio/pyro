# Proxies, user agents, headers

Configure per-context or per-profile network identity, headers, locale, timezone, geolocation, auth, and device emulation.

```ts
const context = await browser.newContext({
  userAgent: 'MyCrawler/1.0 (+https://example.com/bot)',
  proxy: { server: 'http://proxy-de.example.net:3128', username: 'user', password: 'pass' },
  locale: 'de-DE',
  timezoneId: 'Europe/Berlin',
});
```

## Quick reference

| Setting | Playwright `newContext` | Limits | Raw CDP |
| --- | --- | --- | --- |
| User agent | `userAgent` | — | `Emulation.setUserAgentOverride` |
| Headers | `extraHTTPHeaders` | Sent to all origins | `Network.setExtraHTTPHeaders` |
| Viewport / DPR | `viewport`, `deviceScaleFactor` | — | `Emulation.setDeviceMetricsOverride` |
| Media | `colorScheme`, `reducedMotion` | — | `Emulation.setEmulatedMedia` |
| Proxy | `proxy` | HTTP forward proxies only | `Target.createBrowserContext { proxyServer }` / `serve --proxy` |
| Locale | `locale` | `Intl` in workers keeps host locale | `Emulation.setLocaleOverride` (`navigator` + `Accept-Language` only) |
| Time zone | `timezoneId` | Errors on Intel macOS | `Emulation.setTimezoneOverride` (per connection) |
| Geolocation | `geolocation`, `permissions` | — | `Emulation.setGeolocationOverride` + `Browser.grantPermissions` |
| HTTP Basic auth | `httpCredentials` | Basic auth only | `Fetch` auth or `authorization` header |
| Mobile / touch | `isMobile`, `hasTouch` | No pinch zoom or touch input | `Emulation.setDeviceMetricsOverride { mobile: true }`, `Emulation.setTouchEmulationEnabled` |
| Offline | `offline` | — | `Network.emulateNetworkConditions` |
| TLS ignore | `ignoreHTTPSErrors` | — | `Security.setIgnoreCertificateErrors` |
| Disable JS | `javaScriptEnabled: false` | — | `Emulation.setScriptExecutionDisabled` |

Send CDP commands directly via `context.newCDPSession(page)` (Playwright), `page.send()` / `pyro.cdp.send()` (native SDK), or `page.createCDPSession()` (Puppeteer).

## User agent

Default `User-Agent` (and `navigator.userAgent`) is `Mozilla/5.0 (compatible; pyro/X.Y.Z)`. Overriding via `userAgent` or `Emulation.setUserAgentOverride` (which also accepts `acceptLanguage`, `platform`, and `userAgentMetadata` for `navigator.userAgentData` / `Sec-CH-UA*`) persists across navigations. Note:

- Pyro runs JavaScriptCore with no stealth mode; changing UA does not mask engine behavior.
- `/json/version` and `Browser.getVersion` report a Chrome 124 UA for client compatibility; sites never see it.
- Google Fonts serves TTF for Pyro's default UA vs. WOFF2 subsets for a Chrome UA; use a Chrome UA when comparing PDFs/screenshots.

## Request headers

`extraHTTPHeaders` (and `context.setExtraHTTPHeaders()`) overrides default headers (`Accept`, `Accept-Encoding: gzip, deflate, br`, `Accept-Language: en-US,en;q=0.9`, `Sec-Fetch-*`) on every request, including third-party origins. Scope sensitive headers to a single host using `page.route()` ([Intercepting JSON APIs](/scraping/extracting#intercepting-json-apis)).

## Proxies

Pyro supports HTTP forward proxies (`http://[user:pass@]host[:port]` or `direct://`). **SOCKS (`socks4`/`5`/`5h`), `https://` proxy URLs, and per-scheme lists (`http=a;https=b`) are refused.**

- **Server-wide**: `pyro serve --proxy http://user:pass@proxy.example.net:3128 --proxy-bypass '*.internal,10.0.0.0/8'` (or `launch({ args })`). Loopback (`localhost`, `127.0.0.1`, `[::1]`) bypasses by default unless `<-loopback>` is included; `--proxy-bypass` without `--proxy` errors. Bypass tokens support hosts, `.sub.com`, `*.sub.com`, `*`, `https://host`, `host:port`, CIDRs, `<local>`, and `<-loopback>`.

### A proxy per context

```ts
// Playwright (`context.request` bypasses proxy; loopback uses proxy unless listed in `bypass`)
const ctx = await browser.newContext({
  proxy: { server: 'http://proxy-de.example.net:3128', bypass: '*.internal', username: 'user', password: 'pass' },
});

// Native SDK profile (applies to `setup` and all forks; see /scraping/fork-profiles)
await pyro.profile('de', { url: 'https://example.com/', userAgent: '...', proxyServer: 'http://user:pass@proxy-de.example.net:3128', proxyBypassList: '*.internal' });

// Raw CDP
const { browserContextId } = await cdp.send('Target.createBrowserContext', {
  proxyServer: 'http://user:pass@proxy-de.example.net:3128', proxyBypassList: '*.internal',
});
```

Puppeteer uses `browser.createBrowserContext({ proxyServer, proxyBypassList })` + `page.authenticate({ username, password })`.

- **Proxy auth (Basic only)**: embed percent-encoded credentials in the URL (`@` → `%40`) or answer `407` via `Fetch.enable { handleAuthRequests: true }` + `Fetch.continueWithAuth`. Digest/NTLM are unsupported.
- **TLS-inspecting proxies**: Pyro trusts built-in Mozilla roots (ignores OS store). For custom CAs you control, pass `ignoreHTTPSErrors: true` or `Security.setIgnoreCertificateErrors { ignore: true }`.

### Mapping identities to proxies

Keep one sticky proxy per identity and rotate jobs across identities, not proxies under one identity (changing IPs mid-session triggers logouts/2FA).

| API | Per-identity proxy setup |
| --- | --- |
| Playwright | `browser.newContext({ proxy })` per identity, or one `pyro serve --proxy` per distinct proxy ([Identity pool](/recipes/scraping-identity-pool)) |
| Native SDK / Fork | `pyro.profile(name, { proxyServer, userAgent })` per identity |
| Raw CDP / Puppeteer | `Target.createBrowserContext` / `createBrowserContext` with `proxyServer` per identity |

## Locale

`newContext({ locale: 'de-DE' })` sets `navigator.language(s)`, `Accept-Language`, and document `Intl` / `toLocale*String` defaults (workers keep host locale). Raw `Emulation.setLocaleOverride` only sets `navigator` and `Accept-Language` (pass `""` to reset).

## Time zone

`newContext({ timezoneId: 'America/New_York' })` sets `Date`, `Intl`, and `Temporal` (allocates separate connections per zone; unsupported on Intel macOS). Raw `Emulation.setTimezoneOverride` applies connection-wide (`Cannot set timezone` if another page holds a different IANA zone; `""` resets). Set `TZ` on `pyro serve` for the server default.

## Geolocation & HTTP Basic auth

- **Geolocation**: pass `geolocation: { latitude, longitude, accuracy }` and `permissions: ['geolocation']` to `newContext()`, or update via `setGeolocation()` / `grantPermissions()` / `clearPermissions()`. Raw CDP: `Browser.grantPermissions` + `Emulation.setGeolocationOverride`.
- **HTTP Basic auth**: `httpCredentials: { username, password, origin?, send? }` in `newContext()` answers `401` challenges (`send: 'always'` sends preemptively), or use `extraHTTPHeaders` / `Fetch.continueWithAuth`.

## Viewport, pixel ratio, mobile

Playwright defaults to `1280×720`; native SDK and `pyro fetch` default to `1920×1080`. `deviceScaleFactor` scales `devicePixelRatio` and screenshot pixels; `isMobile: true` enables `<meta name="viewport">` (980 px fallback); `hasTouch` sets `navigator.maxTouchPoints` (`tap()` dispatches a click; no pinch zoom). Pre-configured descriptors (`Desktop Chrome`, `Pixel 7`, `iPhone 15`) are exported via `devices` from `@povio/pyro/wright`:

```ts
import { chromium, devices } from '@povio/pyro/wright';
const context = await browser.newContext({ ...devices['Pixel 7'] });
```
