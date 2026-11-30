# hyper 1.13.0, patched

The published `hyper` 1.13.0 crate (crates.io, 2026-11-23, git `5524776`; MIT, `LICENSE`), used through
`[patch.crates-io]` in the workspace `Cargo.toml`. It is the version `Cargo.lock` has, with the same features
(`pyro-net` asks for `client`, `http1`, `http2`; `hyper-util` and `hyper-rustls` use it unchanged), so nothing else
in the lockfile moved: the `hyper` entry has no `source` and `checksum` lines (as `httparse`'s has) and its
[dependencies] are 1.12.0's (the only manifest changes: a `__deny_warnings` feature and lint tables). `src/` is copied as published.
`Cargo.lock`, `Cargo.toml.orig` and `.cargo_vcs_info.json` were left out of the copy; in `Cargo.toml` the `[dev-dependencies.*]` and `[profile.*]` sections were removed (the checkout is not built
for its tests or benches, and a path crate's profiles are ignored). No dependency was added.

## The change

`src/ext/mod.rs`: `hyper::ext::HeaderCaseMap`, the map hyper's HTTP/1 writer reads from a request's extensions to
write a header name as it was spelled (`write_headers_original_case`, `proto/h1/role.rs`), was `pub(crate)`, so an
embedder could not build one. A name with an entry in the map goes out as stored, a name without one falls back to
Title-Case when `http1_title_case_headers(true)` is on, which is exactly what a browser wants: WPT
`fetch/api/basic/request-headers-case`, `xhr/setrequestheader-*` read the names a page wrote (`THIS-is-A-test`,
`x-test`), while the names the browser adds itself (`User-Agent`, `Accept`, `Origin`, `Referer`) stay Title-Case.

The whole diff against the published crate (nothing else differs in `src/`):

```diff
--- hyper-1.13.0/src/ext/mod.rs
+++ vendor/hyper/src/ext/mod.rs
@@ -158,10 +158,16 @@
 /// [`preserve_header_case`]: /client/struct.Client.html#method.preserve_header_case
 #[cfg(all(any(feature = "client", feature = "server"), feature = "http1"))]
 #[derive(Clone, Debug)]
-pub(crate) struct HeaderCaseMap(HeaderMap<Bytes>);
+pub struct HeaderCaseMap(HeaderMap<Bytes>);
 
 #[cfg(all(any(feature = "client", feature = "server"), feature = "http1"))]
 impl HeaderCaseMap {
+    /// pyro: an empty map, to be put in a request's extensions so the HTTP/1 writer sends a
+    /// name as the author spelled it (upstream keeps this type crate-private).
+    pub fn new() -> Self {
+        Self(HeaderMap::default())
+    }
+
     /// Returns a view of all spellings associated with that header name,
     /// in the order they were found.
     #[cfg(feature = "client")]
@@ -189,8 +195,10 @@
         self.0.insert(name, orig);
     }
 
+    /// pyro: records one more spelling of `name`; the writer pairs the spellings of a name with
+    /// its values in order, and a value without a spelling is written as the title-case fallback.
     #[cfg(any(feature = "client", feature = "server"))]
-    pub(crate) fn append<N>(&mut self, name: N, orig: Bytes)
+    pub fn append<N>(&mut self, name: N, orig: Bytes)
     where
         N: IntoHeaderName,
     {
```

The type stays `Clone + Debug`; `get_all`, `get_all_internal` and `default` stay `pub(crate)`. Nothing is
compiled that was not compiled before (the type, `append` and the writer exist in the published crate's HTTP/1 client
build), so the binary does not grow.

## Size cost

The source tree is 900 KB in the repository (`vendor/hyper/src` is 884 KB of it; `vendor/httparse` is 196 KB). The
compiled code is unchanged: the one added function, `HeaderCaseMap::new`, is an empty `HeaderMap`.

## Safety

Pyro uses the map only through `pyro-net`'s `header_case_map` (`client.rs`), which takes a spelling only for a name the
request has and only when it is that name in other ASCII letter case, so the writer cannot be handed a byte that is not
a token character: no CR, LF, NUL, colon or space gets into a request head through it. HTTP/2 ignores the map (names
are lowercase on the wire).

## UPSTREAM.patch

`UPSTREAM.patch` is the whole diff between the published `hyper` 1.13.0 crate (crates.io, as its `.crate` file has it) and this
directory, as `git apply` takes it on a copy of that crate: the files this directory has (`Cargo.toml` included, where the
copy cut the `[dev-dependencies]`, `[[test]]`, `[[bench]]`/`[[example]]` and `[profile.*]` sections of the published manifest). The crate's own metadata and the directories left out of the copy are not in it. `scripts/vendor/regen-patch hyper` rewrites it
and `--check` verifies it (`.github/workflows/vendor-patches.yml`).
