use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use librqbit::limits::LimitsConfig;
use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, CreateTorrentOptions, ListenerMode,
    ListenerOptions, ManagedTorrent, Session, SessionOptions, SessionPersistenceConfig,
    TorrentStatsState,
};
use serde::{Deserialize, Serialize};

use crate::config::recommended_piece_length;
use crate::error::AppError;

/// Configuration for spinning up a `ModelTorrentEngine` BitTorrent session.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub output_dir: PathBuf,
    pub persistence_dir: Option<PathBuf>,
    pub disable_dht: bool,
    pub disable_trackers: bool,
    pub enable_upnp: bool,
    pub listen_addr: Option<SocketAddr>,
    pub download_limit_bps: Option<u64>,
    pub upload_limit_bps: Option<u64>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            output_dir: PathBuf::from("."),
            persistence_dir: None,
            disable_dht: false,
            disable_trackers: false,
            enable_upnp: true,
            listen_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)),
            download_limit_bps: None,
            upload_limit_bps: None,
        }
    }
}

/// Options when adding an OpenWeight model torrent for download or seeding.
#[derive(Debug, Clone, Default)]
pub struct DownloadOptions {
    pub output_folder: Option<PathBuf>,
    pub only_files_regex: Option<String>,
    pub overwrite: bool,
    pub paused: bool,
    pub disable_trackers: bool,
    pub initial_peers: Vec<SocketAddr>,
    pub trackers: Option<Vec<String>>,
}

/// Metadata returned after creating a `.torrent` for an OpenWeight model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedModelTorrent {
    pub name: String,
    pub infohash: String,
    pub magnet_uri: String,
    pub piece_length: u32,
    pub torrent_path: Option<PathBuf>,
    #[serde(skip)]
    pub torrent_bytes: Vec<u8>,
}

/// Summary of a single file inside a `.torrent`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentFileSummary {
    pub path: String,
    pub length: u64,
}

/// Parsed metadata of an existing `.torrent` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentInspection {
    pub name: String,
    pub infohash: String,
    pub total_bytes: u64,
    pub piece_length: u32,
    pub trackers: Vec<String>,
    pub files: Vec<TorrentFileSummary>,
    pub magnet_uri: String,
}

/// Live transfer telemetry snapshot suitable for CLI progress bars, NDJSON streams, or a future GUI/TUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferSnapshot {
    pub state: String,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_bps: u64,
    pub upload_bps: u64,
    pub live_peers: u32,
    pub seen_peers: u32,
    pub finished: bool,
    pub error: Option<String>,
}

/// High-performance BitTorrent engine backed by `librqbit` for OpenWeight model distribution.
pub struct ModelTorrentEngine {
    session: Arc<Session>,
}

impl ModelTorrentEngine {
    /// Start a new BitTorrent session with modern defaults (DHT, uTP, UPnP, fastresume).
    pub async fn start(cfg: EngineConfig) -> Result<Self> {
        std::fs::create_dir_all(&cfg.output_dir).with_context(|| {
            format!(
                "failed to create output directory {}",
                cfg.output_dir.display()
            )
        })?;

        let persistence = cfg
            .persistence_dir
            .map(|folder| SessionPersistenceConfig::Json {
                folder: Some(folder),
            });

        let listen = cfg.listen_addr.map(|addr| ListenerOptions {
            mode: ListenerMode::TcpAndUtp,
            listen_addr: addr,
            enable_upnp_port_forwarding: cfg.enable_upnp,
            ..Default::default()
        });

        let ratelimits = LimitsConfig {
            upload_bps: cfg.upload_limit_bps.and_then(bps_to_nonzero_u32),
            download_bps: cfg.download_limit_bps.and_then(bps_to_nonzero_u32),
        };

        let opts = SessionOptions {
            dht: if cfg.disable_dht {
                None
            } else {
                Some(Default::default())
            },
            disable_trackers: cfg.disable_trackers,
            persistence,
            fastresume: true,
            listen,
            ratelimits,
            ..Default::default()
        };

        let session = Session::new_with_opts(cfg.output_dir, opts)
            .await
            .context("failed to initialize librqbit BitTorrent session")?;

        Ok(Self { session })
    }

    /// Return the underlying `librqbit::Session` handle.
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Return the local TCP/uTP listen socket address assigned by the OS.
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.session.listen_addr()
    }

    /// Return the local TCP/uTP listen port assigned by the OS (useful when binding to port 0).
    pub fn listen_port(&self) -> Option<u16> {
        self.session.listen_addr().map(|a| a.port())
    }

    /// Gracefully stop the BitTorrent session and flush persistence state.
    pub async fn stop(self) {
        self.session.stop().await;
    }

    /// Wait until a managed torrent finishes initializing and enters the `live` state
    /// (and optionally `finished == true` for seeders) before announcing readiness.
    pub async fn wait_until_live(
        handle: &ManagedTorrent,
        require_finished: bool,
        timeout: Duration,
    ) -> Result<TransferSnapshot> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let snap = snapshot_stats(handle);
            if let Some(err) = snap.error {
                anyhow::bail!("torrent failed while initializing: {err}");
            }
            if snap.state == "live" && (!require_finished || snap.finished) {
                return Ok(snap);
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "timed out waiting for torrent to become live (state={}, progress={}/{})",
                    snap.state,
                    snap.progress_bytes,
                    snap.total_bytes
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Create a `.torrent` for a local OpenWeight model file/directory and optionally begin seeding.
    pub async fn create_and_optionally_seed(
        &self,
        path: &Path,
        name: Option<&str>,
        trackers: Vec<String>,
        piece_length: Option<u32>,
        write_torrent_to: Option<&Path>,
        seed: bool,
    ) -> Result<(CreatedModelTorrent, Option<Arc<ManagedTorrent>>)> {
        if let Some(pl) = piece_length {
            if pl < 16 * 1024 || !pl.is_power_of_two() {
                return Err(AppError::usage(format!(
                    "piece_size must be a power of two >= 16384 bytes, got {pl}"
                ))
                .into());
            }
        }

        let total_bytes = compute_path_bytes(path)?;
        let chosen_piece_len = piece_length.unwrap_or_else(|| recommended_piece_length(total_bytes));

        let create_opts = CreateTorrentOptions {
            name,
            trackers: trackers.clone(),
            piece_length: Some(chosen_piece_len),
        };

        let (created, handle) = if seed {
            let (res, h) = self
                .session
                .create_and_serve_torrent(path, create_opts)
                .await
                .map_err(|e| anyhow::anyhow!("failed to create and serve torrent: {e}"))?;
            (res, Some(h))
        } else {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4);
            let spawner = BlockingSpawner::new(threads);
            let res = librqbit::create_torrent(path, create_opts, &spawner)
                .await
                .context("failed to create torrent")?;
            (res, None)
        };

        let infohash = created.info_hash().as_string();
        let display_name = name
            .map(ToOwned::to_owned)
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| infohash.clone());
        let magnet_uri = build_magnet_uri(&infohash, Some(&display_name), &trackers);
        let torrent_bytes = created
            .as_bytes()
            .context("failed to serialize .torrent bencode")?
            .to_vec();

        let torrent_path = if let Some(dest) = write_torrent_to {
            if let Some(parent) = dest.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            std::fs::write(dest, &torrent_bytes)
                .with_context(|| format!("failed to write .torrent to {}", dest.display()))?;
            Some(dest.to_path_buf())
        } else {
            None
        };

        Ok((
            CreatedModelTorrent {
                name: display_name,
                infohash,
                magnet_uri,
                piece_length: chosen_piece_len,
                torrent_path,
                torrent_bytes,
            },
            handle,
        ))
    }

    /// Add an OpenWeight model torrent from a magnet URI, HTTP(S) `.torrent` URL, or local `.torrent` path.
    pub async fn add_source(
        &self,
        source: &str,
        opts: DownloadOptions,
    ) -> Result<Arc<ManagedTorrent>> {
        let local_path = Path::new(source);
        let add = if source.starts_with("magnet:")
            || source.starts_with("http://")
            || source.starts_with("https://")
        {
            AddTorrent::from_url(source)
        } else if local_path.exists() {
            let bytes = std::fs::read(local_path)
                .with_context(|| format!("failed to read torrent file {}", local_path.display()))?;
            AddTorrent::from_bytes(bytes)
        } else {
            return Err(AppError::not_found(format!(
                "source '{source}' is not a catalog ID, magnet URI, HTTP(S) URL, or existing .torrent file"
            ))
            .with_hint("Run `modeltorrent search` to browse OpenWeight models or pass a valid .torrent path.")
            .into());
        };

        self.add_torrent_inner(add, opts).await
    }

    /// Add an OpenWeight model torrent from raw `.torrent` bytes.
    pub async fn add_bytes(
        &self,
        bytes: Vec<u8>,
        opts: DownloadOptions,
    ) -> Result<Arc<ManagedTorrent>> {
        self.add_torrent_inner(AddTorrent::from_bytes(bytes), opts)
            .await
    }

    async fn add_torrent_inner(
        &self,
        add: AddTorrent<'_>,
        opts: DownloadOptions,
    ) -> Result<Arc<ManagedTorrent>> {
        let rq_opts = AddTorrentOptions {
            paused: opts.paused,
            only_files_regex: opts.only_files_regex,
            overwrite: opts.overwrite,
            output_folder: opts
                .output_folder
                .map(|p| p.to_string_lossy().into_owned()),
            disable_trackers: opts.disable_trackers,
            initial_peers: if opts.initial_peers.is_empty() {
                None
            } else {
                Some(opts.initial_peers)
            },
            trackers: opts.trackers,
            ..Default::default()
        };

        let resp = self
            .session
            .add_torrent(add, Some(rq_opts))
            .await
            .context("failed to add OpenWeight model torrent to session")?;

        match resp {
            AddTorrentResponse::Added(_, handle) | AddTorrentResponse::AlreadyManaged(_, handle) => {
                Ok(handle)
            }
            AddTorrentResponse::ListOnly(_) => {
                anyhow::bail!("unexpected list-only response when adding torrent")
            }
        }
    }
}

/// Inspect a `.torrent` file from raw bytes without starting a BitTorrent session.
pub fn inspect_torrent_bytes(bytes: &[u8]) -> Result<TorrentInspection> {
    let parsed =
        librqbit::torrent_from_bytes(bytes).context("failed to parse .torrent metainfo")?;

    let infohash = parsed.info_hash.as_string();
    let name = parsed
        .info
        .data
        .name
        .as_ref()
        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
        .unwrap_or_else(|| infohash.clone());
    let piece_length = parsed.info.data.piece_length;

    let trackers: Vec<String> = parsed
        .iter_announce()
        .map(|t| String::from_utf8_lossy(t.as_ref()).into_owned())
        .collect();

    let validated = parsed
        .info
        .data
        .validate()
        .context("invalid .torrent info dictionary")?;

    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    for f in validated.iter_file_details() {
        let path = f.filename.to_string();
        total_bytes = total_bytes.saturating_add(f.len);
        files.push(TorrentFileSummary {
            path,
            length: f.len,
        });
    }

    let magnet_uri = build_magnet_uri(&infohash, Some(&name), &trackers);

    Ok(TorrentInspection {
        name,
        infohash,
        total_bytes,
        piece_length,
        trackers,
        files,
        magnet_uri,
    })
}

/// Read a live telemetry snapshot from a `ManagedTorrent`.
pub fn snapshot_stats(handle: &ManagedTorrent) -> TransferSnapshot {
    let stats = handle.stats();
    let state = match stats.state {
        TorrentStatsState::Initializing { .. } => "initializing",
        TorrentStatsState::Live => "live",
        TorrentStatsState::Paused => "paused",
        TorrentStatsState::Error => "error",
    }
    .to_string();

    let (download_bps, upload_bps, live_peers, seen_peers) = match &stats.live {
        Some(live) => (
            (live.download_speed.mbps * 1_000_000.0 / 8.0) as u64,
            (live.upload_speed.mbps * 1_000_000.0 / 8.0) as u64,
            live.snapshot.peer_stats.live,
            live.snapshot.peer_stats.seen,
        ),
        None => (0, 0, 0, 0),
    };

    TransferSnapshot {
        state,
        progress_bytes: stats.progress_bytes,
        total_bytes: stats.total_bytes,
        uploaded_bytes: stats.uploaded_bytes,
        download_bps,
        upload_bps,
        live_peers,
        seen_peers,
        finished: stats.finished,
        error: stats.error,
    }
}

/// Construct a standards-compliant BitTorrent magnet URI for an OpenWeight model.
pub fn build_magnet_uri(infohash: &str, display_name: Option<&str>, trackers: &[String]) -> String {
    let mut uri = format!("magnet:?xt=urn:btih:{infohash}");
    if let Some(dn) = display_name {
        uri.push_str("&dn=");
        uri.push_str(&percent_encode(dn));
    }
    for tr in trackers {
        uri.push_str("&tr=");
        uri.push_str(&percent_encode(tr));
    }
    uri
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn bps_to_nonzero_u32(bps: u64) -> Option<NonZeroU32> {
    let clamped = bps.min(u32::MAX as u64) as u32;
    NonZeroU32::new(clamped)
}

fn compute_path_bytes(path: &Path) -> Result<u64> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("failed to stat {}", path.display()))?;
    if meta.is_file() {
        return Ok(meta.len());
    }
    let mut total = 0u64;
    for entry in walkdir::WalkDir::new(path).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnet_uri_encodes_name_and_trackers() {
        let uri = build_magnet_uri(
            "0123456789abcdef0123456789abcdef01234567",
            Some("Llama 3.3 OpenWeight"),
            &["udp://tracker.opentrackr.org:1337/announce".into()],
        );
        assert!(uri.starts_with("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"));
        assert!(uri.contains("&dn=Llama%203.3%20OpenWeight"));
        assert!(uri.contains("&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));
    }
}
