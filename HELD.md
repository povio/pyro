# HELD: r10/jscbatch (the round-10 JSC patch batch), not landed

State: patches 0050 v2 to 0054 on top of `941c7e954` (integration/round10-testharness), one cache key change:
`0e0dd7038a7a-cd23acce0b58` -> `0e0dd7038a7a-ee24fca6a4ff`. Second review: `r10/out/secreview-jscbatch-2.md` (head `cd0bb2c8e`).
Held for the next round by the coordinator (a cold JSC build would block a security fix's CI before the release). Nothing here
was built or run after the second review; no fix for B1 was started.

| patch | verdict of the second review |
|---|---|
| 0051 import-map resolved set + scope order | LAND, unchanged |
| 0052 import-map integrity | LAND, unchanged |
| 0053 legacy platform objects `[[DefineOwnProperty]]` / `[[GetOwnProperty]]` | LAND, with its two nits applied (null `tryCreate` -> OutOfMemoryError; generic descriptor uses `!isAccessorDescriptor()`); not re-tested at runtime by the reviewer |
| 0054 `String(Interface)` / callable Proxy name | LAND, unchanged |
| 0050 v2 parser memo (F1/F2/F3) | **DO NOT LAND as written** |

Final lane measurements on the tip (my own, for what they are worth): 3,766 pages try vs base: 21 page gains, 0 losses;
cargo: pyro-jsc-sys 6 parser_nesting tests, pyro-js 173+25, pyro-webapi 797 passed 0 failed, pyro-browser integration 701 passed.

## Why 0050 v2 does not land

**B1 (blocker, a silent semantics change).** Minimal input, classic script, sloppy:

    var x = 1; function F(){ return (((q = eval("var x=7")) => 1)) } F(); String(x)

old `1`, Chrome 158 `1`, **new `7`**. An arrow function with a direct `eval("var ...")` in its parameter defaults, three or
more `(` heads deep, declares the var in the wrong scope. Two heads are fine; the third flips it, which matches
`minimumArrowHeadFramesForHeadFirst = 3`: from the third nested arrow head the pre-check runs first and the expression parse of
the parameters is skipped. Also `isArrowFunctionParametersRemembered` returns a remembered verdict without running the pre-check.
Suspected mechanism (NOT confirmed, nobody has built to check): the skipped expression parse used to mark the enclosing scope
as using eval (`Scope::useVariable(.., isEval)` -> `m_usesEval`, merged upward by `popScope`), which decides whether the
enclosing function needs a dynamic var scope. The memo replays a verdict, not the side effects of the parse it skipped.
Scale: 69 programs in 6.4 million behavioural runs (all `eval("var ...")` in an arrow default in at least 3 `(` heads); a
1,848-program feature matrix (22 features x 12 head shapes x 7 contexts) found only this class (47 programs): `arguments`,
`this`, `new.target`, `super`, `eval("loc")` reads and writes, `eval("function ff(){}")`, `eval("let ..")` are identical in old/new/Chrome.
(The OLD build is wrong for the two-head case `var x=1; (([q=eval("var x=7")])=>1)([]); x` -> 7, Chrome 1: a JSC fragility
the patch extends to function level.)
My differential compared accept/reject and test262 outcomes, not the runtime behaviour of scope analysis; that is why I did not see it.

**B2 (the claim is false).** "Linear" holds for the 11 shapes of `parser_nesting.rs` (F1-F3 and relatives: every row of the
reviewer's 132-row table <= 0.08 s and <= 28 MB). It does not hold for nested assignment patterns, which are as bad as old
(time and memory quadratic, bounded by the stack): `[[{}]=1]` (n=1600: 1.2 GB), `[{a:{}=1}]` (1.66 GB), `[[{}]=[{}]]` (n=1600: 4.0 s,
1.5 GB), `[{}] = [(a={}) => 1]` (n=2400: 3.95 s, 2.46 GB), `[{a:{}} = 1]` (n=1600: 1.68 GB). 6 of 119 templates run flag. The
success-then-`=` retry of an ELEMENT parse (`parseAssignmentElement`) is not memoized. The commit message and
`docs/COMPATIBILITY.md` row 10 say "linear"; they must say what was measured.

**B3 (state it).** Syntax check (the SyntaxChecker pre-parse of function bodies) of FLAT code is slower: 100,000 flat arrows
+16% / +26%; 100,000 pattern-heavy statements +16% / +46% (noisy); random JSON-ish literals +22% / +6%; pdf.worker.js +3.6%;
testharness.js x50 and the other real bundles within noise. Full evaluation (JSEvaluateScript) unchanged, peak RSS within 1-2%.
Cost sits in the `m_resultLog` append and in `before = m_parserState` copied for every `[`/`{` AssignmentExpression; the reviewer
suggests gating it on `m_failedParseFrames > 1`. My "+40-60% on synthetic deep nests" figure could not be reproduced (a
microsecond effect on a 3 KB input): do not quote it. Neither figure is in the commit message.

**F4.** Max valid depth, 8 MB stack: array 4,816 -> 4,360 (-9.5%), `({a:` 2,081 -> 1,909 (-8.3%), `(` 4,302 -> 3,934 (-8.6%).
Chrome 158: 1,709 / 931 / 1,708. My "drops 2-9%" was at the top edge.

**F5.** Memo cap (2^17 failures, 2^14 logged results, 2^14 pre-check functions): after a clear the memo works again at once, no
wrong answer (measured: 140,000-200,000 failing literals then F1-F3 nests: 0.4-0.6 s, <= 783 MB; old killed at 4 GB).
Reasoned, not run: >= 2^17 failing literals INSIDE each nesting level reset the table at every level and bring the exponential
back (about 1.3 MB of script per level, ~26 MB for 2^20 work). Say so in the doc. Flat 400,000 failing `[{a=1}]=x` elements: +45% time,
+4% memory vs old.

**Accepted:** the old-accept/new-reject family (e.g. `function* g() { (a = (yield) => 1) => 2 }`, SyntaxError now) is a genuine old
JSC early-error bug (the pre-check's laxer fake scope cached an accepting function verdict that the real parse then reused).
Reviewer matrix: 170,152 programs x sloppy/strict: old accept / new reject / Chrome reject 3,027 (sloppy, all `yield` in a
generator or async generator), old accept / new reject / Chrome accept 0, old reject / new accept 0. Test262 (19,310 files)
identical. State it as a deliberate change in the commit message (it is, with the programs); say "a family", not "3 programs".
Also (F6a) 4 programs where old threw `ReferenceError: Can't find private variable: PrivateSymbol.newTargetLocal` (`new.target` in
an arrow default in an arrow default in a class field initializer) now run: an improvement, but "valid code is unaffected" and
"the same outcome but for ONE deliberate change" in the commit message are false and must be reworded.

What the reviewer could NOT run: the JIT-off differential (I ran 150,000 programs with the JIT off, not re-verified), the
160,000 (I ran 100,000) module programs, real worker probes (dedicated / shared / service: I ran them, not re-verified), the
sticky stack-overflow flag on 256/512 KB stacks and "deep parse then eval('1+1')" after a RangeError, call/optional-chain/
destructuring max depth, 31 of 150 template shapes, the Linux archive.

## What the next round must do

1. **Fix B1** by carrying every scope-analysis side effect of the parse the head-first path and the memo skip, or by not taking
   those paths when one could occur. Confirm the cause first with a build. Audit ALL side effects a skipped parse records: uses of
   `eval` / `arguments` / `this` / `super` / `new.target`, strict-mode violations recorded for later, declared names, label sets,
   lexer state, `usedVariables`, `m_usesEval` / `m_innerArrowFunctionFeatures`. Cheap options: carry `usesEval` (and what the audit
   finds) in the `ArrowVerdict` entry and re-apply it to `currentScope()` on a hit and in the head-first branch; or do not go
   head-first when the parameter tokens contain the identifier `eval` (a bounded token scan to the matching `)`).
2. **Make the differential behavioural**, like the reviewer's `gen2.py` (`/tmp/rvjsc2`, described in `secreview-jscbatch-2.md`): programs whose
   result depends on scope analysis (closures over parameters/defaults, parameter vs body shadowing, `arguments` mapping, direct
   `eval('var ...')`, `this`/`new.target`/`super` in arrows in defaults, TDZ, Annex B block functions, `with`, labels, generators,
   async, classes with fields/static blocks/private names), compared by completion value, a trace, and the scripts' global state,
   not only accept/reject. Run it to zero non-explained mismatches (the reviewer's was 6.4 M runs, old vs new), plus the JIT-off and module runs.
3. **B2:** memoize the successful ELEMENT parse (the `parseAssignmentElement` result), as the literal result log does for
   AssignmentExpressions, and measure `[[{}]=1]`, `[{a:{}=1}]`, `[[{}]=[{}]]`, `[{}] = [(a={}) => 1]` at n = 800/1600/2400; OR reword the
   claim ("exponential time and memory removed for the listed shapes; nested assignment patterns stay quadratic, bounded by the stack").
4. **B3:** measure the flat-code cost and state it in the commit message and docs; gate the `ParserState` copy on `m_failedParseFrames > 1`
   and measure again against the 3% bar.
5. Add to `crates/pyro-jsc-sys/tests/parser_nesting.rs`: the B1 input at 3, 4 and 6 heads (expect `1`, never `7`) and the B2
   shapes (work counter, doubling n), the async variant of the yield family and the `await` neighbours, and a memo-cap overflow case.
   Keep every assertion counter-based (no wall clock).
6. Fix the commit message, the 0050 header and `docs/COMPATIBILITY.md` row 10 (F4, F5, F8 above): no "linear" beyond the measured shapes,
   no "valid code is unaffected".

## Option: land 0051-0054 without 0050

0051-0054 are independent of the parser patch (0050 touches only Parser.cpp/Parser.h; the others touch import maps, the JSC C API
and Proxy `toString`). Without 0050 the series is `0042, 0043, 0044, 0051, 0052, 0053, 0054`, and the cache key becomes
**`0e0dd7038a7a-9813548523d3`** (the hash `scripts/jsc/cache-key.sh` gives for the patch list without 0050; computed from the files,
the build was not run, so a `git apply` of 0051-0054 without 0050 is not verified). It is still ONE key change. To do it: drop
`dca08412f` (0050 and `tests/parser_nesting.rs`) from the branch in a rebase, and drop its cfg line `pyro_jsc_parser_work_counter`
in `crates/pyro-jsc-sys/build.rs` (the other commits do not depend on it); the docs commit `cd0bb2c8e` (COMPATIBILITY row 10) then
needs its nesting claims removed; the 0051-0054 results quoted above were measured with 0050 in the build, so run the gate again
on the 0051-0054 build. 0050 v3 then lands in a later key change (a second key change, with its own build).
