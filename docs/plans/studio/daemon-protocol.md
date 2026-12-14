# space-daemon protocol (version 1)

`space-daemon` is Pyro Space's core as a local service. A browser UI (T3 Code's renderer in
Electron, CSP `connect-src ... ws: ...`, no SharedArrayBuffer) paints frames on `<canvas>` from
dirty tiles it receives over a loopback WebSocket.

Code: `crates/pyro-studio/src/daemon/` (`proto.rs`, `encode.rs`, `hub.rs`, `server.rs`),
`src/bin/space-daemon.rs`. Reference client: `apps/studio-web-spike/`.

## Process

```
space-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding auto|raw|rle|png|deflate]
              [--dev-token T] [--pyro PATH] [--allow-origin ORIGIN]... [--project DIR] [--dev-url URL] [--pairing-prompt]
space-daemon install|uninstall|status|code [--data-dir DIR] [--port N] [--launch-agents-dir DIR] [--no-launchctl]
```

`--project` and `--dev-url` are optional: without them the service starts, serves `/health` and waits for a page to send `project.open`.

### Running it as a service (macOS)

```
space-daemon install [--pyro PATH] [--allow-origin ORIGIN]...   # once; run it again to upgrade
space-daemon uninstall
space-daemon status
space-daemon code
```

* `install` copies the running binary to `<data-dir>/bin/space-daemon` (temp file + rename), writes
  `~/Library/LaunchAgents/com.povio.pyro-space.plist` (`RunAtLoad`, `KeepAlive`, `ThrottleInterval 5`, `ProcessType Interactive`,
  `LimitLoadToSessionType Aqua`, a `PATH`, stdout and stderr to `<data-dir>/logs/daemon.log`; the arguments are
  `<data-dir>/bin/space-daemon --data-dir <data-dir> --port <port> --pairing-prompt [--pyro PATH] [--allow-origin ORIGIN]...`), then
  `launchctl bootout gui/<uid>/com.povio.pyro-space` (ignored when it was not loaded) and `launchctl bootstrap gui/<uid> <plist>`, so a
  second run is an upgrade. It prints what it did. Running it from the installed copy skips the copy.
* `uninstall` boots the agent out and removes the plist. The data dir (pairings, logs, binary, remembered dev URLs) stays.
* `status` prints installed (plist exists), loaded (`launchctl print`), and whether `/health` answers on the port; exit 0 only when it answers.
* `code` prints the pairing code of the running service (the file below). Exit 1 and a sentence when no service runs on that data dir.
* `--launch-agents-dir DIR` and `--no-launchctl` exist so tests (and a dry run) write the plist and the file layout under a temp
  dir and never call `launchctl`.
* **Pairing code file.** The daemon keeps its current code in `<data-dir>/pairing-code` (mode 0600), rewritten whenever the code
  rotates and removed on clean shutdown. It is not on `/health`, not on any WebSocket message, and under `--pairing-prompt` it is not
  printed to the log either. `space-daemon code` reads it only when `daemon.json`'s pid is alive.
* **`--pairing-prompt`.** See Pairing below. Without the flag nothing ever pops up.

Binds `127.0.0.1` only. On start it prints `space-daemon listening on 127.0.0.1:<port> token <token> ...` and
writes `<data-dir>/daemon.json` (`{port, token, pid, protocol}`, mode 0600; removed on clean shutdown, a stale file
is recognised by its pid). The token is 128 random bits.

## HTTP

* `GET /health` -> `{"ok":true,"version":"...","protocol":1,"auth":"pairing"}`. Unauthenticated, no secrets in it.
* `OPTIONS *` preflight -> 204; `Access-Control-Allow-Private-Network: true` when the request asks for it.
* CORS and WebSocket `Origin` allowlist: `t3code://app` and the origins passed with `--allow-origin` (exact match; the fork's dev server is `http://127.0.0.1:5733`). There is no loopback wildcard. Any other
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

A page cannot read `daemon.json`. The daemon prints `space-daemon pairing code ABC234` (6 characters from a 32-letter
alphabet without look-alikes) on start. The user types it into the Design page once per origin:

1. page opens `/ws` (its `Origin` must be on the allowlist), sends `hello` with no token -> `needsPairing`.
2. page sends `{"type":"pair","code":"ABC234"}` -> `paired {token}` (the connection is authenticated) or
   `pairFailed {message, retryInMs}`. The page keeps the token in `localStorage` and sends it in `hello` from then on.
   An unpaired page may also send `{"type":"pair.request"}` -> `pairPrompt {dialog, shown}`. With `--pairing-prompt` the daemon then shows
   the code in a native dialog (`osascript` `display dialog`, title "Pyro Space", the page's origin and the code, one OK button, gives up
   after 120 s). At most one dialog is open at a time, at most one starts per 30 s, and none while pairing is locked; `shown` says whether
   one started now and `dialog` whether the flag is on (the page can say "a dialog on this Mac shows the code", else "run
   `space-daemon code`"). Only a connection with an allowed `Origin` can ask. The code is not in the reply.
3. The code is single use: it rotates (and is printed again) after a pairing and after five wrong tries, which also lock pairing for 30 s.
4. Tokens are per origin (random 128 bit), kept in `<data-dir>/pairings.json` (0600) so they survive a restart. A token does not work
   from another origin or in a connection without one.

What this does and does not stop:

* A page on a **remote site** (evil.example, a DNS-rebinding host): refused, `Origin` and `Host` are checked before anything.
* A page on **another loopback origin** (any other local dev server): refused like a remote site, because only `t3code://app` and the `--allow-origin` origins are allowed. A page on an allowed origin can try codes: five guesses per code in 32^6 (about 10^9), then a 30 s lockout. If the user types the code into a hostile page served from an allowed origin (XSS in the app itself), it pairs: pairing is one-time consent, not strong identity.
* A **local process of the same user** can read `daemon.json` and the token in it, and can send any `Origin`: it is trusted, as it is by every CLI.
* A **local process of another user**: `daemon.json` and `pairings.json` are 0600; the socket is loopback only, so it can connect, try codes and fail.
* The WebSocket is not encrypted: another local user could sniff loopback traffic as root only.

## Opening and switching projects

The service can start with no project. A page sends `project.open {path, devUrl?}` on every connect (the Design page sends the folder
of the T3 Code project it is on), so it must be cheap and idempotent:

* The dev URL is the one given, else the open project's own (same folder), else the one remembered for that folder in
  `<data-dir>/projects.json` (mode 0600; a URL given is stored there). `devUrl: null` in the answer means none is known: the page asks the user.
* Same folder and same dev URL as now: `changed: false`, nothing else happens and nobody is told.
* Otherwise the project starts over, in this order: the old project's States, the fork server and the frames that show them close
  (`states.changed {reset: true}`); the edit session is replaced (undo, redo and **unsaved edits are discarded**, their count is
  `discardedEdits`) and the selection clears; live frames load the new dev URL (they keep their ids and sizes), or close when
  there is no dev URL (`framesChanged`). Everyone hears `projectChanged {project, discardedEdits}`, then `editApplied {kind:"reset", canUndo:false,
  canRedo:false, pending:0}` and `selectionChanged {path:null}` when there was history or a selection to clear.
* A save (`commitEdits`) that is already running finishes against the folder it started with.

## Design view messages

Frames opened with `"keep": true` outlive their connection (the Design page reattaches after a reload); all others still close with it.
`welcome` now also has `frameInfos [{frame, url, cssWidth, cssHeight, dpr, mobile, width, height, keep}]`, `project`, `selection`, `canUndo`,
`canRedo` and `connId`. After a reload the page `subscribe`s to each listed frame (the whole frame is sent again).

| client -> daemon | reply |
|---|---|
| `project.open {path, devUrl?}` | `project {project:{root,devUrl}, changed, discardedEdits}`. `error` when `path` is not a folder. `project.get` just answers (`project: null` before the first open). Write-back needs it. See "Opening and switching projects". |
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

## States messages

A project's States (named situations of the app: mocked API answers, storage, sign-in, form values ...) are files in
`<project>/.pyro-studio/states/`, handled by the core's `StatesCore`. They need an open project (`project.open`); without one every `states.*`
request answers `error` "Open a project first ...". A State's `id` is the slug of the name it was created with; renaming keeps the id.

Requests (answers carry the request's `reqId`; a failure is `error {message}` with a sentence a person can read):

| Request | Answer |
| --- | --- |
| `states.list` | `states.list {states:[summary], statuses:[status], frames:[{frame, state}], server}` |
| `states.get {id, resolved?}` | `states.state {id, resolved, state, summary}`; `state` is the State as stored (its differences from its base), or with `resolved` the effective one |
| `states.create {name, base?}` | `states.created {state: summary}` |
| `states.update {state}` (the whole State object, `id` names which) | `states.updated {state: summary}`; a circle of bases is refused |
| `states.rename {id, name}` / `states.duplicate {id, name}` | `states.renamed` / `states.duplicated {state: summary}` |
| `states.delete {id}` | `states.deleted {id, frames:[old frame ids]}`; States derived from it move to its base, frames that showed it go back to the live page (`framesChanged`) |
| `states.materialize {ids?}` | `states.materialized {statuses}`: builds them (all when empty) as fork profiles; takes seconds, on its own thread |
| `states.show {frame, state}` (`state: null` = the live page) | `states.shown {oldFrame, frame, state, width, height, cssWidth, cssHeight, dpr}`; builds the State when it is not built, opens it, closes the old frame |
| `states.openFrame {state, width, height, dpr?, mobile?}` | `states.shown` with `oldFrame: null`: one more frame |
| `states.reset {frame}` | `states.resetDone {frame}`: Reset to state, a fresh fork of the frame's State |

`summary`: `{id, name, base, route, mocks, storageEntries, hasAuth, hasEnvironment, formValues, forcedPseudoStates, steps, notes}` (counts of what the State itself holds).
`status`: `{id, phase: building|ready|failed, message, part, buildMs, cached, hash}`. `server` (the fork server `pyro serve --fork`, started with the first build
and stopped with the daemon): `{phase: stopped|starting|running|failed, appUrl, pid, message, starts}`; `appUrl` is the project's `devUrl`.

Events, pushed to every authenticated connection:

* `states.changed {ids, states:[summary]}`: States were added, changed or removed, by any client or on disk (git, an agent; the daemon looks every 2 s). `states` is the whole list.
  `reset: true` when another project was opened.
* `states.status {status}`: a State started building, became ready or failed. `states.server {server}`: the fork server started, stopped or died.
* `framesChanged {frameInfos, replaced:[[old, new]]}`: the set of frames changed (a frame now shows another State, was replaced, a project closed them). `frameInfos` is as in `welcome`.

**Frames that show a State.** A State frame is a page in the fork server, registered next to the engine's live frames, so `subscribe`, `input`, `hitTest`,
`layers`, `inspect`, `select`, `edit`, `undo`, `redo` and `closeFrame` take its id like any other, and an edit previews on live and State frames together.
Its id comes from its own range (1000000 and up; the engine's count from 1), and showing another State (or the live page) in a frame gives it a new id:
the old frame is closed, the new one keeps its size, scale and `keep`. Every `frameInfos` entry has `state` (the State id, or `null` for the live page). State
frames are always `keep: true`. Not supported on them: `resizeFrame` (error; show the State again), `navigate` (a State has its route; the message skips them),
input of kind `key` (not in the protocol yet). Pending edits are applied again to a newly opened State frame. After `commitEdits` writes files, the next build
starts from a fresh load of the app.

`daemon.json` and the binary: `space-daemon --pyro PATH` names the `pyro` binary that serves States (else `PYRO_BIN`, the one next to `space-daemon`, or the repository's build).

## Encoding default

A connection that did not ask for an encoding gets `auto` (`welcome.encoding`): per tile, rle at dpr >= 2 or when the tile has at least 64x64 device px,
raw otherwise. `hello {encoding: "raw"|"rle"|...}` fixes one. Messages of four or more non-raw tiles are encoded on up to 8 threads (tiles are independent).
Fairness: the next message goes to the frame after the one served last (round robin), so a frame that is always dirty cannot starve the others.
Also fixed: padding of a tile payload was counted from the start of the buffer (which has 10 bytes of WebSocket room), so a message of several
tiles with payloads that are not a multiple of 4 bytes could not be parsed.
