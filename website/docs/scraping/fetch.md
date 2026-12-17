# One-off fetches (CLI)

`pyro fetch` loads a URL, runs its scripts, and prints the rendered HTML to stdout; `pyro eval` runs JavaScript in `about:blank`.

```sh
pyro fetch --wait-ms 2000 'https://example.com/products?page=1'
```

If installed locally, prefix with `npx pyro` or `bunx pyro`. For cookies, proxies, clicks, headers, or multi-page crawls, use [Scripting a browser](/scraping/library).

## `fetch`

```sh
pyro fetch [--dump html|none] [--wait-ms N] [--timeout-ms N] [--bytecode-cache DIR] URL
```

| Flag | Default | Description |
| --- | --- | --- |
| `URL` | required | Single page URL to load (quote `?` and `&` in zsh). |
| `--dump html \| none` | `html` | `html` prints `<!DOCTYPE html>` + `<html>` outer HTML; `none` suppresses HTML (useful for console logs). |
| `--wait-ms N` | `0` | Max ms to keep running after `load` until quiet (no queued tasks, timers, or in-flight requests). |
| `--timeout-ms N` | `30000` | Total deadline in ms (including `load` and `--wait-ms`); stops JS on expiry. |
| `--bytecode-cache DIR` | off | Cache compiled JS bytecode in `DIR` across runs ([`--bytecode-cache`](/reference/serve#bytecode-cache)). |

### `--wait-ms` and JavaScript-rendered pages {#wait-ms}

Without `--wait-ms`, `fetch` dumps at `load`, before post-load timers or `fetch()`/XHR calls finish. `--wait-ms` is an upper bound, not a fixed sleep: it exits as soon as no tasks, timers, or network requests remain. Pages that poll (`setInterval`) run until the cap; pages requiring clicks or scrolling need a script ([SPA data recipe](/recipes/scraping-spa-data)).

### Output, exit codes, and limits

- **Streams**: HTML, `console.log`, and `console.info` go to stdout; `console.warn`, `console.error`, and uncaught exceptions go to stderr. Early pipe close (`| head -1`) exits `0`.
- **Defaults & limits**: Default UA is `Mozilla/5.0 (compatible; pyro/<version>)`. `fetch` has no proxy, cookies, custom headers, input actions, screenshots, or PDFs, and runs one process per URL.

| Exit code | Meaning |
| --- | --- |
| `0` | Page loaded and dumped (even if page scripts threw). |
| `1` | Navigation failed (DNS, connection refused, etc.); reason on stderr. |
| `2` | Invalid arguments. |
| `124` | `--timeout-ms` expired before `load` or quiet. |

## `eval`

```sh
pyro eval [--timeout-ms N] (-e CODE | FILE | -)
```

| Flag | Default | Description |
| --- | --- | --- |
| `-e CODE` / `FILE` / `-` | required | Run inline JS, a file, or stdin until all tasks, timers, and `fetch()`/XHR requests settle. |
| `--timeout-ms N` | `30000` | Deadline in ms; exits `124` on timeout. |

`console.log` prints to stdout; `console.error`, uncaught exceptions, and unhandled rejections print to stderr and exit `1`. `eval` runs in `about:blank` (opaque origin), so cross-origin `fetch()` requires server `Access-Control-Allow-Origin` headers.

```sh
pyro eval -e 'console.log(navigator.userAgent)'
echo 'console.log(JSON.stringify({ ok: 1 }))' | pyro eval -
```

## Piping and shell loops

Pipe rendered HTML into `htmlq`, `pandoc`, or Python, or run bounded parallel batches with `xargs` (keep `-P` polite; see [Scraping responsibly](/scraping/overview#scraping-responsibly)):

```sh
pyro fetch --wait-ms 2000 'http://127.0.0.1:4500/products?page=1' | htmlq --text '.product .name'

# Batch URLs (4 at a time), retrying once on exit 124 timeout
cat -n urls.txt | xargs -P 4 -L 1 sh -c \
  'pyro fetch --wait-ms 2000 --timeout-ms 20000 "$1" > "out/$0.html" || \
   { [ $? -eq 124 ] && sleep 5 && pyro fetch --wait-ms 2000 --timeout-ms 40000 "$1" > "out/$0.html"; } || \
   { rm -f "out/$0.html"; echo "failed: $1" >&2; }'
```

See the [CLI reference](/reference/cli) for all commands and flags.
