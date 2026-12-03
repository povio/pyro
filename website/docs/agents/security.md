# Security & Stored Identities

Both the native agent CLI (`pyro`) and `pyro mcp` enforce the same defense-in-depth boundaries so an agent cannot wander off allowed domains, exfiltrate local files, or overwrite credentials.

## Immutable session security lock

In the CLI, security flags are locked when the session daemon starts (from CLI flags or `PYRO_*` environment variables). Any subsequent command that tries to widen or alter them fails immediately with exit code `2`:

```sh
pyro --session work \
  --allowed-origins "https://app.example.com,*.example.com" \
  --blocked-origins "https://admin.example.com" \
  --output-dir ./captures \
  --file-roots ./uploads \
  --caps -evaluate \
  --fence \
  open https://app.example.com
```

| Policy | CLI flag / env | What it enforces |
| --- | --- | --- |
| **Origin allowlist** | `--allowed-origins` / `PYRO_ALLOWED_ORIGINS` | Aborts all navigations and subresource requests outside the listed origins. |
| **Origin blocklist** | `--blocked-origins` / `PYRO_BLOCKED_ORIGINS` | Blocks matching origins (takes precedence over allowlist). |
| **Output confinement** | `--output-dir` / `PYRO_OUTPUT_DIR` | Confines `screenshot`, `pdf`, and `state save` writes; rejects `..`, absolute paths, and escaping symlinks. |
| **Upload confinement** | `--file-roots` / `PYRO_FILE_ROOTS` | Restricts which directories `upload` / `browser_file_upload` may read from. |
| **Capability groups** | `--caps` / `PYRO_CAPS` | Enable/disable groups (`core`, `tabs`, `evaluate`, `files`, `profiles`, `network`, e.g. `-evaluate,-files`). |
| **Isolated mode** | `--isolated` / `PYRO_ISOLATED=1` | Prevents writing to `~/.pyro/profiles` while still allowing read-only `--profile` loading. |
| **Untrusted content fencing** | `--fence` / `PYRO_FENCE=1` | Wraps page-derived text in a random-nonce fence the page cannot close (always on in `pyro mcp`). |

## Stored identities {#stored-identities}

A human signs in once; the agent loads the saved identity without ever seeing passwords or magic links:

```sh
pyro profile login sandbox --url https://sandbox.example.com/app
# Paste the sign-in link from email (hidden input), then press Enter.
```

The session is stored owner-only (`0600`) in `~/.pyro/profiles/<name>.json` (Playwright `storageState` format) alongside optional `<name>.identity.json` (viewport, `deviceScaleFactor`, `userAgent`, `proxy`, `locale`, `timezoneId`).

Use it from either the CLI or MCP:

```sh
# Native CLI
pyro --session app --profile sandbox open https://sandbox.example.com/app

# MCP server
pyro mcp --profile sandbox
```

Manage stored identities from the terminal:

```sh
pyro profile list
pyro profile show sandbox
pyro profile delete sandbox [--all]
```
