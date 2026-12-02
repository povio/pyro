# Render & Locator Benchmark Report

- Date: `2026-12-01T22:19:59.155Z`
- Rounds: 3, Scale: 1
- Binary `main`: `/Users/xban1x/.gemini/antigravity/worktrees/6919585a-0ea7-40c5-88ec-b00055f0d51e/swarm-bench-baseline-001f1831/target/release/pyro` (sha256 `230ed13c109e`)

| Scenario | Group | Median (ms) | p95 (ms) | Min (ms) | Samples | Notes / Browser Stages |
|---|---|---:|---:|---:|---:|---|
| `locator.getByRole.2k` | locators | 1.07 | 1.90 | 1.02 | 36 | matched=btn 1999 hiddenCss=0 hiddenAria=0 |
| `locator.getByLabel.500` | locators | 7.21 | 7.40 | 6.94 | 48 | field599=val-599 wrapped49=wval-49 |
| `locator.text_testid_filter_or` | locators | 1.65 | 20.35 | 1.52 | 36 | byText=1 filtered=1 orCount=2 orFirst=card-10 |
| `locator.click_and_hittest` | locators | 7.11 | 7.35 | 6.20 | 48 | expectedClicks=18 actualClicks=18 inBox=true |
| `locator.fill_reads` | locators | 0.46 | 0.69 | 0.40 | 60 | text=Order #4821 confirmed attr=ready vis=true checked=true |
| `locator.expect_matchers` | locators | 0.47 | 0.93 | 0.41 | 48 | allMatchersPassed=true |
| `cdp.callFunctionOn.40kb` | cdp | 0.12 | 0.15 | 0.11 | 240 | declBytes=43804 result=200 |
| `dom.mutate.1k` | dom | 1.27 | 1.88 | 1.10 | 120 | count=1000 |
| `dom.querySelectorAll.2k` | dom | 0.12 | 0.14 | 0.10 | 360 | count=286 |
| `render.fullpage.png` | render | 40.06 | 41.79 | 39.52 | 24 | encode=8.541 layout=14.46 raster=7.465 scene=2.911 snapshot=0.426 total=35.904 |
| `render.fullpage.jpeg` | render | 8.65 | 15.52 | 3.99 | 48 | encode=1.054 layout=0.515 raster=0.905 scene=1.092 snapshot=0.589 total=4.458 |
| `render.clip.deep_y` | render | 2.68 | 2.90 | 2.53 | 48 | encode=0.12 layout=0.013 raster=1.449 scene=0.85 snapshot=0.004 total=2.515 |
| `render.element.deep_y` | render | 2.40 | 2.68 | 2.26 | 36 | width=1280 height=50 |
| `render.repeat.tiny_mutation` | render | 8.36 | 14.00 | 3.85 | 60 | encode=0.557 layout=0.594 raster=0.942 scene=1.131 snapshot=0.657 total=4.439 |
| `render.rich_spans.relayout` | render | 16.75 | 17.65 | 15.40 | 36 | encode=1.06 layout=1.755 raster=2.352 scene=0.446 snapshot=1.708 total=15.889 |
| `render.pdf.multipage` | render | 9.19 | 10.85 | 8.16 | 24 | pageCount=12 pdfBytes=72038 |
