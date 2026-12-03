# Native Agent CLI (`agent-browser` compatible)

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
- **Concise output by default:** Actions wait for Pyro's native quiet/idle settle and print a short status line. Pass `--snapshot` on any action to include a fresh interactive snapshot, or `--json` on any command for structured output.
- **Agent skill included:** Point your coding agent at `node_modules/@povio/pyro/SKILL.md`.

## Commands

| Group | Commands |
| --- | --- |
| **Navigation** | `open <url>` (alias `goto`), `back`, `forward`, `reload`, `close [--all]`, `sessions` |
| **Observation** | `snapshot [-i] [-c] [-d N] [-s CSS] [--max-chars N]`, `diff snapshot [-i] [-c]` |
| **Interaction** | `click`, `dblclick`, `fill`, `type`, `press`, `hover`, `select`, `check`, `uncheck`, `focus`, `blur`, `drag <src> <dst>`, `scroll <dir> [px]`, `scrollintoview <target>`, `upload <target> <files...>`, `dialog <accept\|dismiss> [text]` |
| **Semantic find** | `find role\|text\|label\|placeholder\|testid\|first\|last\|nth <query> [action] [val]` (`--name`, `--exact`) |
| **Getters & checks** | `get text\|html\|value\|attr\|title\|url\|count\|box <target>`, `is visible\|enabled\|checked <target>` |
| **Waiting** | `wait <@ref\|css\|ms>` (`--text`, `--url`, `--load`, `--fn`, `--timeout`) |
| **Capture** | `screenshot [path] [--full] [--clip x,y,w,h] [--element T] [--scale css\|device] [--annotate]`, `pdf [path]` |
| **Evaluation** | `eval <js>` (runs in the active session; standalone one-shot JS is `pyro run-js`) |
| **Tabs & frames** | `tab [list\|new [url]\|close [n]\|<n>]`, `frame <css\|main>` |
| **Viewport & emulation** | `resize <w> <h> [--dpr N]`, `set viewport\|media\|ua\|headers\|offline ...` |
| **Debugging & mocks** | `console [--clear]`, `errors [--clear]`, `network [requests \| route <url> --abort\|--status\|--body\|--json \| unroute]` |
| **State & profiles** | `cookies [get\|set\|clear]`, `storage <local\|session> [get\|set\|clear]`, `state save\|load <file>`, `profile list\|load\|save\|delete [name]` |
| **Batch** | `batch [--no-bail]` (pipe newline commands or JSON array on stdin in one round-trip) |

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
