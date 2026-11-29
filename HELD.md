# HELD: r10/held/refcss-import-once (an @import is requested once)

Held for the next round (decision of 2026-11-29). Round 10 ships WITHOUT these commits: the round tip
behaves like main for `@import` (the page and the layout may each request an import: two requests in
some orders; no wait).

## Commits (on round tip 8d84df6f2)

- `4c7596383` the page's fetch of an @import marks its layout slot in flight first, so the renderer asks once
- `57fe51261` its counting test (50 documents, one request per import)
- `8f02d1a57` an import that ends without an answer lets go of its mark; a non-CSS answer is one request
- `aa116ac62` a request acts on a mark only if it owns it; a non-applying media fails its marks

## Why held

Reviews: `secreview-refcss-3.md`, `-4.md`, `-5.md` (the last: DO NOT LAND).

1. BLOCKER (review 5): when a slot is failed and a body fills it later (`restart_failed` in
   `provide_layout_body`), a screenshot taken while the slot was failed is unstyled AND every later
   screenshot of that document stays unstyled, although `getComputedStyle` turns green. Cases: two
   identical imports, 404 first then CSS 1.5 s later, capture at 0.3 s; a link whose `media` goes away
   and back while its import is in flight (4 of 4 runs). Without the mark and in Chrome the capture
   waits and is styled. Cause not instrumented (the capture's read of the failed slot sticks).
   Proposed: keep the mark pending while another request of the same key is in flight, or let the
   media path release instead of fail.
2. A hung owner plus a duplicate's 404 holds a capture for the 10 s cap (without the mark 9 ms; Chrome waits).
3. `<style media>` changed to print while its import hangs: 10 s (without the mark ~10 ms; Chrome waits).
4. Quirks-mode same-origin text/plain import: still two requests (Chrome one).
5. Tests do not look at pixels after a late body, and do not cap the request count in every order.

## Measured with the commits (integrated binary aa116ac62)

Each import requested once in 20 of 20 documents (without: 18-19 of 20 twice); text/plain, 404, reset:
1 request (without 2, Chrome 1); screenshot after `window.stop()`, link media/disabled/href change,
removal: 2-4 ms; both new engine tests 50 of 50 alone; pyro-cdp 442 passed.

## To resume

Fix 1 with a test that captures in the gap and again after the body, compares pixels; rerun
`hang.mjs`, `hang2.mjs`, `cnt.mjs` and review 5's probes (`rv-refcss5`) against the round tip and
Chrome; second review on the integrated binary.
