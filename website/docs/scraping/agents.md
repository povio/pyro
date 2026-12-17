# AI agents: CLI, MCP and tool calling

Drive Pyro from an LLM via `@eN` accessibility refs using the stateful agent CLI, `pyro mcp`, or `@povio/pyro/agent`.

```sh
pyro open https://example.com && pyro snapshot -i && pyro click @e1 && pyro get text
```

| Interface | Transport & footprint | Best for | Docs |
| --- | --- | --- | --- |
| `pyro` / `pyro-agent-browser` | Rust CLI + per-session daemon (zero MCP schema tax, `agent-browser` compatible) | Shell/coding agents | `node_modules/@povio/pyro/SKILL.md` |
| `pyro mcp` | MCP server (`stdio` or Streamable HTTP), 24 tools, auto-fenced | Claude Code, Cursor, Codex, VS Code | `node_modules/@povio/pyro/AGENTS.md` |
| `@povio/pyro/agent` | TypeScript tool-calling SDK | Custom LLM loops | [Tool calling](#tool-calling-from-your-own-loop) |

Switch existing `agent-browser` workflows via `npx @povio/pyro-agent-browser` or `alias agent-browser=pyro`. For agents writing tests, see [Writing tests with AI agents](/e2e/ai-agents).

## The stateful agent CLI

Commands share an auto-started per-session daemon (`-s/--session <name>` or `$PYRO_SESSION`) with native quiet/idle settling:

| Command | Action |
| --- | --- |
| `open, goto <url>` / `back` | Navigate in current tab or go back |
| `snapshot [-i\|-c\|-d\|-s]` / `diff snapshot` | Accessibility tree with `@eN` refs (`-i` interactive only) or diff |
| `click` / `dblclick` / `hover` / `drag` | Pointer actions by `@eN` or `eN` (`--double`, `--button`) |
| `fill, type <ref> <text>` / `press <key>` / `select` | Input (`--submit`, `--slowly`), key chords, dropdowns |
| `find <locator>` / `frame <sel\|main>` | Semantic locators (`role\|text\|label\|placeholder\|testid\|first\|last\|nth`) & iframes |
| `batch` | Execute piped JSON/line commands in one round trip |
| `wait <ms> \| --text \| --text-gone` | Wait for time or text |
| `get text [ref] \| url \| title \| box <ref...>` | Read text, URL, title, or CSS+device bounding boxes |
| `screenshot [path]` / `pdf [path]` | Capture (`--full`, `--clip`, `--element`, `--scale`, `--device-scale-factor`, `--annotate`, `--jpeg`) or PDF |
| `tab` / `dialog` / `upload` / `resize` | Manage tabs, JS dialogs (`accept\|dismiss`), file uploads, viewport (`--dpr`) |
| `console [--errors]` / `network` / `cookies` / `storage` / `js` | Inspect logs, requests/routes, state, or evaluate JS (`--ref`) |
| `state save\|load` / `profile list\|load\|save\|delete` | Save/load `storageState` or `~/.pyro/profiles` |
| `sessions` / `close [--all]` | List or stop session daemons |

Global flags (`--json`, `--snapshot`, `--no-snapshot`, `--profile`, `--fork`, `--ws`, `--viewport`, `--allowed-origins`, `--blocked-origins`, `--output-dir`, `--file-roots`, `--caps`, `--isolated`, `--fence`, `--idle-timeout`) lock immutably at daemon start. Run `pyro open --help` for details.

## The MCP server

```sh
claude mcp add pyro -- npx -y @povio/pyro mcp
```

Generic JSON (`{ "mcpServers": { "pyro": { "command": "npx", "args": ["-y", "@povio/pyro", "mcp"] } } }`) works in Claude Desktop/Cursor/Windsurf; VS Code uses `"servers"` with `"type": "stdio"`; Codex uses `[mcp_servers.pyro]` in `~/.codex/config.toml`. Runs on Node 22+ or Bun (`bunx @povio/pyro mcp`).

| Flag | Description |
| --- | --- |
| `--ws <url>` / `--fork` | Connect to `pyro serve` (`$PYRO_WS`) or launch with `--fork` |
| `--viewport <w>x<h>` / `--device-scale-factor <n>` | New-tab CSS viewport (default `1280x720`) and DPR (`0.5–8`, default `1`) |
| `--user-agent <str>` / `--proxy <url>` | Default UA and HTTP proxy (`http://[user:pass@]host:port`) |
| `--timeout-action` / `--timeout-navigation` | Action (`5000` ms) and navigation (`60000` ms) timeouts |
| `--profile-dir` / `--profile` / `--isolated` | Profile directory (`~/.pyro/profiles`), initial identity, or read-only mode |
| `--allowed-origins` / `--blocked-origins` | Comma-separated origin allow/block lists (wildcards supported) |
| `--output-dir` / `--file-roots` | Output write dir (`<tmp>/pyro-mcp-output-<uid>`) and allowed upload/`file:` dirs |
| `--caps <list>` / `--no-snapshot-after-action` | Filter tool groups (`core`, `tabs`, `evaluate`, `files`, `profiles`) or skip post-action snapshots |
| `--port` / `--host` / `--allowed-http-origins` | Enable Streamable HTTP (`http://<host>:<port>/mcp`, `Mcp-Session-Id`) instead of stdio |

**Tools**: Playwright-compatible (`browser_navigate`, `browser_navigate_back`, `browser_snapshot`, `browser_click`, `browser_type`, `browser_fill_form`, `browser_select_option`, `browser_hover`, `browser_drag`, `browser_press_key`, `browser_wait_for`, `browser_handle_dialog`, `browser_file_upload`, `browser_tabs`, `browser_evaluate`, `browser_take_screenshot`, `browser_pdf_save`, `browser_console_messages`, `browser_network_requests`, `browser_resize`, `browser_close`) plus `browser_get_text`, `browser_get_bounding_box`, and `browser_profiles`.

## Tool calling from your own loop

```ts
import Anthropic from '@anthropic-ai/sdk';
import { INSTRUCTIONS, createBrowserTools, toAnthropicContent, toAnthropicTools } from '@povio/pyro/agent';

const browser = createBrowserTools({ allowedOrigins: ['https://shop.example.com'] });
const tools = toAnthropicTools(browser.tools, { strict: true });
// In your tool loop: const r = await browser.execute(call.name, call.input);
// Return toAnthropicContent(r.content) with is_error: r.isError; call await browser.close() when done.
```

Exports: `createBrowserTools(opts)`, `execute(name, input, { signal })` (validates schema, returns `{ content, isError }`), `tools`, `toAnthropicTools(tools, { strict })`, `toOpenAITools(tools)`, `toAnthropicContent()`, `toolResultText()`, `INSTRUCTIONS`. Options mirror `pyro mcp` flags (`wsEndpoint`, `fork`, `bin`, `args`, `viewport`, `deviceScaleFactor`, `userAgent`, `proxy`, `contextOptions`, `profileDir`, `profile`, `isolated`, `allowedOrigins`, `blockedOrigins`, `outputDir`, `fileRoots`, `caps`, `snapshotAfterAction`, `actionTimeout`, `navigationTimeout`, `maxSnapshotChars` default `100000`).

## Screen capture

`browser_take_screenshot` writes lossless device-pixel PNGs (`scale: "css"` for CSS pixels) into `--output-dir`, supporting `clip` (CSS px), `element` (`ref`), and `includeImage: false` to avoid returning base64 previews. Images exceeding `2576` px / `4784` tokens return a preview; full pages over `16384` px return suggested clip tiles.

## Stored identities {#stored-identities}

Identities live in `~/.pyro/profiles` as `<name>.json` (`storageState`, mode `600`) and optional `<name>.identity.json` (settings). A human signs in—never the agent—by pasting a magic link or sign-in URL:

```sh
pyro profile login sandbox --url https://sandbox.example.com/app
pyro profile list | pyro profile show sandbox | pyro profile delete sandbox [--all] [--json]
```

`pyro profile login` reads the link without echo (or via stdin) and supports `--url`, `--identity`, `--wait-for-url`, `--wait-for-selector`, `--timeout` (`60000`), `--ws`, and `--profile-dir`. Note: these are disk files, not SDK pre-booted `pyro.profile()` snapshots ([Profiles](/guide/profiles)).

## Security

- Untrusted page text is fenced in MCP/`@povio/pyro/agent` (opt-in `--fence` on CLI).
- `--allowed-origins` / `--blocked-origins` filter HTTP requests (WebSockets are not filtered); `javascript:` URLs are blocked.
- File writes are jailed to `--output-dir`; uploads/`file:` reads are jailed to `--file-roots`; `--caps -evaluate,-files,-profiles` disables risky groups.
- Profile files are owner-only and secrets are never exposed to the model. Streamable HTTP binds `127.0.0.1` with `Host`/`Origin` validation. See [CLI reference](/reference/cli#pyro-mcp).
