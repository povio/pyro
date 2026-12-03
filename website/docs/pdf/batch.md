# Batch & Production Scale

Rendering one PDF is easy; rendering thousands of invoices, reports, or statements in a worker queue is where Pyro's architecture pays off.

## 1. Reuse one browser across jobs

Never launch a fresh `pyro` process per PDF. Keep one `pyro serve` process running (or one `chromium.launch()` handle) and open a fresh page or context per job:

- Each CDP connection runs on its own lock-free browser thread (so 4 connections use 4 CPU cores in parallel).
- Closed pages immediately return their heap memory to the OS.

See the complete end-to-end worker example in [Recipe: A batch of URLs to PDF](/recipes/scraping-pdf-batch).

## 2. Serve templates directly with `--static`

If your PDF templates are a built SPA or static bundle (React/Vite/Tailwind), pass `--static` to `pyro serve` so Pyro reads HTML, CSS, JS, and fonts straight from disk with zero HTTP server overhead:

```sh
pyro serve --port 9222 --static http://templates.local=./dist-templates
```

## 3. Pre-boot heavy report templates with `--fork`

If your PDF renderer is a heavy SPA (charting libraries, large React bundle, web fonts), boot the template **once** in a fork-mode profile (`pyro serve --fork`) and hand each job a copy-on-write fork in ~20 ms. Each worker injects the job's JSON payload, waits for settle, calls `Page.printToPDF`, and closes. See [Connections and fork mode](/guide/fork-mode).

## 4. Running in Linux containers

Pyro ships self-contained Linux `x64` and `arm64` binaries (`glibc 2.39+`, e.g. Ubuntu 24.04). Unlike headless Chrome:

- No `apt-get install chromium` or 300 MB browser download.
- No `--no-sandbox`, `--disable-dev-shm-usage`, or `/dev/shm` tuning.
- Install only the system fonts your templates reference (e.g. `fonts-inter`, `fonts-noto`, `fonts-dejavu`), or bundle `.woff2` fonts with your template.

See [Rendering: screenshots and PDF](/guide/rendering) for font loading details and [Running as a service](/scraping/service) for production supervision.
