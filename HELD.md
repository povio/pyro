# r9/held/orb — Opaque Response Blocking (whatwg/fetch#1442)

One commit (1bc10c8a2) on an OLD integration tip (53f35c891); NOT rebased onto the release tip. Measured by the lane on its try build: 13 of 16 target pages (fetch/corb, fetch/orb/tentative), and a 18,940-page sweep of previously passing pages with 3 real regressions:
- service-workers/service-worker/static-router-subresource.https.html (17/18)
- fetch/orb/tentative/unknown-mime-type.sub.any.html and .worker.html
Cause: wptserve's 404 for a missing file is application/json; these pages fetch a missing file with no-cors and expect an opaque response. The lane wrote a fix (allow a fetch() with status ≥ 400; keep the strict rule for script/style/image/media destinations; commit 77d76e5c7 in its worktree reflog) that was never built or measured, and it is not in this branch.
Also open: the JavaScript-or-JSON step parses with a JavaScriptCore context kept alive on the network thread (review the exposure); a request whose origin is the string "null" is treated as cross-origin and is now blocked where it used to resolve; no security review was done.
