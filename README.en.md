# SaveSync-Server

[Français](README.md) · **English**

Self-hosted server for **SaveSync**. It receives the game saves sent by the
[SaveSync](https://github.com/Corrosive35/SaveSync) app, keeps their versions and restores them on a fresh install.
It runs in a Docker container (amd64 and arm64), with Unraid as the main target.

> **Status: version 0.1.0 released; 0.3.0-beta.1 test pre-release** (sync between devices, shared save locations, trash,
> full web interface, Windows registry, invitations). Image: `ghcr.io/corrosive35/savesync-server` (amd64, arm64):
> `latest` for the stable version, `beta` or `0.3.0-beta.1` for the pre-release, with the
> [SaveSync](https://github.com/Corrosive35/SaveSync) app of the same version.
> This page describes the main branch, which prepares V1: the trash, full history, notifications, integrity check
> and export are not in the published image yet.

## Features

- **Deduplicated storage**: each file is stored once, however many versions or devices send it.
- **Complete, immutable versions** for each game, numbered by the server. If two devices send different
  playthroughs, neither is lost: the game is flagged "To check".
- **Automatic discovery**: the server announces itself on the local network, so the app finds it without typing an
  address.
- **Secure pairing**: each new device shows a 6-digit code to compare and approve in the web interface. The code is
  bound to the server certificate, which defeats a fake server on the network.
- **Invitation**: "Inviter un appareil" (Invite a device) in the web interface gives a 10-character code, easy to type
  with a gamepad, and a `savesync://` link to paste or open. The device is linked without any further approval. The
  invitation works once, expires after 24 hours and can be revoked at any time; the server only keeps a hash of it,
  limits attempts and logs each use. The code is bound to the certificate: typed into a fake server, it is useless to
  it.
- **HTTPS out of the box**: a self-signed certificate is created on first start (or bring your own).
- **Tiered retention**: the last 20 versions of each game, plus one per day over 7 days and one per week over 8 weeks
  (adjustable). The current version, pinned versions and both playthroughs of a game "To check" are never deleted.
  The last ten set-asides of each device (files found before a restore) are kept for a year, whatever this
  setting.
- **Append-only devices**: a linked device uploads versions, pins and labels them, but cannot delete anything. Only
  the web interface deletes, and everything first goes to a **30-day trash**, restorable. Ransomware on a PC
  therefore cannot wipe the history.
- **Web interface** (in French): status and disk usage, devices, history of each game, **differences between two
  versions** (added, modified, removed files), ZIP download, rename a game, **merge** two games (a non-Steam game seen
  under two names), trash, action log, settings.
- **Shared save locations**: the save folders found by one device are stored per game on the server and offered to
  the other devices, which then compare the same files. The server refuses locations that are too broad or
  sensitive (hidden files of the home folder, autostart, SSH keys, browser profiles, programs). The game page lists
  them; you can remove one. When you remove a device, the locations that only it had confirmed go back to "to
  confirm".
- **Live events** (`/api/v1/events`): the web interface and the apps learn about a new version or a new device without
  polling the server.
- **Notifications** through ntfy, Discord or Gotify: two different playthroughs, disk almost full, device silent for a
  long time, damaged file. "Send a test" button.
- **Scheduled integrity check** (weekly by default): every file is read back and its hash verified.
- **Export**: a ZIP readable without SaveSync (latest version of each game, in folders) and a full archive to move to
  another server.
- **Windows registry**: for games that keep their progress there, the app sends each key as a `.reg` file
  (`winRegistry` folder of the ZIP), readable and importable by the Windows Registry Editor. The server only accepts
  keys under `HKEY_CURRENT_USER\Software` and refuses keys that start programs or configure Windows. It announces this
  support: an app only sends registry keys to a server that offers it.
- **Resumable uploads**: a large file (32 MB and more) is sent in chunks. After a Wi-Fi drop, sleep mode or an app
  restart, the upload resumes where it stopped. The file is only kept once complete and its hash verified; an upload
  abandoned for 24 hours is deleted.
- **Action log**: logins, approved or removed devices, deletions, restores, settings.
- **Prometheus metrics** (`/metrics`), off by default.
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
docker compose up -d
docker compose logs savesync
```

Mounted folders must be writable by UID 99 / GID 100.

### Verifying the image

Images published after 0.2.0-beta.2 are signed keylessly with [cosign](https://docs.sigstore.dev/): the signature
proves they were built by this repository's release workflow from a version tag. To check it (cosign 3.1 or later;
replace `latest` with the tag you use):

```bash
cosign verify ghcr.io/corrosive35/savesync-server:latest \
  --certificate-identity-regexp '^https://github\.com/Corrosive35/SaveSync-Server/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

## First start

1. Read the **admin key** in the container log. It is shown again on every start until someone logs in.
2. Open the web interface: `https://<server address>:7420/`. The browser warns that the certificate is self-signed:
   this is expected.
3. Log in with the key.
4. To link a device, start SaveSync on it: its request shows up in the web interface with a code. Check that it
   matches the one on the device, then click **Autoriser** (Approve). Or click **Inviter un appareil** (Invite a
   device) and, in SaveSync, choose "J'ai une invitation" (I have an invitation): type the code (server on the same
   network) or paste the link.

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
- Nothing is written to disk while the server is idle: disks can spin down. An app connected to the event stream writes
  nothing either.
- A deletion made in the web interface goes through the trash (30 days). A device can neither delete a version, nor
  reduce retention, nor unpin a version pinned by someone else. A removed device loses its event stream at once.
- Notification addresses and tokens are stored in clear in the database (and therefore in its copies in
  `/data/backups`): protect access to `/data` as you would the saves themselves.
- The integrity check moves a damaged file aside (`/data/quarantine`) and removes it from the index: the next upload
  from a device that still has it replaces it. The result is shown in the web interface and sent as a notification.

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
| `SAVESYNC_MAX_FILE_MB` | `16384` | Maximum size of an uploaded file (in one piece or in chunks) |
| `SAVESYNC_GC_INTERVAL_HOURS` | `24` | Interval of the cleanup and database copy |
| `SAVESYNC_GC_GRACE_HOURS` | `24` | Minimum age of an unused file before it is deleted |
| `SAVESYNC_METRICS_TOKEN` | — | Enables `/metrics` (Prometheus), protected by this token (at least 16 characters) |
| `SAVESYNC_ALLOW_UNMOUNTED` | `false` | Accepts unmounted folders (development outside a container) |
| `SAVESYNC_LOG` | `info` | Log level: `warn`, `info` or `debug` |

Binary commands: `savesync-server [healthcheck | reset-admin-key | export <file.zip> | import <file.zip> | version]`.

Tiered retention, notifications and the integrity check are set in the web interface ("Réglages" tab).

## Notifications

In "Réglages", fill in one or more services, then click **Envoyer un test** (send a test):

- **ntfy**: the topic address (`https://ntfy.sh/my-topic`, or your own ntfy server), and an access token if the topic
  is protected;
- **Discord**: the channel webhook address (Channel settings > Integrations > Webhooks);
- **Gotify**: your Gotify server address and an application token.

Addresses and tokens are never shown again nor written to the log. Sends give up after 10 seconds; the same alert is
not repeated within 24 hours. A service on the local network over HTTPS needs a recognised certificate (otherwise,
use its `http://` address).

## Prometheus

With `SAVESYNC_METRICS_TOKEN` set, `/metrics` reports the number of games, versions, devices, the space used, the
result of the last integrity check, etc. Example configuration:

```yaml
scrape_configs:
  - job_name: savesync
    scheme: https
    tls_config: { insecure_skip_verify: true }   # self-signed certificate
    authorization: { credentials: "<token>" }
    static_configs: [{ targets: ["tower:7420"] }]
```

## Moving to another server

1. On the old server: web interface > Réglages > Exporter > **Archive complète** (full archive), or
   `docker exec savesync /usr/local/bin/savesync-server export /data/archive.zip`.
2. Install the new server, copy the archive into its saves folder, then, before using that server:

   ```bash
   docker exec savesync /usr/local/bin/savesync-server import /data/archive.zip
   ```

   Every file is checked against its SHA-256 hash; a damaged or modified archive is rejected without writing anything
   to the database. The trash and the action log are not carried over.
3. Link each device again (the new server's certificate is different).

The **readable ZIP** (latest version of each game) opens without SaveSync: each game has its folder, the first level
gives the original location (`winAppData` = `%APPDATA%`, etc., detailed in `LISEZMOI.txt`).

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
- Retention: the last N versions of each game (20 by default), plus the most recent one of each day (7 days) and of
  each week (8 weeks, Monday to Sunday, UTC). The current version, pinned versions and, while the game is "To check",
  both conflicting playthroughs are never deleted. The last ten `pre_restore` versions of each device (files set
  aside before a restore) are kept for 365 days, whatever the rule. A version less than a day old dropped after an
  upload goes to the trash (a burst of uploads cannot wipe out the day); otherwise retention deletes directly.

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
published to `ghcr.io/corrosive35/savesync-server` (`X.Y.Z`, `X.Y` and `latest`); a pre-release tag (`vX.Y.Z-beta.N`)
publishes `X.Y.Z-beta.N` and `beta`, leaving `latest` untouched. The image is then signed with cosign (workflow
identity, no key to keep).

## License

SaveSync-Server is distributed under the [PolyForm Noncommercial 1.0.0](LICENSE.md) license: you may use, change
and share it for personal or noncommercial purposes. Any commercial use requires the author's permission.
