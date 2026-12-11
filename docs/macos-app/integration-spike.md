# macOS app integration spike

Status: spike, read-only. No Rust was built or run, and no daemon was started. Everything below comes from reading the source. Anything marked TBD was not verified.

Source state: git HEAD `cf72993` (which added `DELETE /v1/torrents/{id}` and `GET /v1/torrents/{id}/verify`). Line numbers below refer to that state. The daemon was being changed while this spike was written, so re-check line numbers before relying on them.

Files read: `src/daemon.rs`, `src/config.rs`, `src/cli.rs`, `src/engine.rs`, `src/catalog.rs`, `src/hub.rs`, `src/error.rs`, `src/tui.rs`, `src/main.rs`.

## 1. Summary

- A SwiftUI app can show live status, add downloads, pause, resume and rescan today, with zero Rust changes. The daemon has seven routes (`src/daemon.rs:448-454`): status, add, rescan, delete, verify, pause, resume.
- The daemon has no endpoints for catalog search, library listing, config, per-file progress, speed history, events, or stopping the daemon. Search, list, config and doctor exist as CLI commands with `--json`, so the app can shell out to the CLI for them. Stop daemon and a few other things need small Rust changes (section 4). Remove and verify now exist on the daemon (section 2.6).
- The torrent `id` in the API is a counter held in memory. It resets whenever the daemon restarts (section 2.7). The app must key rows by `infohash`, not `id`.
- The control API has no authentication. It is bound to loopback only. For a GUI that is acceptable for phase 1, but any local process or any web page the user visits can call it (section 6).
- Recommendation: poll `GET /v1/status` once per second while a window is visible, every 5 seconds when only the menu bar item is live, as the TUI does. Do not build streaming yet.

## 2. Daemon HTTP API (exact JSON)

Base URL: `http://127.0.0.1:<daemon_port>`, default port 7878 (`src/config.rs:17`). The server only starts if the bind address is loopback (`src/daemon.rs:464`). There is no auth, no CORS handling, and no version field.

JSON conventions (serde defaults, no renames): field names are snake_case. `PathBuf` is encoded as a JSON string. `Option` fields are always present and encode as `null`. `usize` and `u64` are JSON integers. Swift `Int` (64-bit) holds all of them.

### 2.1 GET /v1/status

Handler `handle_status` (`src/daemon.rs:545`), type `DaemonStatus` (`src/daemon.rs:74-82`), torrent type `DaemonTorrentInfo` (`src/daemon.rs:63-70`), stats type `TransferSnapshot` (`src/engine.rs:93-104`).

```json
{
  "ok": true,
  "uptime_secs": 123,
  "models_dir": "/Users/me/ModelTorrent",
  "bt_listen_port": 6881,
  "hub_url": null,
  "torrent_count": 1,
  "torrents": [
    {
      "id": 0,
      "name": "qwen2.5-coder-32b-q4",
      "infohash": "0123abcd...",
      "magnet_uri": "magnet:?xt=urn:btih:...&dn=...",
      "output_folder": "/Users/me/ModelTorrent/qwen2.5-coder-32b-q4",
      "stats": {
        "state": "live",
        "progress_bytes": 123456,
        "total_bytes": 987654321,
        "uploaded_bytes": 5555,
        "download_bps": 1048576,
        "upload_bps": 0,
        "live_peers": 3,
        "seen_peers": 10,
        "finished": false,
        "error": null
      }
    }
  ]
}
```

Notes on fields:
- `stats.state` is one of `"initializing"`, `"live"`, `"paused"`, `"error"` (`src/engine.rs:424-429`). Model it as a Swift enum with an `unknown` fallback so a new state does not break decoding.
- `download_bps` and `upload_bps` are bytes per second, despite the "bps" name. They are computed as `mbps * 1_000_000 / 8` (`src/engine.rs:434-435`). The `format_speed` helper in the Rust UI treats them as bytes/s (`src/ui.rs:28`).
- Both speeds are 0 when the torrent is not live (`src/engine.rs:439`).
- `bt_listen_port` is null if the engine has no listener.
- `finished` is true when the download is complete. A finished torrent that is seeding has `state == "live"`, `finished == true`.
- A seeded model (auto-seed or add of a model you already have) shows `progress_bytes == total_bytes`.

Swift:

```swift
import Foundation

struct DaemonStatus: Codable, Equatable {
    let ok: Bool
    let uptimeSecs: UInt64
    let modelsDir: String
    let btListenPort: UInt16?
    let hubUrl: String?
    let torrentCount: Int
    let torrents: [DaemonTorrent]
}

struct DaemonTorrent: Codable, Equatable, Identifiable {
    let id: Int                 // index in the daemon's list; resets on daemon restart
    let name: String
    let infohash: String        // stable key
    let magnetUri: String
    let outputFolder: String
    let stats: TransferStats
}

struct TransferStats: Codable, Equatable {
    let state: TransferState
    let progressBytes: UInt64
    let totalBytes: UInt64
    let uploadedBytes: UInt64
    let downloadBps: UInt64     // bytes per second
    let uploadBps: UInt64       // bytes per second
    let livePeers: UInt32
    let seenPeers: UInt32
    let finished: Bool
    let error: String?
}

enum TransferState: Codable, Equatable {
    case initializing, live, paused, error, unknown(String)
    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        switch raw {
        case "initializing": self = .initializing
        case "live": self = .live
        case "paused": self = .paused
        case "error": self = .error
        default: self = .unknown(raw)
        }
    }
    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .initializing: try c.encode("initializing")
        case .live: try c.encode("live")
        case .paused: try c.encode("paused")
        case .error: try c.encode("error")
        case .unknown(let s): try c.encode(s)
        }
    }
}

// Use: decoder.keyDecodingStrategy = .convertFromSnakeCase
// Caveat: "magnet_uri" -> magnetUri, "uptime_secs" -> uptimeSecs, "bt_listen_port" -> btListenPort. All map cleanly.
```

### 2.2 POST /v1/torrents/add

Handler `handle_add` (`src/daemon.rs:566-690`). Request type `DaemonAddRequest` (`src/daemon.rs:86-100`), response `DaemonAddResponse` (`src/daemon.rs:103-107`).

Request body (Content-Type `application/json`):

```json
{
  "source": "magnet:?xt=urn:btih:...",
  "hub_url": null,
  "only_files_regex": null,
  "peers": [],
  "overwrite": false
}
```

- `source` (required): a magnet URI, a local `.torrent` path, an http(s) `.torrent` URL, or a Discovery Hub model id. If it is none of the first three and a hub URL is known (request `hub_url` or the daemon's configured hub), it is looked up on the hub (`src/daemon.rs:580-620`, TBD exact range). If no hub is configured, the string is passed straight to the engine and will most likely fail with 400 (TBD, not run).
- `hub_url`, `only_files_regex`: optional, may be omitted or null.
- `peers`: array of `"ip:port"` strings, defaults to `[]` if omitted (`serde(default)`).
- `overwrite`: defaults to false if omitted.
- A local-path `source` is read by the daemon process, not the app. A sandboxed app cannot rely on the daemon seeing the same path.

Success (200):

```json
{ "ok": true, "torrent": { /* same DaemonTorrentInfo as in /v1/status */ } }
```

Errors: JSON `{"error": "<message>"}` with status 400 (bad source or engine rejection, hub URL invalid), 502 (hub lookup failed) (`src/daemon.rs:580-665`, TBD exact range).

Adding the same torrent twice is not deduplicated by the handler (it always pushes a new entry, `src/daemon.rs:671-680`). Whether the engine rejects a duplicate is TBD. The app should check `infohash` against its current list before sending.

### 2.3 POST /v1/torrents/rescan

Handler `handle_rescan` (`src/daemon.rs:549`). No request body.

```json
{ "ok": true, "newly_seeded": ["model-dir-name"], "total_torrents": 2 }
```

Type `RescanResponse` (`src/daemon.rs:110-114`). Error: 500 with `{"error": "..."}`. This call can be slow: each new model directory is hashed and must go live within 60 seconds (`src/daemon.rs:313`). Use a long timeout (the Rust client uses 30 s total, `src/daemon.rs:854`; use 120 s or more in the app, or show a spinner and do not time out).

### 2.4 POST /v1/torrents/{id}/pause and /resume

Handlers `handle_pause` (`src/daemon.rs:696`), `handle_resume` (`src/daemon.rs:724`). No body.

```json
{ "ok": true, "id": 0, "action": "paused" }     // or "resumed"
```

Errors: 404 `{"error": "torrent id 7 not found"}`, 500 `{"error": "..."}`.

Swift:

```swift
struct DaemonAddRequest: Codable {
    var source: String
    var hubUrl: String? = nil
    var onlyFilesRegex: String? = nil
    var peers: [String] = []
    var overwrite: Bool = false
}
struct DaemonAddResponse: Codable { let ok: Bool; let torrent: DaemonTorrent }
struct RescanResponse: Codable { let ok: Bool; let newlySeeded: [String]; let totalTorrents: Int }
struct ControlResponse: Codable { let ok: Bool; let id: Int; let action: String }
struct DaemonErrorBody: Codable { let error: String }   // 4xx/5xx from the daemon

// Encoder needs keyEncodingStrategy = .convertToSnakeCase (hubUrl -> hub_url, onlyFilesRegex -> only_files_regex).
// With the default Swift Optional encoding, nil fields are omitted; the daemon accepts that (they are Option<T>).
```

### 2.5 Behavior to know

- No endpoint returns a list of files inside a torrent, peers, or history. Only the aggregate `TransferSnapshot` per torrent exists.
- There is no stop, no config, and no separate health route. `GET /v1/status` serves as the health check.
- Unknown routes return the axum default 404 with an empty body, so decode errors need a guard on status code first.
- `torrent_count` always equals `torrents.count`.

### 2.6 Delete and verify (added in `cf72993`)

**DELETE /v1/torrents/{id}?delete_files=true|false** (`handle_delete`, `src/daemon.rs:752-796`). `delete_files` defaults to false (`DeleteTorrentQuery`, `src/daemon.rs:117-122`). It removes the torrent from the librqbit session and from the daemon list, and deletes files from disk only if `delete_files=true`. Response (`DaemonDeleteResponse`, `src/daemon.rs:125-132`):

```json
{ "ok": true, "id": 0, "name": "qwen2.5-coder-32b-q4", "infohash": "0123abcd...", "deleted_files": false }
```
Errors: 404 `{"error": "torrent id 7 not found"}`, 500 `{"error": "..."}`. `delete_files=true` is irreversible; the app must confirm before sending it.

**GET /v1/torrents/{id}/verify** (`handle_verify`, `src/daemon.rs:797-842`). Runs `verify_directory` on the torrent's output folder in a blocking task and returns when finished. There is no progress output, so for large models the request can take minutes. Response (`DaemonVerifyResponse`, `src/daemon.rs:135-143`):

```json
{
  "ok": true, "id": 0, "name": "...", "output_folder": "/Users/me/ModelTorrent/...",
  "verified": true,
  "report": { "model_name": "...", "total_files": 3, "verified_files": 3,
              "missing_files": [], "mismatched_files": [], "invalid_headers": [], "unexpected_files": [] }
}
```
`ok` is true even when `verified` is false (a failed check is a result, not an error). Errors: 404 for an unknown id, 400 `{"error": "..."}` if verification could not run (for example no `modeltorrent.json`; exact conditions TBD), 500 if the task panicked. Use a long or no request timeout and a cancellable Task.

Swift:

```swift
struct DaemonDeleteResponse: Codable { let ok: Bool; let id: Int; let name: String; let infohash: String; let deletedFiles: Bool }
struct DaemonVerifyResponse: Codable {
    let ok: Bool; let id: Int; let name: String; let outputFolder: String
    let verified: Bool; let report: VerificationReport   // VerificationReport is defined in section 4
}
```

### 2.7 The `id` is not stable across restarts

New ids are `max(existing id) + 1`, or 0 for an empty list (`src/daemon.rs:330`, `src/daemon.rs:671`). Because delete exists, ids are not reused while the daemon runs, but there can be gaps. After a daemon restart the list starts empty and is rebuilt by auto-seed (sorted directory order) and new adds, so the same model can get a different id. Also, torrents added by `add` live only in this in-memory list. Whether librqbit's JSON session persistence (`persistence_dir`, `src/engine.rs:121-125`) brings back in-progress downloads in the engine without a matching daemon list item is TBD. If it does, those torrents would be invisible to `/v1/status`. This needs a test on a machine that can run the daemon.

App rule: key all UI state by `infohash`, and always read the current `id` from the latest status before calling any `{id}` route.

## 3. Config and files

`AppConfig` (`src/config.rs:91-115`), JSON file at `dirs::config_dir()/modeltorrent/config.json` (`src/config.rs:150-156`). On macOS `dirs::config_dir()` is `~/Library/Application Support`, so the path is `~/Library/Application Support/modeltorrent/config.json` (inferred from the `dirs` crate behavior, not verified on this machine). State dir default is `dirs::data_local_dir()/modeltorrent/state`, which is also under `~/Library/Application Support` on macOS (`src/config.rs:122`).

```json
{
  "models_dir": "/Users/me/ModelTorrent",
  "state_dir": "/Users/me/Library/Application Support/modeltorrent/state",
  "trackers": ["udp://..."],
  "catalog_sources": [],
  "default_hub": null,
  "default_max_down": null,
  "default_max_up": null,
  "default_ratio": null,
  "daemon_port": 7878
}
```

- `models_dir` also accepts the alias `download_dir` when reading (`src/config.rs:78`).
- `catalog_sources`, `default_hub`, `default_max_down`, `default_max_up`, `default_ratio`, `daemon_port` all have serde defaults, so older files load.
- Rate strings such as `"50M"` are parsed by the CLI (`parse_rate_bps`, `src/config.rs:275`): accepts values like `50M`, `10MB`, `500K`, `1048576`, case-insensitive, optional `/s`; units are binary (K=1024, M=1024^2, G=1024^3), result is bytes per second.
- `MODELTORRENT_DIR` env var overrides `models_dir` when loading (`src/config.rs:126`, `src/config.rs:188`). `MODELTORRENT_CONFIG` overrides the config path (`src/cli.rs:46`). `MODELTORRENT_DAEMON_URL` overrides the daemon URL for CLI and TUI (`src/cli.rs:440`, `src/cli.rs:571`).
- Config writes are atomic (`atomic_write_bytes`, `src/config.rs:21-70`). Config is read once at daemon start, so changes to models dir, port, or rate limits need a daemon restart (the daemon holds `cfg` in `DaemonState`, `src/daemon.rs:203-208`).

The app can read `config.json` directly with a Swift `Codable` mirror. It should write config only through the CLI (`modeltorrent config set ...`) so the Rust validation stays in one place.

Swift mirror:

```swift
struct AppConfig: Codable {
    var modelsDir: String
    var stateDir: String
    var trackers: [String]
    var catalogSources: [String] = []
    var defaultHub: String?
    var defaultMaxDown: String?
    var defaultMaxUp: String?
    var defaultRatio: Double?
    var daemonPort: Int = 7878
    // Decoder: keyDecodingStrategy = .convertFromSnakeCase, and make the defaulted fields optional
    // or write a custom init(from:) because synthesized Codable requires keys unless the property is Optional.
}
```

## 4. What the UI needs that the API lacks

CLI commands with JSON: the global flag `--json` gives one JSON document on stdout; errors also come as JSON on stdout (`src/main.rs:20-37`, `src/error.rs:84-163`). Use `--non-interactive` too (`src/cli.rs:44-46`). `get` and `seed` additionally support `--ndjson` (`src/cli.rs:254-256`, `src/cli.rs:368-370`). Exit codes: 0 ok, 1 runtime, 2 usage, 3 verification failed, 4 not found, 130 interrupted (`src/error.rs:6-12`).

Error shape for `--json` (stdout, `src/error.rs:86-110`):

```json
{ "error": { "code": "not_found", "exit_code": 4, "message": "...", "hint": "...", "details": {} } }
```
`hint` and `details` are omitted when absent.

CLI commands with `--json` that matter to the app:

| Command | JSON output shape | Source |
|---|---|---|
| `modeltorrent --json search [query] [--format F] [--quant Q] [--family F] [--license L] [--max-size-gb N] [--hub URL] [--catalog SRC]` | Array of `CatalogEntry`, or, when a hub is set (via `--hub` or `default_hub`), an array of `DiscoveredModel` | `src/cli.rs:692-730` |
| `modeltorrent --json info <id-or-.torrent>` | `CatalogEntry` for a catalog id, `TorrentInspection` for a `.torrent` file (with `files`) | `src/cli.rs:737-755`, `src/engine.rs:81-89` |
| `modeltorrent --json list [--dir D]` | `{ "models_dir", "total_bytes", "models": [{ "name", "path", "is_dir", "size_bytes", "has_manifest", "format", "quantization", "license" }] }` (last three can be null) | `src/cli.rs:1686-1735` |
| `modeltorrent --json path <name> [--weight]` | `{ "name", "path", "model_dir", "primary_weight" }` | `src/cli.rs:1763-1785` |
| `modeltorrent --json rm <name>` | `{ "removed", "path" }` | `src/cli.rs:1794-1812` |
| `modeltorrent --json verify <path>` (the CLI also has `daemon verify <id>`, `src/cli.rs:514`, `src/cli.rs:2084`) | `VerificationReport` `{ model_name, total_files, verified_files, missing_files[], mismatched_files[], invalid_headers[], unexpected_files[] }`. On failure: exit 3 and the error envelope with the report in `details` | `src/manifest.rs:93-101`, `src/cli.rs:1652-1685` |
| `modeltorrent --json config show` | `AppConfig` (section 3) | `src/cli.rs:1833-1836` |
| `modeltorrent --json config set <key> <value>` | `{ "updated", "value", "config" }`. Keys: models-dir, hub, max-down, max-up, ratio, daemon-port | `src/cli.rs:1900-1910` |
| `modeltorrent --json config unset <key>` | `{ "unset", "config" }`. Keys: hub, max-down, max-up, ratio | `src/cli.rs:1927-1935` |
| `modeltorrent --json doctor` | `{ ok, version, os, arch, config_path, models_dir, download_dir, state_dir, default_hub, daemon_port, indexed_openweight_models, default_trackers, tcp_bind_ok }` | `src/cli.rs:2220-2241` |
| `modeltorrent --json daemon status` | Same JSON as `GET /v1/status` | `src/cli.rs:1989-1992` |
| `modeltorrent --json publish <dir> --license L [--seed]` | `{ status, torrent, manifest, listen_port, infohash, magnet_uri, torrent_path, hub }` | `src/cli.rs:1370-1380` |

`CatalogEntry` (`src/catalog.rs:12-43`): `id`, `name`, `family`, `parameters`, `format`, `quantization`, `license`, `size_bytes`, `magnet` (nullable; null means metadata only, not downloadable), `source_url` (nullable), `description`, `tags` (default `[]`).

`DiscoveredModel` (`src/hub.rs:54-70`): `id, name, family, parameters, format, quantization, license, size_bytes, infohash, magnet, seeders, peers[], torrent_b64?` (key omitted when none).

Swift:

```swift
struct CatalogEntry: Codable, Identifiable, Equatable {
    let id, name, family, parameters, format, quantization, license: String
    let sizeBytes: UInt64
    let magnet: String?
    let sourceUrl: String?
    let description: String
    var tags: [String]?   // decode missing as nil
}
struct LocalModel: Codable, Identifiable {
    var id: String { name }
    let name: String, path: String
    let isDir: Bool, sizeBytes: UInt64, hasManifest: Bool
    let format: String?, quantization: String?, license: String?
}
struct LocalModelList: Codable { let modelsDir: String; let totalBytes: UInt64; let models: [LocalModel] }
struct VerificationReport: Codable {
    let modelName: String; let totalFiles: Int; let verifiedFiles: Int
    let missingFiles, mismatchedFiles, invalidHeaders, unexpectedFiles: [String]
}
struct CLIErrorEnvelope: Codable { struct Body: Codable { let code: String; let exitCode: Int; let message: String; let hint: String? } ; let error: Body }
```

### 4.1 Gaps and the smallest fix for each

| Need | Today | Smallest option |
|---|---|---|
| Catalog / search | No daemon route. Search uses the built-in catalog plus local catalog plus configured feeds, loaded in the CLI process (`src/cli.rs:666-680`, `src/cli.rs:692`). | CLI fallback: run `modeltorrent --json search <q>` per query (debounced). Cost: process start per query plus parsing the catalog each time; TBD how slow. Later Rust change: `GET /v1/catalog?q=...` in the daemon, reusing `load_merged_catalog`. |
| Library list (models on disk, including not seeded) | None. Status only shows daemon-managed torrents. | CLI fallback: `modeltorrent --json list`. Cross-reference by `name` == `output_folder` last path component (not guaranteed, TBD). |
| Remove a model | `DELETE /v1/torrents/{id}?delete_files=` exists (section 2.6). The CLI `rm` still deletes files with `remove_dir_all` without telling the daemon (`src/cli.rs:1794-1812`). | Use the daemon route for any model the daemon manages, with an explicit confirmation before `delete_files=true`. Use CLI `rm` only for models on disk that the daemon does not manage. |
| Daemon stop | Only Ctrl-C (`src/daemon.rs:534-536`). | App-owned daemon: send SIGTERM/interrupt to the child process it started. Is SIGTERM graceful? `ctrl_c()` handles SIGINT only, so use SIGINT (`Process.interrupt()`); SIGTERM would kill without `state.stop()` (TBD, not run). Launchd-managed: `launchctl bootout`. Later Rust change: `POST /v1/shutdown`. |
| Config get/set | Not on the API. | CLI fallback (section 4 table) plus daemon restart. |
| Per-file progress | `TransferSnapshot` is aggregate. | New field in `DaemonTorrentInfo` or `GET /v1/torrents/{id}`: `files: [{path, length, progress_bytes}]`. Source: librqbit per-file stats (API not checked, TBD). Phase 3. |
| Speed history (sparkline) | None. | Client side: the app keeps a ring buffer of `downloadBps`/`uploadBps` per infohash from each poll (e.g. 120 samples). No Rust change. Starts empty each launch. |
| Events / streaming | None. | See section 7. Phase 1: poll. |
| Verify | `GET /v1/torrents/{id}/verify` exists (section 2.6) but blocks until done and has no progress. The CLI `verify <path>` runs the same check. | Use the daemon route for managed models and the CLI for other folders. Show an indeterminate spinner. Whether the server stops hashing when the client cancels is TBD (probably not, since it runs in `spawn_blocking`). A progress route is a later Rust change. |
| Peers list, trackers, ratio | None (only counts). | Not needed for v1. Ratio can be computed client-side: `uploadedBytes / totalBytes` (`uploaded_bytes` is session-based or cumulative: TBD). |
| Download folder per add | `DownloadOptions.output_folder` is always `None` from the API (`src/daemon.rs:632`). | Add `output_folder` to `DaemonAddRequest` only if the UI needs it. Not v1. |
| Rate limits live | Set once at daemon start (`src/daemon.rs:231` via engine config). | Needs restart. Note that in the UI. |
| Daemon version / capabilities | None in status. | Add `version` to `/v1/status` so the app can warn on a mismatch with the bundled CLI. Tiny change, phase 2. |

## 5. Daemon lifecycle from the app

### 5.1 Discovering a running daemon

1. Read the port: parse `config.json` (`daemon_port`, default 7878), apply `MODELTORRENT_DAEMON_URL` if set in the app's environment.
2. `GET http://127.0.0.1:<port>/v1/status` with a 1 s connect timeout.
   - 200 and valid JSON with `"ok": true`: running. Show data.
   - Connection refused / timeout: not running.
   - Any other response (not JSON, no `ok`): something else owns the port. Show "port in use by another program", do not start a second daemon.
3. A GUI app launched from Finder does not inherit the shell environment, so `MODELTORRENT_DIR` and `MODELTORRENT_CONFIG` from a shell profile are not visible. Use the config file and treat the env overrides as unsupported in the app, or pass them explicitly to child processes.

The daemon can write a ready file (`--ready-file`, `src/daemon.rs:501-515`) with `{ "status": "running", "control_addr", "control_port", "bt_listen_port", "models_dir", "auto_seeded_count" }`. That is useful if the app starts the daemon and wants to know the real bound port (for example `--listen 127.0.0.1:0` is not documented as supported; TBD). For the default flow the status poll is enough.

### 5.2 Starting it

The command is `modeltorrent daemon start` (`src/cli.rs:450-500`). Flags that matter: `--listen`, `--bt-port` (default 6881), `--hub`, `--no-upnp`, `--no-dht`, `--no-trackers`, `--no-auto-seed`, `--ready-file`. It runs in the foreground until Ctrl-C and prints to stdout. It does not fork or daemonize itself.

Options, in the order I would build them:

1. **App-owned child process (phase 2).** The app bundles the `modeltorrent` binary (for example in `Contents/Resources` or `Contents/MacOS` helper) and launches it with `Process`, stdout and stderr to a log file in `~/Library/Logs/ModelTorrent/`. Pros: simplest, no install step, binary version matches the app. Cons: the daemon dies when the app quits, which defeats auto-seeding; Swift 6 `Process` handling and orphan processes need care. If the app is quit, do not kill a daemon it did not start.
2. **Login-item LaunchAgent via `SMAppService.agent` (phase 4, the right end state).** Bundle a launchd plist in `Contents/Library/LaunchAgents/` with `ProgramArguments` pointing at the bundled binary (`BundleProgram`) and `KeepAlive`. The user approves it once in System Settings, Login Items. The daemon then runs independent of the app, which is what an always-seeding daemon needs. The app only talks to it over HTTP. Needs a signed and notarized app (signing identity and Team ID: TBD). Pros: survives app quit and reboot, restart on crash. Cons: more setup, approval prompt, harder to debug.
3. **Binary found on PATH (developer mode only).** Look in `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin` (a GUI app has a minimal PATH, so check these locations explicitly). Use for development and as a fallback if no bundled binary exists. Do not make it the product path.

Mac App Store sandboxing is incompatible with a daemon that opens a listening BitTorrent port, reads arbitrary folders and runs a bundled CLI helper without extra entitlements. Plan on Developer ID distribution (outside the App Store), non-sandboxed (TBD: confirm with the release owner).

The binary would need to be built universal (arm64 and x86_64) or arm64 only: TBD, decision for release.

### 5.3 When the daemon is not running

- Menu bar: show a "stopped" state, a "Start daemon" action, and nothing that implies seeding is happening.
- Main window: an empty state with a Start button and the exact command in a copyable field (`modeltorrent daemon start`) for users who run it themselves.
- If start fails (port in use, bind failure, `models_dir` not creatable, `DaemonState::start`, `src/daemon.rs:213-220`), show the first lines of the daemon's stderr from the log file.
- Add, pause, resume, rescan are disabled while disconnected. Local-only features (list, search, verify, config) still work through the CLI.
- Reconnect: keep polling at a slow interval (every 3 to 5 s) and flip back to live on the first success. The TUI does this the same way (`src/tui.rs:499-505`, `record_disconnect`).
- After a daemon restart the torrent `id`s change (section 2.7). Drop cached ids and re-read.

### 5.4 Auto-seed side effects the app should surface

On start the daemon seeds every directory in `models_dir` that has a `modeltorrent.json` or a recognized weight file (`src/daemon.rs:430-440`, `src/daemon.rs:255-345`), and it announces them to the hub if one is configured (`src/daemon.rs:320-327`). The default `models_dir` is `~/ModelTorrent`. This means starting the daemon uploads local files to the swarm. The first-run flow should say so and let the user choose the folder before the first start, and offer `--no-auto-seed`. UPnP is on by default (`src/daemon.rs:50`), which changes router port mappings.

## 6. Security

Facts:
- The daemon refuses a non-loopback bind (`src/daemon.rs:464-470`). No authentication, no TLS, no origin check, no CORS headers. Requests are plain HTTP to `127.0.0.1:7878`.
- Any process of any user on the machine can connect to loopback. Any process of the same user can read `config.json` and everything in `models_dir`.

Risks for a GUI client:
1. **Cross-site requests from a browser.** A web page the user visits can send a request to `http://127.0.0.1:7878`. A simple `POST` with no body (`/rescan`, `/pause`, `/resume`) works without CORS preflight, so a page can pause torrents or trigger a rescan blind. `POST /v1/torrents/add` with `Content-Type: application/json` needs a preflight, which the daemon does not answer with allow headers, so the browser blocks that one. But an attacker can send `Content-Type: text/plain` with a JSON body only if axum's `Json` extractor accepts it. By default it requires a JSON content type, so this is probably blocked (TBD, not tested). DNS rebinding is also possible because there is no `Host` header check. Result: an attacker page could at least control pause, resume and rescan (and, through DNS rebinding, delete torrents and their files), and possibly read `/v1/status` through rebinding (leaks model names and local paths).
2. **Local file reads via add.** `source` accepts a local path, and the daemon reads it (`src/daemon.rs:618-630`). Another local user process could ask the daemon to read any `.torrent`-like file it can read and add it. Impact is low (it must parse as a torrent), but it also writes downloads to the models dir. Another local process could queue arbitrary downloads (disk and bandwidth).
3. **No stable identity.** The app cannot tell whether the thing on port 7878 is the real daemon (section 5.1 step 2).
4. **Spoofed daemon.** A malicious process could bind 7878 before the daemon starts and feed the app fake status or capture `add` requests (magnet URIs are not secret, but a local path might be).

Recommendations:
- Phase 1 (read-only against today's API): acceptable as is. Do not send anything but GET. Do not put secrets in requests.
- Before the app can add, pause, resume or rescan against a shared daemon: add an optional bearer token to the daemon (small Rust change). Design: on first start the daemon creates a random 32-byte token and stores it at `<state_dir>/control.token` with mode 0600 (`atomic_write_bytes` exists, mode setting does not, so a small addition). Every request must send `Authorization: Bearer <token>`, else 401. The app reads the token file (same user) and sends the header. Browsers cannot send this header cross-origin without a preflight that the daemon refuses, which closes the cross-site and rebinding cases. Keep `GET /v1/status` also authenticated, since it leaks paths. Make it opt-in at first (`--require-token`), so the CLI, TUI and MCP (which use `DaemonClient`, `src/daemon.rs:844-960`) need an update to send the header too.
- Cheaper partial step, no token: reject requests whose `Host` header is not `127.0.0.1:<port>` or `localhost:<port>` (stops DNS rebinding), and reject `Origin` headers that are present and not loopback (stops browser cross-site). Both are a few lines in an axum middleware.
- The app should treat all strings from the daemon (names, paths, error text) as untrusted text. Do not interpret them as markdown, URLs to open, or shell input.
- When shelling out to the CLI, always pass arguments as an array (`Process.arguments`), never via `/bin/sh -c`, and put user text after `--` where the CLI allows it. `rm` already rejects path separators and `..` (`src/config.rs:209-215`).
- The app should show a confirmation before `DELETE ...?delete_files=true` and before the first rescan. Delete is a destructive unauthenticated route, so risk 1 above applies to it: a cross-origin browser `DELETE` needs a preflight the daemon does not grant, but DNS rebinding bypasses that, and `delete_files=true` would then remove model files. This makes the Host/Origin check and the token a requirement before the app ships, not an option.

## 7. Polling versus streaming

Recommendation: poll `GET /v1/status`.

Reasons:
- It is what the existing TUI does: a timer calls `client.status()` every `refresh_ms` (default 1000, allowed 250 to 10000, `src/cli.rs:574-576`, `src/tui.rs:487-505`).
- The payload is small. One entry is roughly 500 bytes, so 20 models is about 10 KB per poll, which is trivial on loopback.
- The server builds the snapshot under a read lock (`src/daemon.rs:400-420`), so frequent polling does not block writes for long.
- Streaming would need a new endpoint (SSE or WebSocket) plus a change feed on the Rust side. That does not pay off until polling is shown to be a problem.

Intervals:
- Main window visible and app active: 1 s.
- Menu bar popover open: 1 s.
- Only the menu bar icon showing (no window or popover): 5 s. This keeps the icon's up/down speed text and badge current without wasting CPU.
- Disconnected: 3 to 5 s with backoff to 10 s.
- App inactive or Mac asleep: pause polling, refresh once on activation.
- Use `URLSession` with `timeoutIntervalForRequest = 2` and cancel any in-flight poll before starting the next, so slow responses do not pile up. Compare the new decoded status with the previous one before publishing to SwiftUI to avoid needless redraws.
- Do not use `Timer` on the main actor for the network call. Use an actor that owns the poll loop and publishes `AsyncStream<DaemonStatus>` (Swift 6 strict concurrency: all the Codable types above are value types and can be `Sendable`).

Later, if needed: `GET /v1/events` as server-sent events with `torrent_added`, `torrent_updated`, `torrent_removed` and `progress`. Phase 5, only if polling is a measured problem.

## 8. Integration plan (ordered)

**Phase 0: contract (no Rust change)**
- Put the Codable types from sections 2 and 4 in a Swift package target `ModelTorrentKit` with unit tests that decode fixture JSON captured from `modeltorrent daemon status --json` on a machine where the daemon can run (the fixtures in this doc are hand-written from the structs, not captured: TBD capture).
- Add a `DaemonClient` actor (URLSession) and a `MockDaemon` for previews and tests.

**Phase 1: read-only status, zero Rust changes (works against HEAD `cf72993`)**
- Read `config.json` for the port. Poll `GET /v1/status`.
- Menu bar extra: state (running / stopped / error), total down and up speed, count of active and seeding models.
- Main window: list of torrents with name, state, progress, speeds, peers, uploaded bytes. Keyed by `infohash`. Client-side speed history.
- Not-running empty state with the copyable start command. No start button yet.

**Phase 2: control with today's API, plus start (small app work, still no Rust change)**
- Buttons: pause, resume, rescan, remove (with confirm), verify, add (magnet / hub id / `.torrent` URL). Show `{"error": ...}` messages.
- Start the daemon as an app-owned child or from PATH, with log capture (section 5.2 option 1 and 3). Stop it with SIGINT only if the app started it.
- CLI fallbacks through a `CLIRunner` wrapper that always passes `--json --non-interactive`: `search`, `info`, `list`, `config show/set`, `doctor`. Library and Discover views become possible.
- Security: Host and Origin check in the daemon if the app will send POSTs on a shared machine (small Rust change; recommended before shipping).

**Phase 3: small Rust changes (each one independent)**
1. Auth token and Host/Origin middleware (section 6).
2. `version` and `config_path` in `/v1/status`.
3. Stable ids or an `infohash`-addressed route (`/v1/torrents/{infohash}/...`). Delete and verify already exist.
4. `POST /v1/shutdown`.
5. `GET /v1/torrents/{id}` with per-file progress.
6. `GET /v1/catalog?q=...` and `GET /v1/library` to replace the CLI fallbacks.
Each has an integration test on a machine that can run the daemon, as the repo rules require (tests do not run on this laptop).

**Phase 4: lifecycle polish**
- Bundle the binary, sign and notarize it, register the LaunchAgent with `SMAppService.agent`, handle the approval-needed state, "Open at login", and crash restart. First-run folder choice and the auto-seed notice (section 5.4).

**Phase 5: optional**
- SSE events, notifications on download complete (via `UserNotifications`, fired client-side when `finished` flips to true between polls, which needs no Rust change and could ship earlier), rate limit editor with daemon restart.

## 9. Liquid Glass and runtime notes (integration-relevant only)

- This laptop runs macOS 15, so Liquid Glass APIs cannot be seen at runtime here. Keep the data layer (`ModelTorrentKit`) free of UI and test it with `swift test` on this machine or the Studio. UI that uses `glassEffect` and related APIs will compile with Xcode 26 but needs a macOS 26 machine to look at. The deployment target decision (macOS 26 only, or 15 with a fallback material) is TBD and affects how much conditional code the views need.
- The app should not depend on any Rust build on this laptop. For development, run the daemon on the Mac Studio and point the app at it only if the port is forwarded by SSH (`ssh -L 7878:127.0.0.1:7878`). This keeps the loopback-only rule intact and is the recommended way to develop against live data.

## 10. Open questions and TBDs

1. Does librqbit session persistence restore torrents in the engine that never appear in `entries` after a daemon restart (section 2.7)? Needs a run on the Studio.
2. Duplicate add of the same infohash: error or second entry?
3. Edge cases of `parse_rate_bps` beyond its doc comment (read only `src/config.rs:275-290`).
4. Is `uploaded_bytes` per session or cumulative?
5. Does the daemon exit cleanly on SIGTERM, or only on SIGINT (Ctrl-C)? `src/daemon.rs:534-536` handles only `ctrl_c`.
6. Exact macOS config and state paths from the `dirs` crate (inferred, not run).
7. Real latency of `modeltorrent --json search` per call (affects whether live search-as-you-type is acceptable or the daemon route is needed first).
8. Distribution: Developer ID outside the App Store (assumed), universal or arm64-only binary, signing identity.
9. Whether `Content-Type: text/plain` JSON is accepted by the axum `Json` extractor in the pinned axum version (affects the cross-site risk for `add`).
