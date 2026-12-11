# ModelTorrent for macOS: user stories

Status: draft for the v1 SwiftUI app (menu bar extra + main window, Liquid Glass on macOS 26).
Companion prototype: `docs/macos-app/prototype.html` (open in a browser; fake data only).

## What the daemon gives us today

The app is a client of the daemon's loopback control API on `127.0.0.1:7878`
(`src/daemon.rs:365-374`). The daemon refuses to bind anywhere but loopback and has no auth
(`src/daemon.rs:381-385`).

| Endpoint | Returns | Source |
| --- | --- | --- |
| `GET /v1/status` | `DaemonStatus`: `ok`, `uptime_secs`, `models_dir`, `bt_listen_port`, `hub_url`, `torrent_count`, `torrents[]` | `src/daemon.rs:72-81`, `319-342` |
| each `torrents[]` item | `id`, `name`, `infohash`, `magnet_uri`, `output_folder`, `stats` | `src/daemon.rs:61-69` |
| `stats` (`TransferSnapshot`) | `state` (`initializing` / `live` / `paused` / `error`), `progress_bytes`, `total_bytes`, `uploaded_bytes`, `download_bps`, `upload_bps`, `live_peers`, `seen_peers`, `finished`, `error` | `src/engine.rs:93-104`, `421-430` |
| `POST /v1/torrents/add` | body `source` (magnet, .torrent URL/path, or catalog id), `hub_url`, `only_files_regex`, `peers`, `overwrite` | `src/daemon.rs:84-105` |
| `POST /v1/torrents/rescan` | `newly_seeded[]`, `total_torrents` | `src/daemon.rs:108-113` |
| `POST /v1/torrents/{id}/pause`, `/resume` | `{ok, id, action}`; 404 if id unknown | `src/daemon.rs:606-660` |

Gaps that matter for the app (none of these exist in the daemon API today):

- No remove/delete torrent endpoint.
- No verify endpoint. Verification lives in `manifest.rs` and is reachable through the CLI
  (`modeltorrent verify`) and MCP `verify_openweight_model` (`src/mcp.rs:409-433`).
- No search/discover endpoint on the daemon. Search is on the hub (`GET /v1/models`,
  `src/hub.rs:191`) and on the built-in catalog via CLI/MCP.
- No model metadata (family, params, format, quant, license) in `/v1/status`. The daemon reads
  `modeltorrent.json` only to build hub announces (`src/daemon.rs:265-317`). The TUI guesses a
  tag from the name (`src/tui.rs:366-386`).
- No speed history. The TUI keeps its own ring buffer of samples (`src/tui.rs:221-258`); the app
  must do the same.
- No pause-all. The app would loop over ids.
- No start/stop daemon endpoint (by definition). Starting the daemon is a process/launchd concern.
- No config read/write endpoint. Config is a file managed by `src/config.rs`
  (`models_dir`, `default_hub`, `default_max_down/up`, `default_ratio`, `daemon_port`).
- No push/stream. The app polls `/v1/status` (the TUI does the same).

"API today" below means: can be built on the endpoints above with no daemon change.
"Needs daemon work" names the missing piece.

## Personas

1. **Maya, local-LLM hobbyist.** Runs llama.cpp and LM Studio on a MacBook Pro. Wants to pull a
   GGUF quant, know when it is done and verified, and find the file. Does not care about swarms.
2. **Theo, seeder / publisher.** Runs a Mac Studio that seeds a dozen models around the clock and
   publishes new quants. Cares about upload totals, ratio, peers, and that the hub can see him.
3. **Priya, agent-heavy developer.** Lets Claude Code and Cursor call the MCP tools to fetch
   models. Wants to glance at what her agents started, stop a runaway download, and copy the MCP
   config snippet.

## Menu bar extra

### MB-1. See daemon health at a glance (v1, API today)
As any user, I want the menu bar icon to show whether the daemon is running and whether anything is
moving, so I do not have to open a window.
- Icon has three looks: idle/seeding (solid), transferring (animated arrow), unreachable (outlined
  with a slash).
- Polls `GET /v1/status` every 1-2 s while the popover is open, every 5 s otherwise (TBD: tune).
- Unreachable means the request failed or timed out; the TUI calls this state "RECONNECTING"
  (`src/tui.rs:768-784`).

### MB-2. Glance at throughput (v1, API today)
As Theo, I want aggregate down and up speed with a short history, so I know the machine is working.
- Popover header shows sum of `download_bps` and sum of `upload_bps` across torrents (same math as
  `src/tui.rs:222-223`).
- Sparkline of the last 60 samples, kept client-side.
- Shows live peers / seen peers and "N models (M seeding, K downloading)" like the TUI swarm card
  (`src/tui.rs:841-862`).

### MB-3. Watch active transfers (v1, API today)
As Maya, I want to see each download's progress and ETA in the popover.
- Lists torrents that are not finished, plus errored ones, newest first; caps at 4 with "Show all
  in window".
- Each row: name, progress bar, percent, down speed, ETA (computed client-side as remaining bytes /
  `download_bps`, like the TUI `format_eta`).
- State badge mapping copies the TUI (`src/tui.rs:460-472`): error, paused, initializing, seeding
  (live + finished), downloading (live + down > 0), syncing (live, no traffic).

### MB-4. Pause and resume (v1, API today)
As Priya, I want to pause one transfer, or everything, from the menu bar.
- Per-row pause/resume button calls `/pause` or `/resume` by id.
- "Pause All" calls pause for every id not already paused; label flips to "Resume All".
- On a 404 (id vanished) or 500, show an inline error on that row and refresh status.

### MB-5. Add a model by magnet or id (v1, API today)
As Maya, I want to paste a magnet link or catalog id into the menu bar and start a download.
- "Add" opens a small sheet with one field; accepts `magnet:`, `.torrent` URL, or catalog id.
- If the clipboard holds a magnet when the sheet opens, prefill it.
- Calls `POST /v1/torrents/add`; on success the new row appears; on error the daemon's message is
  shown verbatim.

### MB-6. Daemon not running (v1, needs app-side process control)
As any user, when the daemon is down I want one obvious action to start it.
- Popover replaces content with: "ModelTorrent daemon is not running", last error text, and
  "Start Daemon" plus "Open Settings".
- Start runs `modeltorrent daemon start` via a bundled binary or a launchd agent (TBD: which; see
  integration spike). Not a daemon API call.
- Speeds, transfers and quick actions are hidden, not shown as zeros.

## Main window

### MW-1. Library of local models (v1, partly API today)
As Maya, I want a list of every model on disk with size, format and whether it is seeding.
- Today: rows from `/v1/status` give name, folder, size, seeding state.
- Needs daemon work (or app reads files): family, params, format, quant, license from
  `modeltorrent.json`. v1 fallback: tag guessed from the name as the TUI does.
- Actions: Reveal in Finder (`output_folder`), Copy Path, Copy Magnet (`magnet_uri`).
- Empty state: "No models yet" with "Add Model" and "Discover" buttons, and the models folder path.

### MW-2. Find the weight file (v1, app-side)
As Maya, I want "Copy weight path" to give me the `.gguf`/`.safetensors` path for llama.cpp.
- Needs daemon work or app-side scan: same logic as `modeltorrent path --weight` / MCP
  `get_model_path`. v1 can shell out to the CLI.

### MW-3. Transfers table (v1, API today)
As Priya, I want a sortable, filterable table of all transfers like the TUI.
- Columns mirror the TUI table (`src/tui.rs:1042`): State, Model, Tag, Progress, Size, Down, Up,
  Peers, ETA.
- Sort by name, progress, down, up, peers (TUI `SortBy`, `src/tui.rs:105-135`).
- Toolbar search filters by name, infohash or state (TUI filter, `src/tui.rs:263-280`).
- Selecting a row shows an inspector: hash, folder, data done/total, uploaded and ratio, peers,
  error text if any.

### MW-4. Discover models (v1 read-only, needs hub reachability)
As Maya, I want to browse and search models and download one with a click.
- Calls the hub's `GET /v1/models` directly (`src/hub.rs:191`) using `hub_url` from status or
  config. Shows family, params, format, quant, license, size, seeders (`DiscoveredModel`,
  `src/hub.rs:55-68`).
- "Get" calls daemon add with the model id and `hub_url`.
- Built-in catalog search without a hub needs either a CLI shell-out or a daemon endpoint (TBD).
- Offline hub state: "Can't reach hub at <url>" with Retry; local Library still works.

### MW-5. Seeding dashboard (v1, API today)
As Theo, I want total uploaded, ratio, and per-model upload so I can see what I give back.
- Uses `uploaded_bytes`, `progress_bytes`, `upload_bps`, `live_peers` per torrent; ratio math as
  `src/tui.rs:865-869`.
- Shows whether the daemon announces to a hub (`hub_url` present or not).
- Hub-side seeder count per model needs a hub call (TBD; `AnnounceResponse.active_seeders`
  exists only in announce responses).

### MW-6. Rescan the models folder (v1, API today)
As Theo, after copying a model into the folder I want it to start seeding without a restart.
- "Rescan" button calls `POST /v1/torrents/rescan`; toast lists `newly_seeded` names, or
  "Nothing new found".

### MW-7. Verify a model (later, needs daemon work)
As Maya, I want to verify SHA-256 and headers and see what failed.
- v1 option: shell out to `modeltorrent verify --json <dir>`.
- Failure state lists missing, mismatched, invalid-header and unexpected files, matching
  `render_verification_report` (`src/ui.rs:133-163`). Exit code 3 means verification failed.
- A red "Verify failed" badge stays on the Library row until a re-verify passes.

### MW-8. Settings (v1 partly, needs config access)
As any user, I want to set the models folder, hub URL, speed limits and launch at login.
- Fields map to `AppConfig` (`src/config.rs:94-116`). The daemon has no config endpoint; v1 edits
  the config file through `modeltorrent config set` and asks to restart the daemon.
- Launch at login uses `SMAppService` (app-side).
- Shows read-only daemon facts from status: uptime, BitTorrent port, models dir, hub URL.

### MW-9. Agent / MCP setup (later, app-side)
As Priya, I want to copy the MCP config snippet for Claude Code or Cursor.
- Shows output of `modeltorrent mcp config`; Copy button.

### MW-10. Publish a model (later, needs daemon work)
As Theo, I want to drag a folder in, set a license, and publish and seed it.
- Today only CLI/MCP `publish`. Out of scope for v1.

### MW-11. Remove a transfer (later, needs daemon work)
As Priya, I want to cancel and remove a download, optionally deleting files.
- No daemon endpoint exists. Out of scope for v1. Deleting model files needs a confirmation.

## Empty and error states (all surfaces)

| State | How the app detects it | What the user sees |
| --- | --- | --- |
| Daemon not running | `/v1/status` connection refused or timeout | Menu icon outlined; popover and window show "Daemon not running" with Start Daemon and the last error. No zeros. |
| No models | status ok, `torrents` empty | "No models yet" with Add Model, Discover, Rescan, and the models folder path. |
| Hub offline | hub request fails, or `hub_url` is null | Discover shows "Can't reach hub at <url>" (or "No hub configured" with a Settings link). Library and Transfers unaffected. |
| Transfer error | `stats.error` set or `state == "error"` | Red badge on row; inspector shows the error string verbatim. |
| Verify failure | CLI exit code 3 (later: daemon endpoint) | Red "Verify failed" badge and the file lists from the report. |
| Action failed | pause/resume/add returns 4xx/5xx | Inline message on the row or sheet with the daemon's `error` text. |

## v1 cut

v1: MB-1 to MB-6, MW-1, MW-3, MW-4 (hub only), MW-5, MW-6, MW-8 (read-only facts + launch at
login; config edits via CLI). Everything else is later.
