# AI Agents with Pyro

Pyro is built to be the browser for AI coding assistants and autonomous agents — a single native Rust + JavaScriptCore binary with zero Chromium download, compact accessibility snapshots with `@eN` refs, settling for action-triggered navigation and requests, locked origin policies, and stored signed-in identities.

There are three ways an agent can drive Pyro:

- **[Native Agent CLI](/agents/cli)** (`pyro open`, `snapshot -i`, `click @e1`, `diff snapshot`, `batch`) — shell-first, `agent-browser`-compatible core workflow, backed by an auto-starting per-session Rust daemon with zero MCP schema overhead. Ships `SKILL.md` and `pyro-agent-browser`.
- **[MCP Server (`pyro mcp`)](/agents/mcp)** — Model Context Protocol server (`stdio` and Streamable HTTP) for Claude Code, Claude Desktop, Cursor, Codex, VS Code, and other MCP clients.
- **[Tool-Calling SDK (`@povio/pyro/agent`)](/agents/sdk)** — provider-neutral browser tools for your own Claude / OpenAI / Gemini agent loop.

## Parity: Pyro CLI vs. Pyro MCP vs. `agent-browser`

| Capability | Pyro (`pyro` CLI & `pyro mcp`) | `agent-browser` |
| --- | --- | --- |
| **Interface & transport** | CLI: Rust socket daemon; MCP: `stdio`/HTTP + TS SDK | Rust CLI + daemon + MCP |
| **Browser engine** | Built-in Pyro (Rust + JavaScriptCore + Blitz/Vello) | External Chromium / Chrome over CDP |
| **Install footprint** | Single binary (Node 22+ or Bun for MCP) | CLI binary + Chromium (~150–300 MB+) |
| **Snapshots & refs** | `snapshot` / `browser_snapshot` (`@eN`, `diff`) | `snapshot`, `@eN` refs, `diff snapshot` |
| **Action output** | CLI concise (`--snapshot`); MCP auto-snapshot | Concise by default (`--json` supported) |
| **Action settling** | Native quiet/idle settle on browser thread | Explicit `wait` commands / CDP round-trips |
| **Multi-step / batch** | CLI `batch`; MCP `browser_fill_form` | `batch` |
| **Locators & frames** | CLI `find` / `frame`; MCP iframe refs (`f1eN`) | `find ...`, `frame` |
| **Network & state** | `network`, `cookies`, `storage`, `state`, `profiles` | `network`, `cookies`, `storage`, `state save/load` |
| **Screenshots & PDFs** | Lossless PNG (`--annotate`, `get box`) + PDF | Chrome screenshots + `--annotate`, `pdf` |
| **Security boundaries** | Immutable origin/path/caps lock + content fencing | Session isolation |
| **Stored identities** | `~/.pyro/profiles` + `state save/load` | `state save/load` & Chrome profiles |
| **Headed mode** | Headless only | `--headed` (opens Chrome window) |

## `agent-browser`-compatible core workflow

Switch an existing `agent-browser` core workflow or script to Pyro without rewriting common commands (note: `pyro skills` is not a command; point agents at `SKILL.md`):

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
