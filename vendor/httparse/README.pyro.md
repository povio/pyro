# httparse 1.10.1, patched

The published `httparse` 1.10.1 crate (crates.io; MIT OR Apache-2.0, `LICENSE-MIT` and `LICENSE-APACHE`), used
through `[patch.crates-io]` in the workspace `Cargo.toml`. It is the same version `Cargo.lock` had before, so
hyper 1.x (the HTTP/1 client of `pyro-net`) and `pyro-net`'s proxy tunnel parser pick it up unchanged.
`Cargo.lock`, `Cargo.toml.orig`, `.github/`, `benches/` and `tests/` were left out of the copy, and the
`[[test]]`, `[[bench]]`, `[dev-dependencies]` and `[profile.bench]` sections were removed from `Cargo.toml`. No
dependency was added.

## The change

`src/lib.rs`: the header value table (`HEADER_VALUE_MAP`) accepts `\t`, 0x20..=0x7e and 0x80..=0xff, so one
response header with another C0 control byte (`\x0b\x0c`) or DEL made hyper fail the whole response ("invalid
HTTP header parsed"). The Fetch "header value" definition (https://fetch.spec.whatwg.org/#header-value) only
forbids 0x00, 0x0A and 0x0D, and Chrome's response parser takes every other byte. WPT `fetch/api/headers/header-values`,
`xhr/getallresponseheaders` and `fetch/api/basic/header-value-combining` depend on it.

* `HeaderParserConfig` has a new field `allow_control_in_values`. It is `true` only in `Response`'s
  `parse_with_config_and_uninit_headers`; the request parser sets it to `false`, and `parse_headers`
  (`HeaderParserConfig::default()`, used for trailers) leaves it `false`. The shared table `HEADER_VALUE_MAP`,
  the header NAME table, the URI, method, version and status parsing are unchanged, and so are the public types:
  no `ParserConfig` option was added, hyper cannot reach it.
* `is_control_value_byte`: 0x01..=0x08, 0x0b..=0x1f and 0x7f. NUL, CR and LF are NOT in it. A response value with
  a NUL still fails with `Error::HeaderValue`, a CR must be followed by LF (it ends the line), and a LF ends the
  line, so no header or response splitting becomes possible.
* After the first value byte the scalar loop continues past such a byte: `match_header_value_vectored` (swar,
  sse4.2, avx2, neon) only ADVANCES over the bytes it likes and returns at the first other byte without
  reporting an error, so the SIMD code needed no change; the byte it stops at goes to the check above.
* Unit tests at the end of the `tests` module in `src/lib.rs` (`pyro_*`): every control byte at the start,
  middle and end of values of 0..70 bytes (crossing the 8, 16 and 32 byte blocks) parses in a response; NUL and a
  bare CR fail; a request value and a response header name with a control byte still fail.

## UPSTREAM.patch

`UPSTREAM.patch` is the whole diff between the published `httparse` 1.10.1 crate (crates.io, as its `.crate` file has it) and this
directory, as `git apply` takes it on a copy of that crate: the files this directory has (`Cargo.toml` included, where the
copy cut the `[dev-dependencies]`, `[[test]]`, `[[bench]]`/`[[example]]` and `[profile.*]` sections of the published manifest). The crate's own metadata and the directories left out of the copy are not in it. `scripts/vendor/regen-patch httparse` rewrites it
and `--check` verifies it (`.github/workflows/vendor-patches.yml`).
