# SaveSync-Server

[Français](README.md) · **English**

Self-hosted server for **SaveSync**. It receives the game saves sent by the
[SaveSync](https://github.com/Corrosive35/SaveSync) app, keeps their versions and restores them on a fresh install.
It runs in a Docker container (amd64 and arm64), with Unraid as the main target.

> **Status: version 0.1 in development.** The server works and is tested, but the Docker image is not published to a
> registry yet: build it yourself for now (see [Building the image](#building-the-image)). The SaveSync app cannot link
> to the server or send saves to it yet.

## Features

- **Deduplicated storage**: each file is stored once, however many versions or devices send it.
- **Complete, immutable versions** for each game, numbered by the server. If two devices send different
  playthroughs, neither is lost: the game is flagged "To check".
- **Automatic discovery**: the server announces itself on the local network, so the app finds it without typing an
  address.
- **Secure pairing**: each new device shows a 6-digit code to compare and approve in the web interface. The code is
  bound to the server certificate, which defeats a fake server on the network.
- **HTTPS out of the box**: a self-signed certificate is created on first start (or bring your own).
- **Web interface** (in French): status and disk usage, devices, games and versions (pin, download as ZIP), number of
  versions to keep.
- **Safeguards** against data loss (see below).

## Installing with Docker

### Unraid

1. Add the `unraid/savesync-server.xml` template (Docker > Add Container > Template, or a template repository).
2. Keep the **host** network (or pick **Custom: br0** with a fixed IP address): this is what lets the app find the
   server on its own. With the bridge network, you will have to type the address in the app.
3. Set two folders:
   - **Saves** (`/data`): an array share is fine (`/mnt/user/savesync`);
   - **Database** (`/db`): on the cache, using a `/mnt/cache/appdata/savesync` path (or `/mnt/<pool>/…`), **never**
     `/mnt/user/…`, where SQLite is unreliable.
4. Start the container, then open its log ("Logs") to read the **admin key**.

### Docker Compose

Copy [`docker-compose.example.yml`](docker-compose.example.yml) to `docker-compose.yml`, adjust the volume paths,
then:

```bash
docker compose up -d --build
docker compose logs savesync
```

Mounted folders must be writable by UID 99 / GID 100.

## First start

1. Read the **admin key** in the container log. It is shown again on every start until someone logs in.
2. Open the web interface: `https://<server address>:7420/`. The browser warns that the certificate is self-signed:
   this is expected.
3. Log in with the key.
4. To link a device, start SaveSync on it: its request shows up in the web interface with a code. Check that it
   matches the one on the device, then click **Autoriser** (Approve).

Lost key:

```bash
docker exec savesync /usr/local/bin/savesync-server reset-admin-key
```

## Safeguards

- The server **refuses to start** if `/data` (and the database folder, if elsewhere) is not a volume mounted from the
  host: otherwise everything would be lost when the container is updated.
- It rejects new uploads (HTTP 507) when less than `SAVESYNC_MIN_FREE_MB` is left on the data disk.
- The database is copied every day, if it changed, to `/data/backups`. The saves disk therefore holds everything
  needed to rebuild if the cache is lost.
- Nothing is written to disk while the server is idle: disks can spin down.

## Environment variables

| Variable | Default | Purpose |
|---|---|---|
| `SAVESYNC_DATA_DIR` | `/data` | Saves (`blobs/`), certificate (`tls/`), database copies (`backups/`) |
| `SAVESYNC_DB_PATH` | `<data>/savesync.sqlite` | SQLite database file (Unraid: `/db/savesync.sqlite`, on the cache) |
| `SAVESYNC_PORT` | `7420` | HTTPS port (API and web interface) |
| `SAVESYNC_BIND` | `0.0.0.0` | Listen address |
| `SAVESYNC_SERVER_NAME` | host name | Name shown by the app |
| `SAVESYNC_MDNS` | `true` | `_savesync._tcp` announcement on the local network |
| `SAVESYNC_ADVERTISE_URL` | — | Address announced instead of the detected one (e.g. `https://192.168.1.20:7420`) |
| `SAVESYNC_ADMIN_KEY` | — | Sets the admin key (at least 12 characters); otherwise it is generated and written to the log |
| `SAVESYNC_TLS_CERT`, `SAVESYNC_TLS_KEY` | — | PEM certificate and key to use instead of the self-signed certificate |
| `SAVESYNC_KEEP_LAST` | `20` | Versions kept per game on first start (afterwards: web interface setting) |
| `SAVESYNC_MIN_FREE_MB` | `1024` | Minimum free space on the data disk |
| `SAVESYNC_MAX_FILE_MB` | `16384` | Maximum size of an uploaded file |
| `SAVESYNC_GC_INTERVAL_HOURS` | `24` | Interval of the cleanup and database copy |
| `SAVESYNC_GC_GRACE_HOURS` | `24` | Minimum age of an unused file before it is deleted |
| `SAVESYNC_ALLOW_UNMOUNTED` | `false` | Accepts unmounted folders (development outside a container) |
| `SAVESYNC_LOG` | `info` | Log level: `warn`, `info` or `debug` |

Binary commands: `savesync-server [healthcheck | reset-admin-key | version]`.

## Building the image

```bash
docker buildx build --platform linux/amd64,linux/arm64 -t savesync-server .
```

Static (musl) binary in an empty image, running as `99:100`, with a built-in health check.

## Storage

- Each saved file is stored under its SHA-256 hash (`/data/blobs/ab/cd/<sha256>`), zstd-compressed and never
  modified: 100 versions of a save that changes little cost barely more than one.
- Safe writes: temporary file, hash checked while receiving, flushed to disk, then renamed. A crash never leaves a
  damaged file visible; leftovers are removed on the next start.
- The file list of each version is also stored in `/data/blobs`: the SQLite database is only an index. To check a
  file without SaveSync: `zstd -dc <file> | sha256sum`.
- Retention: the last N versions of each game (20 by default), plus the current version and pinned versions, which
  are never deleted.

## Development

The repository holds two Rust crates:

| Crate | Purpose |
|---|---|
| `crates/savesync-core` | Format shared with the app: game keys, portable paths, hashes, versions, pairing, API objects |
| `crates/savesync-server` | The server (axum, SQLite, rustls, mDNS) and its web interface (`web/`) |

The app uses `savesync-core` through a relative path: clone both repositories side by side.

```
projects/
├── SaveSync/
└── SaveSync-Server/
```

Recent stable Rust:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Run the server outside a container:

```bash
SAVESYNC_DATA_DIR=./data SAVESYNC_ALLOW_UNMOUNTED=1 cargo run -p savesync-server
```

Releasing: push a `vX.Y.Z` tag matching the version in `Cargo.toml`. The amd64 + arm64 image is then built and
published to `ghcr.io/corrosive35/savesync-server` (`X.Y.Z`, `X.Y` and `latest`).
