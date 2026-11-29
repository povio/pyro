# WebTransport over HTTP/3

`crates/pyro-webapi/src/webtransport.rs` and `webtransport.js` implement the `WebTransport` interfaces in secure
windows and workers. The session is pyro-net's (`crates/pyro-net/src/webtransport.rs`, wire formats in `h3wt.rs`): QUIC
by `quinn` on the context's I/O thread, one UDP socket and one QUIC connection per session, HTTP/3 framing, QPACK
decoding and capsules written here. Every trust decision (URL, secure context, CSP `connect-src`, ports, headers,
certificate mode, `Origin`) is taken in Rust.

## Certificates

A session verifies the server against the Mozilla roots like https, unless the page passed `serverCertificateHashes`
(then exactly the W3C custom-certificate rules: hash match, valid now, at most 14 days, ECDSA P-256, handshake signature;
this wins over the next case), or the context ignores certificate errors (`Security.setIgnoreCertificateErrors`,
`ignoreHTTPSErrors`; the WPT runner sets it).

## Limits that bound what a peer can make the browser do

| what | limit |
|---|---|
| sessions per context | 64, counted until the UDP socket is closed (QUIC's closing period, up to minutes against a hostile peer) |
| open file descriptors | the soft limit is raised to min(hard, 10,240) at start (unix) |
| response field section | 128 fields, 64 KiB; 8 informational responses; our SETTINGS says so |
| control stream | one SETTINGS frame first, frames of at most 4 KiB, PUSH_PROMISE / MAX_PUSH_ID / reserved HTTP/2 frame types refused (H3_FRAME_UNEXPECTED), closing it is H3_CLOSED_CRITICAL_STREAM; one control stream and one QPACK encoder and decoder stream (a second is H3_STREAM_CREATION_ERROR) |
| session stream | frames of at most 1 MiB, capsules of at most 64 KiB; one DRAIN event, one CLOSE |
| datagrams | 256 posted to the page and not yet handled per session, the rest dropped (RFC 9221); 1 MiB QUIC buffers |
| peer-opened streams | 256 the page has neither taken from `incomingBidirectionalStreams` / `incomingUnidirectionalStreams` nor used, the rest refused (H3_REQUEST_REJECTED), whether or not the peer has reset them; 1,024 concurrent per direction |
| `incomingMaxBufferedDatagrams`, `outgoingMaxBufferedDatagrams` | page-settable, kept at 65,536 at most (Chrome accepts up to 2^32 - 1; the queue is in the page's heap) |
| streams of a session | 16K open or waiting for credit |
| receive memory | QUIC windows of 2 MiB per connection and 512 KiB per stream; reads are pull driven |

A failed session's `WebTransportError.message` is always "Opening handshake failed."; the transport's own text is
dropped (it would let a page probe hosts it must not see).

## Destinations

Bad ports (Fetch's list) and multicast, broadcast and unspecified addresses are refused. Private, loopback and
link-local hosts are allowed, as for fetch and WebSocket: Pyro has no private-network policy. A context whose proxy
applies to the URL fails the session (QUIC cannot use an HTTP proxy). `PYRO_HOST_RESOLVER_RULES` (`MAP` rules, Chrome's
`--host-resolver-rules` syntax) maps hosts and skips that check, and is honoured only with `PYRO_TEST_APIS=1`.

## CDP and embedder network controls

* `Fetch.enable` interception is the only request-blocking facility Pyro has (`Network.setBlockedURLs` answers "not supported
  by pyro" for every request, fetch included, so there is no blocklist to escape). Interception cannot see a QUIC session, so
  a context that has an interceptor **refuses every WebTransport session** (the generic failure, `ERR_BLOCKED_BY_CLIENT`
  inside) and closes the ones that are open when the interceptor is installed: a page that cannot `fetch()` a host must not
  be able to reach it over WebTransport. WebSockets are different: they do not consult the interceptor today (a
  pre-existing gap, not changed here).
* `Network.emulateNetworkConditions({offline: true})` refuses new sessions and closes open ones (as a lost connection).
* `Network.setExtraHTTPHeaders` and the `Network.*` events do not see WebTransport at all.
* CSP `connect-src` and the Connection-Allowlist apply (checked before any packet).
* `tracing` is compiled out of release builds (`release_max_level_off`), so quinn's internal events are never logged.

## Not implemented

`atomicWrite`, `exportKeyingMaterial`, `congestionControl` (always the default Cubic), `allowPooling` (every session is
its own connection), `sendGroup` (stored only).
