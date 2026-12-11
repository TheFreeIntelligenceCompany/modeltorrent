use serde::Serialize;

use crate::mcp::{mcp_tool_catalog, McpToolSummary};

/// Machine-readable argument/flag specification for a CLI subcommand.
#[derive(Debug, Serialize)]
pub struct ArgSpec {
    pub name: &'static str,
    pub flag: Option<&'static str>,
    pub value_type: &'static str,
    pub required: bool,
    pub default: Option<&'static str>,
    pub description: &'static str,
}

/// Machine-readable command specification emitted by `modeltorrent schema`.
#[derive(Debug, Serialize)]
pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
    pub mutates_disk: bool,
    pub network: bool,
    pub args: Vec<ArgSpec>,
    pub example: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ExitCodeSpec {
    pub code: i32,
    pub name: &'static str,
    pub meaning: &'static str,
}

#[derive(Debug, Serialize)]
pub struct EnvVarSpec {
    pub name: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Serialize)]
pub struct CliSchema {
    pub name: &'static str,
    pub version: &'static str,
    pub purpose: &'static str,
    pub global_flags: &'static [&'static str],
    pub env_vars: Vec<EnvVarSpec>,
    pub exit_codes: Vec<ExitCodeSpec>,
    pub commands: Vec<CommandSpec>,
    pub mcp_tools: Vec<McpToolSummary>,
}

/// Return the machine-readable CLI & MCP contract for agents, scripts, and future UI frontends.
pub fn build_schema() -> CliSchema {
    CliSchema {
        name: "modeltorrent",
        version: env!("CARGO_PKG_VERSION"),
        purpose: "Peer-to-peer BitTorrent CLI and MCP server for discovering, downloading, verifying, and seeding OpenWeight AI/ML models.",
        global_flags: &[
            "--json (single structured JSON document on stdout; errors emit structured JSON + non-zero exit code)",
            "--config <path> / env MODELTORRENT_CONFIG (override config JSON path)",
            "--non-interactive / env MODELTORRENT_NON_INTERACTIVE (disable ANSI spinners and progress bars)",
        ],
        env_vars: vec![
            EnvVarSpec {
                name: "MODELTORRENT_CONFIG",
                description: "Override the path to config.json.",
            },
            EnvVarSpec {
                name: "MODELTORRENT_DAEMON_TOKEN",
                description: "Bearer token for the daemon control API (overrides the daemon.token file next to config.json).",
            },
            EnvVarSpec {
                name: "MODELTORRENT_NON_INTERACTIVE",
                description: "Disable spinners and interactive progress bars when set.",
            },
            EnvVarSpec {
                name: "RUST_LOG",
                description: "Control diagnostic tracing verbosity written to stderr (default: warn).",
            },
        ],
        exit_codes: vec![
            ExitCodeSpec { code: 0, name: "ok", meaning: "Command completed successfully." },
            ExitCodeSpec { code: 1, name: "runtime_error", meaning: "Network, BitTorrent session, or filesystem error." },
            ExitCodeSpec { code: 2, name: "usage_error", meaning: "Invalid CLI arguments, rate limit, regex, or piece size." },
            ExitCodeSpec { code: 3, name: "verification_failed", meaning: "SHA-256 mismatch, missing/extra file, or invalid GGUF/SafeTensors header." },
            ExitCodeSpec { code: 4, name: "not_found", meaning: "Catalog model ID, .torrent file, or target path does not exist." },
            ExitCodeSpec { code: 130, name: "interrupted", meaning: "Transfer interrupted by SIGINT/Ctrl-C before completion." },
        ],
        commands: vec![
            CommandSpec {
                name: "search",
                aliases: &[],
                summary: "Search the OpenWeight model catalog by query, family, format, quant, license, or max size.",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "query", flag: None, value_type: "string", required: false, default: None, description: "Free-text search query." },
                    ArgSpec { name: "format", flag: Some("--format"), value_type: "string", required: false, default: None, description: "Filter by weight format (gguf, safetensors, onnx)." },
                    ArgSpec { name: "quant", flag: Some("--quant"), value_type: "string", required: false, default: None, description: "Filter by quantization tag (Q4_K_M, BF16, FP8, ...)." },
                    ArgSpec { name: "family", flag: Some("--family"), value_type: "string", required: false, default: None, description: "Filter by model family (llama, qwen, deepseek, ...)." },
                    ArgSpec { name: "license", flag: Some("--license"), value_type: "string", required: false, default: None, description: "Filter by OpenWeight license substring." },
                    ArgSpec { name: "max_size_gb", flag: Some("--max-size-gb"), value_type: "f64", required: false, default: None, description: "Maximum model size in GiB." },
                    ArgSpec { name: "catalog", flag: Some("--catalog"), value_type: "string[]", required: false, default: None, description: "Extra catalog JSON URLs or local paths." },
                ],
                example: "modeltorrent search qwen --format gguf --quant Q4_K_M --json",
            },
            CommandSpec {
                name: "info",
                aliases: &[],
                summary: "Inspect a .torrent file, catalog model ID, or magnet URI without downloading.",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "source", flag: None, value_type: "string", required: true, default: None, description: "Catalog model ID, .torrent file path, or magnet URI." },
                    ArgSpec { name: "catalog", flag: Some("--catalog"), value_type: "string[]", required: false, default: None, description: "Extra catalog JSON URLs or local paths." },
                ],
                example: "modeltorrent info ./model.torrent --json",
            },
            CommandSpec {
                name: "get",
                aliases: &["download", "pull"],
                summary: "Download an OpenWeight model by catalog ID, magnet URI, or .torrent path/URL.",
                mutates_disk: true,
                network: true,
                args: vec![
                    ArgSpec { name: "source", flag: None, value_type: "string", required: true, default: None, description: "Catalog ID, magnet URI, HTTP(S) .torrent URL, or local .torrent path." },
                    ArgSpec { name: "output", flag: Some("--output"), value_type: "path", required: false, default: Some("<download_dir>"), description: "Parent directory for per-torrent isolated model folder." },
                    ArgSpec { name: "only", flag: Some("--only"), value_type: "regex", required: false, default: None, description: "Only download files matching regex (incompatible with --verify)." },
                    ArgSpec { name: "verify", flag: Some("--verify"), value_type: "bool", required: false, default: Some("false"), description: "Strictly verify modeltorrent.json SHA-256 & headers after download." },
                    ArgSpec { name: "dry_run", flag: Some("--dry-run"), value_type: "bool", required: false, default: Some("false"), description: "Preview download plan without touching disk or network." },
                    ArgSpec { name: "overwrite", flag: Some("--overwrite"), value_type: "bool", required: false, default: Some("false"), description: "Allow overwriting existing files." },
                    ArgSpec { name: "seed", flag: Some("--seed"), value_type: "bool", required: false, default: Some("false"), description: "Keep seeding after completion." },
                    ArgSpec { name: "ratio", flag: Some("--ratio"), value_type: "f64", required: false, default: None, description: "Seed until upload/download ratio is reached." },
                    ArgSpec { name: "peer", flag: Some("--peer"), value_type: "ip:port[]", required: false, default: None, description: "Direct initial peer addresses for LAN/private swarms." },
                    ArgSpec { name: "ndjson", flag: Some("--ndjson"), value_type: "bool", required: false, default: Some("false"), description: "Stream typed one-line JSON events (progress, complete, error); conflicts with --json." },
                    ArgSpec { name: "timeout", flag: Some("--timeout"), value_type: "u64", required: false, default: Some("0"), description: "Timeout in seconds (0 = unlimited)." },
                ],
                example: "modeltorrent get ./model.torrent --output ./models --verify --peer 10.0.0.5:6881",
            },
            CommandSpec {
                name: "publish",
                aliases: &["create"],
                summary: "Generate modeltorrent.json SHA-256 manifest + .torrent for an OpenWeight model and optionally seed.",
                mutates_disk: true,
                network: false,
                args: vec![
                    ArgSpec { name: "path", flag: None, value_type: "path", required: true, default: None, description: "Local OpenWeight model directory or weight file." },
                    ArgSpec { name: "license", flag: Some("--license"), value_type: "string", required: true, default: None, description: "Explicit OpenWeight license identifier (e.g. Apache-2.0, MIT)." },
                    ArgSpec { name: "output", flag: Some("--output"), value_type: "path", required: false, default: Some("<name>.torrent"), description: "Destination .torrent path." },
                    ArgSpec { name: "dry_run", flag: Some("--dry-run"), value_type: "bool", required: false, default: Some("false"), description: "Fast non-hashing preview of manifest & torrent plan." },
                    ArgSpec { name: "seed", flag: Some("--seed"), value_type: "bool", required: false, default: Some("false"), description: "Start seeding immediately after creation." },
                    ArgSpec { name: "ready_file", flag: Some("--ready-file"), value_type: "path", required: false, default: None, description: "Atomically write JSON readiness file once live (requires --seed)." },
                    ArgSpec { name: "register", flag: Some("--register"), value_type: "bool", required: false, default: Some("false"), description: "Register model in local OpenWeight catalog." },
                ],
                example: "modeltorrent publish ./my-openweight-model --license Apache-2.0 --seed --ready-file /tmp/seed.json",
            },
            CommandSpec {
                name: "seed",
                aliases: &[],
                summary: "Seed an existing OpenWeight model directory, weight file, or .torrent to peers.",
                mutates_disk: false,
                network: true,
                args: vec![
                    ArgSpec { name: "target", flag: None, value_type: "path", required: true, default: None, description: "Model directory, weight file, or .torrent file." },
                    ArgSpec { name: "data_dir", flag: Some("--data-dir"), value_type: "path", required: false, default: None, description: "Data directory when seeding from a .torrent file." },
                    ArgSpec { name: "listen_port", flag: Some("--listen-port"), value_type: "u16", required: false, default: Some("0"), description: "TCP/uTP listen port (0 = ephemeral)." },
                    ArgSpec { name: "ready_file", flag: Some("--ready-file"), value_type: "path", required: false, default: None, description: "Atomically write JSON readiness file once live." },
                    ArgSpec { name: "ndjson", flag: Some("--ndjson"), value_type: "bool", required: false, default: Some("false"), description: "Stream typed one-line JSON events (ready, progress, error)." },
                ],
                example: "modeltorrent seed ./my-openweight-model --listen-port 6881 --ready-file /tmp/seed.json",
            },
            CommandSpec {
                name: "verify",
                aliases: &[],
                summary: "Verify SHA-256 checksums, exact file membership, and GGUF/SafeTensors headers against modeltorrent.json.",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "path", flag: None, value_type: "path", required: true, default: None, description: "Model directory or modeltorrent.json path." },
                ],
                example: "modeltorrent verify ./models/my-openweight-model --json",
            },
            CommandSpec {
                name: "list",
                aliases: &["ls"],
                summary: "List locally downloaded OpenWeight models, sizes, and manifest status in models_dir.",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "dir", flag: Some("--dir"), value_type: "path", required: false, default: Some("<models_dir>"), description: "Directory to inspect." },
                ],
                example: "modeltorrent list --json",
            },
            CommandSpec {
                name: "path",
                aliases: &[],
                summary: "Print the local directory or primary weight file (--weight) for a model inside models_dir.",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "name", flag: None, value_type: "string", required: true, default: None, description: "Model name inside models_dir." },
                    ArgSpec { name: "weight", flag: Some("--weight"), value_type: "bool", required: false, default: Some("false"), description: "Return primary .gguf/.safetensors/.onnx file path." },
                ],
                example: "modeltorrent path my-openweight-model --weight",
            },
            CommandSpec {
                name: "rm",
                aliases: &["remove"],
                summary: "Remove a locally stored OpenWeight model from models_dir.",
                mutates_disk: true,
                network: false,
                args: vec![
                    ArgSpec { name: "name", flag: None, value_type: "string", required: true, default: None, description: "Model name inside models_dir." },
                ],
                example: "modeltorrent rm my-openweight-model",
            },
            CommandSpec {
                name: "config",
                aliases: &[],
                summary: "Show, set, or unset persistent config (models-dir, hub, max-down, max-up, ratio, daemon-port).",
                mutates_disk: true,
                network: false,
                args: vec![
                    ArgSpec { name: "action", flag: None, value_type: "show|set|unset", required: true, default: None, description: "Configuration operation." },
                ],
                example: "modeltorrent config set models-dir ~/ModelTorrent",
            },
            CommandSpec {
                name: "daemon",
                aliases: &[],
                summary: "Run or control the persistent background daemon (auto-seeds models_dir + loopback control API; every request needs the bearer token from daemon.token next to config.json).",
                mutates_disk: true,
                network: true,
                args: vec![
                    ArgSpec { name: "action", flag: None, value_type: "start|status|add|pause|resume|rescan", required: true, default: None, description: "Daemon lifecycle or control subcommand." },
                ],
                example: "modeltorrent daemon start --hub http://127.0.0.1:8787",
            },
            CommandSpec {
                name: "catalog",
                aliases: &[],
                summary: "Manage community OpenWeight catalog JSON feeds (list, add, remove, export).",
                mutates_disk: true,
                network: false,
                args: vec![
                    ArgSpec { name: "action", flag: None, value_type: "list|add|remove|export", required: true, default: None, description: "Catalog management subcommand." },
                ],
                example: "modeltorrent catalog add https://example.org/openweight-catalog.json",
            },
            CommandSpec {
                name: "mcp",
                aliases: &[],
                summary: "Run or inspect the built-in Model Context Protocol (MCP) server for AI agents (serve, tools, config).",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "action", flag: None, value_type: "serve|tools|config", required: true, default: None, description: "Start stdio MCP server, list exposed tools, or print client config JSON." },
                ],
                example: "modeltorrent mcp serve",
            },
            CommandSpec {
                name: "hub",
                aliases: &[],
                summary: "Run a live OpenWeight Discovery Hub where seeders announce and peers/agents search.",
                mutates_disk: false,
                network: true,
                args: vec![
                    ArgSpec { name: "listen", flag: Some("--listen"), value_type: "ip:port", required: false, default: Some("0.0.0.0:8787"), description: "Socket address for the discovery hub HTTP API." },
                ],
                example: "modeltorrent hub serve --listen 0.0.0.0:8787",
            },
            CommandSpec {
                name: "doctor",
                aliases: &[],
                summary: "Run environment, disk, config, and BitTorrent socket diagnostics.",
                mutates_disk: false,
                network: false,
                args: vec![],
                example: "modeltorrent doctor --json",
            },
            CommandSpec {
                name: "guide",
                aliases: &[],
                summary: "Print a concise human + AI-agent quickstart cookbook.",
                mutates_disk: false,
                network: false,
                args: vec![],
                example: "modeltorrent guide --json",
            },
            CommandSpec {
                name: "schema",
                aliases: &[],
                summary: "Print the machine-readable CLI + MCP contract as JSON (optionally filtered with --command).",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "command", flag: Some("--command"), value_type: "string", required: false, default: None, description: "Filter schema to a single subcommand." },
                ],
                example: "modeltorrent schema --command get",
            },
            CommandSpec {
                name: "completion",
                aliases: &[],
                summary: "Generate shell completion scripts (bash, zsh, fish, powershell).",
                mutates_disk: false,
                network: false,
                args: vec![
                    ArgSpec { name: "shell", flag: None, value_type: "bash|zsh|fish|powershell", required: true, default: None, description: "Target shell." },
                ],
                example: "modeltorrent completion zsh > _modeltorrent",
            },
        ],
        mcp_tools: mcp_tool_catalog(),
    }
}

/// Human-readable quickstart cookbook printed by `modeltorrent guide`.
pub fn render_guide_text() -> String {
    r#"ModelTorrent — Quickstart, Agent & MCP Guide (OpenWeight AI/ML Models)
======================================================================

1. DISCOVER OPENWEIGHT MODELS
   modeltorrent search llama --format gguf --quant Q4_K_M
   modeltorrent info llama-3.3-70b-instruct-q4_k_m

2. DOWNLOAD & VERIFY (HUMAN OR AGENT)
   # Preview files before downloading (--dry-run)
   modeltorrent get ./model.torrent --dry-run

   # Download full OpenWeight model, verify SHA-256 + GGUF header, then seed to ratio 2.0
   modeltorrent get ./model.torrent --output ./models --verify --ratio 2.0

   # Or selectively download only one quantization (without full-directory --verify)
   modeltorrent get ./model.torrent --output ./models --only "Q4_K_M"

   # Direct peer-to-peer transfer (LAN / private cluster / multi-node sandbox)
   modeltorrent get ./model.torrent --peer 10.0.0.2:6881 --no-dht --no-trackers --verify

3. PUBLISH & SEED YOUR OWN OPENWEIGHT MODEL
   # Creates modeltorrent.json (SHA-256 + GGUF/SafeTensors check) + .torrent and seeds
   modeltorrent publish ./my-openweight-model --license "Apache-2.0" --seed --ready-file /tmp/seed.json

4. MCP SERVER FOR AI AGENTS (CLAUDE, CODEX, CURSOR, ANTIGRAVITY)
   # Start the official stdio MCP server (JSON-RPC 2.0 over stdin/stdout)
   modeltorrent mcp serve

   # List all MCP tools exposed by ModelTorrent
   modeltorrent mcp tools --json

   # Print ready-to-paste MCP client config JSON
   modeltorrent mcp config

5. AGENT & AUTOMATION TIPS
   - Pass `--json` to any command for a single deterministic JSON document (including errors).
   - Pass `--ndjson` (mutually exclusive with `--json`) to `get` or `seed` for typed one-line
     events: `ready`, `progress`, `complete`, `error`.
   - Pass `--ready-file <path>` to `publish --seed` or `seed` to atomically write
     `{"infohash", "magnet_uri", "listen_port", "torrent_path"}` once the seed is LIVE.
   - Progress bars and ANSI colors auto-disable when stdout is piped (not a TTY).
   - Run `modeltorrent schema` (or `modeltorrent schema --command get`) for the full JSON contract.
   - Run `modeltorrent completion zsh` (or bash/fish/powershell) for tab completion.

6. EXIT CODES
   0    ok                   Command succeeded
   1    runtime_error        Network, session, or I/O error
   2    usage_error          Invalid flags, rate, regex, or piece size
   3    verification_failed  SHA-256 mismatch, extra/missing files, or corrupt header
   4    not_found            Model ID, .torrent, or path not found
   130  interrupted          Transfer interrupted before completion (Ctrl-C)
"#
    .to_string()
}
