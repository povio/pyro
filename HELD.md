# HELD: r10/held/pr423-sysjsc-csp

Branch content: `pr423-with-sysjsc` (a2ef9167c) = the PR #423 branch with three more commits, taken OUT of the PR after the
second security review (secreview-pr423.md, verdict DO NOT LAND):

- 46a5f53ae `fix(csp): without reported referrers, an import takes the document's script nonce` (author Urban Lavbič)
- 430f92d4f `fix(handlers): on the system JavaScriptCore an event handler's import() resolves` (author Urban Lavbič)
- a2ef9167c `fix(csp): the system-JavaScriptCore nonce fallback fails closed once a script without the nonce runs` (Fable 5.2)

What they are for: the system JavaScriptCore (macOS standard archives, npm Intel browser) has no patch 0039, so a module
fetch has no referrer and, under a nonce policy, every `import()`/static import is blocked (WPT dynamic-import
propagate-nonce-*, code-cache-nonce, v8-code-cache, string-compilation-*; all passed in rc.5, which had no script CSP).
Measured on a system-JSC build (623-page job set): main 4,719 passing subtests, with the three commits 4,749 (+30, 15 pages,
no loss); `iframe_sandbox_anchor_download_allow_downloads` gains came from the listener-pin commit, which stays in the PR.

## What the review found (system JSC, sys-B = a2ef9167c, against Chrome, main's system build and the patched build)

The fallback (loader.rs `import_nonce`, no referrer -> the document's `script_nonce`) hands the PAGE nonce to any code that
imports without a referrer, but the "a script without the nonce ran" note (`note_without_nonce`) is only called from script
ELEMENT paths. Rows where sys-B is LAXER than Chrome (Chrome ERR, sys-B loads and runs the remote module):

| row | scenario |
|---|---|
| c2 | inline event handler allowed by `'unsafe-hashes'` + hash, handler does `import(x-origin)` |
| c3 | `script-src-attr 'unsafe-inline'`, `onclick` handler |
| c4 | the same policy, injected `<img src=x onerror="import('http://...')">` (the classic attack the nonce policy is for) |
| d  | `'unsafe-eval'` policy: `setTimeout("import(...)")` string (Chrome: a timer string has no nonce) |
| d4 | nonce-only policy: nonced script does `eval("import(x-origin)")` / `new Function(...)`; Chrome blocks eval, the system build has no compile-strings hooks so does not block |
| h2 | `document.write('<script>import(x-origin)</script>')` allowed by hash: `html.rs:5937-5944` (`run_parser_script` -> `eval_parser_script`) never calls `note_inline_script_nonce` |
| nit | CDP `Runtime.evaluate` (main and isolated world) `import()` under a nonce policy gets the nonce |

430f92d4f (a handler's source URL = the document base URL when the engine has no module base-URL callback) is CSP-neutral
alone (the import's referrer is None on system JSC anyway) but is what makes the handler rows resolvable at all.

Stricter than Chrome (acceptable, fail closed): two different nonces on one page; a hash-/host-allowed un-nonced script
anywhere on the page switches the fallback off for the whole document; imports started before a later un-nonced script
(the state is read in the networking task).

## What a fix must do

Best: do not hand out the page nonce at all when there is no referrer. An import with no referrer on the system engine is
checked as a nonce-less request (it then fails under a nonce-only policy, as it does on main today), and the pages it fixed
are fixed another way: attribute the import to the script that made it. Options to get the attribution without patch 0039:
(a) wrap each script element's evaluation so the script's own nonce is the "current script" in native Rust for the duration of
the synchronous run, and read it when the engine asks for a module fetch started from that run (no page-patchable state);
(b) ask for patch 0039's hook in the system framework's SPI if one exists on the macOS versions shipped.
If a page-wide fallback is kept anyway it must note EVERY non-element execution path as "no nonce" (clear it): content
attribute handlers when compiled/run, `javascript:` URLs, `eval`/`new Function`/timer strings, `document.write`n inline
scripts (html.rs), CDP evaluate (main and isolated worlds), plus decide eval under a nonce-only policy (enforce what Chrome
does, or fail closed). The rows c2, c3, c4, d, d4, h2 and the CDP nit, plus the measured gains (propagate-nonce-*, code-cache-
nonce, v8-code-cache, string-compilation-*, inline-event-handler) are the acceptance set; drivers and pages:
`r10/poc/rv-pr423/` (gen.py, server.py, run.mjs, out*.json).
