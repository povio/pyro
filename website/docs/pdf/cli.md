# CLI & Agent PDF Capture

Pyro's native CLI can open any page — public, local, or signed in via a stored profile — wait for scripts and network requests to settle, and write a PDF in one shell workflow.

## Basic usage

```sh
pyro open https://example.com/report
pyro pdf report.pdf
pyro close
```

Because `pyro` keeps a lightweight background daemon per `--session`, you can interact with the page (click tabs, expand sections, apply filters, switch media) before exporting:

```sh
pyro --session reports open http://localhost:3000/q4
pyro --session reports click @e4            # expand summary table
pyro --session reports set media light      # force light theme
pyro --session reports pdf q4-report.pdf
pyro --session reports close
```

## Batch multiple pages in one round-trip

Use `pyro batch` to render a list of URLs without spawning a browser per file:

```sh
printf '%s\n' \
  'open http://localhost:3000/invoices/101' \
  'pdf out/invoice-101.pdf' \
  'open http://localhost:3000/invoices/102' \
  'pdf out/invoice-102.pdf' \
  'close' | pyro --session invoices batch
```

## Signed-in pages & output confinement

Combine `--profile` (a session signed in by a person via `pyro profile login`) with `--output-dir` so automated jobs or AI agents can only write PDFs inside one directory:

```sh
pyro --session billing \
  --profile finance \
  --output-dir ./exports \
  --allowed-origins "https://billing.example.com" \
  open https://billing.example.com/statements/latest

pyro --session billing pdf statement.pdf
pyro --session billing close
```

## From MCP (`pyro mcp`)

When an AI agent drives Pyro over MCP, it uses the `browser_pdf_save` tool, which writes inside `--output-dir` and returns the file path and byte size. See [AI agents: CLI, MCP and tool calling](/scraping/agents).
