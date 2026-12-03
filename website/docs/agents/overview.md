# AI Agents with Pyro

Pyro is built to be the browser for AI coding assistants and autonomous agents — a single native Rust + JavaScriptCore binary with zero Chromium download, compact accessibility snapshots with `@eN` refs, native quiet/idle settling, locked origin policies, and stored signed-in identities.

There are three ways an agent can drive Pyro:

- **[Native Agent CLI](/agents/cli)** (`pyro open`, `snapshot -i`, `click @e1`, `diff snapshot`, `batch`) — shell-first, drop-in compatible with [agent-browser](https://agent-browser.dev/), backed by an auto-starting per-session Rust daemon with zero MCP schema overhead. Ships `SKILL.md` and `pyro-agent-browser`.
- **[MCP Server (`pyro mcp`)](/agents/mcp)** — Model Context Protocol server (`stdio` and Streamable HTTP) for Claude Code, Claude Desktop, Cursor, Codex, VS Code, and other MCP clients.
- **[Tool-Calling SDK (`@povio/pyro/agent`)](/agents/sdk)** — provider-neutral browser tools for your own Claude / OpenAI / Gemini agent loop.

## Parity: Pyro CLI vs. Pyro MCP vs. `agent-browser`

| Capability | Pyro CLI (`pyro` / `pyro-agent-browser`) | Pyro MCP (`pyro mcp` / `@povio/pyro/agent`) | `agent-browser` |
| --- | --- | --- | --- |
| **Interface & transport** | Native Rust CLI + per-session Unix-socket daemon (zero MCP schema tax) | MCP server (`stdio` / Streamable HTTP) + JS/TS tool-calling SDK | Native Rust CLI + per-session daemon + MCP |
| **Browser engine** | **Built-in Pyro** (Rust + JavaScriptCore + Blitz/Vello) — single binary | **Built-in Pyro** (same binary, launched or `--ws`) | Launches external **Chromium / Chrome** over CDP |
| **Install footprint** | One self-contained binary (no browser download, no V8) | Same `@povio/pyro` package (Node 22+ or Bun) | CLI binary + Chromium download (~150–300 MB+) |
| **Snapshots & refs** | `snapshot -i/-c/-d/-s`, `@eN` refs, **`diff snapshot`** | `browser_snapshot`, `[ref=eN]` refs (returned after actions by default) | `snapshot -i/-c/-d/-s`, `@eN` refs, `diff snapshot` |
| **Action output** | Concise by default (`--snapshot` opt-in, `--json` everywhere) | Full snapshot + state after every action (`--no-snapshot-after-action` opt-out) | Concise by default (`--json` everywhere) |
| **Action settling** | **Native quiet/idle settle** on the browser thread | **Native quiet/idle settle** on the browser thread | Explicit `wait` commands / CDP round-trips |
| **Multi-step / batch** | `batch` (pipe JSON or line commands in one round-trip) | `browser_fill_form` (multi-field fill in one tool call) | `batch` |
| **Semantic locators & frames** | `find role\|text\|label\|placeholder\|testid\|first\|last\|nth`, `frame <sel\|main>` | Refs from `browser_snapshot` (includes nested iframes `f1eN`) | `find ...`, `frame` |
| **Network & state** | `network requests`, `network route`/`unroute`, `cookies`, `storage`, `state save/load` | `browser_network_requests`, `browser_console_messages`, `browser_profiles` | `network`, `cookies`, `storage`, `state save/load` |
| **Screenshots & PDFs** | `--full`, `--clip`, `--element`, `--scale css\|device`, `--device-scale-factor`, **`--annotate`**, `get box` (CSS + device px), `pdf` | `browser_take_screenshot` (lossless device px + vision preview), `browser_get_bounding_box`, `browser_pdf_save` | Standard Chrome screenshots + `--annotate`, `pdf` |
| **Security boundaries** | **Immutable daemon-start lock** on `--allowed-origins`, `--blocked-origins`, `--output-dir`, `--file-roots`, `--caps`, `--isolated`; opt-in `--fence` | Same flags locked at MCP server start; **always-on** untrusted-content fencing | Session isolation |
| **Stored identities** | Shared `~/.pyro/profiles` (`--profile`, `profile list/load/save/delete`) + `state save/load` | Shared `~/.pyro/profiles` (`--profile`, `browser_profiles`, `pyro profile login`) | `state save/load` & Chrome profiles |
| **Headed mode** | Headless only | Headless only | `--headed` (opens Chrome window) |

## Drop-in `agent-browser` compatibility

Switch an existing `agent-browser` workflow, skill, or script to Pyro without rewriting commands:

```sh
# Option 1: use the bundled compat binary
npx @povio/pyro-agent-browser open https://example.com

# Option 2: shell alias
alias agent-browser=pyro
```

## Next steps

- [Native Agent CLI](/agents/cli) — full command reference, `SKILL.md`, sessions, and `batch`
- [MCP Server (`pyro mcp`)](/agents/mcp) — connect Claude Code, Cursor, Codex, and VS Code
- [Tool-Calling SDK](/agents/sdk) — wire `@povio/pyro/agent` into your own model loop
- [Security & Stored Identities](/agents/security) — origin allowlists, path confinement, and human-signed-in profiles
