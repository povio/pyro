# Platforms and limits

Pyro's browser runs on macOS, Linux, and Windows x64 (final releases), while the client SDK runs anywhere Node 22+ or Bun runs and can drive a remote browser.

```sh
bunx pyro version   # verify bundled binary and fork capability (fork: true | false)
```

## Supported platforms

| Platform | Browser | Fork mode | JavaScriptCore | Release CI runner |
| --- | --- | --- | --- | --- |
| macOS 14+, Apple silicon | Bundled | Yes | Patched, linked | Self-hosted Apple silicon |
| macOS 14+, Intel | Bundled | No | macOS system framework | `macos-15-intel` |
| Linux x64, glibc 2.39+ | Bundled | Yes | Patched, linked (+ `lib/` ICU) | `ubuntu-24.04` |
| Linux arm64, glibc 2.39+ | Bundled | Yes | Patched, linked (+ `lib/` ICU) | `ubuntu-24.04-arm` |
| Windows x64 | Bundled (final releases) | Emulated | Patched, bundled DLLs | `windows-latest` |
| Older Linux / Alpine (musl) | None | — | — | Client only (remote browser) |

`glibc 2.39+` (`ldd --version`) corresponds to Ubuntu 24.04, Debian 13 (`trixie`), or Fedora 40+ (excluding `node:22` / `node:22-bookworm` with glibc 2.36 and `ubuntu:22.04` with glibc 2.35). An unpacked Linux install is ~168 MB (~131 MB binary + ICU `lib/`). The client needs Node 22+ or Bun; `pyro run` and `pyro e2e` require Bun on `PATH`.

- **Intel Macs:** Use macOS's system JavaScriptCore — `--fork` errors (`pyro e2e` falls back to thread mode), import maps warn and are ignored, and `page.coverage` is unavailable. Use [profiles](/guide/profiles) with multiple connections instead.

## The JIT entitlement on macOS

macOS requires `com.apple.security.cs.allow-jit` for JavaScriptCore to JIT-compile (without it, scripts run slowly in the interpreter). Bundled binaries ship ad-hoc signed with it; copy `native/<platform>/` intact (Linux needs `lib/`), and avoid stripping or re-signing. Inspect or restore:

```sh
codesign -d --entitlements - path/to/pyro

cat > jit.entitlements <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>
EOF
codesign -f -s - --entitlements jit.entitlements path/to/pyro
```

## Windows

Final releases (`0.0.50`+) bundle `win32-x64` with patched JavaScriptCore and **thread-mode fork emulation** (`setup`, `base`, and shared named profiles work on separate threads without OS copy-on-write). For POSIX `fork()` or RCs without a Windows binary, run `pyro serve` on macOS/Linux/WSL 2 (glibc 2.39+) and connect via `Pyro.connect('ws://pyro-host:9222/')` or `PYRO_WS` (keep on a trusted network — no auth; `--static` and upload paths resolve on the browser host).

## Docker and Linux

Use `ubuntu:24.04`, `debian:trixie`, or `node:22-trixie` (not `node:22-bookworm`, `ubuntu:22.04`, or Alpine/musl; no Linux benchmarks published yet). JavaScriptCore and fontconfig are linked in (`libfontconfig1` required for `<= 0.0.50-rc.17`), plus fonts for screenshots/PDFs:

```dockerfile
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
  ca-certificates curl unzip fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://bun.sh/install | bash
ENV PATH=/root/.bun/bin:$PATH
WORKDIR /app
COPY package.json bun.lock ./
RUN bun install --frozen-lockfile
COPY . .
CMD ["bunx", "pyro", "serve", "--host", "0.0.0.0", "--port", "9222"]
```

## Limits

| Limit | Default | Override |
| --- | --- | --- |
| Concurrent CDP connections | `16` (extra wait in backlog) | `--cdp-max-connections` |
| CDP WebSocket / HTTP message size | `64 MiB` / `1 MiB` | `--cdp-max-message-size` / `--cdp-max-http-message-size` |
| `Pyro.run` step / max timeout | `5 s` / `600 s` | `page.run(steps, { timeout })` or step `{ timeout }` |
| Steps per `Pyro.run` | `10,000` | — |
| Action settle timeout | `1 s` (continues after) | `{ settle: false }` |
| Pages per profile pool / fork spares | `1`–`8` / `2` | `pool` / `PYRO_FORK_SPARES` |

See [Web platform support](/reference/web-platform) for API coverage (WebGL, WebGPU, WebRTC, and `SharedWorker` are absent).
