# ModelTorrent

**ModelTorrent** is a high-performance, cross-platform (Linux & macOS) Rust CLI and **MCP (Model Context Protocol) server** for discovering, downloading, verifying, and seeding **OpenWeight** AI/ML models over modern BitTorrent.

Built on [`librqbit`](https://github.com/ikatson/rqbit) and the official Rust [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk) SDK, ModelTorrent is designed to be equally effortless for **humans** and **AI agents**:
- **Modern BitTorrent Engine**: Pure Rust async I/O (`tokio`), DHT, uTP, UPnP, Local Service Discovery (LSD), HTTP/UDP trackers, magnet links, per-torrent directory isolation, and selective file downloads.
- **OpenWeight Model Catalog**: Search and filter OpenWeight models (Llama, Qwen, DeepSeek, Mistral, Gemma, Whisper, etc.) by architecture family, format (`gguf`, `safetensors`, `onnx`), quantization (`Q4_K_M`, `BF16`, `FP8`, ...), license, and size — plus custom community JSON feeds.
- **Cryptographic OpenWeight Verification**: Automatic SHA-256 manifest (`modeltorrent.json`) generation, GGUF/SafeTensors header validation, exact file-membership checks, and `O_NOFOLLOW` symlink protection.
- **Self-Documenting CLI**: Built-in `guide`, machine-readable `schema` (with per-command flags, types, exit codes, and MCP tools), `doctor`, `completion`, `--dry-run`, single-document `--json`, typed `--ndjson` streaming events, and atomic `--ready-file` handshakes.
- **Built-in MCP Server (`modeltorrent mcp serve`)**: Exposes 9 typed JSON-Schema MCP tools over stdio so Claude Code, Codex, Cursor, Antigravity, or any MCP client can query and operate ModelTorrent directly.

## Quickstart (Human)

```bash
# Built-in cookbook & environment check
modeltorrent guide
modeltorrent doctor

# Search & inspect OpenWeight models
modeltorrent search qwen --format gguf --quant Q4_K_M
modeltorrent info qwen2.5-coder-32b-instruct-q4_k_m

# Package a local OpenWeight model into modeltorrent.json + .torrent and seed
modeltorrent publish ./my-openweight-model --license "Apache-2.0" --seed

# Download & strictly verify SHA-256 + GGUF/SafeTensors headers
modeltorrent get ./my-openweight-model.torrent --output ./models --verify

# Generate shell tab completions
modeltorrent completion zsh > _modeltorrent
```

## AI-Agent & Automation Usage

```bash
# Discover the complete CLI & MCP contract in one call
modeltorrent schema
modeltorrent schema --command get

# Single deterministic JSON output (errors also return a single JSON object)
modeltorrent search llama --json
modeltorrent verify ./models/my-openweight-model --json

# Stream typed one-line NDJSON events (progress, complete, error)
modeltorrent get ./model.torrent --peer 10.0.0.2:6881 --no-dht --no-trackers --verify --ndjson

# Multi-node orchestration with atomic readiness handshake (written only when seed is LIVE)
modeltorrent seed ./my-openweight-model --listen-port 6881 --ready-file /tmp/seed.json
```

### Exit Codes

| Code | Name | Meaning |
| --- | --- | --- |
| `0` | `ok` | Command succeeded |
| `1` | `runtime_error` | Network, BitTorrent session, or filesystem error |
| `2` | `usage_error` | Invalid flags, rate string, regex, or piece size |
| `3` | `verification_failed` | SHA-256 mismatch, extra/missing files, or corrupt GGUF/SafeTensors header |
| `4` | `not_found` | Catalog model ID, `.torrent` file, or target path not found |
| `130` | `interrupted` | Transfer interrupted by Ctrl-C before completion |

## MCP Server for AI Agents

ModelTorrent ships an official stdio **Model Context Protocol** server (`modeltorrent mcp serve`):

```bash
# Print ready-to-paste MCP client configuration JSON
modeltorrent mcp config

# List all exposed MCP tools
modeltorrent mcp tools --json
```

Example MCP client configuration (`claude_desktop_config.json`, Cursor, Codex, Antigravity):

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

### Exposed MCP Tools
- `search_openweight_models` *(read-only)* — Search OpenWeight catalog by query, family, format, quant, license, max size.
- `inspect_openweight_model` *(read-only)* — Inspect catalog model ID, `.torrent` file, or magnet URI without downloading.
- `list_local_models` *(read-only)* — List locally downloaded OpenWeight models and manifest status.
- `verify_openweight_model` *(read-only)* — Strictly verify SHA-256 checksums, file membership, and GGUF/SafeTensors headers.
- `plan_publish_openweight_model` *(read-only)* — Fast non-hashing publish preview (format, quant, piece size).
- `publish_openweight_model` — Generate `modeltorrent.json` + `.torrent` + magnet URI (requires explicit OpenWeight `license`).
- `catalog_status` *(read-only)* — Inspect indexed model counts and configured community feeds.
- `doctor` *(read-only)* — Check OS/arch, config, catalog, and local BitTorrent TCP bind capability.
- `get_cli_guide` *(read-only)* — Retrieve the complete CLI cookbook and JSON command schema.

## License

Dual-licensed under MIT or Apache-2.0. ModelTorrent is designed exclusively for distributing legitimate **OpenWeight** AI/ML models under their respective open licenses.
