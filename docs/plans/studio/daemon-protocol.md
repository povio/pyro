# studio-daemon protocol (version 1)

`studio-daemon` is Pyro Studio's core as a local service. A browser UI (T3 Code's renderer in
Electron, CSP `connect-src ... ws: ...`, no SharedArrayBuffer) paints frames on `<canvas>` from
dirty tiles it receives over a loopback WebSocket.

Code: `crates/pyro-studio/src/daemon/` (`proto.rs`, `encode.rs`, `hub.rs`, `server.rs`),
`src/bin/studio-daemon.rs`. Reference client: `apps/studio-web-spike/`.

## Process

```
studio-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding raw|rle|png|deflate]
```

Binds `127.0.0.1` only. On start it prints `studio-daemon listening on 127.0.0.1:<port> token <token> ...` and
writes `<data-dir>/daemon.json` (`{port, token, pid, protocol}`, mode 0600; removed on clean shutdown, a stale file
is recognised by its pid). The token is 128 random bits.

## HTTP

* `GET /health` -> `{"ok":true,"version":"...","protocol":1}`.
* `OPTIONS *` preflight -> 204; `Access-Control-Allow-Private-Network: true` when the request asks for it.
* CORS and WebSocket `Origin` allowlist: `t3code://app`, `http(s)://localhost|127.0.0.1|[::1]` on any port. Any other
  `Origin` gets 403; requests without an `Origin` (curl, Node) pass. The `Host` header must be loopback (DNS rebinding).

## WebSocket `/ws`

Auth: `/ws?token=<token>` (wrong token: HTTP 401 before the upgrade), or no query token and the first message is
`{"type":"hello","token":"..."}` (anything else: close 1008). The Upgrade is routed by `pyro_cdp::http::route` and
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
