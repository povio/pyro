# HELD: r10/streamparse (a navigation commits at its response head; its parser takes the body as it arrives)

Held for the next round (decision of 2026-11-29: no clean integrated build, re-read and census fit before the
freeze). Based on `origin/integration/round10-testharness` at `941c7e954`. 16 commits.

## What it is
A text/html 2xx navigation over http(s) (no service worker, prerender, prefetch claim, part fetch or
client-followed redirect hop: see the gate in `NetLoader::fetch_cancellable`, `stream_target`, and
`streams_to_parser`) commits at its response head with an empty body; every judgement of the head (embedded CSP,
Connection-Allowlist, 204/205, attachment, COOP sandbox, COEP, frame-ancestors, X-Frame-Options, prerender
discard, CSP header, sandbox, DIP, Integrity-Policy) runs in `done` before a byte reaches a parser; pieces of
the body then go to the document's parser (`Browser::body_stream_chunk`), the transfer belongs to the document
load, a body that fails leaves the document loading as Chrome does. Navigation Timing's `responseEnd`/sizes
are 0 until the body ends and the `navigation` entry is one live object. The preload scan reads pieces as they
arrive (carry of cut constructs, skip of long comments, a tag over 8 KiB stops the scan). The encoding of an
undeclared document is detected from its first non-ASCII byte on: 2 MiB window for a streamed body, the whole
body for one that is not streamed; ASCII before streams at once.

## Commits (all on r10/streamparse; "built" = a `try streamparse` build of that SHA or a later one that includes it; "tests run" = cargo tests of the touched crates)
| subject | built | tests run |
|---|---|---|
| e05a46487 feat(browser): commit at the head, parser takes the body as it arrives | yes (reviewed SHAs below) | yes |
| f53b24f68 detector reads first 1024 bytes (superseded by the detection commits) | yes | yes |
| 46e6dfcda, 3fcc8f5a6 tests: refused frames, required CSP, 204, download | yes | yes |
| 95ff66796, 8502d88ee preload scan skips long comments; empty piece | yes | yes |
| e62c0b99f a tag over 8 KiB stops the preload scan | yes | yes |
| b92b49f97, 513aa90e2, d6f3b2ea3, 50ea5b8c5 detection from the first non-ASCII byte (ESC is ASCII; the piece is held from its start) | yes | yes |
| eb7afa92f whole body when not streamed, 64 KiB window when streamed; failure releases held bytes | yes | yes |
| 5448d43bb window is 2 MiB | yes (SHA 6e394c04c before the last rebase) | yes |
| 79cd85c49, 4b311fce1 tests: service-worker gate, prerender gate | yes (tests only) | yes |
| 6b2dcf3f9 only http(s) streams; `Browser::streamed_documents`; data:/blob: test; DIP test reads the key while the body is held | yes: try build OK 21:40 on 941c7e954 | yes |

Last cargo lines (tip 6b2dcf3f9 on 941c7e954, own target dir, JSC key 0e0dd7038a7a-cd23acce0b58):
pyro-dom --lib prescan 21 passed; pyro-dom --test integration 297 passed; pyro-browser --test integration 717
passed, 0 failed, 4 ignored; pyro-browser --lib 131 passed; streamed_navigation:: 19 passed; csp_embedded:: 11
passed. (The CSP-inheritance lane was reverted on the round tip meanwhile; its `csp_inherit::` tests are gone.)

## Reviewed
Security reviews 1-4 (reports `r10/out/secreview-streamparse{,-2,-3,-4}.md`): LAND up to `4afee9bea` (the SHA
before the last two rebases; same content as the commits above up to 4b311fce1). Rebase onto baf4ef838:
LAND (range-diff). Findings closed: preload overlong construct (skip state), tag over 8 KiB (stop scan),
deferred ordering, encoding window (whole body when not streamed, 2 MiB streamed), failure with held bytes.

## NOT reviewed / NOT done since 4afee9bea
- 6b2dcf3f9 (http/https-only gate, `streamed_documents` counter, data:/blob: test, DIP test change): not
  re-read by a reviewer. It was asked: a one-commit re-read of the gate change.
- Last rebases (onto e398861ea, then 941c7e954): no conflicts, not re-read.
- Page measurements of the final tip: 15/15 targets, encoding set (1,860 pages): c3 equal, 0 lost; Gate 1
  (5,214 pages) only 2,550 pages done when stopped: 0 lost, 2 gained. An earlier run of the same content
  (58c69b8ac on e398861ea) had one real loss, `content-security-policy/inheritance/inheritance-from-initiator.sub.html?scheme=blob`
  (2/5 against 5/5 on the round binary), which came from the CSP-inheritance lane that the round tip then
  reverted; not re-measured after the revert except as the partial run above.
- Whole-suite census of the final tip: not run. The census of 6e394c04c was clean (23 losses, 0 real).

## Open items
- Residual by design: a document with more than 2 MiB between a first non-ASCII byte it did not write and its
  own text is detected from the window (the streamed path); a body that is not streamed is detected whole.
- No test for the COOP-sandbox refusal on the streamed path (needs a sandboxed opener and a popup created by
  the embedder, as tests/popups.rs does); the first attempt did not reach the server.
- The Document-Isolation-Policy test checks `document_isolation() != 0` while the body is held; nothing
  JavaScript-observable differs at first-chunk time (crossOriginIsolated and SharedArrayBuffer read the same).
- `|| self.whole` in `detect_input` is kept on purpose (a whole body decides before anything is parsed, so a
  script sees the detected `document.characterSet` as on main).
- Flaky on the round binary too, not losses: speculation-rules/prerender/session-history-subframe-reload,
  service-workers/service-worker/extendable-event-waituntil, fetch/api/basic/response-null-body.any.*.

## How to resume
1. `git checkout r10/held/streamparse` (or this branch); `git fetch origin`; `git rebase origin/integration/round10-testharness`
   (files: pyro-browser loader.rs nav.rs speculate.rs lib.rs; pyro-dom parse.rs prescan.rs; pyro-webapi performance.rs;
   tests streamed_navigation.rs, pyro-dom tests/loader.rs). Check `git diff` of `response_resource` in loader.rs against
   the tip's `Finished`-arm `Resource` literal: every field the tip adds must be added there (the one conflict so far).
2. `cd` into the worktree; `source $L/pyro-env.sh`; `export PYRO_JSC_KEY=$(bash scripts/jsc/cache-key.sh) PYRO_JSC_DIR=$L/jsc/$PYRO_JSC_KEY` (after the cd),
   `CARGO_PROFILE_WPTITER_INHERITS=release-fast CARGO_PROFILE_WPTITER_LTO=false CARGO_PROFILE_WPTITER_CODEGEN_UNITS=16 CARGO_PROFILE_WPTITER_INCREMENTAL=false`;
   `cargo test --profile wptiter -p pyro-dom --lib prescan`, `-p pyro-dom --test integration`, `-p pyro-browser --test integration`, `-p pyro-browser --lib`.
   Remove `target` afterwards.
3. `r10/try streamparse`; mv+cp the `.bin`; then `runp` on: the 15 `move-back-*` / nav2 targets, the 75
   `encoding-detection/` pages, the 1,860-page encoding set (encoding-detection/, encoding/, html/syntax/,
   the-meta-element/), Gate 1 (5,214 pages with a base pass in the listed directories + the 120-page smoke list),
   content-security-policy/inheritance and html/browsers/browsing-the-web; compare per subtest against the newest census;
   3 reruns on both binaries for anything flagged.
4. A reviewer re-reads 6b2dcf3f9 and the rebase; then a whole-suite census of the branch alone.
