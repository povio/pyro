# Render & Locator Benchmark Report

- Date: `2026-12-07T06:52:55.183Z`
- Rounds: 2, Scale: 0.5
- Binary `base`: `/Users/xban1x/pyro/target/release/pyro` (sha256 `fb9d9eac7f0f`)

| Scenario | Group | Median (ms) | p95 (ms) | Min (ms) | Samples | Notes / Browser Stages |
|---|---|---:|---:|---:|---:|---|
| `locator.getByRole.2k` | locators | 0.19 | 0.20 | 0.18 | 12 | matched=btn 1999 hiddenCss=0 hiddenAria=0 |
| `locator.getByLabel.500` | locators | 0.14 | 0.16 | 0.13 | 16 | field599=val-599 wrapped49=wval-49 |
| `locator.text_testid_filter_or` | locators | 0.53 | 34.46 | 0.50 | 12 | byText=1 filtered=1 orCount=2 orFirst=card-10 |
| `locator.click_and_hittest` | locators | 0.21 | 0.28 | 0.19 | 16 | expectedClicks=10 actualClicks=10 inBox=true |
| `locator.fill_reads` | locators | 0.45 | 0.58 | 0.40 | 20 | text=Order #4821 confirmed attr=ready vis=true checked=true |
| `locator.expect_matchers` | locators | 0.37 | 0.46 | 0.33 | 16 | allMatchersPassed=true |
| `cdp.callFunctionOn.40kb` | cdp | 0.13 | 0.21 | 0.11 | 80 | declBytes=43804 result=200 |
| `dom.mutate.1k` | dom | 4.43 | 5.07 | 4.10 | 40 | count=1000 |
| `dom.querySelectorAll.2k` | dom | 0.12 | 0.15 | 0.10 | 120 | count=286 |
| `css.pseudo_and_combinators` | dom | 0.28 | 0.29 | 0.27 | 40 | counts=600,150,20,1,399,116,1200,10,1,1 |
| `css.strict_limit2` | locators | 0.28 | 0.31 | 0.25 | 24 | a=i0 b=i5 c=4 d=row 3 |
| `locator.placeholder_alt_title` | locators | 0.26 | 0.29 | 0.25 | 20 | v1=v199 v2=Banner 99 v3=Tip 99 |
| `locator.xpath` | locators | 0.33 | 0.35 | 0.31 | 16 | c1=16 t2=Pay 160 r3=200 |
| `locator.text_variants` | locators | 2.21 | 77.37 | 2.10 | 16 | c1=1 c2=2 c3=1 |
| `locator.role_states_and_testid_regex` | locators | 0.19 | 0.21 | 0.18 | 16 | c1=20 c2=6 c3=2 |
| `locator.combinators` | locators | 0.25 | 0.29 | 0.23 | 16 | cAnd=10 nth3=Pay 80 cFilt=25 |
| `locator.aria_snapshot` | locators | 0.14 | 0.16 | 0.12 | 16 | snapLen=609 |
| `locator.post_mutation` | locators | 0.55 | 0.59 | 0.52 | 12 | mutated=true |
