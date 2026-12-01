# blitz-traits, Blitz main (c27b4ca), patched

`packages/blitz-traits` of [DioxusLabs/blitz](https://github.com/dioxuslabs/blitz) main at commit
`c27b4ca14158dc457f35c78eb32b8c4fec906b7e`, the same checkout as `vendor/blitz-dom` (see its README.pyro.md), which
needs this version. `Cargo.toml` is the package manifest with the workspace's dependency versions written in (not
upstream's text, so it is not covered by the patch). Drop the crate (and its `[patch.crates-io]` entry) once a Blitz
release carries these commits and the changes below are upstream or gone.

`UPSTREAM.patch` (applies with `git apply` from the root of an upstream checkout at that commit) is the whole diff of
`src/`; `scripts/vendor/regen-patch blitz-traits` rewrites it. It is +179 / -0 lines in three files (additions only: no
upstream line is removed); the rest of `src/` is upstream's.

## The changes

- `src/net.rs` (the bulk): the network contract blitz-dom's resource loading goes through carries what a browser
  needs to say about a request and what it learns from the response.
  - `Request` has a field `options: FetchOptions` (CORS mode and credentials, integrity metadata, referrer policy,
    referrer, the id of the frame the request is made for, its destination, the render snapshot's sheet).
    `FetchOptions` (`is_default`, `for_destination`, `cache_key`), `CorsCredentials` and `Destination` are new.
  - `NetHandler` has default methods `bytes_at` (the response's URL after redirects), `bytes_from` (and whether it is
    opaque) and `bytes_meta` (and the `Referrer-Policy` it came with); each forwards to the one before it, so a
    handler written for `bytes` keeps working. `block_period` (a `font-display: optional` face's block period) is a
    default method too.
  - `NetHandler::prepare(&mut self, bytes)`: work on a response that can be done ahead of its delivery and off its
    thread (an image's decode), as a job the provider may run on any thread first; default: none. pyro-render's
    provider runs the jobs of the responses it holds on several threads and then delivers in order.
  - `NetProvider::document_client(doc_id, client)`: the document is a frame's; default: nothing.
- `src/navigation.rs`: `NavigationOptions::into_request` fills the new `options` field with its default.
- `src/shell.rs`: `Pointer` and `InputCapabilities` (the primary pointer and hover capability CSS interaction media
  features read) and the `Viewport` field `input` (Fine, hover: the defaults of both constructors).

The values come from pyro-net and the DOM and are read in blitz-dom, whose README sections say what they change.
