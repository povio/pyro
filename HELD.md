# HELD: r10/held/navsmall-a (who may navigate whom; document.location on the receiver's document)

Held for the next round (decision of 2026-11-29: three review blockers on these commits; the fixes are built and
partly tested but not measured on the review matrix and not re-read before the freeze).

The lane was split. Its first part (Document.location as an own unforgeable accessor as first reviewed, structuredClone
receiver realm and cross-origin refusal, Navigator compatibility mode, import maps under the inline-script CSP) landed
in round 10 from `r10/navsmall-bde`. This branch is the rest.

## State

`r10/navsmall` at `2500749f0`, on the OLD round base `e398861ea` (not rebased onto the round tip). The first six commits
are the landed part (as older SHAs); the held commits are the last four:

- `c232ca8e8` first cross-origin ancestor rule
- `d66a0c939` one `can_navigate` predicate on every route that navigates another frame
- `b4f7c8f68` document.location's getter and setter act on their receiver's document (C-1)
- `2500749f0` fixes for the second review's blockers

Reviews: `secreview-navsmall.md` (first), `secreview-navsmall-2.md` (second, measured on an integrated binary:
navigation matrix 424 -> 479 of 490 rows equal to Chrome 158, 0 new stricter rows, laxer 60 -> 5; three blockers).

## Per finding of the second review ("built" = try build of 2500749f0 compiled)

| # | Finding | State | Built | Tested / measured |
|---|---|---|---|---|
| 1 | In a CDP isolated world, document.location returned the main world's Location | Fixed: the accessor reads the receiver's Location in the caller's world, null when that world has no realm there | yes | Rust test passes; the CDP isolated-world probe NOT run |
| 8 | A stale or removed document navigated its frame through the setter | Fixed: null when not fully active, setter throws | yes | Rust test passes |
| 2 | The sandbox check on the same-origin Location path judged the wrong script (stricter than Chrome, new vs base) | The check is REMOVED; the same-origin sandbox rows (A-5) stay a follow-up | yes | Rust test passes; the 7 A-5 matrix rows are lax again; probes NOT run |
| 3 | A source frame that no longer exists was allowed | Fixed: a gone source is refused; nested frames inherit ancestors' sandbox flags | yes | Rust test passes |
| 4 | A Location's source is fixed when `.location` is read | PARTLY: a removed or replaced reader is refused; a Location read by a live frame and handed to another is still judged by the reader | yes | matrix rows NOT run |
| 5, 6 | Named targets: cross-origin frames reachable through an ancestor; duplicate names | Fixed: frames walked in tree order with the origin rule | yes | Rust test passes; matrix rows NOT run |
| 7 | structuredClone on a popup handle; fail-open helper | Fixed (landed with the first part) | yes | passes |

Measured on `2500749f0`: `pyro-browser --test integration` 725 passed, 0 failed; 17 targets plus 2,239 pages of
html/browsers, the-iframe-element and forms: 0 lost subtests (run stopped before the COOP, CSP-navigation and links
sets). NOT run: pyro-webapi and pyro-cdp tests, the 490-row matrix, the second review's new probes, the CDP
isolated-world probe.

## Open

- Same-origin `Location` sandbox rule (A-5): a sandboxed same-origin frame without the top-navigation flag can navigate
  its parent, top and siblings (same on main; Chrome blocks).
- Finding 4, the case where the reader of the Location is still alive.
- Popup/opener routes (A-4): a cross-origin child of a popup can navigate the popup's opener, and the opener a
  cross-origin frame inside its popup (same on main; Chrome blocks).
- Import-map `integrity` section ignored (B-1).

## How to resume

1. Rebase the four held commits onto the round tip (the first six are already there under other SHAs: drop them).
2. Run the 490-row matrix and the probes `m9..m17` archived with the second review; three counts: rows equal to Chrome,
   stricter than Chrome (must be 0 new), laxer than Chrome.
3. Run the CDP isolated-world probe for document.location.
4. `cargo test -p pyro-browser --test integration`, `-p pyro-webapi --test integration`, all of `-p pyro-cdp`.
5. The remaining page sets (COOP, CSP navigation and sandbox, links, html/browsers/sandboxing), 3 reruns for anything flagged.
6. A reviewer re-reads `can_navigate`, `named_frame`, `effective_sandbox`, `document_location` and `CrossLocationData`
   and reruns its pages on the integrated binary.
