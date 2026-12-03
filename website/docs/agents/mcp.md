# MCP Server (`pyro mcp`)

`pyro mcp` exposes Pyro over the Model Context Protocol (`stdio` or Streamable HTTP) with 24 browser tools whose names and parameters match Playwright MCP, plus Pyro's own `browser_get_text`, `browser_get_bounding_box`, and `browser_profiles`.

## Client setup

Claude Code:

```sh
claude mcp add pyro -- npx -y @povio/pyro mcp
```

Claude Desktop, Cursor, Windsurf and other clients with a JSON configuration:

```json
{ "mcpServers": { "pyro": { "command": "npx", "args": ["-y", "@povio/pyro", "mcp"] } } }
```

VS Code (`.vscode/mcp.json`):

```json
{ "servers": { "pyro": { "type": "stdio", "command": "npx", "args": ["-y", "@povio/pyro", "mcp"] } } }
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.pyro]
command = "npx"
args = ["-y", "@povio/pyro", "mcp"]
```

`bunx @povio/pyro mcp` works as well. The server runs under Node 22+ and Bun. The browser starts on the first tool call and exits with the server.

## Flags

| Flag | Meaning |
| --- | --- |
| `--ws <url>` | Use a running `pyro serve` (`ws://...` or `http://host:port`). Default: `$PYRO_WS`, else a browser is launched. |
| `--fork` | Launch `pyro serve --fork`. |
| `--viewport <w>x<h>` | Viewport of new tabs in CSS pixels. Default `1280x720`. |
| `--device-scale-factor <n>` | Device pixels per CSS pixel, `0.5` to `8`. Default `1`. |
| `--user-agent <string>` | User agent of new contexts. |
| `--proxy <url>` | Proxy of new contexts: `http://[user:pass@]host:port`. |
| `--timeout-action <ms>` | Action wait timeout. Default `5000`. |
| `--timeout-navigation <ms>` | Navigation timeout. Default `60000`. |
| `--profile-dir <dir>` | Stored identities directory. Default `~/.pyro/profiles`. |
| `--profile <name>` | Start in that [stored identity](/agents/security#stored-identities). |
| `--isolated` | Write nothing to the profile directory. |
| `--allowed-origins <list>` | Allowed origins (comma-separated: `https://app.example.com`, `*.example.com`). |
| `--blocked-origins <list>` | Blocked origins. |
| `--output-dir <dir>` | Confines screenshots, PDFs and downloads. |
| `--file-roots <list>` | Directories `browser_file_upload` may read from. |
| `--caps <list>` | Tool groups: `core`, `tabs`, `evaluate`, `files`, `profiles` (e.g. `-evaluate,-files`). |
| `--no-snapshot-after-action` | Actions return no snapshot; the agent calls `browser_snapshot`. |
| `--port <port>` | Serve Streamable HTTP at `http://<host>:<port>/mcp` instead of stdio. |
| `--host <host>` | HTTP bind address. Default `127.0.0.1`. |

## Tools

Playwright MCP compatible:

`browser_navigate`, `browser_navigate_back`, `browser_snapshot`, `browser_click`, `browser_type`, `browser_fill_form`, `browser_select_option`, `browser_hover`, `browser_drag`, `browser_press_key`, `browser_wait_for`, `browser_handle_dialog`, `browser_file_upload`, `browser_tabs`, `browser_evaluate`, `browser_take_screenshot`, `browser_pdf_save`, `browser_console_messages`, `browser_network_requests`, `browser_resize`, `browser_close`.

Pyro extensions:

| Tool | What it does |
| --- | --- |
| `browser_get_text` | Visible page text — cheapest way to read an article or list. |
| `browser_get_bounding_box` | Element boxes in CSS and device pixels for cropped captures. |
| `browser_profiles` | [Stored identities](/agents/security#stored-identities): `list`, `save`, `load`, `delete`. |
