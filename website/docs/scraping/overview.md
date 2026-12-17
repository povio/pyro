# Scraping and automation

Pyro is a headless browser (Rust, JavaScriptCore, Blitz/Stylo) speaking the Chrome DevTools Protocol (CDP) for JavaScript scraping, signed-in automation, PDFs, and screenshots.

```sh
pyro fetch --wait-ms 2000 https://example.com
```

## Ways to drive Pyro

| Tool | Best for | Guide |
| --- | --- | --- |
| `pyro fetch` / `eval` | One URL to stdout, shell pipelines, cron jobs | [One-off fetches (CLI)](/scraping/fetch) |
| `@povio/pyro/wright` | Playwright API (`Browser`, `Locator`, `storageState`) | [Scripting a browser](/scraping/library) |
| `@povio/pyro` | Native SDK: single-round-trip `page.run()`, fork profiles | [Scripting a browser](/scraping/library), [Profiles booted once](/scraping/fork-profiles) |
| Puppeteer / raw CDP | Existing Puppeteer code or any WebSocket client | [Puppeteer and raw CDP](/scraping/cdp) |

### Signed-in identities

| Requirement | Recommended approach |
| --- | --- |
| Portable sessions across restarts/machines; Playwright API | `storageState` files: [Stored profiles](/scraping/profiles), [Identity pool recipe](/recipes/scraping-identity-pool) |
| High-throughput short jobs on Linux or Apple silicon | Pre-booted fork profiles: [Profiles booted once](/scraping/fork-profiles), [Fork recipe](/recipes/scraping-fork-signed-in-jobs) |
| Existing Puppeteer codebase | `puppeteer-core` on `pyro serve`: [Puppeteer and raw CDP](/scraping/cdp#puppeteer-habits-that-change) |

Every path supports per-identity user agents and proxies ([Mapping identities to proxies](/scraping/identity#mapping-identities-to-proxies)).

## How Pyro compares with Chrome

Most sites work identically; key differences stem from running JavaScriptCore and Blitz/Stylo instead of Chromium/Blink/V8:

| Area | Supported | Differences & limits |
| --- | --- | --- |
| Web platform | DOM, ES modules, `fetch`/XHR, WebSockets, cookies, `localStorage`/`sessionStorage`, in-memory IndexedDB, Web Crypto, Canvas 2D, dedicated/partial service workers | Some web APIs are partial ([Web platform support](/reference/web-platform)); default UA contains `pyro` and engine is JSC (no stealth mode or captcha solving) |
| Storage | In-memory per browser context | No `--user-data-dir` or `launchPersistentContext`; use `storageState` ([Stored profiles](/scraping/profiles)) |
| Networking | HTTP/1.1, HTTP/2, redirects, gzip/deflate/brotli, CORS, `http://` forward proxies (Basic auth), request interception | No SOCKS or `https://` proxies ([Proxies, user agents, headers](/scraping/identity)) |
| Emulation | `proxy`, `locale`, `timezoneId`, `geolocation`, `permissions`, `httpCredentials`, `deviceScaleFactor`, `isMobile`, `hasTouch`, `offline`, `javaScriptEnabled` | `timezoneId` errors on Intel macOS; `locale` skips `Intl` in workers; mobile has no touch input or pinch zoom |
| Output | CPU-rendered PNG/JPEG/raw frames and PDFs, accessibility tree (`getByRole`, `ariaSnapshot()`), `recordVideo` (needs `ffmpeg`), `Page.startScreencast` | Layout/pixels differ slightly from Chrome; no Playwright tracing or trace viewer |

If a site works in Chrome but fails in Pyro, see [Troubleshooting](/guide/troubleshooting).

## Platforms

`@povio/pyro` runs on Node.js 22+ and Bun, and bundles native binaries for:

| Platform | Fork mode |
| --- | --- |
| macOS 14+ (Apple silicon) | Yes |
| macOS 14+ (Intel, system JSC) | No |
| Linux x64 / arm64 (`glibc` 2.39+, e.g. Ubuntu 24.04) | Yes |

On unsupported systems, run `pyro serve` on a supported host and connect over CDP ([Running as a service](/scraping/service)).

## Scraping responsibly

Pyro does not enforce `robots.txt` or rate limits automatically:

- Read and honor `robots.txt` and `Crawl-delay`.
- Cap concurrency per host, add delays, back off on `429`/`503`, and abort unused assets ([Cut what you do not need](/scraping/extracting#cut-what-you-do-not-need)).
- Identify your crawler in `User-Agent` (e.g., `MyCrawler/1.0 (+https://example.com/bot)`), respect site terms/privacy laws, and prefer official APIs when available.

## Recipes & license

- **Recipes**: [Identity pool](/recipes/scraping-identity-pool) · [Fork-mode signed-in jobs](/recipes/scraping-fork-signed-in-jobs) · [SPA data](/recipes/scraping-spa-data) · [PDF batch](/recipes/scraping-pdf-batch) · [Encrypted profile sync](/recipes/scraping-move-profiles-securely)
- **License**: AGPL-3.0-only (derivative of Lightpanda). Scripts talking to `pyro serve` over CDP are separate programs; modifying Pyro and exposing it over a network triggers AGPL section 13 ([License details](/scraping/service#license)).
