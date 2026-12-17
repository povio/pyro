# Running as a service

Run `pyro serve` as a long-lived daemon instead of spawning a browser per script.

```sh
pyro serve --host 127.0.0.1 --port 9222 --cdp-max-connections 32
```

## Server flags

| Flag | Default | Description |
| --- | --- | --- |
| `--host <HOST>` | `127.0.0.1` | Bind address (`0.0.0.0` exposes all interfaces; see [Securing it](#securing-it)). |
| `--port <INT>` | `9222` | Listening port. |
| `--advertise-host <HOST>` | `--host` | IP written to `webSocketDebuggerUrl` in `/json/version` (must be an IP or `localhost`). |
| `--cdp-max-connections <INT>` | `16` | Max concurrent connections (or concurrent forked pages under `--fork`); excess wait in backlog. |
| `--cdp-max-message-size <INT>` | `67108864` | Max WebSocket message bytes (64 MiB). |
| `--cdp-max-http-message-size <INT>` | `1048576` | Max HTTP discovery request bytes. |
| `--log-level <LEVEL>` | `info` | `debug`, `info`, `warn`, `error`, or `fatal`. |
| `--parent-pid <PID>` | — | Exit when parent exits (used by `launch()`). |

Also supports `--proxy`, `--proxy-bypass`, `--local-storage` (`PYRO_LOCAL_STORAGE`), `--fork` (`PYRO_FORK=1`), `--prepare` (`PYRO_PREPARE`), `--hyphen-digit-breaks` (`PYRO_HYPHEN_DIGIT_BREAKS`), and `--render-prewarm` (`--experimental-features` and `--load-resources` are no-op compatibility flags; see [serve options](/reference/serve) and [Environment variables](/reference/env)). Stops cleanly on `SIGTERM`/`SIGINT`.

## Binary and system requirements

`@povio/pyro` bundles binaries under `node_modules/@povio/pyro/native/<platform>/` (`linux-x64`, `linux-arm64` with `lib/` ICU—keep `pyro` and `lib/` together; `darwin-arm64`, `darwin-x64`). Linux requires `glibc` 2.39+ (e.g. Ubuntu 24.04), `libstdc++6`, `libatomic1`, and fonts (fontconfig and Mozilla root CAs are built in; no GPU or display server needed).

## systemd (Ubuntu 24.04)

```sh
sudo apt-get install -y nodejs npm libatomic1 fonts-dejavu-core fonts-liberation
sudo mkdir -p /opt/pyro && cd /opt/pyro && sudo npm install --omit=dev @povio/pyro@X.Y.Z
sudo useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin pyro
```

`/etc/systemd/system/pyro.service`:

```ini
[Unit]
Description=Pyro headless browser (CDP)
After=network-online.target
Wants=network-online.target

[Service]
User=pyro
Group=pyro
ExecStart=/opt/pyro/node_modules/@povio/pyro/native/linux-x64/pyro \
  serve --host 127.0.0.1 --port 9222 --cdp-max-connections 32 --log-level info
Restart=always
RestartSec=2
MemoryMax=4G
TasksMax=4096
LimitNOFILE=65536
Environment=TZ=UTC
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=yes
ProtectKernelTunables=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
StateDirectory=pyro
# Do not set MemoryDenyWriteExecute=yes: JavaScriptCore JIT requires RWX memory.

[Install]
WantedBy=multi-user.target
```

Enable with `sudo systemctl daemon-reload && sudo systemctl enable --now pyro`. Clients must reconnect and re-register fork profiles after a restart; `TZ` sets the default page timezone.

## Docker

```dockerfile
FROM oven/bun:1 AS fetch
WORKDIR /pkg
RUN bun add @povio/pyro@X.Y.Z
RUN cp -r "node_modules/@povio/pyro/native/linux-$(uname -m | sed 's/x86_64/x64/;s/aarch64/arm64/')" /pyro

FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends libatomic1 fonts-dejavu-core fonts-liberation curl \
 && rm -rf /var/lib/apt/lists/*
COPY --from=fetch /pyro /opt/pyro
RUN useradd --system --uid 10001 --home-dir /nonexistent --shell /usr/sbin/nologin pyro
USER pyro
EXPOSE 9222
HEALTHCHECK --interval=30s --timeout=5s --retries=3 CMD curl -fsS --max-time 4 http://127.0.0.1:9222/json/version > /dev/null || exit 1
ENTRYPOINT ["/opt/pyro/pyro", "serve", "--host", "0.0.0.0", "--port", "9222"]
```

```sh
docker run -d --name pyro --restart unless-stopped -p 127.0.0.1:9222:9222 --memory 4g \
  pyro --advertise-host 127.0.0.1 --cdp-max-connections 32
```

**Container `Host` header**: `pyro serve` rejects non-IP/`localhost` `Host` headers with `403`. In Docker Compose or Kubernetes, connect via resolved IP (`ws://<ip>:9222/`), share a pod/network namespace on `127.0.0.1`, or rewrite `Host` in a proxy—and set `--advertise-host` to a reachable IP.

## Health checks and logging

`curl -fsS --max-time 4 http://127.0.0.1:9222/json/version` verifies the listener is accepting (note: it queues if `--cdp-max-connections` is saturated and does not boot a JS engine; connect and call `page.setContent()` for a deep check). Server startup/template errors log to stderr (`--log-level warn` quiets startup lines); collect page console/request errors in your client.

## Securing it

CDP has **no authentication**—anyone reaching the port can read every context's cookies and reach internal/metadata URLs (`169.254.169.254`):

- Bind to `127.0.0.1` or a private interface behind a firewall/VPN/SSH tunnel (`ssh -N -L 9222:127.0.0.1:9222 user@host`).
- Run one server per trust boundary as an unprivileged user, and restrict egress via firewall or `--proxy`.

## License

Pyro is licensed under **AGPL-3.0-only** (a Lightpanda derivative; `LICENSE` and `NOTICE` included). Commercial use is permitted; if you **modify** Pyro and expose it over a network, AGPL section 13 requires offering source code to users. External scripts communicating over CDP are separate programs.
