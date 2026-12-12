use std::io::IsTerminal;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine as _;
use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::{generate, Shell};

use crate::catalog::{upsert_local_entry, CatalogEntry, CatalogFeed, ModelCatalog, SearchFilter};
use crate::config::{parse_rate_bps, resolve_local_model, AppConfig};
use crate::daemon::{run_daemon, DaemonAddRequest, DaemonClient, DaemonConfig};
use crate::docs::{build_schema, render_guide_text};
use crate::engine::{
    inspect_torrent_bytes, snapshot_stats, DownloadOptions, EngineConfig, ModelTorrentEngine,
};
use crate::error::{AppError, ExitCode};
use crate::hub::{serve_hub, AnnounceRequest, HubClient};
use crate::manifest::{
    build_manifest, plan_publish, verify_directory, write_manifest, ManifestBuildOptions,
    ModelFormat,
};
use crate::mcp::{mcp_client_config_snippet, mcp_tool_catalog, serve_stdio};
use crate::ui::{
    create_download_bar, format_bytes, format_speed, render_catalog_table,
    render_torrent_inspection, render_verification_report, update_download_bar,
};

/// ModelTorrent — high-performance BitTorrent CLI for OpenWeight AI/ML models.
#[derive(Debug, Parser)]
#[command(
    name = "modeltorrent",
    version,
    about = "Fast peer-to-peer BitTorrent CLI for discovering, downloading, verifying, and seeding OpenWeight AI/ML models",
    long_about = "ModelTorrent is a high-performance, pure-Rust BitTorrent CLI (powered by librqbit) built specifically for distributing legitimate OpenWeight AI/ML models (GGUF, SafeTensors, ONNX).\n\nDesigned for both humans (rich tables, progress bars, clear hints) and AI agents (--json, --ndjson, --dry-run, --ready-file, deterministic exit codes, `guide`, and `schema`).",
    after_help = "QUICKSTART:\n  modeltorrent search qwen --format gguf\n  modeltorrent publish ./my-openweight-model --license Apache-2.0 --seed\n  modeltorrent get ./my-openweight-model.torrent --verify\n  modeltorrent mcp serve      # Start stdio MCP server for AI agents\n  modeltorrent guide          # Full human & agent cookbook\n  modeltorrent schema         # Machine-readable JSON command & MCP contract"
)]
pub struct Cli {
    /// Emit a single machine-readable JSON document on stdout (errors also emit structured JSON).
    #[arg(long, global = true)]
    pub json: bool,

    /// Disable interactive spinners, progress bars, and ANSI status lines (auto-enabled when piped).
    #[arg(long, global = true, env = "MODELTORRENT_NON_INTERACTIVE")]
    pub non_interactive: bool,

    /// Override the ModelTorrent config file path.
    #[arg(long, global = true, env = "MODELTORRENT_CONFIG")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    pub fn is_ndjson(&self) -> bool {
        match &self.command {
            Command::Get(a) => a.ndjson,
            Command::Seed(a) => a.ndjson,
            _ => false,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Search the OpenWeight model catalog (built-in, local, and community feeds).
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent search llama --format gguf --quant Q4_K_M\n  modeltorrent search --license Apache-2.0 --max-size-gb 25 --json"
    )]
    Search(SearchArgs),

    /// Inspect a .torrent file, catalog model ID, or magnet URI without downloading.
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent info qwen2.5-coder-32b-instruct-q4_k_m\n  modeltorrent info ./my-openweight.torrent --json"
    )]
    Info(InfoArgs),

    /// Download an OpenWeight model by catalog ID, magnet URI, or .torrent file/URL.
    #[command(
        visible_alias = "download",
        visible_alias = "pull",
        after_help = "EXAMPLES:\n  modeltorrent get ./model.torrent --dry-run\n  modeltorrent get ./model.torrent --output ./models --verify\n  modeltorrent get ./model.torrent --output ./models --only 'Q4_K_M'\n  modeltorrent get ./model.torrent --peer 10.0.0.2:6881 --no-dht --no-trackers --ndjson"
    )]
    Get(GetArgs),

    /// Package a local OpenWeight model directory/file into a .torrent + SHA-256 manifest.
    #[command(
        visible_alias = "create",
        after_help = "EXAMPLES:\n  modeltorrent publish ./my-openweight-model --license Apache-2.0\n  modeltorrent publish ./my-openweight-model --license Apache-2.0 --seed --listen-port 6881 --ready-file /tmp/seed.json"
    )]
    Publish(PublishArgs),

    /// Seed a local OpenWeight model directory, weight file, or .torrent to peers.
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent seed ./my-openweight-model --listen-port 6881\n  modeltorrent seed ./my-openweight.torrent --data-dir ./models --ready-file /tmp/seed.json"
    )]
    Seed(SeedArgs),

    /// Verify a downloaded OpenWeight model directory against its modeltorrent.json manifest.
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent verify ./models/my-openweight-model\n  modeltorrent verify ./models/my-openweight-model --json"
    )]
    Verify(VerifyArgs),

    /// List locally downloaded OpenWeight models and manifest status.
    #[command(visible_alias = "ls")]
    List(ListArgs),

    /// Print the local filesystem path (or primary weight file with --weight) for a model in models_dir.
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent path my-openweight-model\n  llama-cli -m \"$(modeltorrent path my-openweight-model --weight)\""
    )]
    Path(PathArgs),

    /// Remove a locally stored OpenWeight model from models_dir.
    #[command(visible_alias = "remove")]
    Rm(RmArgs),

    /// View or update persistent ModelTorrent configuration (models_dir, default hub, rate limits, daemon port).
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent config show\n  modeltorrent config set models-dir ~/ModelTorrent\n  modeltorrent config set hub https://hub.example.org"
    )]
    Config(ConfigArgs),

    /// Run or control the persistent background ModelTorrent daemon (auto-seeds models_dir + local control API).
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent daemon start --hub http://127.0.0.1:8787\n  modeltorrent daemon status --json\n  modeltorrent daemon add qwen-0.5b --hub http://127.0.0.1:8787"
    )]
    Daemon(DaemonArgs),

    /// Launch a persistent interactive terminal UI (TUI) for viewing and controlling OpenWeight torrents.
    #[command(
        visible_alias = "top",
        visible_alias = "ui",
        after_help = "EXAMPLES:\n  modeltorrent tui\n  modeltorrent top --daemon http://127.0.0.1:7878 --refresh-ms 1000"
    )]
    Tui(TuiArgs),

    /// Manage community OpenWeight catalog sources (JSON URLs or local files).
    Catalog(CatalogArgs),

    /// Run or inspect the built-in Model Context Protocol (MCP) server for AI agents.
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent mcp serve\n  modeltorrent mcp tools --json\n  modeltorrent mcp config"
    )]
    Mcp(McpArgs),

    /// Run a live OpenWeight Discovery Hub where seeders announce and peers/agents search.
    #[command(
        after_help = "EXAMPLES:\n  modeltorrent hub serve --listen 0.0.0.0:8787\n  modeltorrent search qwen --hub http://127.0.0.1:8787"
    )]
    Hub(HubArgs),

    /// Run self-diagnostics on config, directories, catalog, and local BitTorrent socket binding.
    Doctor,

    /// Print a concise human + AI-agent quickstart cookbook (supports --json).
    Guide,

    /// Print the machine-readable JSON contract of all commands, flags, exit codes, and MCP tools.
    Schema(SchemaArgs),

    /// Generate shell tab-completion scripts (bash, zsh, fish, powershell).
    Completion(CompletionArgs),
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Free-text search query (matches ID, name, family, tags, description).
    pub query: Option<String>,
    /// Filter by weight format (e.g. gguf, safetensors, onnx).
    #[arg(long)]
    pub format: Option<String>,
    /// Filter by quantization (e.g. Q4_K_M, Q8_0, BF16, FP8).
    #[arg(long)]
    pub quant: Option<String>,
    /// Filter by model family (e.g. llama, qwen, deepseek, mistral, gemma, whisper).
    #[arg(long)]
    pub family: Option<String>,
    /// Filter by OpenWeight license substring (e.g. Apache-2.0, MIT).
    #[arg(long)]
    pub license: Option<String>,
    /// Maximum model size in GiB.
    #[arg(long)]
    pub max_size_gb: Option<f64>,
    /// Additional catalog JSON URL or local file to include in this search.
    #[arg(long)]
    pub catalog: Vec<String>,
    /// Live OpenWeight Discovery Hub URL (e.g. http://127.0.0.1:8787) to query for active swarms.
    #[arg(long, env = "MODELTORRENT_HUB")]
    pub hub: Option<String>,
}

#[derive(Debug, Args)]
pub struct InfoArgs {
    /// Catalog model ID, path to a .torrent file, or magnet URI.
    pub source: String,
    /// Additional catalog JSON URL or local file to search for IDs.
    #[arg(long)]
    pub catalog: Vec<String>,
}

#[derive(Debug, Args)]
pub struct GetArgs {
    /// Catalog model ID, magnet URI, HTTP(S) .torrent URL, or local .torrent file path.
    pub source: String,
    /// Parent directory where the model's per-torrent folder will be downloaded.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Only download files matching this regex (cannot be combined with full-directory --verify).
    #[arg(long)]
    pub only: Option<String>,
    /// Allow overwriting existing files (required when resuming into an existing directory).
    #[arg(long)]
    pub overwrite: bool,
    /// Preview resolved source and file list without downloading anything to disk.
    #[arg(long)]
    pub dry_run: bool,
    /// Keep seeding the OpenWeight model after download completes.
    #[arg(long)]
    pub seed: bool,
    /// Target upload/download share ratio before stopping (implies --seed).
    #[arg(long)]
    pub ratio: Option<f64>,
    /// Maximum download rate (e.g. "50M", "10MB/s").
    #[arg(long)]
    pub max_down: Option<String>,
    /// Maximum upload rate (e.g. "20M", "5MB/s").
    #[arg(long)]
    pub max_up: Option<String>,
    /// Explicit initial peer address (ip:port) for direct LAN or private swarm transfers.
    #[arg(long = "peer")]
    pub peers: Vec<SocketAddr>,
    /// Local IP address to bind BitTorrent TCP/uTP listener to.
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
    pub listen_ip: IpAddr,
    /// Listen port for BitTorrent TCP/uTP (0 = OS-assigned ephemeral port).
    #[arg(long, default_value_t = 0)]
    pub listen_port: u16,
    /// Disable DHT peer discovery (useful for LAN-only or private swarm testing).
    #[arg(long)]
    pub no_dht: bool,
    /// Disable HTTP/UDP trackers (useful with --peer or DHT-only swarms).
    #[arg(long)]
    pub no_trackers: bool,
    /// Disable UPnP port forwarding.
    #[arg(long)]
    pub no_upnp: bool,
    /// Strictly verify modeltorrent.json SHA-256 manifest after download (fails exit 3 if missing/invalid).
    #[arg(long)]
    pub verify: bool,
    /// Emit typed newline-delimited JSON events (`progress`, `complete`, `error`); conflicts with --json.
    #[arg(long, conflicts_with = "json")]
    pub ndjson: bool,
    /// Maximum seconds to wait for download completion before timing out (0 = no timeout).
    #[arg(long, default_value_t = 0)]
    pub timeout: u64,
    /// Additional catalog JSON URL or local file to resolve model IDs.
    #[arg(long)]
    pub catalog: Vec<String>,
    /// Live OpenWeight Discovery Hub URL to resolve model ID, .torrent, and active seeder peers.
    #[arg(long, env = "MODELTORRENT_HUB")]
    pub hub: Option<String>,
}

#[derive(Debug, Args)]
pub struct PublishArgs {
    /// Path to an OpenWeight model directory or single weight file (.gguf / .safetensors / .onnx).
    pub path: PathBuf,
    /// Output path for the generated .torrent file (defaults to <name>.torrent).
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Display name embedded in the .torrent and manifest.
    #[arg(long)]
    pub name: Option<String>,
    /// Model family (e.g. llama, qwen, deepseek, mistral).
    #[arg(long)]
    pub family: Option<String>,
    /// OpenWeight license identifier (required, e.g. "Apache-2.0", "MIT", "Llama-3.3-Community").
    #[arg(long)]
    pub license: String,
    /// Quantization tag override (auto-detected from filenames if omitted).
    #[arg(long)]
    pub quant: Option<String>,
    /// Parameter count string (e.g. "7B", "70B").
    #[arg(long)]
    pub params: Option<String>,
    /// Custom piece length in bytes (power of two >= 16384; auto-tuned if omitted).
    #[arg(long)]
    pub piece_size: Option<u32>,
    /// Additional tracker announce URLs.
    #[arg(long = "tracker")]
    pub trackers: Vec<String>,
    /// Do not include default public trackers.
    #[arg(long)]
    pub no_default_trackers: bool,
    /// Skip writing modeltorrent.json SHA-256 manifest before hashing the torrent.
    #[arg(long)]
    pub no_manifest: bool,
    /// Allow publishing even if no .gguf/.safetensors/.onnx weights are detected.
    #[arg(long)]
    pub allow_unknown_format: bool,
    /// Preview manifest and torrent plan without hashing multi-GB files or writing to disk.
    #[arg(long)]
    pub dry_run: bool,
    /// Register the published OpenWeight model in your local catalog.
    #[arg(long)]
    pub register: bool,
    /// Start seeding immediately after creating the .torrent.
    #[arg(long)]
    pub seed: bool,
    /// Local IP address to bind when --seed is active.
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
    pub listen_ip: IpAddr,
    /// Listen port when --seed is active (0 = ephemeral).
    #[arg(long, default_value_t = 0)]
    pub listen_port: u16,
    /// Disable DHT when --seed is active.
    #[arg(long)]
    pub no_dht: bool,
    /// Disable trackers when --seed is active.
    #[arg(long)]
    pub no_trackers: bool,
    /// Disable UPnP when --seed is active.
    #[arg(long)]
    pub no_upnp: bool,
    /// Write atomic JSON readiness info once the seed is LIVE (requires --seed).
    #[arg(long)]
    pub ready_file: Option<PathBuf>,
    /// Announce this live OpenWeight seed to a Discovery Hub URL (requires --seed).
    #[arg(long, env = "MODELTORRENT_HUB")]
    pub hub: Option<String>,
    /// Reachable peer address (host:port) to advertise to the Discovery Hub.
    #[arg(long)]
    pub advertise_peer: Option<String>,
    /// Optional unique seeder node ID for Discovery Hub heartbeats.
    #[arg(long)]
    pub seeder_id: Option<String>,
}

#[derive(Debug, Args)]
pub struct SeedArgs {
    /// Path to an OpenWeight model directory, weight file, or .torrent file.
    pub target: PathBuf,
    /// Data directory containing the weights (when target is a .torrent stored elsewhere).
    #[arg(short, long)]
    pub data_dir: Option<PathBuf>,
    /// Local IP address to bind BitTorrent TCP/uTP listener to.
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
    pub listen_ip: IpAddr,
    /// Listen port for incoming BitTorrent TCP/uTP peers (0 = OS-assigned).
    #[arg(long, default_value_t = 0)]
    pub listen_port: u16,
    /// Maximum upload rate (e.g. "20M").
    #[arg(long)]
    pub max_up: Option<String>,
    /// Disable DHT.
    #[arg(long)]
    pub no_dht: bool,
    /// Disable trackers.
    #[arg(long)]
    pub no_trackers: bool,
    /// Disable UPnP port forwarding.
    #[arg(long)]
    pub no_upnp: bool,
    /// Emit typed newline-delimited JSON seeding events (`ready`, `progress`, `error`); conflicts with --json.
    #[arg(long, conflicts_with = "json")]
    pub ndjson: bool,
    /// Write atomic JSON readiness info once the seed is LIVE.
    #[arg(long)]
    pub ready_file: Option<PathBuf>,
    /// Announce this live OpenWeight seed to a Discovery Hub URL.
    #[arg(long, env = "MODELTORRENT_HUB")]
    pub hub: Option<String>,
    /// Reachable peer address (host:port) to advertise to the Discovery Hub.
    #[arg(long)]
    pub advertise_peer: Option<String>,
    /// Optional unique seeder node ID for Discovery Hub heartbeats.
    #[arg(long)]
    pub seeder_id: Option<String>,
}

#[derive(Debug, Args)]
pub struct VerifyArgs {
    /// Path to the downloaded OpenWeight model directory or modeltorrent.json file.
    pub path: PathBuf,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Directory to inspect (defaults to configured models_dir).
    #[arg(short, long)]
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct PathArgs {
    /// Model directory or file name inside models_dir.
    pub name: String,
    /// Print the path to the primary weight file (.gguf / .safetensors / .onnx) instead of the folder.
    #[arg(long)]
    pub weight: bool,
}

#[derive(Debug, Args)]
pub struct RmArgs {
    /// Model directory or file name inside models_dir to delete.
    pub name: String,
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub action: ConfigAction,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print current configuration.
    Show,
    /// Set a configuration key (models-dir, hub, max-down, max-up, ratio, daemon-port).
    Set {
        /// Key name: models-dir | hub | max-down | max-up | ratio | daemon-port
        key: String,
        /// Value to store.
        value: String,
    },
    /// Clear an optional configuration key (hub, max-down, max-up, ratio).
    Unset {
        /// Key name: hub | max-down | max-up | ratio
        key: String,
    },
}

#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// Override daemon control API URL (defaults to http://127.0.0.1:<daemon_port>).
    #[arg(long, global = true, env = "MODELTORRENT_DAEMON_URL")]
    pub addr: Option<String>,

    #[command(subcommand)]
    pub action: DaemonAction,
}

#[derive(Debug, Subcommand)]
pub enum DaemonAction {
    /// Start the persistent ModelTorrent daemon (auto-seeds models_dir + exposes local control API).
    Start {
        /// Loopback address for the local control API (default: 127.0.0.1:<daemon_port>).
        #[arg(long)]
        listen: Option<SocketAddr>,
        /// BitTorrent TCP/uTP listen port (default: 6881; 0 = ephemeral).
        #[arg(long, default_value_t = 6881)]
        bt_port: u16,
        /// Discovery Hub URL for auto-announcing live seeds.
        #[arg(long, env = "MODELTORRENT_HUB")]
        hub: Option<String>,
        /// Reachable peer address (host:port) advertised to the Discovery Hub.
        #[arg(long)]
        advertise_peer: Option<String>,
        /// Unique seeder ID for Discovery Hub heartbeats.
        #[arg(long)]
        seeder_id: Option<String>,
        /// Skip auto-seeding existing models in models_dir on startup.
        #[arg(long)]
        no_auto_seed: bool,
        /// Disable DHT.
        #[arg(long)]
        no_dht: bool,
        /// Disable trackers.
        #[arg(long)]
        no_trackers: bool,
        /// Disable UPnP port forwarding.
        #[arg(long)]
        no_upnp: bool,
        /// Write atomic JSON readiness file once daemon is listening.
        #[arg(long)]
        ready_file: Option<PathBuf>,
    },
    /// Query status, speeds, peers, and progress of all daemon-managed OpenWeight swarms.
    Status,
    /// Queue an OpenWeight model download on the running daemon (magnet, .torrent, or Hub ID).
    Add {
        /// Magnet URI, .torrent file/URL, or Discovery Hub model ID.
        source: String,
        /// Optional Discovery Hub URL override.
        #[arg(long, env = "MODELTORRENT_HUB")]
        hub: Option<String>,
        /// Only download files matching this regex.
        #[arg(long)]
        only: Option<String>,
        /// Direct initial peer addresses (ip:port).
        #[arg(long = "peer")]
        peers: Vec<SocketAddr>,
        /// Allow overwriting existing files.
        #[arg(long)]
        overwrite: bool,
    },
    /// Pause an active torrent by numeric daemon ID.
    Pause { id: usize },
    /// Resume a paused torrent by numeric daemon ID.
    Resume { id: usize },
    /// Remove a torrent from the daemon by numeric ID (preserves files on disk unless --delete-files is passed).
    #[command(visible_alias = "remove", visible_alias = "delete")]
    Rm {
        id: usize,
        /// Also delete the downloaded OpenWeight model files from disk.
        #[arg(long)]
        delete_files: bool,
    },
    /// Verify a daemon-managed OpenWeight model's SHA-256 manifest and weight headers by numeric ID.
    Verify { id: usize },
    /// Rescan models_dir and auto-seed any newly added OpenWeight models.
    Rescan,
}

#[derive(Debug, Args)]
pub struct CatalogArgs {
    #[command(subcommand)]
    pub action: CatalogAction,
}

#[derive(Debug, Subcommand)]
pub enum CatalogAction {
    /// List configured OpenWeight catalog sources and total indexed models.
    List,
    /// Add a community OpenWeight catalog JSON URL or local file path to config.
    Add {
        /// HTTPS URL or local filesystem path to a catalog JSON feed.
        source: String,
    },
    /// Remove a configured catalog source from config.
    Remove {
        /// Exact source string to remove.
        source: String,
    },
    /// Export the merged OpenWeight catalog as a shareable JSON feed.
    Export {
        /// Destination file path (prints to stdout if omitted).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub action: McpAction,
}

#[derive(Debug, Subcommand)]
pub enum McpAction {
    /// Start the ModelTorrent MCP server over stdio (JSON-RPC 2.0) for AI agents.
    #[command(visible_alias = "start")]
    Serve,
    /// List all MCP tools exposed by `modeltorrent mcp serve`.
    Tools,
    /// Print a ready-to-paste MCP client config snippet (Claude, Cursor, Codex, Antigravity).
    Config {
        /// Optional override for the command path placed in the snippet (default: "modeltorrent").
        #[arg(long, default_value = "modeltorrent")]
        command: String,
    },
}

#[derive(Debug, Args)]
pub struct TuiArgs {
    /// Daemon control API URL (defaults to http://127.0.0.1:<daemon_port> from config).
    #[arg(long, env = "MODELTORRENT_DAEMON_URL")]
    pub daemon: Option<String>,

    /// UI telemetry poll interval in milliseconds (250–10000).
    #[arg(long, default_value_t = 1000)]
    pub refresh_ms: u64,
}

#[derive(Debug, Args)]
pub struct SchemaArgs {
    /// Optional subcommand name to filter the schema to (e.g. "get", "publish", "mcp").
    #[arg(long)]
    pub command: Option<String>,
}

#[derive(Debug, Args)]
pub struct CompletionArgs {
    /// Target shell for tab-completion generation.
    pub shell: Shell,
}

#[derive(Debug, Args)]
pub struct HubArgs {
    #[command(subcommand)]
    pub action: HubAction,
}

#[derive(Debug, Subcommand)]
pub enum HubAction {
    /// Start the OpenWeight Discovery Hub HTTP server (GET /v1/models, POST /v1/announce).
    Serve {
        /// Socket address to bind the discovery hub HTTP server to.
        #[arg(long, default_value = "0.0.0.0:8787")]
        listen: SocketAddr,
        /// Write atomic JSON readiness file once listening.
        #[arg(long)]
        ready_file: Option<PathBuf>,
        /// Curated mode: JSON array of approved models (id, name, family, parameters, format,
        /// quantization, license, size_bytes, infohash). Other infohashes are rejected, and
        /// listings use these details instead of what seeders announce.
        #[arg(long, env = "MODELTORRENT_HUB_ALLOWLIST")]
        allowlist: Option<PathBuf>,
    },
}

/// Main CLI dispatcher.
pub async fn run(cli: Cli) -> Result<()> {
    if cli.json && cli.is_ndjson() {
        return Err(
            AppError::usage("cannot combine --json and --ndjson; choose one output mode").into(),
        );
    }

    crate::daemon_auth::set_config_path(cli.config.clone());
    let mut cfg = match &cli.config {
        Some(p) => {
            if p.exists() {
                AppConfig::load_from(p)?
            } else {
                AppConfig::default_paths()
            }
        }
        None => AppConfig::load()?,
    };

    let interactive = !cli.non_interactive && !cli.json && std::io::stdout().is_terminal();

    match cli.command {
        Command::Search(args) => cmd_search(&cfg, args, cli.json).await,
        Command::Info(args) => cmd_info(&cfg, args, cli.json).await,
        Command::Get(args) => cmd_get(&cfg, args, cli.json, interactive).await,
        Command::Publish(args) => cmd_publish(&cfg, args, cli.json, interactive).await,
        Command::Seed(args) => cmd_seed(&cfg, args, cli.json, interactive).await,
        Command::Verify(args) => cmd_verify(args, cli.json).await,
        Command::List(args) => cmd_list(&cfg, args, cli.json),
        Command::Path(args) => cmd_path(&cfg, args, cli.json),
        Command::Rm(args) => cmd_rm(&cfg, args, cli.json),
        Command::Config(args) => cmd_config(&mut cfg, cli.config.as_deref(), args, cli.json),
        Command::Daemon(args) => cmd_daemon(&cfg, args, cli.json).await,
        Command::Tui(args) => {
            let daemon_url = args
                .daemon
                .unwrap_or_else(|| format!("http://127.0.0.1:{}", cfg.daemon_port));
            crate::tui::run_tui(crate::tui::TuiOptions {
                daemon_url,
                refresh_ms: args.refresh_ms,
            })
            .await
        }
        Command::Catalog(args) => {
            cmd_catalog(&mut cfg, cli.config.as_deref(), args, cli.json).await
        }
        Command::Mcp(args) => cmd_mcp(&cfg, cli.config.as_deref(), args, cli.json).await,
        Command::Hub(args) => cmd_hub(args, cli.json).await,
        Command::Doctor => cmd_doctor(&cfg, cli.config.as_deref(), cli.json).await,
        Command::Guide => cmd_guide(cli.json),
        Command::Schema(args) => cmd_schema(args),
        Command::Completion(args) => cmd_completion(args),
    }
}

async fn load_merged_catalog(cfg: &AppConfig, explicit_sources: &[String]) -> Result<ModelCatalog> {
    let mut catalog = ModelCatalog::builtin();
    let local_path = cfg.local_catalog_path();
    if local_path.exists() {
        catalog.load_file(&local_path)?;
    }
    for src in &cfg.catalog_sources {
        if let Err(err) = catalog.load_source(src).await {
            tracing::warn!("failed to load configured catalog source '{src}': {err}");
        }
    }
    // Explicitly passed `--catalog` sources fail fast so callers never silently get partial results.
    for src in explicit_sources {
        catalog
            .load_source(src)
            .await
            .with_context(|| format!("failed to load requested catalog source '{src}'"))?;
    }
    Ok(catalog)
}

fn write_ready_file(path: &Path, value: &serde_json::Value) -> Result<()> {
    let json = serde_json::to_string_pretty(value)?;
    crate::config::atomic_write_bytes(path, json.as_bytes())
}

async fn cmd_search(cfg: &AppConfig, args: SearchArgs, as_json: bool) -> Result<()> {
    let filter = SearchFilter {
        query: args.query,
        format: args.format,
        quantization: args.quant,
        family: args.family,
        license: args.license,
        max_size_gb: args.max_size_gb,
    };

    let hub_opt = args.hub.as_deref().or(cfg.default_hub.as_deref());
    if let Some(hub_url) = hub_opt {
        let client = HubClient::new(hub_url)?;
        let live = client.search(&filter).await?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&live)?);
        } else if live.is_empty() {
            println!("No live OpenWeight models found on discovery hub {hub_url}.");
        } else {
            let entries: Vec<CatalogEntry> = live.iter().map(|m| m.to_catalog_entry()).collect();
            let refs: Vec<&CatalogEntry> = entries.iter().collect();
            println!("Live OpenWeight swarms on {hub_url}:");
            println!("{}", render_catalog_table(&refs));
            for m in &live {
                println!(
                    "  * {} — {} live seeder(s), peers: [{}]",
                    m.id,
                    m.seeders,
                    m.peers.join(", ")
                );
            }
        }
        return Ok(());
    }

    let catalog = load_merged_catalog(cfg, &args.catalog).await?;
    let results = catalog.search(&filter);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else {
        println!("{}", render_catalog_table(&results));
    }
    Ok(())
}

async fn cmd_info(cfg: &AppConfig, args: InfoArgs, as_json: bool) -> Result<()> {
    let candidate_path = Path::new(&args.source);
    if candidate_path.is_file() {
        let bytes = std::fs::read(candidate_path)
            .with_context(|| format!("failed to read {}", candidate_path.display()))?;
        let inspection = inspect_torrent_bytes(&bytes)?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&inspection)?);
        } else {
            println!("{}", render_torrent_inspection(&inspection));
        }
        return Ok(());
    }

    let catalog = load_merged_catalog(cfg, &args.catalog).await?;
    if let Some(entry) = catalog.get(&args.source) {
        if as_json {
            println!("{}", serde_json::to_string_pretty(entry)?);
        } else {
            println!("OpenWeight Model : {} ({})", entry.name, entry.id);
            println!("Family / Params  : {} / {}", entry.family, entry.parameters);
            println!("Format / Quant   : {} / {}", entry.format, entry.quantization);
            println!("License          : {}", entry.license);
            println!("Size             : {}", format_bytes(entry.size_bytes));
            if let Some(url) = &entry.source_url {
                println!("Upstream Source  : {url}");
            }
            println!("Description      : {}", entry.description);
            match &entry.magnet {
                Some(m) => println!("Magnet URI       : {m}"),
                None => println!(
                    "Swarm Status     : metadata-only (add a community feed with `modeltorrent catalog add` or publish your own)"
                ),
            }
        }
        return Ok(());
    }

    if args.source.starts_with("magnet:") {
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "type": "magnet",
                    "uri": args.source
                }))?
            );
        } else {
            println!("Magnet URI: {}", args.source);
            println!(
                "Tip: run `modeltorrent get \"{}\"` to fetch metadata and download.",
                args.source
            );
        }
        return Ok(());
    }

    Err(AppError::not_found(format!(
        "could not find OpenWeight model ID or .torrent file '{}'",
        args.source
    ))
    .with_hint("Run `modeltorrent search` to list available OpenWeight model IDs.")
    .into())
}

async fn cmd_get(
    cfg: &AppConfig,
    args: GetArgs,
    as_json: bool,
    interactive: bool,
) -> Result<()> {
    if args.only.is_some() && args.verify {
        return Err(AppError::usage(
            "cannot combine --only with --verify because partial downloads omit files required by modeltorrent.json",
        )
        .with_hint("Download the complete model with --verify, or omit --verify for selective --only pulls.")
        .into());
    }

    let mut resolved_torrent_bytes: Option<Vec<u8>> = None;
    let mut initial_peers = args.peers.clone();

    let effective_hub = args.hub.as_deref().or(cfg.default_hub.as_deref());
    let (resolved_entry, resolved_source) = if let Some(hub_url) = effective_hub {
        let client = HubClient::new(hub_url)?;
        if let Some(discovered) = client.get_model(&args.source).await? {
            if !as_json && !args.ndjson {
                println!(
                    "Discovered live OpenWeight model '{}' on {} ({} seeder(s), {}, {})",
                    discovered.name,
                    hub_url,
                    discovered.seeders,
                    discovered.license,
                    format_bytes(discovered.size_bytes)
                );
            }
            for p in &discovered.peers {
                if let Ok(sock) = p.parse::<SocketAddr>() {
                    if !initial_peers.contains(&sock) {
                        initial_peers.push(sock);
                    }
                }
            }
            if let Some(b64) = &discovered.torrent_b64 {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                    resolved_torrent_bytes = Some(bytes);
                }
            }
            (Some(discovered.to_catalog_entry()), discovered.magnet)
        } else {
            return Err(AppError::not_found(format!(
                "OpenWeight model '{}' not found on discovery hub {}",
                args.source, hub_url
            ))
            .with_hint("Run `modeltorrent search --hub <url>` to list live swarms.")
            .into());
        }
    } else {
        let catalog = load_merged_catalog(cfg, &args.catalog).await?;
        let entry = catalog.get(&args.source).cloned();
        let src = if let Some(e) = &entry {
            match &e.magnet {
                Some(m) if e.is_downloadable() => {
                    if !as_json && !args.ndjson {
                        println!(
                            "Resolved OpenWeight catalog entry '{}' ({}, {})",
                            e.name,
                            e.license,
                            format_bytes(e.size_bytes)
                        );
                    }
                    m.clone()
                }
                _ => {
                    return Err(AppError::not_found(format!(
                        "OpenWeight catalog entry '{}' is metadata-only and has no verified swarm magnet yet",
                        e.id
                    ))
                    .with_hint(
                        "Add a verified community catalog (`modeltorrent catalog add <url-or-file>`), query a live hub (`--hub <url>`), or pass a .torrent / magnet directly.",
                    )
                    .into());
                }
            }
        } else {
            args.source.clone()
        };
        (entry, src)
    };

    let output_dir = args.output.unwrap_or_else(|| cfg.models_dir.clone());

    if args.dry_run {
        let local_path = Path::new(&resolved_source);
        let inspection = if local_path.is_file() {
            let bytes = std::fs::read(local_path)?;
            Some(inspect_torrent_bytes(&bytes)?)
        } else {
            None
        };
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "dry_run": true,
                    "source": resolved_source,
                    "output_dir": output_dir,
                    "only_files_regex": args.only,
                    "peers": args.peers,
                    "catalog_entry": resolved_entry,
                    "torrent": inspection,
                }))?
            );
        } else {
            println!("Dry run — no files will be downloaded:");
            println!("  Source     : {resolved_source}");
            println!("  Output Dir : {}", output_dir.display());
            if let Some(re) = &args.only {
                println!("  File Filter: /{re}/");
            }
            if let Some(info) = &inspection {
                println!("\n{}", render_torrent_inspection(info));
            }
        }
        return Ok(());
    }

    let down_limit = args
        .max_down
        .as_deref()
        .or(cfg.default_max_down.as_deref())
        .map(parse_rate_bps)
        .transpose()
        .map_err(|e| AppError::usage(e.to_string()))?;
    let up_limit = args
        .max_up
        .as_deref()
        .or(cfg.default_max_up.as_deref())
        .map(parse_rate_bps)
        .transpose()
        .map_err(|e| AppError::usage(e.to_string()))?;

    // Isolate one-shot CLI sessions (no shared session.json across concurrent `get` calls).
    let engine = ModelTorrentEngine::start(EngineConfig {
        output_dir: output_dir.clone(),
        persistence_dir: None,
        disable_dht: args.no_dht,
        disable_trackers: args.no_trackers,
        enable_upnp: !args.no_upnp,
        listen_addr: Some(SocketAddr::new(args.listen_ip, args.listen_port)),
        download_limit_bps: down_limit,
        upload_limit_bps: up_limit,
    })
    .await?;

    // Leave `output_folder: None` so librqbit automatically isolates multi-file torrents into
    // `<output_dir>/<validated_torrent_name>` without colliding across downloads!
    let dl_opts = DownloadOptions {
        output_folder: None,
        only_files_regex: args.only,
        overwrite: args.overwrite,
        paused: false,
        disable_trackers: args.no_trackers,
        initial_peers,
        trackers: None,
    };
    let handle = if let Some(bytes) = resolved_torrent_bytes {
        engine.add_bytes(bytes, dl_opts).await?
    } else {
        engine.add_source(&resolved_source, dl_opts).await?
    };

    let torrent_output_dir = handle.output_folder().to_path_buf();

    let pb = if interactive && !args.ndjson {
        Some(create_download_bar(handle.stats().total_bytes))
    } else {
        None
    };

    let keep_seeding = args.seed || args.ratio.is_some();
    let target_ratio = args.ratio;
    let deadline = if args.timeout > 0 {
        Some(tokio::time::Instant::now() + Duration::from_secs(args.timeout))
    } else {
        None
    };

    let mut interrupted = false;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                interrupted = true;
                if let Some(bar) = &pb {
                    bar.finish_with_message("Interrupted");
                }
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                let snap = snapshot_stats(&handle);
                if args.ndjson {
                    println!(
                        "{}",
                        serde_json::to_string(&serde_json::json!({
                            "event": "progress",
                            "stats": snap,
                        }))?
                    );
                }
                if let Some(err) = &snap.error {
                    if let Some(bar) = &pb {
                        bar.abandon_with_message(format!("Error: {err}"));
                    }
                    engine.stop().await;
                    anyhow::bail!("torrent error: {err}");
                }
                if let Some(bar) = &pb {
                    update_download_bar(bar, &snap);
                }
                if snap.finished {
                    if !keep_seeding {
                        if let Some(bar) = &pb {
                            bar.finish_with_message("OpenWeight download complete!");
                        }
                        break;
                    }
                    if let Some(ratio) = target_ratio {
                        let current_ratio = if snap.total_bytes > 0 {
                            snap.uploaded_bytes as f64 / snap.total_bytes as f64
                        } else {
                            ratio
                        };
                        if current_ratio >= ratio {
                            if let Some(bar) = &pb {
                                bar.finish_with_message(format!(
                                    "Seeding target ratio {ratio:.2} reached!"
                                ));
                            }
                            break;
                        }
                    }
                }
                if let Some(dl) = deadline {
                    if tokio::time::Instant::now() >= dl {
                        if let Some(bar) = &pb {
                            bar.abandon_with_message("Timed out waiting for peers/pieces");
                        }
                        engine.stop().await;
                        anyhow::bail!(
                            "download timed out after {}s (progress {}/{})",
                            args.timeout,
                            snap.progress_bytes,
                            snap.total_bytes
                        );
                    }
                }
            }
        }
    }

    let final_snap = snapshot_stats(&handle);
    engine.stop().await;

    if interrupted && !final_snap.finished {
        return Err(AppError::interrupted(format!(
            "download interrupted before completion ({}/{} bytes)",
            final_snap.progress_bytes, final_snap.total_bytes
        ))
        .into());
    }

    if args.verify {
        let verify_path = torrent_output_dir.clone();
        let report = tokio::task::spawn_blocking(move || verify_directory(&verify_path))
            .await
            .context("verification worker panicked")?
            .map_err(|e| {
                AppError::verification_failed(format!("OpenWeight manifest verification error: {e}"))
            })?;

        if !report.is_ok() {
            if !as_json && !args.ndjson {
                println!("{}", render_verification_report(&report));
            }
            return Err(AppError::verification_failed(
                "OpenWeight manifest verification failed",
            )
            .with_details(serde_json::to_value(&report)?)
            .into());
        }

        if args.ndjson {
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({
                    "event": "complete",
                    "output_dir": torrent_output_dir,
                    "transfer": final_snap,
                    "verification": report,
                }))?
            );
        } else if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "output_dir": torrent_output_dir,
                    "transfer": final_snap,
                    "verification": report,
                }))?
            );
        } else {
            println!("{}", render_verification_report(&report));
        }
        return Ok(());
    }

    if args.ndjson {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "event": "complete",
                "output_dir": torrent_output_dir,
                "transfer": final_snap,
            }))?
        );
    } else if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "output_dir": torrent_output_dir,
                "transfer": final_snap,
            }))?
        );
    }
    Ok(())
}

async fn cmd_publish(
    cfg: &AppConfig,
    args: PublishArgs,
    as_json: bool,
    interactive: bool,
) -> Result<()> {
    if args.ready_file.is_some() && !args.seed {
        return Err(
            AppError::usage("--ready-file requires --seed when using `publish`").into(),
        );
    }
    if args.hub.is_some() && !args.seed {
        return Err(
            AppError::usage("--hub announcement requires --seed when using `publish`").into(),
        );
    }
    if args.license.trim().is_empty() {
        return Err(
            AppError::usage("--license must be a non-empty OpenWeight license identifier").into(),
        );
    }
    if !args.path.exists() {
        return Err(
            AppError::not_found(format!("path not found: {}", args.path.display())).into(),
        );
    }
    let canonical = args.path.canonicalize()?;

    let manifest_opts = ManifestBuildOptions {
        name: args.name.clone(),
        family: args.family.clone(),
        license: Some(args.license.clone()),
        quantization: args.quant.clone(),
        parameters: args.params.clone(),
    };

    let mut trackers = if args.no_default_trackers {
        Vec::new()
    } else {
        cfg.trackers.clone()
    };
    trackers.extend(args.trackers);

    let default_torrent_name = args
        .name
        .clone()
        .or_else(|| {
            canonical
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "openweight-model".to_string());

    let torrent_out = args
        .output
        .unwrap_or_else(|| PathBuf::from(format!("{default_torrent_name}.torrent")));

    if args.dry_run {
        let plan_path = canonical.clone();
        let plan_opts = manifest_opts.clone();
        let plan = tokio::task::spawn_blocking(move || plan_publish(&plan_path, &plan_opts))
            .await
            .context("publish plan worker panicked")??;

        if plan.format == ModelFormat::Unknown && !args.allow_unknown_format {
            return Err(AppError::usage(
                "no recognized OpenWeight model weights (.gguf, .safetensors, .onnx) found; pass --allow-unknown-format to override",
            )
            .into());
        }

        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "dry_run": true,
                    "source_path": canonical,
                    "torrent_output": torrent_out,
                    "trackers": trackers,
                    "plan": plan,
                }))?
            );
        } else {
            println!("Dry run — no files hashed or written:");
            println!("  Source Path    : {}", canonical.display());
            println!("  Torrent Output : {}", torrent_out.display());
            println!("  Trackers       : {}", trackers.len());
            println!(
                "  Model Plan     : {} ({}, {} files, {}, piece {})",
                plan.name,
                plan.format,
                plan.file_count,
                format_bytes(plan.total_bytes),
                format_bytes(plan.recommended_piece_length as u64)
            );
        }
        return Ok(());
    }

    let manifest = if !args.no_manifest {
        let m_path = canonical.clone();
        let m_opts = manifest_opts.clone();
        let m = tokio::task::spawn_blocking(move || build_manifest(&m_path, &m_opts))
            .await
            .context("manifest hashing worker panicked")??;

        if m.format == ModelFormat::Unknown && !args.allow_unknown_format {
            return Err(AppError::usage(
                "no recognized OpenWeight model weights (.gguf, .safetensors, .onnx) found; pass --allow-unknown-format to override",
            )
            .into());
        }

        write_manifest(&canonical, &m)?;
        Some(m)
    } else {
        None
    };

    let session_root = canonical
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let engine = ModelTorrentEngine::start(EngineConfig {
        output_dir: session_root,
        persistence_dir: None,
        disable_dht: args.no_dht || !args.seed,
        disable_trackers: args.no_trackers || !args.seed,
        enable_upnp: args.seed && !args.no_upnp,
        listen_addr: if args.seed {
            Some(SocketAddr::new(args.listen_ip, args.listen_port))
        } else {
            None
        },
        download_limit_bps: None,
        upload_limit_bps: None,
    })
    .await?;

    let (created, handle) = engine
        .create_and_optionally_seed(
            &canonical,
            args.name.as_deref(),
            trackers,
            args.piece_size,
            Some(&torrent_out),
            args.seed,
        )
        .await?;

    // Wait until the seeder is genuinely LIVE and finished checking pieces before announcing readiness!
    if let Some(h) = &handle {
        ModelTorrentEngine::wait_until_live(h, true, Duration::from_secs(120)).await?;
    }

    let listen_port = engine.listen_port();
    let slug = created
        .name
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.', "-");

    // Announce to Discovery Hub if `--hub` was provided (with background heartbeat while seeding).
    let mut hub_announce_resp = None;
    let mut heartbeat_task = None;
    let hub_opt = args.hub.as_deref().or(cfg.default_hub.as_deref());
    if let Some(hub_url) = hub_opt {
        let client = HubClient::new(hub_url)?;
        let peer_addr = args.advertise_peer.clone().or_else(|| {
            listen_port.map(|p| format!("127.0.0.1:{p}"))
        });
        let torrent_b64 = if created.torrent_bytes.len() <= 1024 * 1024 {
            Some(base64::engine::general_purpose::STANDARD.encode(&created.torrent_bytes))
        } else {
            None
        };
        let req = AnnounceRequest {
            id: slug.clone(),
            name: created.name.clone(),
            family: args.family.clone().unwrap_or_else(|| "custom".into()),
            parameters: args.params.clone().unwrap_or_else(|| "unknown".into()),
            format: manifest
                .as_ref()
                .map(|m| m.format.to_string())
                .unwrap_or_else(|| "gguf".into()),
            quantization: manifest
                .as_ref()
                .and_then(|m| m.quantization.clone())
                .or_else(|| args.quant.clone())
                .unwrap_or_else(|| "unknown".into()),
            license: args.license.clone(),
            size_bytes: manifest.as_ref().map(|m| m.total_bytes).unwrap_or(0),
            infohash: created.infohash.clone(),
            magnet: created.magnet_uri.clone(),
            peer_addr,
            seeder_id: args.seeder_id.clone(),
            torrent_b64,
            ttl_secs: None,
        };
        let resp = client.announce(&req).await?;
        hub_announce_resp = Some(resp);
        heartbeat_task = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let _ = client.announce(&req).await;
            }
        }));
    }

    if args.register {
        let entry = CatalogEntry {
            id: slug,
            name: created.name.clone(),
            family: args.family.unwrap_or_else(|| "custom".into()),
            parameters: args.params.unwrap_or_else(|| "unknown".into()),
            format: manifest
                .as_ref()
                .map(|m| m.format.to_string())
                .unwrap_or_else(|| "gguf".into()),
            quantization: manifest
                .as_ref()
                .and_then(|m| m.quantization.clone())
                .or(args.quant)
                .unwrap_or_else(|| "unknown".into()),
            license: args.license,
            size_bytes: manifest.as_ref().map(|m| m.total_bytes).unwrap_or(0),
            magnet: Some(created.magnet_uri.clone()),
            source_url: None,
            description: "Locally published OpenWeight model.".into(),
            tags: vec!["openweight".into(), "local".into()],
        };
        upsert_local_entry(&cfg.local_catalog_path(), entry)?;
    }

    let payload = serde_json::json!({
        "status": if args.seed { "seeding" } else { "published" },
        "torrent": created,
        "manifest": manifest,
        "listen_port": listen_port,
        "infohash": created.infohash,
        "magnet_uri": created.magnet_uri,
        "torrent_path": created.torrent_path,
        "hub": hub_announce_resp,
    });

    if let Some(rf) = &args.ready_file {
        write_ready_file(rf, &payload)?;
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("Published OpenWeight Model Torrent:");
        println!("  Name         : {}", created.name);
        println!("  InfoHash     : {}", created.infohash);
        println!(
            "  Piece Length : {}",
            format_bytes(created.piece_length as u64)
        );
        if let Some(tp) = &created.torrent_path {
            println!("  Torrent File : {}", tp.display());
        }
        println!("  Magnet URI   : {}", created.magnet_uri);
    }

    let seed_result = if let Some(h) = handle {
        if !as_json {
            if let Some(port) = listen_port {
                println!("  Seeding Port : {port} (live — Ctrl+C to stop)");
            }
        }
        wait_until_ctrl_c(&h, as_json, false, interactive).await
    } else {
        Ok(())
    };

    if let Some(hb) = heartbeat_task {
        hb.abort();
    }
    engine.stop().await;
    seed_result
}

async fn cmd_seed(
    cfg: &AppConfig,
    args: SeedArgs,
    as_json: bool,
    interactive: bool,
) -> Result<()> {
    if !args.target.exists() {
        return Err(
            AppError::not_found(format!("target not found: {}", args.target.display())).into(),
        );
    }
    let target = args.target.canonicalize()?;
    let up_limit = args
        .max_up
        .as_deref()
        .map(parse_rate_bps)
        .transpose()
        .map_err(|e| AppError::usage(e.to_string()))?;

    let is_torrent_file = target
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.eq_ignore_ascii_case("torrent"))
        .unwrap_or(false);

    let output_dir = if is_torrent_file {
        args.data_dir
            .clone()
            .or_else(|| target.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| cfg.models_dir.clone())
    } else {
        target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };

    let engine = ModelTorrentEngine::start(EngineConfig {
        output_dir: output_dir.clone(),
        persistence_dir: None,
        disable_dht: args.no_dht,
        disable_trackers: args.no_trackers,
        enable_upnp: !args.no_upnp,
        listen_addr: Some(SocketAddr::new(args.listen_ip, args.listen_port)),
        download_limit_bps: None,
        upload_limit_bps: up_limit,
    })
    .await?;

    let (infohash, magnet_uri, handle) = if is_torrent_file {
        let bytes = std::fs::read(&target)?;
        let inspected = inspect_torrent_bytes(&bytes)?;
        let h = engine
            .add_bytes(
                bytes,
                DownloadOptions {
                    output_folder: Some(output_dir),
                    overwrite: true,
                    disable_trackers: args.no_trackers,
                    ..Default::default()
                },
            )
            .await?;
        (inspected.infohash, inspected.magnet_uri, h)
    } else {
        let trackers = if args.no_trackers {
            Vec::new()
        } else {
            cfg.trackers.clone()
        };
        let (created, h) = engine
            .create_and_optionally_seed(&target, None, trackers, None, None, true)
            .await?;
        (
            created.infohash,
            created.magnet_uri,
            h.context("expected live seeding handle")?,
        )
    };

    // Wait until librqbit finishes piece verification and enters live seeding state.
    ModelTorrentEngine::wait_until_live(&handle, true, Duration::from_secs(120)).await?;

    let listen_port = engine.listen_port();

    let mut hub_announce_resp = None;
    let mut heartbeat_task = None;
    let hub_opt = args.hub.as_deref().or(cfg.default_hub.as_deref());
    if let Some(hub_url) = hub_opt {
        let client = HubClient::new(hub_url)?;
        let manifest_opt = if is_torrent_file {
            args.data_dir
                .as_deref()
                .and_then(|d| crate::manifest::load_manifest(d).ok())
                .map(|(_, m)| m)
        } else {
            crate::manifest::load_manifest(&target).ok().map(|(_, m)| m)
        };
        let model_name = manifest_opt
            .as_ref()
            .map(|m| m.name.clone())
            .or_else(|| {
                target
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| infohash.clone());
        let slug = model_name
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.', "-");
        let peer_addr = args
            .advertise_peer
            .clone()
            .or_else(|| listen_port.map(|p| format!("127.0.0.1:{p}")));
        let req = AnnounceRequest {
            id: slug,
            name: model_name,
            family: manifest_opt
                .as_ref()
                .and_then(|m| m.family.clone())
                .unwrap_or_else(|| "custom".into()),
            parameters: manifest_opt
                .as_ref()
                .and_then(|m| m.parameters.clone())
                .unwrap_or_else(|| "unknown".into()),
            format: manifest_opt
                .as_ref()
                .map(|m| m.format.to_string())
                .unwrap_or_else(|| "gguf".into()),
            quantization: manifest_opt
                .as_ref()
                .and_then(|m| m.quantization.clone())
                .unwrap_or_else(|| "unknown".into()),
            license: manifest_opt
                .as_ref()
                .map(|m| m.license.clone())
                .unwrap_or_else(|| "Apache-2.0".into()),
            size_bytes: manifest_opt
                .as_ref()
                .map(|m| m.total_bytes)
                .unwrap_or_else(|| handle.stats().total_bytes),
            infohash: infohash.clone(),
            magnet: magnet_uri.clone(),
            peer_addr,
            seeder_id: args.seeder_id.clone(),
            torrent_b64: None,
            ttl_secs: None,
        };
        let resp = client.announce(&req).await?;
        hub_announce_resp = Some(resp);
        heartbeat_task = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let _ = client.announce(&req).await;
            }
        }));
    }

    let ready_payload = serde_json::json!({
        "event": "ready",
        "status": "seeding",
        "infohash": infohash,
        "magnet_uri": magnet_uri,
        "listen_port": listen_port,
        "hub": hub_announce_resp,
    });

    if let Some(rf) = &args.ready_file {
        write_ready_file(rf, &ready_payload)?;
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&ready_payload)?);
    } else if args.ndjson {
        println!("{}", serde_json::to_string(&ready_payload)?);
    } else {
        println!("Seeding OpenWeight model (LIVE):");
        println!("  InfoHash   : {infohash}");
        println!("  Magnet URI : {magnet_uri}");
        if let Some(port) = listen_port {
            println!("  Listen Port: {port} (press Ctrl+C to stop seeding)");
        }
    }

    let seed_result = wait_until_ctrl_c(&handle, as_json, args.ndjson, interactive).await;
    if let Some(hb) = heartbeat_task {
        hb.abort();
    }
    engine.stop().await;
    seed_result
}

async fn wait_until_ctrl_c(
    handle: &librqbit::ManagedTorrent,
    as_json: bool,
    ndjson: bool,
    interactive: bool,
) -> Result<()> {
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if interactive && !as_json && !ndjson {
                    println!("\nStopping seed session gracefully...");
                }
                return Ok(());
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                let snap = snapshot_stats(handle);
                if let Some(err) = snap.error {
                    anyhow::bail!("seeding torrent entered error state: {err}");
                }
                if ndjson {
                    if let Ok(line) = serde_json::to_string(&serde_json::json!({
                        "event": "progress",
                        "stats": snap,
                    })) {
                        println!("{line}");
                    }
                } else if interactive && !as_json {
                    eprint!(
                        "\r[seeding] ↑ {} total ({}) | peers: {}/{}     ",
                        format_bytes(snap.uploaded_bytes),
                        format_speed(snap.upload_bps),
                        snap.live_peers,
                        snap.seen_peers
                    );
                }
            }
        }
    }
}

async fn cmd_verify(args: VerifyArgs, as_json: bool) -> Result<()> {
    if !args.path.exists() {
        return Err(
            AppError::not_found(format!("path not found: {}", args.path.display())).into(),
        );
    }
    let path = args.path.clone();
    let report = tokio::task::spawn_blocking(move || verify_directory(&path))
        .await
        .context("verification worker panicked")?
        .map_err(|e| {
            AppError::verification_failed(format!("OpenWeight manifest verification error: {e}"))
        })?;

    if !report.is_ok() {
        if !as_json {
            println!("{}", render_verification_report(&report));
        }
        return Err(AppError::verification_failed(
            "OpenWeight model SHA-256, membership, or header verification failed",
        )
        .with_hint("Re-download corrupted pieces with `modeltorrent get <source> --verify`.")
        .with_details(serde_json::to_value(&report)?)
        .into());
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", render_verification_report(&report));
    }
    Ok(())
}

fn cmd_list(cfg: &AppConfig, args: ListArgs, as_json: bool) -> Result<()> {
    let dir = args.dir.unwrap_or_else(|| cfg.models_dir.clone());
    let mut items = Vec::new();
    let mut total_library_bytes = 0u64;
    if dir.exists() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = entry.metadata()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let has_manifest =
                path.is_dir() && path.join(crate::manifest::MANIFEST_FILENAME).exists();
            let manifest_opt = if has_manifest {
                crate::manifest::load_manifest(&path).ok().map(|(_, m)| m)
            } else {
                None
            };
            let size_bytes = if let Some(m) = &manifest_opt {
                m.total_bytes
            } else if meta.is_file() {
                meta.len()
            } else {
                walkdir::WalkDir::new(&path)
                    .follow_links(false)
                    .into_iter()
                    .flatten()
                    .filter(|e| e.file_type().is_file())
                    .filter_map(|e| e.metadata().ok().map(|m| m.len()))
                    .sum()
            };
            total_library_bytes = total_library_bytes.saturating_add(size_bytes);
            items.push(serde_json::json!({
                "name": name,
                "path": path,
                "is_dir": meta.is_dir(),
                "size_bytes": size_bytes,
                "has_manifest": has_manifest,
                "format": manifest_opt.as_ref().map(|m| m.format.to_string()),
                "quantization": manifest_opt.as_ref().and_then(|m| m.quantization.clone()),
                "license": manifest_opt.as_ref().map(|m| m.license.clone()),
            }));
        }
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "models_dir": dir,
                "total_bytes": total_library_bytes,
                "models": items,
            }))?
        );
    } else {
        println!(
            "OpenWeight Models Library: {} (total: {})",
            dir.display(),
            format_bytes(total_library_bytes)
        );
        if items.is_empty() {
            println!("  (empty — run `modeltorrent search` and `modeltorrent get <id>` to download)");
        } else {
            for item in items {
                let name = item["name"].as_str().unwrap_or("");
                let sz = format_bytes(item["size_bytes"].as_u64().unwrap_or(0));
                let verified_tag = if item["has_manifest"].as_bool().unwrap_or(false) {
                    " [manifest]"
                } else {
                    ""
                };
                println!("  - {name} ({sz}){verified_tag}");
            }
        }
    }
    Ok(())
}

fn cmd_path(cfg: &AppConfig, args: PathArgs, as_json: bool) -> Result<()> {
    let (model_root, primary_weight) = resolve_local_model(&cfg.models_dir, &args.name)
        .map_err(|e| AppError::not_found(e.to_string()))?;

    let chosen = if args.weight {
        primary_weight.clone().ok_or_else(|| {
            AppError::not_found(format!(
                "no .gguf/.safetensors/.onnx weight file found inside {}",
                model_root.display()
            ))
        })?
    } else {
        model_root.clone()
    };

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "name": args.name,
                "path": chosen,
                "model_dir": model_root,
                "primary_weight": primary_weight,
            }))?
        );
    } else {
        println!("{}", chosen.display());
    }
    Ok(())
}

fn cmd_rm(cfg: &AppConfig, args: RmArgs, as_json: bool) -> Result<()> {
    let (model_root, _) = resolve_local_model(&cfg.models_dir, &args.name)
        .map_err(|e| AppError::not_found(e.to_string()))?;

    let meta = std::fs::symlink_metadata(&model_root)?;
    if meta.file_type().is_symlink() || meta.is_file() {
        std::fs::remove_file(&model_root)?;
    } else {
        std::fs::remove_dir_all(&model_root)?;
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "removed": args.name,
                "path": model_root,
            }))?
        );
    } else {
        println!("Removed OpenWeight model '{}' ({})", args.name, model_root.display());
    }
    Ok(())
}

fn cmd_config(
    cfg: &mut AppConfig,
    cfg_path: Option<&Path>,
    args: ConfigArgs,
    as_json: bool,
) -> Result<()> {
    let save = |c: &AppConfig| -> Result<()> {
        match cfg_path {
            Some(p) => c.save_to(p),
            None => c.save(),
        }
    };

    match args.action {
        ConfigAction::Show => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(cfg)?);
            } else {
                println!("ModelTorrent Configuration:");
                println!("  models-dir   : {}", cfg.models_dir.display());
                println!("  state-dir    : {}", cfg.state_dir.display());
                println!(
                    "  hub          : {}",
                    cfg.default_hub.as_deref().unwrap_or("(none)")
                );
                println!(
                    "  max-down     : {}",
                    cfg.default_max_down.as_deref().unwrap_or("(unlimited)")
                );
                println!(
                    "  max-up       : {}",
                    cfg.default_max_up.as_deref().unwrap_or("(unlimited)")
                );
                println!(
                    "  ratio        : {}",
                    cfg.default_ratio
                        .map(|r| format!("{r:.2}"))
                        .unwrap_or_else(|| "(none)".into())
                );
                println!("  daemon-port  : {}", cfg.daemon_port);
            }
        }
        ConfigAction::Set { key, value } => {
            match key.as_str() {
                "models-dir" | "models_dir" | "download-dir" => {
                    cfg.models_dir = PathBuf::from(&value);
                }
                "hub" | "default-hub" => {
                    cfg.default_hub = Some(value.clone());
                }
                "max-down" => {
                    parse_rate_bps(&value).map_err(|e| AppError::usage(e.to_string()))?;
                    cfg.default_max_down = Some(value.clone());
                }
                "max-up" => {
                    parse_rate_bps(&value).map_err(|e| AppError::usage(e.to_string()))?;
                    cfg.default_max_up = Some(value.clone());
                }
                "ratio" => {
                    let r: f64 = value
                        .parse()
                        .map_err(|_| AppError::usage(format!("invalid ratio '{value}'")))?;
                    if !r.is_finite() || r <= 0.0 {
                        return Err(AppError::usage("ratio must be a positive number").into());
                    }
                    cfg.default_ratio = Some(r);
                }
                "daemon-port" => {
                    let p: u16 = value
                        .parse()
                        .map_err(|_| AppError::usage(format!("invalid port '{value}'")))?;
                    cfg.daemon_port = p;
                }
                _ => {
                    return Err(AppError::usage(format!(
                        "unknown config key '{key}' (valid: models-dir, hub, max-down, max-up, ratio, daemon-port)"
                    ))
                    .into());
                }
            }
            save(cfg)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "updated": key,
                        "value": value,
                        "config": cfg,
                    }))?
                );
            } else {
                println!("Set {key} = {value}");
            }
        }
        ConfigAction::Unset { key } => {
            match key.as_str() {
                "hub" | "default-hub" => cfg.default_hub = None,
                "max-down" => cfg.default_max_down = None,
                "max-up" => cfg.default_max_up = None,
                "ratio" => cfg.default_ratio = None,
                _ => {
                    return Err(AppError::usage(format!(
                        "cannot unset '{key}' (valid: hub, max-down, max-up, ratio)"
                    ))
                    .into());
                }
            }
            save(cfg)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "unset": key,
                        "config": cfg,
                    }))?
                );
            } else {
                println!("Unset {key}");
            }
        }
    }
    Ok(())
}

async fn cmd_daemon(cfg: &AppConfig, args: DaemonArgs, as_json: bool) -> Result<()> {
    let daemon_url = args.addr.unwrap_or_else(|| cfg.daemon_url());
    match args.action {
        DaemonAction::Start {
            listen,
            bt_port,
            hub,
            advertise_peer,
            seeder_id,
            no_auto_seed,
            no_dht,
            no_trackers,
            no_upnp,
            ready_file,
        } => {
            let control_addr = listen.unwrap_or_else(|| {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), cfg.daemon_port)
            });
            let down_limit = cfg
                .default_max_down
                .as_deref()
                .map(parse_rate_bps)
                .transpose()?;
            let up_limit = cfg
                .default_max_up
                .as_deref()
                .map(parse_rate_bps)
                .transpose()?;

            let dcfg = DaemonConfig {
                models_dir: cfg.models_dir.clone(),
                persistence_dir: Some(cfg.session_persistence_dir()),
                control_addr,
                bt_listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), bt_port),
                disable_dht: no_dht,
                disable_trackers: no_trackers,
                enable_upnp: !no_upnp,
                auto_seed: !no_auto_seed,
                hub_url: hub.or_else(|| cfg.default_hub.clone()),
                advertise_peer,
                seeder_id,
                download_limit_bps: down_limit,
                upload_limit_bps: up_limit,
            };
            run_daemon(dcfg, ready_file.as_deref(), as_json).await
        }
        DaemonAction::Status => {
            let client = DaemonClient::new(&daemon_url)?;
            let st = client.status().await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else {
                println!(
                    "ModelTorrent Daemon (uptime {}s, models_dir: {})",
                    st.uptime_secs,
                    st.models_dir.display()
                );
                if st.torrents.is_empty() {
                    println!("  (no active torrents)");
                } else {
                    for t in st.torrents {
                        println!(
                            "  [{}] {} — {} ({}/{}, ↓ {}, ↑ {}, peers {}/{})",
                            t.id,
                            t.name,
                            t.stats.state,
                            format_bytes(t.stats.progress_bytes),
                            format_bytes(t.stats.total_bytes),
                            format_speed(t.stats.download_bps),
                            format_speed(t.stats.upload_bps),
                            t.stats.live_peers,
                            t.stats.seen_peers
                        );
                    }
                }
            }
            Ok(())
        }
        DaemonAction::Add {
            source,
            hub,
            only,
            peers,
            overwrite,
        } => {
            let client = DaemonClient::new(&daemon_url)?;
            let resp = client
                .add_torrent(&DaemonAddRequest {
                    source,
                    hub_url: hub.or_else(|| cfg.default_hub.clone()),
                    only_files_regex: only,
                    peers,
                    overwrite,
                })
                .await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "Queued [{}] {} (infohash: {}, dir: {})",
                    resp.torrent.id,
                    resp.torrent.name,
                    resp.torrent.infohash,
                    resp.torrent.output_folder.display()
                );
            }
            Ok(())
        }
        DaemonAction::Pause { id } => {
            let client = DaemonClient::new(&daemon_url)?;
            let resp = client.pause(id, None).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!("Paused torrent [{id}]");
            }
            Ok(())
        }
        DaemonAction::Resume { id } => {
            let client = DaemonClient::new(&daemon_url)?;
            let resp = client.resume(id, None).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!("Resumed torrent [{id}]");
            }
            Ok(())
        }
        DaemonAction::Rm { id, delete_files } => {
            let client = DaemonClient::new(&daemon_url)?;
            let resp = client.delete_torrent(id, delete_files, None).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "Removed [{}] {} (deleted_files: {})",
                    resp.id, resp.name, resp.deleted_files
                );
            }
            Ok(())
        }
        DaemonAction::Verify { id } => {
            let client = DaemonClient::new(&daemon_url)?;
            let resp = client.verify_torrent(id).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!("{}", render_verification_report(&resp.report));
            }
            if !resp.verified {
                return Err(AppError::verification_failed(format!(
                    "verification failed for torrent [{}] {}",
                    resp.id, resp.name
                ))
                .into());
            }
            Ok(())
        }
        DaemonAction::Rescan => {
            let client = DaemonClient::new(&daemon_url)?;
            let resp = client.rescan().await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "Rescanned models_dir: {} newly auto-seeded, {} total active",
                    resp.newly_seeded.len(),
                    resp.total_torrents
                );
            }
            Ok(())
        }
    }
}

async fn cmd_catalog(
    cfg: &mut AppConfig,
    cfg_path: Option<&Path>,
    args: CatalogArgs,
    as_json: bool,
) -> Result<()> {
    match args.action {
        CatalogAction::List => {
            let catalog = load_merged_catalog(cfg, &[]).await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "total_models": catalog.all().len(),
                        "local_catalog": cfg.local_catalog_path(),
                        "sources": cfg.catalog_sources,
                    }))?
                );
            } else {
                println!("Indexed OpenWeight models : {}", catalog.all().len());
                println!(
                    "Local catalog file        : {}",
                    cfg.local_catalog_path().display()
                );
                if cfg.catalog_sources.is_empty() {
                    println!("External catalog feeds    : (none configured)");
                } else {
                    println!("External catalog feeds:");
                    for s in &cfg.catalog_sources {
                        println!("  - {s}");
                    }
                }
            }
        }
        CatalogAction::Add { source } => {
            if !cfg.catalog_sources.contains(&source) {
                cfg.catalog_sources.push(source.clone());
                match cfg_path {
                    Some(p) => cfg.save_to(p)?,
                    None => cfg.save()?,
                }
            }
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({ "added": source }))?
                );
            } else {
                println!("Added OpenWeight catalog source: {source}");
            }
        }
        CatalogAction::Remove { source } => {
            let before = cfg.catalog_sources.len();
            cfg.catalog_sources.retain(|s| s != &source);
            if cfg.catalog_sources.len() != before {
                match cfg_path {
                    Some(p) => cfg.save_to(p)?,
                    None => cfg.save()?,
                }
            }
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({ "removed": source }))?
                );
            } else {
                println!("Removed OpenWeight catalog source: {source}");
            }
        }
        CatalogAction::Export { output } => {
            let catalog = load_merged_catalog(cfg, &[]).await?;
            let feed = CatalogFeed {
                name: "modeltorrent-openweight-export".into(),
                version: 1,
                models: catalog.all().to_vec(),
            };
            let json = serde_json::to_string_pretty(&feed)?;
            if let Some(dest) = output {
                std::fs::write(&dest, &json)?;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "exported": dest,
                            "count": feed.models.len()
                        }))?
                    );
                } else {
                    println!(
                        "Exported {} OpenWeight catalog entries to {}",
                        feed.models.len(),
                        dest.display()
                    );
                }
            } else {
                println!("{json}");
            }
        }
    }
    Ok(())
}

async fn cmd_doctor(cfg: &AppConfig, cfg_path: Option<&Path>, as_json: bool) -> Result<()> {
    let tcp_bind_ok = TcpListener::bind(("127.0.0.1", 0)).is_ok();
    let catalog = load_merged_catalog(cfg, &[]).await?;
    let config_file = cfg_path
        .map(Path::to_path_buf)
        .unwrap_or_else(AppConfig::config_file_path);

    let report = serde_json::json!({
        "ok": tcp_bind_ok,
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "config_path": config_file,
        "models_dir": cfg.models_dir,
        "download_dir": cfg.models_dir,
        "state_dir": cfg.state_dir,
        "default_hub": cfg.default_hub,
        "daemon_port": cfg.daemon_port,
        "indexed_openweight_models": catalog.all().len(),
        "default_trackers": cfg.trackers.len(),
        "tcp_bind_ok": tcp_bind_ok,
    });

    if !tcp_bind_ok {
        if !as_json {
            println!("ModelTorrent Doctor (v{}) — FAILED", env!("CARGO_PKG_VERSION"));
            println!("  TCP Socket Bind : FAILED");
        }
        return Err(
            AppError::new(ExitCode::General, "ModelTorrent doctor checks failed")
                .with_details(report)
                .into(),
        );
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("ModelTorrent Doctor (v{})", env!("CARGO_PKG_VERSION"));
        println!(
            "  Platform           : {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        println!("  Config Path        : {}", config_file.display());
        println!("  Models Dir         : {}", cfg.models_dir.display());
        println!("  State Dir          : {}", cfg.state_dir.display());
        println!("  OpenWeight Models  : {} indexed", catalog.all().len());
        println!("  Default Trackers   : {}", cfg.trackers.len());
        println!("  TCP Socket Bind    : OK");
    }
    Ok(())
}

fn cmd_guide(as_json: bool) -> Result<()> {
    if as_json {
        let schema = build_schema();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "guide": render_guide_text(),
                "schema": schema,
            }))?
        );
    } else {
        print!("{}", render_guide_text());
    }
    Ok(())
}

fn cmd_schema(args: SchemaArgs) -> Result<()> {
    let schema = build_schema();
    if let Some(cmd_name) = args.command {
        let needle = cmd_name.trim().to_ascii_lowercase();
        let found = schema.commands.into_iter().find(|c| {
            c.name == needle || c.aliases.iter().any(|a| a.eq_ignore_ascii_case(&needle))
        });
        match found {
            Some(cmd) => {
                println!("{}", serde_json::to_string_pretty(&cmd)?);
                return Ok(());
            }
            None => {
                return Err(AppError::not_found(format!(
                    "unknown subcommand '{cmd_name}' in schema"
                ))
                .with_hint("Run `modeltorrent schema` without --command to list all subcommands.")
                .into());
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&schema)?);
    Ok(())
}

async fn cmd_mcp(
    cfg: &AppConfig,
    cfg_path: Option<&Path>,
    args: McpArgs,
    as_json: bool,
) -> Result<()> {
    match args.action {
        McpAction::Serve => serve_stdio(cfg.clone(), cfg_path.map(Path::to_path_buf)).await,
        McpAction::Tools => {
            let tools = mcp_tool_catalog();
            if as_json {
                println!("{}", serde_json::to_string_pretty(&tools)?);
            } else {
                println!("ModelTorrent MCP Tools (run `modeltorrent mcp serve` over stdio):");
                for t in tools {
                    let mode = if t.read_only { "read-only" } else { "mutates" };
                    println!("  - {} [{}]: {}", t.name, mode, t.description);
                }
            }
            Ok(())
        }
        McpAction::Config { command } => {
            let snippet = mcp_client_config_snippet(&command, cfg_path);
            println!("{}", serde_json::to_string_pretty(&snippet)?);
            Ok(())
        }
    }
}

fn cmd_completion(args: CompletionArgs) -> Result<()> {
    let mut cmd = Cli::command();
    generate(args.shell, &mut cmd, "modeltorrent", &mut std::io::stdout());
    Ok(())
}

async fn cmd_hub(args: HubArgs, as_json: bool) -> Result<()> {
    match args.action {
        HubAction::Serve { listen, ready_file, allowlist } => {
            serve_hub(listen, ready_file.as_deref(), allowlist.as_deref(), as_json).await
        }
    }
}
