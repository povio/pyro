# space-daemon protocol (version 1)

`space-daemon` is Pyro Space's core as a local service. A browser UI (T3 Code's renderer in
Electron, CSP `connect-src ... ws: ...`, no SharedArrayBuffer) paints frames on `<canvas>` from
dirty tiles it receives over a loopback WebSocket.

Code: `crates/pyro-studio/src/daemon/` (`proto.rs`, `encode.rs`, `hub.rs`, `server.rs`),
`src/bin/space-daemon.rs`. Reference client: `apps/studio-web-spike/`.

## Process

```
space-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding auto|raw|rle|png|deflate]
              [--dev-token T] [--pyro PATH] [--login-shell PATH] [--allow-origin ORIGIN]... [--project DIR] [--dev-url URL] [--pairing-prompt]
space-daemon install|uninstall|status|code [--data-dir DIR] [--port N] [--launch-agents-dir DIR] [--no-launchctl]
```

`--project` and `--dev-url` are optional: without them the service starts, serves `/health` and waits for a page to send `project.open`. `--project` without `--dev-url` makes the service find or start the dev server (see "The dev server"). `--login-shell` names the shell whose environment dev servers get (default `$SHELL`, else `/bin/zsh`; tests pass a stub).

### Started by the Design page (no install, no pairing)

The fork's Design page starts the daemon itself, through T3 Code's own terminal RPCs, and hands it a token on the command line:

```
cd "${TMPDIR:-/tmp}" && exec <command> --port 0 --dev-token <random 128 bit hex> --data-dir "${TMPDIR:-/tmp}/pyro-space-<id>" \
    --remove-data-dir --allow-origin <the page's origin> --idle-exit 300
```

* `--port 0` picks a free port; the daemon prints `space-daemon listening on 127.0.0.1:<port> token ...` and the page reads the port
  from that line (and confirms with `/health`). The page connects with `hello {token}`, so no pairing happens.
* `--idle-exit SECONDS`: once no WebSocket client has been connected for this long (counted from the start, so a page that never
  connects does not leave it running), the process stops the way SIGTERM does: frames close, the dev servers it started are stopped.
  A `/health` probe is not a client. Unset: never.
* `--remove-data-dir`: removes `--data-dir` after the orderly shutdown. The page gives every start its own directory, because two
  daemons sharing one would reap each other's dev servers at start (`dev-pids.json`).
* SIGHUP stops it like SIGTERM, so closing the terminal it runs in ends it (`exec` replaces the shell with the daemon).
* The dev-server finder (`find_running`) ignores every `space-daemon` listener, not only its own: another window's daemon must not
  pass for the app.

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

* The dev URL is the one given (stored in `<data-dir>/projects.json`, mode 0600, as the folder's address), else the open project's own
  (same folder), else the remembered one **if it still answers** (a TCP connect). With none of them the service finds or starts the dev
  server itself ("The dev server" below): the answer has `devUrl: null` and `devServer.status: "searching"`, and the address arrives later in
  `devServer` and `projectChanged` events. Nobody has to type an address.
* Same folder and same dev URL as now: `changed: false`, nothing else happens and nobody is told.
* Otherwise the project starts over, in this order: the old project's States, the fork server and the frames that show them close
  (`states.changed {reset: true}`); the edit session is replaced (undo, redo and **unsaved edits are discarded**, their count is
  `discardedEdits`) and the selection clears; live frames load the new dev URL (they keep their ids and sizes), or close when
  there is no dev URL (`framesChanged`). Everyone hears `projectChanged {project, discardedEdits}`, then `editApplied {kind:"reset", canUndo:false,
  canRedo:false, pending:0}` and `selectionChanged {path:null}` when there was history or a selection to clear.
* A save (`commitEdits`) that is already running finishes against the folder it started with.

## The dev server

`project.open` returns at once. For a folder with no reachable address a thread (`daemon/dev.rs`, on the earlier app's dev-server manager
`workspace/devserver.rs` in discover mode) does the following, and every step is pushed as an event. The project object everywhere
(`welcome`, `project`, `projectChanged`) carries the current `devServer`.

**State** (`devServer`): `{status, url, command, how, cwd, source, message, pid, output}`.
`status` is `searching | starting | ready | failed | stopped`. `how`: `found` (already running, not ours; also a remembered address that still
answers), `started` (the service started it), `manual` (an address was given). `command`/`cwd`/`source` say what was run and where it came from
(`override`, `t3.json`, `package.json`, `workspace`). `message` is a sentence for the user on `failed`/`stopped`; `output` holds the last 30 lines on `failed`
(ANSI stripped). `url` is the address of the page, with its path, when known.

**Events** to every connection: `devServer {project, devServer}` on each change; `devServerOutput {lines}` with what the process prints
while it runs (at most ten batches a second). When the address is known the service sets the project's `devUrl`, navigates its live frames
to it and sends `projectChanged`; a page with no frames opens them then.

**Requests**: `devServer.get` (answers `devServer`), `devServer.restart` (Retry: stop what we started and look again from the top; `error`
for a found server, which is not ours to restart), `devServer.stop` (stops ours; a found one is only forgotten), `devServer.output {max?}`
(answers `devServerOutput {lines}`, up to 500 lines), `devServer.setCommand {command: string|null}` (saves the folder's override in
`<data-dir>/dev-commands.json`, mode 0600, stops what we started and runs it, skipping the search; `null` clears it and searches again),
`devServer.command` (answers `devServerCommand {override, plan: {command, cwd, source}|null, error}`: what would run).

**1. Find one that runs.** `lsof` lists every loopback (or wildcard) TCP listener. A listener counts when its process, or its parent or
grandparent (an `npm run`/`sh -c` in front, never an interactive shell, `tmux`, `login`...), has its working directory inside the project
folder. Each candidate gets `GET /` (0.5 s connect, 1.5 s read); ones that answer HTTP below 500 are kept, HTML before other content types,
then ones started right in the folder before ones below it, then the lowest port. The address uses the bind address (`127.0.0.1`, `[::1]`;
`localhost` for wildcard binds). Nothing is ever signalled. Skipped when a command was set explicitly.

**2. Otherwise start one.** The command, first match wins: (a) the folder's saved override; (b) `t3.json` in the folder (T3 Code's project
file: `scripts` is a list of `{name, command, icon?, previewUrl?, autoOpenPreview?, runOnWorktreeCreate?, runOnSettle?}`; it has no "dev"
role, so the first script with a `previewUrl` that is not a setup/settle script, else the first whose name has the word `dev`, `serve`,
`server`, `start`, `run` or `preview` and none of `build`, `test`, `lint`, `install`, `setup`, `deploy`, `format`, `typecheck`); (c) `package.json`
scripts `dev`, then `start`, then `serve`, run as `bun run X` (`bun.lock`/`bun.lockb`), `pnpm run X` (`pnpm-lock.yaml`), `yarn X` (`yarn.lock`)
or `npm run X`; (d) a monorepo (root `package.json` or workspace files, no script of its own): the one app that has such a script under `apps/`,
else the only one under `apps/*`, `packages/*` or a direct subfolder, run in its folder with the lockfile's manager (the app's, else the root's); more than one
is `failed` with a message naming them and asking to choose. When `node_modules` exists neither in the app nor in the root and the
manifest has dependencies, `<manager> install` runs first (shown as `starting`). Nothing found: `failed`, "Enter the command to run".

**3. Environment.** The service runs as a LaunchAgent with a minimal `PATH`, so once per service run it captures the user's login environment:
`$SHELL -l -i -c 'echo BEGIN; env; echo END'` (stdin closed, 20 s limit, stderr dropped), keeping only what is between the markers, so greetings
and rc-file noise do not matter. Interactive as well as login because version managers (nvm, asdf, mise, fnm) are set up in `.zshrc`. If that
fails, the service's own environment with the usual tool directories appended to `PATH` is used. The command runs as `/bin/sh -c <command>`
with exactly that environment (cleared first), `cwd` the project (or app) folder, its own process group, `BROWSER=none`, `FORCE_COLOR=0`, no
stdin. No port is forced. The address is read from the output (ANSI stripped; the first `http(s)://localhost|127.0.0.1|[::1]|0.0.0.0:port` in
a line, so a `Network:` line with a LAN address is ignored) and, when it prints none, from the listening ports of the process group and its
descendants (`lsof`). `ready` is when that port accepts a connection; 180 s without one is `failed`. The process exiting is `failed`, with the output.

**4. Lifecycle.** Only what the service started is stopped, always as a whole process group (`SIGTERM`, `SIGKILL` after three seconds); a
found server is never signalled. Stopped: on a project switch (immediately, in the background, before the next open starts anything), on
`devServer.stop`, on `devServer.restart`/`setCommand`, and on service shutdown. Reopening the same folder does not retry a `failed` or `stopped`
server by itself (a page reconnecting would loop); `devServer.restart` does. After a crash the next start reads `<data-dir>/dev-pids.json` and
kills the groups listed there, but only a group leader whose command line is still the recorded command. Keeping a started server alive
across service restarts is not done: the server belongs to the service run that started it.

## Design view messages

Frames opened with `"keep": true` outlive their connection (the Design page reattaches after a reload); all others still close with it.
`welcome` now also has `frameInfos [{frame, url, cssWidth, cssHeight, dpr, mobile, width, height, keep}]`, `project`, `selection`, `canUndo`,
`canRedo` and `connId`. After a reload the page `subscribe`s to each listed frame (the whole frame is sent again).

| client -> daemon | reply |
|---|---|
| `project.open {path, devUrl?}` | `project {project:{root,devUrl,devServer}, changed, discardedEdits}`. `error` when `path` is not a folder. `project.get` just answers (`project: null` before the first open). Write-back needs it. See "Opening and switching projects". |
| `subscribe {frame}` | `subscribed {frame}`, then pixels |
| `navigate {url, frame?}` | `navigated {frames, url}` (no frame: all of them) |
| `layers {frame}` | `layersList {frame, layers:[{path,depth,tag,id,classes,text,children,component?,source?}], generation}`; in a React dev build `component` is the component the element is the outermost element of (nearest first) and `source` `{file,line,column}` where its JSX is written (each distinct stack resolved once per call) |
| `subscribe {frame}` / `unsubscribe {frame}` | `subscribed` / `unsubscribed {frame, was}`: an off-screen frame is unsubscribed, so nothing is encoded or sent for it; `subscribe` sends it whole again |
| `pages.list` | `pages {pages:[{path,file,line,router}], router:[names], visited:[paths]}`: the app's routes read from its source (`daemon/pages.rs`: React Router `<Route path>` and object routers, TanStack `createFileRoute`, Next `app/`/`pages/` file routes), and the paths live frames have been on (`navigate` and in-page navigation, newest last, at most 50). `error` without a project |
| `inspect {frame, node}` (`node` = child index path from `<html>`) | `inspected {frame, node, inspection:{tag,id,classes,boxes:{margin_box,border_box,padding_box,content_box,margin,border,padding},computed:[{group,name,value}],rules:[{selector,declarations:[{name,value,important,overridden}],origin,sheet,file,line,at,specificity,layer}],component:{chain,source,used_at,source_note},scroll}, target}`; `target` is the `EditIntent` target, with the element's source |
| `hitTest {frame,x,y}` | `hit` (unchanged) |
| `select {frame, x, y}` or `{frame, node}` or `{node:null}` | `selected` = the `selectionChanged` event below (to everyone) |
| `edit {id, intents[], coalesce?, scope?}` | `editDone {id, ms, canUndo, canRedo, pending, frames, skipped}`; the live preview is in **every** open frame. `scope: "all"` (the Design page's "All N": one intent per element its JSX line makes) marks those elements so `commitEdits` writes the change where the element is written (the component, the loop body: write-back's `Choice::AllInstances`) instead of refusing a shared element |
| `undo {id?}` / `redo {id?}` | `undone` / `redone {id, frames}` |
| `edits.view {id?, view: before\|after\|split}` | `editView {id, view, frames}`: `before` turns every pending override off in every frame (the page as its files are now), `after` back on; `split` is `after` for the renderer (the client keeps the Before pixels it saw and draws them left of a divider). `editViewChanged {by, view}` goes to everyone. An `edit` while `before` shows turns the overrides back on first (and sends `editViewChanged {view: "after"}`) |
| `tokens.list {frame?}` | `tokens {frame, tokens:[{name, group, value, dark, resolved, usage, file, line, old, new}]}`: the custom properties declared on the root (`:root`, `html`, `:host`, Tailwind v4 `@theme` output) and for dark, as `frame` (default: the first live frame) shows them. `group` is Colors, Typography, Spacing, Radius, Sizing, Effects or Other; `file` is relative to the project; `old`/`new` are set while a pending `set_token` edit overrides it. Change one with `edit {intents:[{type:"set_token", name, value, scope:"light"}]}`; `commitEdits` writes it into the CSS file that declares it (write-back's theme-css adapter) |
| `commitEdits {timeoutMs?}` | `committed {written:[relative files], diffs:[{file,diff}], refusals:[{change,kind,reason,at}], notes, formatter, hmr, kept, error, summary, canUndo, canRedo, pending}`; `summary` is a sentence for the user. Runs on its own thread, so pixels keep flowing. Without a project: `error` "Open a project first..." |

Events, pushed to every authenticated connection:

* `selectionChanged {by, frame, path, target, rects:{<frame>:[x,y,w,h]}, instance}`: `path: null` = cleared. `rects` is the element's box in each frame (CSS px) of the group the selection was made in: the live frames, or, when it was made in an instance's frame (a variant), that instance's frames, with `instance` its id (`null` for the live frames). The target is read in the frame it was made in.
  Also sent with `refreshed: true` after the page changed under the selection.
* `editApplied {kind: edit|undo|redo|commit, by, id, canUndo, canRedo, pending, selection}`: someone's edit; refetch the inspector.
* `layersChanged {frame}`, `hmrReloaded {frames, source: commit|page, hmr?}`: the page changed without an edit of ours (dev-server HMR or a reload,
  seen as a change of the frame's generation counter more than 0.9 s after our last edit; polled every 250 ms).
* `projectChanged {project}`, `loaded {frame, ok}`.
* `frameNavigated {frame, url}`: a live frame's page moved by itself (a link, the app's router, seen when its generation changes);
  `frameInfos` carry the new `url` from then on.

`tag`: the `id` of an `edit`, `undo` or `redo` is echoed in the header of the first pixel message each frame gets from it; a client measures
edit -> presented with it.

## Instances: the base branch and variants

An *instance* is another copy of the open project's app: a git worktree of the project at a ref, with its own dev server
(same plan as the project's: override, `t3.json`, `package.json`; its own process group and port, recorded in
`dev-pids.json`; reaped with the others). Worktrees live in `<data-dir>/worktrees/<project hash>/<id>`, never in the
user's tree; they are made with `git worktree add` (objects shared) and removed with `git worktree remove --force` +
`git worktree prune`. A worktree gets the project's `node_modules` cloned copy-on-write (`cp -cR`; an install runs
where that fails). Dev tools whose port flag is known (`vite`, `astro`, `next`) get a free port of their own on the
command line (`npm run dev -- --port N --strictPort`): otherwise a second Vite binds `::1:5173` beside the first one's
`127.0.0.1:5173` and `localhost` reaches either. Nothing here commits, checks out or changes branches in the user's
working tree, and nothing is pushed.

| Client sends | Reply |
|---|---|
| `git.info` (alias `instances.list`) | `gitInfo {git: {repo, branch, base: {name, ref} \| null, variants: [instance]}}`: `base` is `origin/HEAD`'s target, else `main`, else `master`; `null` (or `repo: false`) when there is none. `variants` lists every `variant/*` branch: open ones as their instance, parked ones with `status: "parked", parked: true` |
| `instance.start {idleSeconds?}` | `instance {instance}`: starts (or returns) the base branch's instance, id `base`, checked out detached. It stops by itself once it has had no frames for `idleSeconds` (default 300). Not a repository, or no base branch: error "This project is not a git repository with a main or master branch…" |
| `instance.get {instance}` / `instance.stop {instance}` | `instance {instance \| null}` / `instanceStopped {instance, was}`: stop closes its frames, stops its server, removes its worktree (a variant's branch stays) |
| `openFrame {instance, url, width, height, dpr?, mobile?}` | `opened {frame, instance, ...}`: a frame on the instance; `url` is a path (or a URL whose path is used) on its dev server. Opened while it still starts, the frame waits on `about:blank` and loads the page when the server is up. Instance frames are not in `frameInfos`/`live`; they have their own edit session |
| `edit`, `undo`, `redo`, `edits.view` with `instance` | as without, on the instance's frames and edit session; the reply carries `instance`, and `instanceChanged` (with `pending`) goes to everyone instead of `editApplied` |
| `commitEdits {instance, timeoutMs?}` | `committed {instance, written, refusals, commit, error, summary, canUndo, canRedo, pending, hmr, verified:[{change, ok, expected, actual}], unconfirmed:[change]}`: a variant's edits are written into its worktree and the written files committed on the variant branch (`git commit` in the worktree, so with the user's own git identity). An edit whose file was written and committed is saved: it leaves the variant's session and counts once, in `commits`, never also in `pending`. That holds for an edit the page did not confirm too (`verified[].ok` false: after the new source arrived the page showed `actual`, not the `expected` the override showed): its override comes off so the frames show what was committed, it is listed in `unconfirmed`, and `summary` says "The page shows `actual` where the edit set `expected`." When the page did not take the new source in time the frames are reloaded and `error` says so. `pending` counts only what was not written (refused) or not committed (the commit failed). The base instance is read-only |
| `variant.create {name}` | `variant {instance, moved}`: makes branch `variant/<slug of name>` (`-2`, `-3`… when taken) from HEAD in a worktree and starts it. The user's unsaved edits **move** to the variant: they are cleared from the user's frames (`editApplied {kind: "moved"}`) and applied to the variant's frames once they have loaded. A variant frame whose page later reloads by itself (a fresh Vite server reloads its pages once it has optimised the dependencies the first load found) or re-renders the element gets its session's overrides back once its render stamp holds still (`instances::maintain`, from the monitor loop; not while the variant saves). Save also puts them back before it reads the values it checks against. Where it started from and its name are kept in the repository's config (`branch.<b>.spaceFrom`, `.spaceName`) |
| `variant.open {branch}` | `variant {instance}`: a parked variant comes back (a worktree on its branch and a server) |
| `variant.keep {branch}` | `variantKept {branch, files}`: the variant's saved changes (`spaceFrom..branch`) are applied to the user's working tree with `git apply --3way`, then unstaged: no commit, no branch change. Unsaved edits in the variant are refused ("Save the variant's edits first"). The variant is then parked |
| `variant.park {branch}` / `variant.discard {branch}` | `variantParked` / `variantDiscarded`: park stops it and removes its worktree, keeping the branch; discard also deletes the branch (`git branch -D`) and its config |

Events: `instanceChanged {instance, removed?}` on every change of an instance (`status`: `starting`, `ready`, `failed` with
`message` and `output`, `stopped`), `variantsChanged {git}` after a variant action. An instance is
`{id, kind: base|variant, branch, ref, name, worktree, status, url, message, pid, output, frames, pending, commits, files, changes, parked}`;
`changes` is unsaved edits plus commits on the variant branch; a saved edit is in its commit only.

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
the old frame is closed, the new one keeps its size, scale and `keep`. Every `frameInfos` entry has `state` (the State id, or `null` for the live page) and `device` (`phone` up to 480 CSS px, `tablet` up to 900, else `desktop`).
The Design page shows one row per shown State: `states.openFrame` once per device for a row, `closeFrame` for each of its frames to hide it. State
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
