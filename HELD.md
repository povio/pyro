# r9/held/webtransport — WebTransport over HTTP/3

Three commits (3a1368d4c net, 65a6ff8ae webapi, 98f3bc0cf bench) on integration tip 84d5ec377; compiled in a try build; cargo test never run on it. NOT security-reviewed. Design notes and end state follow (r9/roots/webtransport.md).

# Round 9 lane `webtransport` (platform-8): plan (phase 1) and what was built (see section 7)

`L=~/Library/Caches/lightningpanda`. Worktree `$L/wt-r9-webtransport`, branch `r9/webtransport` from `e3bc24842`.
Verdict of phase 1: it can work. Nothing blocks it; the one open risk is that every line of Rust is written blind
(3 try builds), so the design below keeps own protocol code small and uses crates for the wire formats.

## 1. Runner side (measured, not read)

- `wpt serve` starts the HTTP/3 server only with the CLI flag `--webtransport-h3` AND a non-empty port list
  `ports["webtransport-h3"]` (serve.py:1172, `start_webtransport_h3_server` :1362). `bench/wpt/wptserve.mjs:109` has
  `'webtransport-h3': []` and passes no flag: server never starts today.
- The venv: `bench/wpt/fetch-wpt.sh --venv` installs only `tools/serve/requirements.txt`. The H3 server needs
  `tools/webtransport/requirements.txt` = `aioquic==1.2.0` (pulls `pylsqpack`, `pyOpenSSL`, `service-identity`,
  `certifi`; wheels exist for macOS/py3.9, `pip install` worked, offline-safe afterwards). I installed it with
  `$L/wpt-scratch/wpt/.git/pyro-venv/bin/pip`, whose shebang points at the CENSUS venv
  (`$L/wpt-full/wpt/.git/pyro-venv`): so aioquic 1.2.0 is now in the census venv too (a pure addition of packages,
  nothing else touched; `pip uninstall aioquic pylsqpack` undoes it). The coordinator needs nothing more for
  this machine. For CI: `fetch-wpt.sh` must also `pip install -r tools/webtransport/requirements.txt` (my commit).
- Started by hand against `$L/wpt-scratch/wpt` with the census venv python: `python wpt --venv <venv> --skip-venv-setup
  serve --config cfg.json --webtransport-h3` with ports `http [a,b] https [a,b] ws wss h2 webtransport-h3 [UDP]`:
  `lsof -iUDP:<port>` shows the Python listener, log line "Starting WebTransport over HTTP/3 server on 127.0.0.1:<port>".
  (wptserve asserts exactly 2 http and 2 https ports; the runner already passes 2.)
- Quirks of that server: `WebTransportH3Server.stop()` raises AttributeError (harmless, group is killed); it
  advertises SETTINGS `H3_DATAGRAM` 0x33 + draft04 0xffd277, `ENABLE_CONNECT_PROTOCOL` 8, `WT_MAX_SESSIONS` draft07
  0xc671706a (=1); `max_datagram_frame_size=65536`; requires `:protocol webtransport` AND an `origin` header on the
  CONNECT. It serves the same cert as https: `tools/certs/web-platform.test.pem` (RSA 2048, CN web-platform.test,
  SANs for every wpt host, issuer CN=web-platform-tests, valid to Oct 2027). Capsule parsing: CLOSE_WEBTRANSPORT_SESSION,
  WT_DRAIN_SESSION; datagram via QUIC DATAGRAM frames (RFC setting).
- Certificate trust: the runner does NOT install the WPT CA anywhere. It gives every context `ignoreHTTPSErrors: true`
  (run.mjs:259) = CDP `Security.setIgnoreCertificateErrors` = `NetClient::set_ignore_certificate_errors`
  (client.rs:1015). The QUIC verifier will follow the same per-context flag (secure default: full webpki verification
  with the Mozilla roots already linked). wptrunner gives Chrome `--ignore-certificate-errors-spki-list` for the same.
- Host mapping: the browser reaches `web-platform.test:<port>` through a TCP forward proxy (`startProxy`, context
  `proxyServer`, bypass `<-loopback>`). QUIC is UDP: a proxy cannot carry it. wptrunner uses
  `--host-resolver-rules="MAP * 127.0.0.1"` for Chrome. There is no equivalent in Pyro (grep: none). Design:
  `PYRO_HOST_RESOLVER_RULES` environment variable of the browser process (the runner already passes env like
  `PYRO_FAKE_MEDIA_DEVICES`), Chrome's `MAP <host-pattern> <host[:port]>` syntax, `*` wildcard only and `EXCLUDE`
  not needed; applied by the QUIC dialer only (documented). With no rule, a context that has a proxy for that URL
  (its bypass list says "use proxy") FAILS the session: WebTransport never leaves around a proxy (Chrome does the same:
  no WebTransport over HTTP proxies). With rules and a proxy: the rule wins (that is the test runner mapping).
  Runner commit: `run.mjs` env `PYRO_HOST_RESOLVER_RULES=MAP * 127.0.0.1`, `wptserve.mjs` UDP port + flag,
  `fetch-wpt.sh --venv` installs aioquic, README paragraph. The UDP port must be free too: `freePort()` is TCP, so
  add a `dgram` bind probe; readiness check adds `lsof -iUDP` for the process group.

## 2. Product side: crates (measured with `cargo metadata` against the repo's Cargo.lock, no build)

Chosen (one QUIC stack, no second TLS stack: quinn's `rustls-ring` feature uses the rustls 0.23.46 and ring 0.17.14
already in Cargo.lock; `default-features = false` drops `bloom`/`platform-verifier`/`log`/`aws-lc`):

| crate | version | license | last release | role | new transitive crates |
|---|---|---|---|---|---|
| `quinn` | 0.11.12 | MIT OR Apache-2.0 | 2026-09-14, 454 M downloads | QUIC endpoint, connections, streams, datagrams (tokio runtime already on the net I/O thread) | `quinn-proto` 0.11.19, `quinn-udp` 0.5.16, `lru-slab` 0.1.3, `rand` 0.10.4 (second rand beside 0.8.8), `rand_pcg` 0.10.3, `chacha20` 0.10.2, `cpufeatures` 0.3.1 |
| (none) | | | | HTTP/3 framing, SETTINGS, QPACK literals/static-table decode + RFC 7541 Huffman decode, CONNECT, capsules and `wt-available-protocols`/`wt-protocol` Structured Field strings are OWN code (`pyro-net/src/h3wt.rs`, ~500 lines, with unit tests from RFC 7541 C.4 / RFC 9204 vectors). Reason (decided after reading `web-transport-proto` 0.7.0 end to end, MIT/Apache, 2.4 M recent downloads, which was the first choice): its `ConnectResponse::decode` fails the whole response on a malformed `wt-protocol` (the WPT test 'malformed subprotocol response header gets ignored' needs the session to open), its QPACK module is private, and it adds `sfv`, `ref-cast`, `url` bumps. | 0 |

Rejected: `web-transport-proto` 0.7.0 (see table), `h3` 0.0.8 + `h3-quinn` + `h3-webtransport` 0.1.2 (last release 2025-05, 0.0.x/0.1.x, SERVER side only:
no client session API, no CLOSE capsule, would still need own client glue); `web-transport-quinn` 0.14 (drags
`rustls-platform-verifier`, security-framework, jni, libcrux, tracing-subscriber, ~70 crates, and owns the TLS
verifier we must control); `wtransport` (server-oriented, wants its own TLS config, 1.88 MSRV).
`quinn-udp` 0.6.3 exists but 0.11.12 uses 0.5.16 (fine). No `unsafe` of ours; quinn-udp has platform unsafe (sendmsg).
Total unique new crates: 7 (quinn, quinn-proto, quinn-udp, lru-slab, rand 0.10, rand_pcg, chacha20, cpufeatures = 8), all pure Rust except quinn-udp's syscalls. Size signal: roughly +0.7-1.0 MB stripped
(quinn-proto state machine + ring paths already linked); measured by comparing try binary vs tip binary at hand-back.
New code of ours: `pyro-net/src/webtransport.rs` (~1,100 lines), `pyro-webapi/src/webtransport.rs` (~700) + `webtransport.js` (~900).

## 3. Design

### pyro-net `webtransport.rs` (on the existing `pyro-net-io` tokio current_thread runtime)
- `NetClient::webtransport(WtRequest, WtSink) -> WtHandle` like `websocket()`: owner thread gets events posted to its loop
  through the page's `RemotePoster`; `WtHandle` commands over an unbounded mpsc; dropping the handle aborts the session
  (CONNECTION_CLOSE, no events). No timers or tasks exist until the first session; the quinn `Endpoint`
  (one per NetClient = per browser context, i.e. network partitioning: no connection or UDP socket shared across
  contexts, and never pooling inside one: each session has its own QUIC connection, which is what `allowPooling:false`
  requires and is stricter than `true`) is created lazily and dropped with the last session.
- Dial: resolve (host-resolver rules, else `tokio::net::lookup_host`), `Endpoint::client("[::]:0" / "0.0.0.0:0")`, rustls
  TLS1.3-only config ALPN `h3`, transport config: `max_concurrent_bidi/uni_streams` 1024, stream/conn windows, datagram
  buffers (RFC 9221 enabled), `keep_alive_interval` none (idle timeout 30 s default only while sessions exist).
- Verifier (three modes): (a) normal: rustls `WebPkiServerVerifier` with `webpki_roots`; (b) context ignores cert
  errors: the existing "accept any" shape (`AnyCertificate`) reused; (c) `serverCertificateHashes` non-empty: the spec's
  custom-certificate rules ONLY (no chain, no hostname): SHA-256 of the leaf matches one entry, `notBefore <= now <=
  notAfter`, `notAfter - notBefore <= 14 days`, leaf public key ECDSA P-256 (Chrome's choice), handshake signature
  verified with ring's ECDSA P-256 verifier through rustls `verify_tls13_signature`. DER walk for validity is ~40 lines.
  Mode (c) takes precedence over (b): hashes given means exactly the hashes, never "ignore".
- HTTP/3 client: open control stream (type 0x00, SETTINGS: `H3_DATAGRAM`=1, `ENABLE_CONNECT_PROTOCOL`... client sends
  `H3_DATAGRAM` 0x33, `WT_MAX_SESSIONS` 0x14e9cd29 =0 (client side) plus the draft07 id the server uses, QPACK table 0),
  QPACK encoder/decoder streams (types 0x02/0x03, empty), CONNECT request stream (HEADERS with `:method CONNECT`,
  `:scheme https`, `:authority`, `:path`, `:protocol webtransport`, `origin`, `user-agent`, `wt-available-protocols`,
  the `headers` option); wait for server SETTINGS (needs `ENABLE_CONNECT_PROTOCOL`, `H3_DATAGRAM`, `WT_MAX_SESSIONS`>0)
  before the session is considered established; response HEADERS: status 2xx = session, else fail ("source: session").
  Redirects are not followed (3xx = failure, spec: redirect mode error).
- After establishment: read the CONNECT stream for capsules (CLOSE_WEBTRANSPORT_SESSION -> close info, WT_DRAIN_SESSION
  -> draining promise, FIN without capsule -> code 0 reason ""), accept incoming bidi streams (first varint 0x41, then
  session id) and uni streams (0x54 + id; other uni types ignored/stopped), datagrams (session id = stream id/4 varint
  prefix; ours only session), outgoing streams (write 0x41/0x54 + session id before the first payload byte), STOP_SENDING /
  RESET_STREAM with the WT<->HTTP/3 error-code mapping (`first=0x52e4a40fa8db; h = first + n + floor(n/0x1e)`), stats
  from `Connection::stats()`/`rtt()`/`congestion_window()`.
- Receive path is demand driven: a receive stream reads from quinn only when JS asked (pull model, like
  `WebSocketStream`), so unread data is flow-controlled by QUIC itself. Send path reports `Sent(n)` acks per write for backpressure.

### pyro-webapi `webtransport.rs` + `webtransport.js` (same module pattern as `websocket.rs`/`websocket.js`)
- Lazy interface globals `WebTransport`, `WebTransportError`, `WebTransportBidirectionalStream`,
  `WebTransportDatagramDuplexStream`, `WebTransportSendStream`, `WebTransportReceiveStream`, `WebTransportSendGroup`
  in windows AND dedicated/shared/service worker globals (`define_globals` + `define_worker_globals`, secure contexts only
  `[SecureContext, Exposed=(Window,Worker)]`: not defined at all in an insecure context).
- JS side uses the realm's own ReadableStream/WritableStream through `streams::module(s)` (as `streamConstructors` in
  websocket.js): byte streams (`type:'bytes'`, autoAllocateChunkSize none) for receive streams so BYOB readers work;
  `WebTransportSendStream` = WritableStream subclass-by-prototype with `sendOrder`, `sendGroup`, `getStats()`;
  datagram readable = bytes stream, writable = WritableStream with `atomicWrite`-free (not in target) path.
  Brand checks use `streams::shared_slot` like WebSocketStream: no private copy of stream internals.
- Native checks (Rust, never JS): URL parse + scheme `https` only, no fragment, port range, mixed content (https page
  only dials https: the scheme is already https, so the check is "document/worker is a secure context" + upgrade-insecure
  n/a), CSP `connect-src` via `crate::csp::check_request` (RequestDest::WebSocket-like; `connect-src` matches the
  `https:` URL), Connection-Allowlist via the same helper fetch uses, bad ports (the WebSocket bad-port list `is_bad_port`),
  protocols validation (SF string rules: no control chars, <=512 bytes... as the WPT test lists), `headers` option
  validation (forbidden names dropped, `wt-available-protocols` TypeError), serverCertificateHashes shape
  (sha-256, 32-byte non-shared BufferSource), `congestionControl` enum, request cookies never sent (not read at all),
  `Origin` set natively from the realm origin.
- Lifetimes: sessions closed on realm cancel (`lifecycle.rs` next to `websocket::cancel_realm`) and `PageDom::dispose`
  (next to `websocket::dispose`), including an iframe removed while connecting (`in-removed-iframe`,
  `datagram-cancel-crash`: JS must tolerate a dead realm: all natives are no-ops after realm death). BFCache pages:
  pages entering bfcache close sessions; Pyro has no bfcache so those two pages stay red unless the existing history
  navigation path (`Could have been BFCached`) already restores; will measure.
- Idle rule: a `thread_local` session map that is empty unless script created a WebTransport; nothing polls; I/O only on
  the net thread; JS timers none (stats are computed on demand).

## 4. Page groups (70 targets) and work order

1. No server (need only the class + validation + failing-connection path): `constructor-sharedarraybuffer` x4 (needs
   platform-1's SAB `WebAssembly.Memory({shared:true})` first: red until that lands), `reliability.https.any` x4
   (`reliability === 'pending'`), `csp-fail` (native CSP block -> WebTransportError on ready/closed),
   `datagram-cancel-crash`, `in-removed-iframe`, the pre-connect subtests of `constructor` x4 (BAD_URLS, BAD protocols, port 0).
2. Session + close (server): `connect` x4, `close` x4, `csp-pass`, `response-headers` x4, `headers` x4 (custom
   `headers` option, `responseHeaders`), `reliability.window`, `server-certificate-hashes` x4 (hash mismatch fails),
   rest of `constructor` x4 (options connect to client-close.py).
3. Streams (server): `streams-echo` x4 (BYOB, large chunks), `streams-close` x4, `streams-reset-bidi-keeps-writing`
   x4, `streams-stop-sending-bidi-keeps-reading` x4, `incoming-multiple-streams` x4, `echo-large-bidirectional-streams`
   x4, `receive-stream-pull` x4, `sendstream-bad-chunk` x4.
4. bfcache `back-forward-cache-with-{closed,open}-webtransport-connection` (needs remote-context-helper + bfcache
   eligibility; Pyro: expect red).
Order: skeleton + group 1 first (no network), then dial + CONNECT + close (group 2), then streams (group 3).
Not in the 70 (Chrome fails them with this server) and therefore not targeted, but implemented where cheap:
datagrams, stats, sendorder/sendgroup, draining, congestion-control, export-keying-material, idlharness.

## 5. Risks / what will stay red
- `*.serviceworker.html` variants (about 13 pages): need a service-worker context with a secure origin and the same
  natives; expected to work if the worker-global define is wired, but the harness for sw variants is the weakest part: measure.
- `constructor-sharedarraybuffer` x4 until platform-1 lands in the integration tip.
- bfcache x2.
- Blind Rust: first try build will show compile errors; budget 3 tries. Behaviour on `web-transport-proto`'s decode of the
  aioquic response headers is unverified until the first run.
- aioquic's `WT_MAX_SESSIONS` draft07 setting id 0xc671706a: web-transport-proto's `supports_webtransport()` accepts the
  deprecated ids (read in source); if not, we read raw settings ourselves.

## 7. State at hand-back (01:25): built, compiled by the try builder, measured

Branch `r9/webtransport` on tip 84d5ec377, 3 commits: `feat(net)` (h3wt.rs, webtransport.rs, quinn, Cargo.lock),
`feat(webapi)` (webtransport.rs/.js + 7 one-line registrations), `feat(bench)` (wptserve UDP port/flag, host rules,
fetch-wpt.sh venv, wpt-paths.txt).

Differences from the plan above: (1) no web-transport-proto; HTTP/3 framing, QPACK decode and capsules are ours
(`pyro-net/src/h3wt.rs`); (2) one UDP socket + one QUIC connection per session (no shared Endpoint); (3)
`PYRO_HOST_RESOLVER_RULES` is read by the QUIC dialer only; (4) `WebTransportWriter.atomicWrite/commit` and
exportKeyingMaterial are NOT implemented (getWriter returns the plain writer), `sendOrder` maps to QUIC stream priority
but `sendGroup` is stored only, `congestionControl` always reports "default", `allowPooling` makes no difference (every
session has a dedicated connection), `anticipatedConcurrent*` is stored only (1024 incoming streams are always allowed);
(5) `WebTransportError` also takes the Chrome dictionary form (needed by streams-close.* in the target list).

Measured on try-webtransport (98f3bc0cf): 70 targets 68 fully green (437/439 subtests; red: 2 BFCache pages); whole webtransport/ 102 of 138 pages (base 0).
Red there: export-keying-material (not implemented), datagrams/stats/send-stream-stats (stats dictionary members, datagram echo timeouts),
anticipated-streams (1024 stream cap), idlharness (21 subtests), historical (Chrome dictionary form), BFCache x4.
Regression (websockets/, fetch/api basic+request+response+abort, streams/, connection-allowlist/, csp connect-src; 1681 pages, base vs try, same runner): 0 pages lost, 108 gained, 3 subtests lost
(fetch/api/basic/response-null-body.any{,.sharedworker}.html, POST 204/304: flaky, base itself varies 11-13 of 22 over 3 reruns, try 12).
Binary: stripped try 114.1 MB vs tip 109.4 MB (+4.7 MB, mostly core/alloc generics, quinn_proto direct 0.22 MB): OVER the 1-1.5 MB estimate.

## Coordinator note at round 9 close (held as r9/held/webtransport)

Measured by the lane on its try build (98f3bc0cf on 84d5ec377): 68 of 70 target pages, 102 of 138 pages of webtransport/ (base 0), 0 full-pass pages lost on a 1,681-page set. Size: stripped try binary 114.1 MB vs 109.4 MB for the tip binary (+4.7 MB, try profile, rough), against the 1-1.5 MB estimate. Not caused by a second TLS stack: quinn 0.11.12 is built with `rustls-ring` + `runtime-tokio` and reuses the rustls 0.23.46 and ring already in Cargo.lock; HTTP/3 framing, QPACK and capsules are own code (h3wt.rs), no h3 crates. New to Cargo.lock: quinn, quinn-proto 0.11.19, quinn-udp 0.5.16, lru-slab, rand 0.10.4 (a SECOND rand next to 0.8.8), rand_pcg, chacha20 0.10.2, cpufeatures 0.3.1. The lane attributes most growth to generic instantiations (core/alloc), with quinn-proto's own code about 0.22 MB. For round 10: measure with the real release profile (thin LTO, 1 CGU) before judging; look at sharing `rand` (0.8) if quinn allows, at `quinn-proto` features (congestion controllers, qlog, platform-verifier off), and at monomorphisation in h3wt.rs. Security review not done: new network stack, certificate-hash pinning path, and the PYRO_HOST_RESOLVER_RULES environment override that skips the proxy check (open question from the lane).
