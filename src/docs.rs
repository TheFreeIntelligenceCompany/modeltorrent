use serde::Serialize;

/// Machine-readable command specification emitted by `modeltorrent schema`.
#[derive(Debug, Serialize)]
pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
    pub mutates_disk: bool,
    pub network: bool,
    pub example: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ExitCodeSpec {
    pub code: i32,
    pub name: &'static str,
    pub meaning: &'static str,
}

#[derive(Debug, Serialize)]
pub struct CliSchema {
    pub name: &'static str,
    pub version: &'static str,
    pub purpose: &'static str,
    pub global_flags: &'static [&'static str],
    pub exit_codes: Vec<ExitCodeSpec>,
    pub commands: Vec<CommandSpec>,
}

/// Return the machine-readable CLI contract for agents, scripts, and future UI frontends.
pub fn build_schema() -> CliSchema {
    CliSchema {
        name: "modeltorrent",
        version: env!("CARGO_PKG_VERSION"),
        purpose: "Peer-to-peer BitTorrent CLI for discovering, downloading, verifying, and seeding OpenWeight AI/ML models.",
        global_flags: &[
            "--json (structured JSON output on stdout; errors return structured JSON + non-zero exit code)",
            "--config <path> / env MODELTORRENT_CONFIG (override config JSON path)",
            "--non-interactive (disable ANSI spinners and progress bars)",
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
                example: "modeltorrent search qwen --format gguf --quant Q4_K_M --json",
            },
            CommandSpec {
                name: "info",
                aliases: &[],
                summary: "Inspect a .torrent file, catalog model ID, or magnet URI without downloading.",
                mutates_disk: false,
                network: false,
                example: "modeltorrent info ./model.torrent --json",
            },
            CommandSpec {
                name: "get",
                aliases: &["download", "pull"],
                summary: "Download an OpenWeight model by catalog ID, magnet URI, or .torrent path/URL.",
                mutates_disk: true,
                network: true,
                example: "modeltorrent get ./model.torrent --output ./models --verify --peer 10.0.0.5:6881",
            },
            CommandSpec {
                name: "publish",
                aliases: &["create"],
                summary: "Generate modeltorrent.json SHA-256 manifest + .torrent for an OpenWeight model and optionally seed.",
                mutates_disk: true,
                network: false,
                example: "modeltorrent publish ./my-openweight-model --license Apache-2.0 --seed --ready-file /tmp/seed.json",
            },
            CommandSpec {
                name: "seed",
                aliases: &[],
                summary: "Seed an existing OpenWeight model directory, weight file, or .torrent to peers.",
                mutates_disk: false,
                network: true,
                example: "modeltorrent seed ./my-openweight-model --listen-port 6881 --ready-file /tmp/seed.json",
            },
            CommandSpec {
                name: "verify",
                aliases: &[],
                summary: "Verify SHA-256 checksums and GGUF/SafeTensors headers against modeltorrent.json.",
                mutates_disk: false,
                network: false,
                example: "modeltorrent verify ./models/my-openweight-model --json",
            },
            CommandSpec {
                name: "list",
                aliases: &["ls"],
                summary: "List locally downloaded OpenWeight models and manifest status.",
                mutates_disk: false,
                network: false,
                example: "modeltorrent list --json",
            },
            CommandSpec {
                name: "catalog",
                aliases: &[],
                summary: "Manage community OpenWeight catalog JSON feeds (list, add, remove, export).",
                mutates_disk: true,
                network: false,
                example: "modeltorrent catalog add https://example.org/openweight-catalog.json",
            },
            CommandSpec {
                name: "doctor",
                aliases: &[],
                summary: "Run environment, disk, config, and BitTorrent socket diagnostics.",
                mutates_disk: false,
                network: false,
                example: "modeltorrent doctor --json",
            },
            CommandSpec {
                name: "guide",
                aliases: &[],
                summary: "Print a concise human + AI-agent quickstart cookbook.",
                mutates_disk: false,
                network: false,
                example: "modeltorrent guide --json",
            },
            CommandSpec {
                name: "schema",
                aliases: &[],
                summary: "Print the machine-readable CLI command & exit-code contract as JSON.",
                mutates_disk: false,
                network: false,
                example: "modeltorrent schema",
            },
        ],
    }
}

/// Human-readable quickstart cookbook printed by `modeltorrent guide`.
pub fn render_guide_text() -> String {
    r#"ModelTorrent — Quickstart & Agent Guide (OpenWeight AI/ML Models)
=================================================================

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

4. AGENT & AUTOMATION TIPS
   - Pass `--json` to any command for a single deterministic JSON document (including errors).
   - Pass `--ndjson` (mutually exclusive with `--json`) to `get` or `seed` for typed one-line
     events: `ready`, `progress`, `complete`, `error`.
   - Pass `--ready-file <path>` to `publish --seed` or `seed` to atomically write
     `{"infohash", "magnet_uri", "listen_port", "torrent_path"}` once the seed is LIVE.
   - Progress bars and ANSI colors auto-disable when stdout is piped (not a TTY).
   - Run `modeltorrent schema` for the full machine-readable command contract.

5. EXIT CODES
   0    ok                   Command succeeded
   1    runtime_error        Network, session, or I/O error
   2    usage_error          Invalid flags, rate, regex, or piece size
   3    verification_failed  SHA-256 mismatch, extra/missing files, or corrupt header
   4    not_found            Model ID, .torrent, or path not found
   130  interrupted          Transfer interrupted before completion (Ctrl-C)
"#
    .to_string()
}
