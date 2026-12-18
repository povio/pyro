# AI agents: CLI, MCP and tool calling

Drive Pyro from an LLM via `@eN` accessibility refs using the stateful agent CLI, `pyro mcp`, or `@povio/pyro/agent`.

```sh
pyro open https://example.com && pyro snapshot -i && pyro click @e1 && pyro get text
```

| Interface | Transport & use | Docs |
| --- | --- | --- |
| `pyro` / `pyro-agent-browser` | Rust CLI + session daemon; zero MCP tax (shell/coding agents) | `node_modules/@povio/pyro/SKILL.md` |
| `pyro mcp` | MCP server (`stdio`/HTTP), 24 tools (Claude Code, Cursor, Codex, VS Code) | `node_modules/@povio/pyro/AGENTS.md` |
| `@povio/pyro/agent` | TypeScript tool-calling SDK (custom LLM loops) | [Tool calling](#tool-calling-from-your-own-loop) |

Switch existing `agent-browser` workflows via `npx @povio/pyro-agent-browser` or `alias agent-browser=pyro`. For agents writing tests, see [Writing tests with AI agents](/e2e/ai-agents).

## The stateful agent CLI

Commands share an auto-started per-session daemon (`-s/--session <name>` or `$PYRO_SESSION`) with native quiet/idle settling:

```sh
pyro [global-options] <command>
  open, goto <url>              navigate in current tab (back to go back)
  snapshot [-i|-c|-d|-s]        accessibility tree with @eN refs (-i interactive)
  diff snapshot                 diff current tree against previous snapshot
  click / dblclick / hover      pointer actions on @eN (--double, --button)
  drag <src> <dst>              drag from source ref or selector to target
  fill, type <ref> <text>       input text (--submit, --slowly)
  press <key> / select          key chords and dropdown selection
  find <locator>                role|text|label|placeholder|testid|first|last|nth
  frame <sel|main>              switch into iframe or back to main frame
  batch                         run piped JSON or line commands in one round trip
  wait <ms|--text|--text-gone>  wait for duration or text condition
  get text|url|title|box        read text, URL, title, or CSS+device bounding boxes
  screenshot [path]             capture PNG/JPEG (--full, --clip, --element, --scale, --device-scale-factor, --annotate, --jpeg)
  pdf [path]                    render page to PDF
  tab / dialog / upload         manage tabs, JS dialogs (accept|dismiss), uploads
  resize <w> <h> [--dpr N]      set viewport size and device pixel ratio
  console [--errors] / network  inspect console logs or network requests/routes
  cookies / storage / js        inspect state or evaluate JS (--ref)
  state save|load               export or restore storageState JSON
  profile list|load|save|delete manage ~/.pyro/profiles
  sessions / close [--all]      list or stop session daemons
```

Global flags (`--json`, `--snapshot`, `--no-snapshot`, `--profile`, `--fork`, `--ws`, `--viewport`, `--allowed-origins`, `--blocked-origins`, `--output-dir`, `--file-roots`, `--caps`, `--isolated`, `--fence`, `--idle-timeout`) lock immutably at daemon start. Run `pyro open --help` for details.

## The MCP server

```sh
claude mcp add pyro -- npx -y @povio/pyro mcp
```

Generic JSON (`{ "mcpServers": { "pyro": { "command": "npx", "args": ["-y", "@povio/pyro", "mcp"] } } }`) works in Claude Desktop/Cursor/Windsurf; VS Code uses `"servers"` with `"type": "stdio"`; Codex uses `[mcp_servers.pyro]` in `~/.codex/config.toml`. Runs on Node 22+ or Bun (`bunx @povio/pyro mcp`).

```sh
pyro mcp [options]
  --ws <url>                    connect to running pyro serve ($PYRO_WS)
  --fork                        launch pyro serve with --fork
  --viewport <w>x<h>            new-tab CSS viewport (default 1280x720)
  --device-scale-factor <n>     device pixel ratio 0.5–8 (default 1)
  --user-agent <str>            default User-Agent for new contexts
  --proxy <url>                 HTTP proxy (http://[user:pass@]host:port)
  --timeout-action <ms>         action timeout (default 5000)
  --timeout-navigation <ms>     navigation timeout (default 60000)
  --profile-dir <dir>           profile directory (default ~/.pyro/profiles)
  --profile <name>              start with a stored identity
  --isolated                    read-only mode (no profile writes)
  --allowed-origins <list>      comma-separated allowed origins (wildcards ok)
  --blocked-origins <list>      comma-separated blocked origins
  --output-dir <dir>            output write dir (<tmp>/pyro-mcp-output-<uid>)
  --file-roots <list>           allowed directories for uploads and file: reads
  --caps <list>                 tool groups: core, tabs, evaluate, files, profiles
  --no-snapshot-after-action    skip automatic post-action snapshots
  --port <n>                    serve Streamable HTTP on /mcp (Mcp-Session-Id)
  --host <addr>                 HTTP bind host (default 127.0.0.1)
  --allowed-http-origins <list> allowed Origin headers for HTTP transport
```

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
