# CLI (`pyro audit`)

Run a full-app or multi-route audit from the command line against any running local, staging, or preview server:

```sh
pyro audit [options] <baseUrl> [routes...]
```

## Basic usage

```sh
# Crawl from / and write report.html, report.md, report.json + PNG contact sheets
pyro audit http://127.0.0.1:3000 --out .pyro-audit

# Audit specific routes and only run smoke, layout, and a11y checks
pyro audit http://127.0.0.1:3000 / /pricing /login \
  --checks smoke,layout,a11y \
  --widths 375,1440 \
  --out .pyro-audit
```

If positional `[routes...]` are omitted, `pyro audit` starts at `<baseUrl>` and discovers same-origin links via breadth-first search (collapsing numeric IDs, UUIDs, and hashes to `:id` so list detail pages are sampled rather than crawled exhaustively).

## Options

| Flag | Default | Description |
| --- | --- | --- |
| `--checks <list>` | all 7 | Comma-separated subset of `smoke,layout,a11y,seo,best-practices,perf,explore`. |
| `--widths <list>` | `375,1024,1440` | Viewport widths in CSS pixels checked by layout and contact sheets. |
| `--max-routes <n>` | `30` | Maximum number of routes to visit during the crawl. |
| `--max-depth <n>` | `3` | Maximum BFS link depth from seed routes. |
| `--max-clicks <n>` | `15` | Maximum interactive probes per route during `explore`. |
| `--route-tree <path>` | — | Path to TanStack Router `routeTree.gen.ts` to seed known routes. |
| `--out <dir>` | — | Directory where `report.html`, `report.md`, `report.json`, and contact sheet PNGs are written. |
| `--fail-on <severity>` | `serious` | Exit `1` if any deduplicated finding has severity `>=` threshold (`critical`, `serious`, `moderate`, `minor`, `none`). |
| `--no-safe-mutations` | `false` | Allow `POST`/`PUT`/`PATCH`/`DELETE` requests during `explore` (by default mutating requests are stubbed and destructive button labels are skipped). |
| `--no-screenshots` | `false` | Skip PNG contact sheet generation even when `--out` is set. |
| `--timeout <ms>` | `25000` | Per-command timeout in milliseconds. |
| `--json` | `false` | Print the full `AuditReport` JSON to stdout instead of the terminal summary. |
| `-h`, `--help` | — | Print CLI help and exit `0`. |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Audit completed with no findings at or above `--fail-on`. |
| `1` | One or more deduplicated findings met or exceeded `--fail-on`. |
| `2` | Invalid CLI usage or unknown option. |

## Generated artifacts (`--out <dir>`)

- **`report.html`**: Self-contained interactive dashboard with severity/category/route filters, search, DOM/coverage metrics, screen-reader transcripts, and embedded contact sheet previews.
- **`report.md`**: Deduplicated Markdown summary and screen-reader AX transcripts.
- **`report.json`**: Full machine-readable `AuditReport` payload.
- **`<route>.png`**: Side-by-side multi-viewport contact sheets stitched across `--widths`.

## CI gate example

```sh
pyro audit http://127.0.0.1:4173 \
  --route-tree apps/web/src/routeTree.gen.ts \
  --fail-on serious \
  --out test-results/audit
```
