# studio-daemon protocol (version 1)

`studio-daemon` is Pyro Studio's core as a local service. A browser UI (T3 Code's renderer in
Electron, CSP `connect-src ... ws: ...`, no SharedArrayBuffer) paints frames on `<canvas>` from
dirty tiles it receives over a loopback WebSocket.

Code: `crates/pyro-studio/src/daemon/` (`proto.rs`, `encode.rs`, `hub.rs`, `server.rs`),
`src/bin/studio-daemon.rs`. Reference client: `apps/studio-web-spike/`.

## Process

```
studio-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding auto|raw|rle|png|deflate]
              [--dev-token T] [--allow-origin ORIGIN]... [--project DIR] [--dev-url URL]
```

Binds `127.0.0.1` only. On start it prints `studio-daemon listening on 127.0.0.1:<port> token <token> ...` and
writes `<data-dir>/daemon.json` (`{port, token, pid, protocol}`, mode 0600; removed on clean shutdown, a stale file
is recognised by its pid). The token is 128 random bits.

## HTTP

* `GET /health` -> `{"ok":true,"version":"...","protocol":1,"auth":"pairing"}`. Unauthenticated, no secrets in it.
* `OPTIONS *` preflight -> 204; `Access-Control-Allow-Private-Network: true` when the request asks for it.
* CORS and WebSocket `Origin` allowlist: `t3code://app`, `http(s)://localhost|127.0.0.1|[::1]` on any port. Any other
  `Origin` gets 403; requests without an `Origin` (curl, Node) pass. The `Host` header must be loopback (DNS rebinding).

## WebSocket `/ws`

Auth: `/ws?token=<token>` (wrong token: HTTP 401 before the upgrade), or no query token and the first message is
`{"type":"hello","token":"..."}` (anything else: close 1008). A token is the daemon's own (`daemon.json`, `--dev-token`) or one paired for exactly the
connection's `Origin` (below). A connection **with an Origin** whose hello has no valid token is not closed: it gets `{"type":"needsPairing"}` and may send `pair`. The Upgrade is routed by `pyro_cdp::http::route` and
frames are decoded by `pyro_cdp::ws::Decoder`: no new HTTP/WS stack.

### Control (JSON text messages)

Every request may carry `reqId`; its reply echoes it. Failures reply `{"type":"error","message":...,"reqId"}`.

| client -> daemon | reply / effect |
|---|---|
| `hello {token?, encoding?, maxUnacked?, tile?}` | `welcome {protocol, version, encoding, maxUnacked, tile, frames[]}` |
| `config {encoding?, maxUnacked?, tile?}` | `configured {...}`; applies to the next tile message |
| `openFrame {url, width, height, dpr, mobile?}` (CSS px) | `opened {frame, width, height, cssWidth, cssHeight, dpr}` (width/height in device px), then pixels; later `loaded {frame, ok}` |
| `closeFrame {frame}` | `closed {frame}`; a connection's frames close with it |
| `resizeFrame {frame, width, height, dpr}` | `resized`; the next message is a full frame of the new size |
| `input {frame, kind: move/down/up/wheel/text, x, y, dx, dy, text, tag?}` | no reply; `tag` is echoed on the first pixel message the input causes |
| `hitTest {frame, x, y}` | `hit {frame, us, hit:{tag,id,classes,rect[x,y,w,h],path,source}\|null, target}` (`target` is the EditIntent target) |
| `locate {frame, path}` | `located {frame, target, rect}` |
| `inspect {frame, path}` | `inspected {...}` (box model summary, counts) |
| `edit {id, intents[], coalesce?}` | `editDone {id, ms, frames[[frame,ok,missing]], skipped}`; intents are the existing `EditIntent` JSON (`{"type":"set_style","target":...,"property":...,"value":...}`); one session for all frames; `id` is echoed as `tag` on the pixel messages the edit causes |
| `ack {frame, seq}` | none |
| `stats` | `stats {bytes, msgs, encodeUs, writeUs, maxWriteUs, engineUpdates, frames:[{frame,sent,coalesced,maxUnacked,unacked}]}` |
| `ping` | `pong` |

Daemon -> client pushes: `loaded`. Coordinates of `input`/`hitTest` are CSS px of the frame viewport; pixel rectangles
are device px.

### Pixels (binary messages)

Little-endian. Multiples of 4 bytes throughout, so a client can build typed-array views on the received buffer.

```
header 48 B: u32 magic 0x54535950 ("PYST") | u16 version=1 | u16 flags (bit0: the message covers the whole frame)
             u32 frame | u32 seq | u32 frame_w | u32 frame_h (device px) | u32 tile_count
             u32 tag (edit id / input tag, 0 none) | u32 cause_us (engine: command -> pixels)
             u32 recv_to_sink_us (daemon: edit/input received -> frame handed to the sink)
             u32 encode_us (daemon: shadow -> message bytes) | u32 reserved
per tile:    u32 x | u32 y | u32 w | u32 h | u32 encoding | u32 payload_len, then payload, zero padded to 4
```

Encodings:

* `0 raw`: straight (non-premultiplied) RGBA8, rows tight (`w*4`). This is what `ImageData`, `putImageData`,
  `texSubImage2D(..., UNPACK_PREMULTIPLY_ALPHA_WEBGL=false)` want; Pyro frames are opaque, so premultiplication never matters.
* `1 rle`: ops `kind, varint n, [literals]`; kind 0 = n literal RGBA pixels follow, 1 = n pixels equal the pixel above (never
  crossing a row end, so `Uint32Array.copyWithin` is exact), 2 = n copies of the previous pixel in raster order (`fill`).
* `2 png`: PNG RGBA8, fast, filter Up; browser decodes with `createImageBitmap(blob)` (off the main thread).
* `3 deflate`: raw deflate (RFC 1951, flate2 level 1) of the raw tile; `DecompressionStream('deflate-raw')`.

### Backpressure and coalescing

Per connection and frame the daemon keeps at most `maxUnacked` (default 2) unacknowledged pixel messages in flight.
Damage that arrives meanwhile is merged into one pending rectangle (union), never queued; when an `ack` frees a slot the
next message carries that union, read from the daemon's shadow copy of the frame at send time, so a slow client sees
fewer, current updates rather than a growing queue of stale ones. `seq` counts messages sent per frame per connection;
`ack {frame, seq}` acknowledges everything up to `seq`. A new subscriber (and `openFrame`) starts with the whole frame pending.
`tile > 0` in `config` cuts a message into tiles of at most that edge; 0 sends one tile per message.

## Pairing (a web page gets a session)

A page cannot read `daemon.json`. The daemon prints `studio-daemon pairing code ABC234` (6 characters from a 32-letter
alphabet without look-alikes) on start. The user types it into the Design page once per origin:

1. page opens `/ws` (its `Origin` must be on the allowlist), sends `hello` with no token -> `needsPairing`.
2. page sends `{"type":"pair","code":"ABC234"}` -> `paired {token}` (the connection is authenticated) or
   `pairFailed {message, retryInMs}`. The page keeps the token in `localStorage` and sends it in `hello` from then on.
3. The code is single use: it rotates (and is printed again) after a pairing and after five wrong tries, which also lock pairing for 30 s.
4. Tokens are per origin (random 128 bit), kept in `<data-dir>/pairings.json` (0600) so they survive a restart. A token does not work
   from another origin or in a connection without one.

What this does and does not stop:

* A page on a **remote site** (evil.example, a DNS-rebinding host): refused, `Origin` and `Host` are checked before anything.
* A page on **another loopback origin** (any local dev server, `http://localhost:<any port>` is on the allowlist because the fork's dev origin is
  one of them): can connect and try codes, nothing else. It gets five guesses per code in 32^6 (about 10^9) and then a 30 s lockout, so about
  one guess in 10^8 per half minute. It cannot read another origin's token from `localStorage`. If it is on a user's screen while they type
  the code into it (a phishing page on localhost), it wins: pairing is one-time consent, not strong identity. Narrow the allowlist with
  `--allow-origin` plus removing the loopback wildcard where the app's origin is fixed (a follow-up).
* A **local process of the same user** can read `daemon.json` and the token in it, and can send any `Origin`: it is trusted, as it is by every CLI.
* A **local process of another user**: `daemon.json` and `pairings.json` are 0600; the socket is loopback only, so it can connect, try codes and fail.
* The WebSocket is not encrypted: another local user could sniff loopback traffic as root only.

## Design view messages

Frames opened with `"keep": true` outlive their connection (the Design page reattaches after a reload); all others still close with it.
`welcome` now also has `frameInfos [{frame, url, cssWidth, cssHeight, dpr, mobile, width, height, keep}]`, `project`, `selection`, `canUndo`,
`canRedo` and `connId`. After a reload the page `subscribe`s to each listed frame (the whole frame is sent again).

| client -> daemon | reply |
|---|---|
| `project.open {path, devUrl?}` | `project {project:{root,devUrl}}` (and `projectChanged` to everyone). `error` when `path` is not a folder. `project.get` just answers. Write-back needs it. |
| `subscribe {frame}` | `subscribed {frame}`, then pixels |
| `navigate {url, frame?}` | `navigated {frames, url}` (no frame: all of them) |
| `layers {frame}` | `layersList {frame, layers:[{path,depth,tag,id,classes,text,children}], generation}` |
| `inspect {frame, node}` (`node` = child index path from `<html>`) | `inspected {frame, node, inspection:{tag,id,classes,boxes:{margin_box,border_box,padding_box,content_box,margin,border,padding},computed:[{group,name,value}],rules:[{selector,declarations:[{name,value,important,overridden}],origin,sheet,file,line,at,specificity,layer}],component:{chain,source,used_at,source_note},scroll}, target}`; `target` is the `EditIntent` target, with the element's source |
| `hitTest {frame,x,y}` | `hit` (unchanged) |
| `select {frame, x, y}` or `{frame, node}` or `{node:null}` | `selected` = the `selectionChanged` event below (to everyone) |
| `edit {id, intents[], coalesce?}` | `editDone {id, ms, canUndo, canRedo, pending, frames, skipped}`; the live preview is in **every** open frame |
| `undo {id?}` / `redo {id?}` | `undone` / `redone {id, frames}` |
| `commitEdits {timeoutMs?}` | `committed {written:[relative files], diffs:[{file,diff}], refusals:[{change,kind,reason,at}], notes, formatter, hmr, kept, error, summary, canUndo, canRedo, pending}`; `summary` is a sentence for the user. Runs on its own thread, so pixels keep flowing. Without a project: `error` "Open a project first..." |

Events, pushed to every authenticated connection:

* `selectionChanged {by, frame, path, target, rects:{<frame>:[x,y,w,h]}}`: `path: null` = cleared. `rects` is the element's box in each frame (CSS px).
  Also sent with `refreshed: true` after the page changed under the selection.
* `editApplied {kind: edit|undo|redo|commit, by, id, canUndo, canRedo, pending, selection}`: someone's edit; refetch the inspector.
* `layersChanged {frame}`, `hmrReloaded {frames, source: commit|page, hmr?}`: the page changed without an edit of ours (dev-server HMR or a reload,
  seen as a change of the frame's generation counter more than 0.9 s after our last edit; polled every 250 ms).
* `projectChanged {project}`, `loaded {frame, ok}`.

`tag`: the `id` of an `edit`, `undo` or `redo` is echoed in the header of the first pixel message each frame gets from it; a client measures
edit -> presented with it.

## Encoding default

A connection that did not ask for an encoding gets `auto` (`welcome.encoding`): per tile, rle at dpr >= 2 or when the tile has at least 64x64 device px,
raw otherwise. `hello {encoding: "raw"|"rle"|...}` fixes one. Messages of four or more non-raw tiles are encoded on up to 8 threads (tiles are independent).
Fairness: the next message goes to the frame after the one served last (round robin), so a frame that is always dirty cannot starve the others.
Also fixed: padding of a tile payload was counted from the start of the buffer (which has 10 bytes of WebSocket room), so a message of several
tiles with payloads that are not a multiple of 4 bytes could not be parsed.
