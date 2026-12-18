# Native Agent CLI (`agent-browser`-compatible core workflow)

Coding agents with shell access (Claude Code, Codex, Cursor, OpenCode, Antigravity) can drive Pyro directly from bash without loading 24 MCP tool schemas into every turn.

## Core loop

```sh
pyro open https://example.com
pyro snapshot -i                  # compact interactive elements with @e1, @e2 refs
pyro fill @e2 "alice@example.com"
pyro click @e3
pyro diff snapshot -i             # inspect only what changed
pyro screenshot page.png --annotate
pyro close
```

- **Auto-starting per-session daemon:** The first command spawns a detached Rust daemon for `--session <name>` (default `"default"`, or `PYRO_SESSION` / `AGENT_BROWSER_SESSION`) over `~/.pyro/sessions/<name>.sock` and shuts down automatically after an idle timeout (default 30 min) or `pyro close`.
- **Concise output by default:** Actions wait for navigation and requests they trigger to settle and print a short status line (use `pyro wait` for complex async UI, or `pyro screenshot --animations disabled` for animations). Pass `--snapshot` on any action to include a fresh interactive snapshot, or `--json` on any command for structured output.
- **Console, errors & JS engine:** `console` and `errors` are cleared on main-frame navigation (`errors` includes both `console.error` calls and uncaught exceptions; `--clear` prints the cleared count). Pyro runs JavaScriptCore rather than V8/Chrome, so JS error wording differs (e.g., `"null is not an object"` instead of `"Cannot read properties of null"`).
- **Agent skill included:** Point your coding agent at `node_modules/@povio/pyro/SKILL.md` (`pyro skills` is not a command).

## Commands

```sh
pyro [global-options] <command>

# Navigation
  open <url>                    navigate to URL (alias: goto)
  back / forward / reload       history navigation and reload
  close [--all] / sessions      stop current or all daemons; list active sessions

# Observation
  snapshot [flags]              AX tree with @eN refs (-i, -c, -d N, -s CSS, --max-chars N)
  diff snapshot [-i] [-c]       diff current tree against previous snapshot

# Interaction
  click / dblclick <target>     click or double-click @ref or CSS selector
  fill / type <target> <text>   set input value or type keystrokes
  press <key> / hover <target>  press key chord or hover element
  select <target> <value>       select dropdown option
  check / uncheck <target>      toggle checkbox or radio input
  focus / blur <target>         focus or blur element
  drag <src> <dst>              drag source to destination
  scroll <dir> [px]             scroll direction by optional pixels
  scrollintoview <target>       scroll element into view
  upload <target> <files...>    attach files to file input
  dialog <accept|dismiss> [txt] respond to JS alert/confirm/prompt

# Semantic find & getters
  find <kind> <query> [act]     kind: role|text|label|placeholder|testid|first|last|nth (--name, --exact)
  get <prop> <target>           prop: text|html|value|attr|title|url|count|box
  is <state> <target>           state: visible|enabled|checked

# Waiting & evaluation
  wait <@ref|css|ms>            wait for element, time, or --text/--url/--load/--fn/--timeout
  eval <js>                     evaluate JS in active session (one-shot: pyro run-js)

# Capture
  screenshot [path] [flags]     PNG capture (--full, --clip x,y,w,h, --element T, --scale css|device, --annotate)
  pdf [path]                    render current page to PDF

# Tabs, frames & emulation
  tab [list|new|close|<n>]      manage tabs (new accepts optional URL)
  frame <css|main>              switch to iframe or main frame
  resize <w> <h> [--dpr N]      set CSS viewport and device pixel ratio
  set <setting> ...             configure viewport|media|ua|headers|offline

# Debugging, mocks, state & batch
  console / errors [--clear]    print or clear console messages and page errors
  network requests              list captured network requests
  network route <url> [opts]    mock/abort requests (--abort, --status, --body, --json; unroute to clear)
  cookies [get|set|clear]       inspect or modify cookies
  storage <local|session>       get, set, or clear Web Storage
  state save|load <file>        save or restore storageState JSON
  profile list|load|save|delete manage ~/.pyro/profiles
  batch [--no-bail]             pipe newline commands or JSON array on stdin
```

## Batching multiple steps in one shell call

```sh
printf '%s\n' \
  'fill @e2 alice@example.com' \
  'fill @e3 hunter2' \
  'click @e4' \
  'snapshot -i' | pyro --session login batch
```

## Multi-session isolation

Run concurrent independent browser tasks side by side using `--session`:

```sh
pyro --session research open https://docs.example.com
pyro --session checkout open https://shop.example.com
pyro sessions
pyro close --all
```
