use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};

use crate::catalog::{upsert_local_entry, CatalogEntry, ModelCatalog, SearchFilter};
use crate::config::{parse_rate_bps, AppConfig};
use crate::engine::{
    inspect_torrent_bytes, snapshot_stats, DownloadOptions, EngineConfig, ModelTorrentEngine,
};
use crate::manifest::{build_manifest, verify_directory, write_manifest, ManifestBuildOptions};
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
    long_about = None
)]
pub struct Cli {
    /// Emit machine-readable JSON output where supported.
    #[arg(long, global = true)]
    pub json: bool,

    /// Override the ModelTorrent config file path.
    #[arg(long, global = true, env = "MODELTORRENT_CONFIG")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Search the OpenWeight model catalog (built-in, local, and community feeds).
    Search(SearchArgs),
    /// Inspect a .torrent file, catalog model ID, or magnet URI without downloading.
    Info(InfoArgs),
    /// Download an OpenWeight model by catalog ID, magnet URI, or .torrent file/URL.
    #[command(visible_alias = "download", visible_alias = "pull")]
    Get(GetArgs),
    /// Package a local OpenWeight model directory/file into a .torrent + SHA-256 manifest.
    #[command(visible_alias = "create")]
    Publish(PublishArgs),
    /// Seed a local OpenWeight model directory or .torrent file to peers.
    Seed(SeedArgs),
    /// Verify a downloaded OpenWeight model directory against its modeltorrent.json manifest.
    Verify(VerifyArgs),
    /// List locally downloaded OpenWeight models and saved catalog entries.
    #[command(visible_alias = "ls")]
    List(ListArgs),
    /// Manage community OpenWeight catalog sources (JSON URLs or local files).
    Catalog(CatalogArgs),
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Free-text search query (matches name, family, tags, description).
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
    /// Destination directory for downloaded OpenWeight model files.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Only download files matching this regex (e.g. "Q4_K_M\\.gguf$" or "config\\.json").
    #[arg(long)]
    pub only: Option<String>,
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
    /// Listen port for BitTorrent TCP/uTP (0 = OS-assigned ephemeral port).
    #[arg(long, default_value_t = 0)]
    pub listen_port: u16,
    /// Disable DHT peer discovery (useful for LAN-only or air-gapped testing).
    #[arg(long)]
    pub no_dht: bool,
    /// Disable HTTP/UDP trackers (useful with --peer or DHT-only swarms).
    #[arg(long)]
    pub no_trackers: bool,
    /// Disable UPnP port forwarding.
    #[arg(long)]
    pub no_upnp: bool,
    /// Verify modeltorrent.json SHA-256 manifest automatically after download if present.
    #[arg(long)]
    pub verify: bool,
    /// Additional catalog JSON URL or local file to resolve model IDs.
    #[arg(long)]
    pub catalog: Vec<String>,
}

#[derive(Debug, Args)]
pub struct PublishArgs {
    /// Path to an OpenWeight model directory or single weight file (.gguf / .safetensors).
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
    /// OpenWeight license identifier (default: Apache-2.0).
    #[arg(long, default_value = "Apache-2.0")]
    pub license: String,
    /// Quantization tag override (auto-detected from filenames if omitted).
    #[arg(long)]
    pub quant: Option<String>,
    /// Parameter count string (e.g. "7B", "70B").
    #[arg(long)]
    pub params: Option<String>,
    /// Custom piece length in bytes (power of two; auto-tuned for OpenWeight size if omitted).
    #[arg(long)]
    pub piece_size: Option<u32>,
    /// Additional tracker announce URLs (overrides defaults if --no-default-trackers is set).
    #[arg(long = "tracker")]
    pub trackers: Vec<String>,
    /// Do not include default public trackers.
    #[arg(long)]
    pub no_default_trackers: bool,
    /// Skip writing modeltorrent.json SHA-256 manifest before hashing the torrent.
    #[arg(long)]
    pub no_manifest: bool,
    /// Register the published OpenWeight model in your local catalog.
    #[arg(long)]
    pub register: bool,
    /// Start seeding immediately after creating the .torrent.
    #[arg(long)]
    pub seed: bool,
    /// Listen port when --seed is active (0 = ephemeral).
    #[arg(long, default_value_t = 0)]
    pub listen_port: u16,
    /// Disable DHT when --seed is active.
    #[arg(long)]
    pub no_dht: bool,
}

#[derive(Debug, Args)]
pub struct SeedArgs {
    /// Path to an OpenWeight model directory, weight file, or .torrent file.
    pub target: PathBuf,
    /// Data directory containing the weights (required when target is a .torrent file stored elsewhere).
    #[arg(short, long)]
    pub data_dir: Option<PathBuf>,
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
}

#[derive(Debug, Args)]
pub struct VerifyArgs {
    /// Path to the downloaded OpenWeight model directory or modeltorrent.json file.
    pub path: PathBuf,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Directory to inspect (defaults to configured download_dir).
    #[arg(short, long)]
    pub dir: Option<PathBuf>,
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
}

/// Main CLI dispatcher.
pub async fn run(cli: Cli) -> Result<()> {
    let mut cfg = match &cli.config {
        Some(p) => AppConfig::load_from(p)?,
        None => AppConfig::load()?,
    };

    match cli.command {
        Command::Search(args) => cmd_search(&cfg, args, cli.json).await,
        Command::Info(args) => cmd_info(&cfg, args, cli.json).await,
        Command::Get(args) => cmd_get(&cfg, args, cli.json).await,
        Command::Publish(args) => cmd_publish(&cfg, args, cli.json).await,
        Command::Seed(args) => cmd_seed(&cfg, args, cli.json).await,
        Command::Verify(args) => cmd_verify(args, cli.json),
        Command::List(args) => cmd_list(&cfg, args, cli.json),
        Command::Catalog(args) => cmd_catalog(&mut cfg, cli.config.as_deref(), args, cli.json).await,
    }
}

async fn load_merged_catalog(cfg: &AppConfig, extra_sources: &[String]) -> Result<ModelCatalog> {
    let mut catalog = ModelCatalog::builtin();
    let _ = catalog.load_file(&cfg.local_catalog_path());
    for src in cfg.catalog_sources.iter().chain(extra_sources.iter()) {
        if let Err(err) = catalog.load_source(src).await {
            tracing::warn!("failed to load catalog source '{src}': {err}");
        }
    }
    Ok(catalog)
}

async fn cmd_search(cfg: &AppConfig, args: SearchArgs, as_json: bool) -> Result<()> {
    let catalog = load_merged_catalog(cfg, &args.catalog).await?;
    let filter = SearchFilter {
        query: args.query,
        format: args.format,
        quantization: args.quant,
        family: args.family,
        license: args.license,
        max_size_gb: args.max_size_gb,
    };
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
            println!("Magnet URI       : {}", entry.magnet);
        }
        return Ok(());
    }

    if args.source.starts_with("magnet:") {
        if as_json {
            println!(
                "{}",
                serde_json::json!({ "type": "magnet", "uri": args.source })
            );
        } else {
            println!("Magnet URI: {}", args.source);
            println!("Tip: run `modeltorrent get \"{}\"` to fetch metadata and download.", args.source);
        }
        return Ok(());
    }

    anyhow::bail!(
        "could not find OpenWeight model ID or .torrent file '{}'",
        args.source
    );
}

async fn cmd_get(cfg: &AppConfig, args: GetArgs, as_json: bool) -> Result<()> {
    let catalog = load_merged_catalog(cfg, &args.catalog).await?;
    let resolved_source = if let Some(entry) = catalog.get(&args.source) {
        if !as_json {
            println!(
                "Resolved OpenWeight catalog entry '{}' ({}, {})",
                entry.name,
                entry.license,
                format_bytes(entry.size_bytes)
            );
        }
        entry.magnet.clone()
    } else {
        args.source.clone()
    };

    let output_dir = args.output.unwrap_or_else(|| cfg.download_dir.clone());
    let down_limit = args
        .max_down
        .as_deref()
        .map(parse_rate_bps)
        .transpose()?;
    let up_limit = args.max_up.as_deref().map(parse_rate_bps).transpose()?;

    let engine = ModelTorrentEngine::start(EngineConfig {
        output_dir: output_dir.clone(),
        persistence_dir: Some(cfg.session_persistence_dir()),
        disable_dht: args.no_dht,
        disable_trackers: args.no_trackers,
        enable_upnp: !args.no_upnp,
        listen_addr: Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            args.listen_port,
        )),
        download_limit_bps: down_limit,
        upload_limit_bps: up_limit,
    })
    .await?;

    let handle = engine
        .add_source(
            &resolved_source,
            DownloadOptions {
                output_folder: Some(output_dir.clone()),
                only_files_regex: args.only,
                overwrite: true,
                paused: false,
                disable_trackers: args.no_trackers,
                initial_peers: args.peers,
                trackers: None,
            },
        )
        .await?;

    let pb = if !as_json {
        Some(create_download_bar(handle.stats().total_bytes))
    } else {
        None
    };

    let keep_seeding = args.seed || args.ratio.is_some();
    let target_ratio = args.ratio;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if let Some(bar) = &pb {
                    bar.finish_with_message("Interrupted — saving fastresume state");
                }
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                let snap = snapshot_stats(&handle);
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
            }
        }
    }

    let final_snap = snapshot_stats(&handle);
    engine.stop().await;

    if args.verify {
        let report = verify_directory(&output_dir);
        match report {
            Ok(rep) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::json!({ "transfer": final_snap, "verification": rep })
                    );
                } else {
                    println!("{}", render_verification_report(&rep));
                }
                if !rep.is_ok() {
                    anyhow::bail!("OpenWeight manifest verification failed");
                }
                return Ok(());
            }
            Err(e) => {
                if !as_json {
                    eprintln!("Note: skipping manifest verification ({e})");
                }
            }
        }
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&final_snap)?);
    }
    Ok(())
}

async fn cmd_publish(cfg: &AppConfig, args: PublishArgs, as_json: bool) -> Result<()> {
    let canonical = args
        .path
        .canonicalize()
        .with_context(|| format!("path not found: {}", args.path.display()))?;

    let manifest = if !args.no_manifest {
        let m = build_manifest(
            &canonical,
            &ManifestBuildOptions {
                name: args.name.clone(),
                family: args.family.clone(),
                license: Some(args.license.clone()),
                quantization: args.quant.clone(),
                parameters: args.params.clone(),
            },
        )?;
        write_manifest(&canonical, &m)?;
        Some(m)
    } else {
        None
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

    let session_root = canonical
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let engine = ModelTorrentEngine::start(EngineConfig {
        output_dir: session_root,
        persistence_dir: None,
        disable_dht: args.no_dht || !args.seed,
        disable_trackers: !args.seed,
        enable_upnp: args.seed,
        listen_addr: if args.seed {
            Some(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                args.listen_port,
            ))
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

    if args.register {
        let slug = created
            .name
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.', "-");
        let entry = CatalogEntry {
            id: slug,
            name: created.name.clone(),
            family: args.family.unwrap_or_else(|| "custom".into()),
            parameters: args.params.unwrap_or_else(|| "unknown".into()),
            format: manifest
                .as_ref()
                .map(|m| m.format.to_string())
                .unwrap_or_else(|| "unknown".into()),
            quantization: manifest
                .as_ref()
                .and_then(|m| m.quantization.clone())
                .or(args.quant)
                .unwrap_or_else(|| "unknown".into()),
            license: args.license,
            size_bytes: manifest.as_ref().map(|m| m.total_bytes).unwrap_or(0),
            magnet: created.magnet_uri.clone(),
            source_url: None,
            description: "Locally published OpenWeight model.".into(),
            tags: vec!["openweight".into(), "local".into()],
        };
        upsert_local_entry(&cfg.local_catalog_path(), entry)?;
    }

    if as_json {
        println!(
            "{}",
            serde_json::json!({
                "torrent": created,
                "manifest": manifest,
                "listen_port": engine.tcp_listen_port(),
            })
        );
    } else {
        println!("Published OpenWeight Model Torrent:");
        println!("  Name         : {}", created.name);
        println!("  InfoHash     : {}", created.infohash);
        println!("  Piece Length : {}", format_bytes(created.piece_length as u64));
        if let Some(tp) = &created.torrent_path {
            println!("  Torrent File : {}", tp.display());
        }
        println!("  Magnet URI   : {}", created.magnet_uri);
    }

    if let Some(h) = handle {
        if !as_json {
            if let Some(port) = engine.tcp_listen_port() {
                println!("  Seeding Port : {port} (Ctrl+C to stop)");
            }
        }
        wait_until_ctrl_c(&h, as_json).await;
    }

    engine.stop().await;
    Ok(())
}

async fn cmd_seed(cfg: &AppConfig, args: SeedArgs, as_json: bool) -> Result<()> {
    let target = args
        .target
        .canonicalize()
        .with_context(|| format!("target not found: {}", args.target.display()))?;
    let up_limit = args.max_up.as_deref().map(parse_rate_bps).transpose()?;

    let is_torrent_file = target
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.eq_ignore_ascii_case("torrent"))
        .unwrap_or(false);

    let output_dir = if is_torrent_file {
        args.data_dir
            .clone()
            .or_else(|| target.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| cfg.download_dir.clone())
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
        listen_addr: Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            args.listen_port,
        )),
        download_limit_bps: None,
        upload_limit_bps: up_limit,
    })
    .await?;

    let handle = if is_torrent_file {
        engine
            .add_source(
                &target.to_string_lossy(),
                DownloadOptions {
                    output_folder: Some(output_dir),
                    overwrite: true,
                    disable_trackers: args.no_trackers,
                    ..Default::default()
                },
            )
            .await?
    } else {
        let trackers = if args.no_trackers {
            Vec::new()
        } else {
            cfg.trackers.clone()
        };
        let (created, h) = engine
            .create_and_optionally_seed(&target, None, trackers, None, None, true)
            .await?;
        if !as_json {
            println!("Seeding OpenWeight model '{}'", created.name);
            println!("  InfoHash   : {}", created.infohash);
            println!("  Magnet URI : {}", created.magnet_uri);
        }
        h.context("expected live seeding handle")?
    };

    if !as_json {
        if let Some(port) = engine.tcp_listen_port() {
            println!("  Listen Port: {port} (press Ctrl+C to stop seeding)");
        }
    }

    wait_until_ctrl_c(&handle, as_json).await;
    engine.stop().await;
    Ok(())
}

async fn wait_until_ctrl_c(handle: &librqbit::ManagedTorrent, as_json: bool) {
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if !as_json {
                    println!("\nStopping seed session gracefully...");
                }
                break;
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                if !as_json {
                    let snap = snapshot_stats(handle);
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

fn cmd_verify(args: VerifyArgs, as_json: bool) -> Result<()> {
    let report = verify_directory(&args.path)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", render_verification_report(&report));
    }
    if !report.is_ok() {
        anyhow::bail!("OpenWeight model verification failed");
    }
    Ok(())
}

fn cmd_list(cfg: &AppConfig, args: ListArgs, as_json: bool) -> Result<()> {
    let dir = args.dir.unwrap_or_else(|| cfg.download_dir.clone());
    let mut items = Vec::new();
    if dir.exists() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = entry.metadata()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let has_manifest = path.is_dir() && path.join(crate::manifest::MANIFEST_FILENAME).exists();
            items.push(serde_json::json!({
                "name": name,
                "path": path,
                "is_dir": meta.is_dir(),
                "has_manifest": has_manifest,
            }));
        }
    }

    if as_json {
        println!(
            "{}",
            serde_json::json!({
                "download_dir": dir,
                "models": items,
            })
        );
    } else {
        println!("Local OpenWeight models directory: {}", dir.display());
        if items.is_empty() {
            println!("  (empty — run `modeltorrent search` and `modeltorrent get <id>` to download)");
        } else {
            for item in items {
                let name = item["name"].as_str().unwrap_or("");
                let verified_tag = if item["has_manifest"].as_bool().unwrap_or(false) {
                    " [manifest]"
                } else {
                    ""
                };
                println!("  - {name}{verified_tag}");
            }
        }
    }
    Ok(())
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
                    serde_json::json!({
                        "total_models": catalog.all().len(),
                        "local_catalog": cfg.local_catalog_path(),
                        "sources": cfg.catalog_sources,
                    })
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
                println!("{}", serde_json::json!({ "added": source }));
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
                println!("{}", serde_json::json!({ "removed": source }));
            } else {
                println!("Removed OpenWeight catalog source: {source}");
            }
        }
    }
    Ok(())
}
