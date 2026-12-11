# ModelTorrent

**ModelTorrent** is a high-performance, pure-Rust BitTorrent CLI, background auto-seeding daemon, live Discovery Hub, and **MCP (Model Context Protocol) server** built for discovering, downloading, verifying, and sharing **OpenWeight** AI/ML models on **Linux** and **macOS**.

Powered by [`librqbit`](https://github.com/ikatson/rqbit) (async `tokio`, DHT, uTP, UPnP, LSD, fastresume, pure-Rust `rustls`) and the official Rust [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk) SDK, ModelTorrent combines the peer-to-peer simplicity of classic file-sharing tools with OpenWeight-native verification and agent-first ergonomics.

---

## Features

- **Modern Pure-Rust BitTorrent Engine**: Fast async I/O, BitTorrent v1 wire protocol, DHT, uTP, UPnP, Local Service Discovery (LSD), HTTP/UDP trackers, magnet URIs, selective file downloads (`--only`), and per-torrent directory isolation.
- **Unified Shared Model Library (`models_dir`)**: One canonical folder (`~/ModelTorrent` by default, configurable via `modeltorrent config set models-dir <path>` or `MODELTORRENT_DIR`) where OpenWeight models are stored, inspected, verified, and auto-seeded.
- **Persistent Auto-Seeding Daemon (`modeltorrent daemon`)**: Runs a single persistent BitTorrent session, auto-seeds every OpenWeight model in `models_dir`, announces live heartbeats to your Discovery Hub, and exposes a loopback-only local control API (`status`, `add`, `pause`, `resume`, `rescan`).
- **Live OpenWeight Discovery Hub (`modeltorrent hub serve`)**: Lightweight HTTP/JSON search & announce server where seeders register live OpenWeight swarms and peers/agents search by model family, format, quantization, license, and size.
- **Cryptographic OpenWeight Verification (`modeltorrent.json`)**: Streaming SHA-256 checksums for every file, GGUF magic & SafeTensors JSON header validation, exact file-membership checks, and `O_NOFOLLOW` symlink protection.
- **Self-Documenting Human & Agent CLI**: Built-in `guide`, machine-readable `schema` (per-command flags, types, exit codes, and MCP tools), `doctor`, `completion`, `--dry-run`, single-document `--json` (including errors), typed `--ndjson` streaming events, and atomic `--ready-file` handshakes.
- **Built-in MCP Server (`modeltorrent mcp serve`)**: Exposes **13 typed JSON-Schema MCP tools** over stdio so Claude Desktop, Claude Code, Codex, Cursor, Windsurf, and Antigravity can search, inspect, verify, publish, and drive daemon downloads directly.

---

## Compatibility

### Regular BitTorrent Clients & Standard Torrents
**Yes — ModelTorrent is 100% standard BitTorrent v1 wire-protocol compatible.**
- **Interoperable with**: qBittorrent, Transmission, Deluge, Aria2, `rqbit`, libtorrent, WebTorrent (TCP), and any standard BitTorrent v1 client.
- **Downloading regular torrents**: `modeltorrent get` and `modeltorrent daemon add` work with any standard `.torrent` file, HTTP(S) `.torrent` URL, or `magnet:?xt=urn:btih:...` URI (just omit `--verify` if the torrent doesn't include a `modeltorrent.json` manifest).
- **Sharing ModelTorrent torrents with regular clients**: Any `.torrent` or magnet URI created by `modeltorrent publish` works directly in qBittorrent, Transmission, etc. — `modeltorrent.json` is simply stored as a normal file inside the torrent.
- **Publishing guard**: `modeltorrent publish` enforces an explicit `--license` and looks for OpenWeight model weights (`.gguf`, `.safetensors`, `.onnx`) by default; pass `--allow-unknown-format` if you ever need to package non-weight files.

### AI / LLM Inference Runtimes
Models stored in `models_dir` are standard unmodified files, so they work immediately with any local inference engine via `modeltorrent path`:
- **`llama.cpp`**: `llama-cli -m "$(modeltorrent path my-model --weight)"`
- **LM Studio / Ollama / Jan**: Point at `~/ModelTorrent/<model>` or import the `.gguf` returned by `modeltorrent path <id> --weight`.
- **vLLM / SGLang / Transformers / MLX (`mlx-lm`)**: Point directly at the SafeTensors directory returned by `modeltorrent path <id>`.
- **Whisper.cpp / ComfyUI / ONNX Runtime**: Works directly with `.safetensors`, `.gguf`, and `.onnx` files in `models_dir`.

### AI Agents & MCP Clients
- **MCP clients**: Claude Desktop, Claude Code, Codex, Cursor, Windsurf, Antigravity (via `modeltorrent mcp serve` and `modeltorrent mcp config`).
- **Shell / CI / Scripts**: Deterministic exit codes (`0`, `1`, `2`, `3`, `4`, `130`), single-document `--json`, typed one-line `--ndjson`, `--dry-run`, `--timeout`, and `--ready-file`.

---

## Installation

Requires Rust (`cargo` / `rustc` 1.85+ with edition 2024 support) on **Linux** or **macOS**:

```bash
git clone https://github.com/thefreeintelligencecompany/modeltorrent.git
cd modeltorrent
cargo install --path .
```

Or build an optimized stripped release binary:

```bash
cargo build --release
./target/release/modeltorrent doctor
```

---

## Quickstart

### 1. Configure Your Shared Models Directory
```bash
# Inspect environment and paths
modeltorrent doctor
modeltorrent config show

# Customize your shared OpenWeight folder and default Discovery Hub
modeltorrent config set models-dir ~/ModelTorrent
modeltorrent config set hub https://your-hub.example.org
```

### 2. Discover, Download & Verify OpenWeight Models
```bash
# Search the built-in OpenWeight directory or a live Discovery Hub
modeltorrent search qwen --format gguf --quant Q4_K_M
modeltorrent search qwen --hub https://your-hub.example.org

# Inspect a .torrent file, magnet URI, or catalog model ID without downloading
modeltorrent info ./my-model.torrent

# Preview a download without touching disk
modeltorrent get ./my-model.torrent --dry-run

# Download into models_dir and strictly verify SHA-256 + GGUF/SafeTensors headers
modeltorrent get ./my-model.torrent --verify

# Or pull directly by model ID from a live Discovery Hub
modeltorrent get live-openweight-qwen-0.5b --hub https://your-hub.example.org --verify

# Print the exact weight file path to launch in llama.cpp
llama-cli -m "$(modeltorrent path live-openweight-qwen-0.5b --weight)"
```

### 3. Publish & Seed Your Own OpenWeight Model
```bash
# Generate modeltorrent.json (SHA-256 + header check) + .torrent and start seeding
modeltorrent publish ./my-openweight-model \
  --license "Apache-2.0" \
  --family qwen \
  --params 7B \
  --seed \
  --hub https://your-hub.example.org

# Verify any local model directory against its modeltorrent.json manifest
modeltorrent verify ~/ModelTorrent/my-openweight-model
```

### 4. Run the Background Auto-Seeding Daemon
```bash
# Auto-seeds every OpenWeight model in models_dir and exposes loopback control API (127.0.0.1:7878)
modeltorrent daemon start --hub https://your-hub.example.org

# Control the running daemon from CLI (or via MCP)
modeltorrent daemon status
modeltorrent daemon add live-openweight-qwen-0.5b --hub https://your-hub.example.org
modeltorrent daemon pause 0
modeltorrent daemon resume 0
modeltorrent daemon rescan
```

**Control API auth.** The control API listens on loopback only and every request must send `Authorization: Bearer <token>`. On first start the daemon creates a random token in `daemon.token` next to `config.json` (`~/Library/Application Support/modeltorrent/daemon.token` on macOS, `~/.config/modeltorrent/daemon.token` on Linux) with mode `0600`; the CLI, TUI, and MCP tools read it automatically, and `MODELTORRENT_DAEMON_TOKEN` overrides it. The daemon also rejects requests whose `Host` is not a loopback name and any request carrying a browser `Origin` header, so web pages cannot drive it. To control a remote node, tunnel with `ssh -L 7878:127.0.0.1:7878 host` and set `MODELTORRENT_DAEMON_TOKEN` to that node's token.

### 5. Run a Live OpenWeight Discovery Hub
```bash
# Lightweight HTTP/JSON Discovery Hub (GET /v1/models, POST /v1/announce, GET /v1/catalog.json)
modeltorrent hub serve --listen 0.0.0.0:8787
```

---

## AI-Agent & MCP Server Integration

ModelTorrent is self-documenting for AI agents:

```bash
# Complete human + agent quickstart cookbook
modeltorrent guide

# Machine-readable JSON contract of all commands, flags, exit codes, and MCP tools
modeltorrent schema
modeltorrent schema --command get

# Generate shell tab completions (bash, zsh, fish, powershell)
modeltorrent completion zsh > _modeltorrent
```

### MCP Server Setup
Print a ready-to-paste MCP client configuration snippet:

```bash
modeltorrent mcp config
```

```json
{
  "mcpServers": {
    "modeltorrent": {
      "command": "modeltorrent",
      "args": ["mcp", "serve"]
    }
  }
}
```

#### Exposed MCP Tools (13)

| Tool | Mode | Description |
| --- | --- | --- |
| `search_openweight_models` | read-only | Search built-in/local catalogs or a live Discovery Hub (`hub_url`) |
| `inspect_openweight_model` | read-only | Inspect a catalog ID, `.torrent` file, or magnet URI without downloading |
| `list_local_models` | read-only | List local OpenWeight models in `models_dir` and manifest status |
| `get_model_path` | read-only | Resolve local model folder and primary weight file (`.gguf`/`.safetensors`/`.onnx`) |
| `verify_openweight_model` | read-only | Strictly verify SHA-256 digests, file membership, and GGUF/SafeTensors headers |
| `plan_publish_openweight_model` | read-only | Fast non-hashing publish preview (format, quant, piece size) |
| `publish_openweight_model` | mutates | Generate `modeltorrent.json` + `.torrent` + magnet URI (requires OpenWeight `license`) |
| `catalog_status` | read-only | Inspect indexed model counts and configured community feeds |
| `doctor` | read-only | Check OS/arch, config, `models_dir`, catalog, and TCP socket binding |
| `get_cli_guide` | read-only | Return the full CLI cookbook and JSON schema |
| `daemon_status` | read-only | Query the running daemon for active swarms, speeds, peers, and progress |
| `daemon_download_model` | mutates | Queue an async OpenWeight download in the running daemon |
| `daemon_control_transfer` | mutates | Pause/resume a transfer by ID or rescan `models_dir` for new models |

---

## Exit Codes

| Code | Name | Meaning |
| --- | --- | --- |
| `0` | `ok` | Command succeeded |
| `1` | `runtime_error` | Network, BitTorrent session, or filesystem error |
| `2` | `usage_error` | Invalid flags, rate string, regex, piece size, or non-loopback daemon bind |
| `3` | `verification_failed` | SHA-256 mismatch, missing/extra files, or corrupt GGUF/SafeTensors header |
| `4` | `not_found` | Catalog model ID, `.torrent` file, or target path not found |
| `130` | `interrupted` | Transfer interrupted by Ctrl-C before completion |

---

## Architecture

ModelTorrent is structured as a reusable Rust library (`src/lib.rs`) + thin CLI binary (`src/main.rs`) so a TUI, desktop GUI, or web frontend can plug directly into the same core:

- `src/engine.rs` — `librqbit` 9.1 session wrapper, piece-size auto-tuning, metainfo inspection, live stats
- `src/manifest.rs` — OpenWeight `modeltorrent.json` SHA-256 builder & strict verifier (`O_NOFOLLOW`, GGUF/SafeTensors headers)
- `src/catalog.rs` — OpenWeight model catalog & bounded HTTPS/local feed loader
- `src/hub.rs` — Live OpenWeight Discovery Hub (`axum`) + HTTP client
- `src/daemon.rs` — Persistent auto-seeding daemon + loopback control API
- `src/mcp.rs` — Official `rmcp` 3.13 stdio MCP server (13 tools)
- `src/cli.rs`, `src/docs.rs`, `src/error.rs`, `src/ui.rs`, `src/config.rs` — Self-documenting CLI, schema, atomic config, and terminal UI

## License

Dual-licensed under **MIT** or **Apache-2.0**. ModelTorrent is designed for distributing legitimate **OpenWeight** AI/ML models under their respective open licenses.
