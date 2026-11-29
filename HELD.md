# Round 9: work held for a later round (`r9/held/*`)

Each branch below is pushed to origin as `r9/held/<name>`: rebased as far as stated, compiling in its last try build unless noted, with measured pages (lane-measured against the round's tip binary, not census) and the open review findings. Nothing here is in the round 9 release.

## r9/held/sab — SharedArrayBuffer for cross-origin isolated agents, with the JSC patches (branch r9/jsc, tip 368d3c0b4)

Measured on the pre-rebase tip 1c66d6d96: 62 of 71 target pages green (20 without the JSC patch), +41 pages on a 1,847-page regression set, 0 lost. New JSC cache key 0e0dd7038a7a-1c3ac0315d01 (patches 0045 SharedArrayBuffer exposure + Atomics.wait gate, 0046 Atomics.waitAsync for C-API VMs, 0047/0048 sampling-profiler hooks, 0049 wasm module source for ESM). The rebase onto 84d5ec377 was not built. Lane notes: `r9/roots/jsc-held.md`; wasm ESM spike: `r9/roots/wasm-esm.md`.

**Security review verdict: DO NOT LAND as is.** The SAB gating itself held (global only in isolated realms; delivery only within the same isolated agent cluster; Atomics.wait refused on window and service-worker threads). Three blockers:

1. `measureUserAgentSpecificMemory()` reports `heap_size` of the whole JavaScriptCore VM, which holds every tab and origin of a connection, in exact bytes, immediately. An isolated page can poll it and watch another origin's activity. Remove it, or make it single-origin and bucket (≥ 1 MiB), add noise and a random delay as Chrome does.
2. **Process model (design decision for the owner).** Every page of a connection runs in one browser thread, one VM, one address space; workers are threads of the same process. Chrome ships SharedArrayBuffer only where cross-origin isolation also means process isolation. Here a page that sets COOP+COEP would get a nanosecond-class timer (a counting worker over a SAB) in the same address space as other origins' data, where today it has a 100 µs clock. Options: (a) an off-by-default switch (launch option or CDP) checked at the exposure points (`Realm::set_shared_array_buffer`, `worker_scope.rs` worker start, `frames.rs` realm reuse), on in WPT runs; (b) one engine process (or at least one VM + thread) per browsing context group, which is the real fix and a large change; (c) keep SAB out. `crossOriginIsolated` must not be true while SAB is absent.
3. Patch 0046: the waitAsync timeout now fires on a separate run-loop thread and `Waiter::scheduleWorkAndClear` dereferences a raw `m_vm` that may already be destroyed (worker exit near the timeout). Reachable from any page through a shared `WebAssembly.Memory`. Hold the VM through a thread-safe weak handle or null it in `cancelAndClear`. Also: an infinite `Atomics.wait` in a worker is not interrupted by termination (wait in ≤ 10 ms slices re-checking `isTerminating()`), and 0046 makes `Atomics.waitAsync` exist in every realm.

Lower: resolve the SAB prototype from a shared wasm memory at factory time instead of the page-replaceable global; same-origin credentialless frame of an isolated parent; refuse to start when the JSC build lacks patch 0045 and force `JSC_useSharedArrayBuffer=false`; `OwnerEmbedder::of` returning `None` skips the worker COEP check.

The no-JSC "step 1" (real `crossOriginIsolated`, memory API) is held with it: step 1 contained the memory API, and a true `crossOriginIsolated` without the SAB global would mislead pages.

## Lane notes (r9/roots/jsc-held.md)

# jsc lane: HELD (not for the r9 release). Tip of r9/jsc: 368d3c0b492bb706624a8da4a6b0ff9a89023cc2

Branch r9/jsc (worktree $L/wt-r9-jsc), rebased onto integration tip 84d5ec377 (sab lane commits 8462d83f3, c14f7dafd, a692a0ea9, dbdb66705, c0c6cc770 as rebased; the 5 us clock commit dropped). NOTE: the rebase onto 84d5ec377 was NOT try-built; the measurements below are from the pre-rebase tip 1c66d6d96 (same content, older integration tip e3bc24842).

## JSC cache key
New key 0e0dd7038a7a-1c3ac0315d01 at $L/jsc/0e0dd7038a7a-1c3ac0315d01 (patches 0045-0049). Warm incremental build 2.5-5 min (no cold build done). Old key dirs untouched. CI (jsc.yml) rebuilds by itself on the key change.

## Patches (crates/pyro-jsc-sys/webkit/patches)
- 0045-shared-array-buffer: JSGlobalContextExposeSharedArrayBuffer (per-realm SAB global), SAB memory handles (copy/make-from/clone/release), JSContextGroupSetAtomicsWaitAllowed.
- 0046-atomics-wait-async: Atomics.waitAsync in C-API VMs; timeout on its own RunLoop thread (see F4).
- 0047-sampling-profiler-enabling-thread: VM::enableSamplingProfiler notices the calling thread (JS Self-Profiling lane).
- 0048-sampling-profiler-function-start: stackTracesAsJSON frames get functionStartLine/functionStartColumn (1-based).
- 0049-webassembly-module-source: JSModuleSourceCreateWebAssembly + resolve accepts a wasm source for a type-less request (wasm ESM, JSC half). Rust helpers resolve_wasm / pyro_jsc_module_script_create_wasm exist but are unwired.
Tests: crates/pyro-jsc-sys/tests/embedder_patches.rs (0046-0049); `cargo test -p pyro-jsc-sys -p pyro-js` passed on the final key.
0047/0048/0049 are independent of SAB (different files) and could land alone if the profiler or wasm lanes want them (each changes the key).

## Measurements (pre-rebase tip 1c66d6d96, try binary)
- sab lane's 71 targets: 62/71 fully green (20 before the JSC patch). Red: DIP cross-origin-isolated (about:blank popup frame SecurityError), origin-agent-cluster.tentative + getter-special-cases (originAgentCluster), DIP shared-array-buffer.tentative (popup->frame with policy gets messageerror), hr-time/clamped-time-origin-isolated (finer clock dropped), blob-data (1 timeout), window-iframe-not-cross-origin-isolated (test wants SAB global in a non-isolated frame: contradicts hard requirement), loaf-cross-origin-isolated, webrtc-encoded-transform/RTCEncodedFrame-shared-buffer (no RTCPeerConnection).
- Regression on pyro-new vs try, 1,847 pages (js/, wasm/, workers/, html/webappapis/, safe-passing, html/browsers/origin, COOP/COEP/DIP, IDB key/serialize/clone, xhr/send*, 120 smoke): 1530 -> 1571 fully passing, +41, 0 pages lost, 0 subtests lost.
- The sab1 (no-JSC) split was try-built OK (cfdbe5637, key unchanged) but its comparison was stopped; not measured to completion.

## Open security findings (from the coordinator's review) to close before any landing
F1 HIGH measureUserAgentSpecificMemory reports whole-VM heap (all tabs/origins), exact bytes: remove or bucket/noise/delay and make single-origin. Also: crossOriginIsolated true without the SAB global would be worse than false, so the sab1 split is out.
F2 owner decision: all tabs share one engine process: off-by-default switch at exposure points (realm.set_shared_array_buffer, worker_scope.rs:989, frames.rs:850/912).
F3 Atomics.wait with infinite timeout in a worker is not woken by termination: wait in <=10 ms slices re-checking isTerminating.
F4 patch 0046: timeout now fires on another thread; Waiter::scheduleWorkAndClear dereferences raw m_vm that may be freed (worker exit): thread-safe weak handle or null m_vm in cancelAndClear; waitAsync now exists in every realm (decide if it should be limited to isolated realms).
F5-F8 low: resolve the SAB prototype from a wasm shared memory at factory time; same-origin credentialless frame; refuse to start when the JSC build lacks the patch and force JSC_useSharedArrayBuffer=false; OwnerEmbedder::of None case.

## wasm ESM spike
See $L/r9/roots/wasm-esm.md. JSC half done (0049, tested); Rust fetch path (bytes through loader.rs/preload.rs, MIME application/wasm, complete() Wasm arm) not done, ~1 day; `import source` has no JSC syntax (~16 of 55 pages); js-string-builtins unsupported; ~30 of 55 reachable.

## wasm ESM spike (r9/roots/wasm-esm.md)

# chromefail-15 wasm ESM integration: spike result (jsc lane)

JSC half: DONE and tested (patch 0049 + C API test `a_webassembly_module_joins_a_javascript_module_graph`: a JS module `import {add} from './add.wasm'` runs add(2,3)=5 through the typed-less C API loader). JSC's module loader already builds a WebAssemblyModuleRecord for a WebAssemblySourceProvider (JSModuleLoader::makeModule -> JSWebAssembly::instantiate; CyclicModuleRecord links wasm imports/exports and cycles). Only missing: a C API to make that source (JSModuleSourceCreateWebAssembly) and the fetch `resolve` accepting it for a request with no `type` attribute. No Options flag needed.
Rust helpers added (not wired): `pyro_jsc_module_script_create_wasm`, `pyro_jsc_wasm_modules_available`, `ModuleRequest::resolve_wasm(scope, &[u8])`, `ModuleRequest::wasm_modules_available()`.

Rust half NOT done (not contained: bytes must reach `complete`):
1. `pyro-browser/src/loader.rs`: `fetch_script` (~4780) and `fetch_imported_module`/preload cache (`preload.rs` 475-483, 983) hand `Result<String,String>` and utf8_decode module bodies. Needs a body type carrying bytes when response MIME essence is `application/wasm` (e.g. `enum ModuleBody{Text(String),Wasm(Vec<u8>)}`), `mime_error(JavaScript, "application/wasm")` must accept it (module_script.rs:20), and `module_script::complete` gets a Wasm arm calling `resolve_wasm`. Blob path (loader.rs 2485) and speculate.rs/preload.rs consumers likewise.
2. `worker_scope.rs` ~1578: bytes are already there (`script_text(&bytes)` is the decode): easy.
3. Top-level `<script type=module src=x.wasm>` path (loader.rs 4468/4552/4958) goes through the same fetch_script.
4. CSP: script-src-elem applies (existing module_script CSP check); tests show NO wasm-unsafe-eval is needed for import (script-src 'self' allows). script-src-blocks-wasm expects violatedDirective script-src-elem: existing.
5. HTML "creating a WebAssembly module script": scripting disabled (sandbox w/o allow-scripts) -> use bodyBytes `\0asm\1\0\0\0` (scripting-disabled page); non-UTF8 irrelevant for bytes.
6. `import source x from "./x.wasm"` (source phase): JSC has NO syntax for it (parser has only `import defer`; ModulePhase = Evaluation|Defer; no `source` keyword). ~16 of 55 pages need it (jsapi source-phase*, 3x2 pages incl. string variants; webapi source-phase*, worker/worklet-import-source-phase, script-src-allows-source-phase, reuse-wasm-loaded-as-classic-script, source-phase-preload). Needs a JSC parser+loader patch (large).
7. string-builtins/string-constants pages (4 jsapi + js-string webapi): JSC has no JS-string-builtins option; likely unreachable.
Reachable estimate: ~30 of 55 (exports, global-exports*, live-bindings, js-wasm-cycle*, mutable-global-sharing, namespace-instance, reserved-import-names, resolve-export, v128-tdz, wasm-import*, execute-start, exported-names, invalid-bytecode, module-parse-error, csp x2, worker, worker-import, scripting-disabled), some may expose JSC wasm ESM semantic bugs. Rust effort: ~1 day (S-M); source phase separate (L).
