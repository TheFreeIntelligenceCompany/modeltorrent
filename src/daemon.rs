use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use librqbit::api::TorrentIdOrHash;
use librqbit::ManagedTorrent;
use serde::{Deserialize, Serialize};

use crate::engine::{snapshot_stats, DownloadOptions, EngineConfig, ModelTorrentEngine, TransferSnapshot};
use crate::hub::{AnnounceRequest, HubClient};
use crate::manifest::{detect_format, load_manifest, verify_directory, ModelFormat, VerificationReport};

/// Configuration for running the persistent ModelTorrent background daemon.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub models_dir: PathBuf,
    pub persistence_dir: Option<PathBuf>,
    pub control_addr: SocketAddr,
    pub bt_listen_addr: SocketAddr,
    pub disable_dht: bool,
    pub disable_trackers: bool,
    pub enable_upnp: bool,
    pub auto_seed: bool,
    pub hub_url: Option<String>,
    pub advertise_peer: Option<String>,
    pub seeder_id: Option<String>,
    pub download_limit_bps: Option<u64>,
    pub upload_limit_bps: Option<u64>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            models_dir: PathBuf::from("."),
            persistence_dir: None,
            control_addr: SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                crate::config::DEFAULT_DAEMON_PORT,
            ),
            bt_listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 6881),
            disable_dht: false,
            disable_trackers: false,
            enable_upnp: true,
            auto_seed: true,
            hub_url: None,
            advertise_peer: None,
            seeder_id: None,
            download_limit_bps: None,
            upload_limit_bps: None,
        }
    }
}

/// Snapshot of a single torrent managed by the ModelTorrent daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonTorrentInfo {
    pub id: usize,
    pub name: String,
    pub infohash: String,
    pub magnet_uri: String,
    pub output_folder: PathBuf,
    pub stats: TransferSnapshot,
}

/// Overall status returned by `GET /v1/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub ok: bool,
    pub uptime_secs: u64,
    pub models_dir: PathBuf,
    pub bt_listen_port: Option<u16>,
    pub hub_url: Option<String>,
    pub torrent_count: usize,
    pub torrents: Vec<DaemonTorrentInfo>,
}

/// Request payload for `POST /v1/torrents/add`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonAddRequest {
    /// Magnet URI, local `.torrent` path, HTTP(S) `.torrent` URL, or Discovery Hub model ID.
    pub source: String,
    /// Optional Discovery Hub URL override for resolving a model ID.
    pub hub_url: Option<String>,
    /// Optional regex to download only matching files.
    pub only_files_regex: Option<String>,
    /// Optional explicit initial peers (`ip:port`).
    #[serde(default)]
    pub peers: Vec<SocketAddr>,
    /// Allow overwriting existing files (default: false).
    #[serde(default)]
    pub overwrite: bool,
}

/// Response payload for `POST /v1/torrents/add`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonAddResponse {
    pub ok: bool,
    pub torrent: DaemonTorrentInfo,
}

/// Response payload for `POST /v1/torrents/rescan`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescanResponse {
    pub ok: bool,
    pub newly_seeded: Vec<String>,
    pub total_torrents: usize,
}

/// Query parameters for `DELETE /v1/torrents/{id}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeleteTorrentQuery {
    /// When `true`, also delete the downloaded model files from disk (default: `false`).
    #[serde(default)]
    pub delete_files: bool,
    /// Optional guard: refuse (409) unless the id still names the torrent with this infohash.
    pub infohash: Option<String>,
}

/// Query parameters for `POST /v1/torrents/{id}/pause` and `/resume`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InfohashQuery {
    /// Optional guard: refuse (409) unless the id still names the torrent with this infohash.
    pub infohash: Option<String>,
}

/// Response payload for `DELETE /v1/torrents/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonDeleteResponse {
    pub ok: bool,
    pub id: usize,
    pub name: String,
    pub infohash: String,
    pub deleted_files: bool,
}

/// Response payload for `GET /v1/torrents/{id}/verify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonVerifyResponse {
    pub ok: bool,
    pub id: usize,
    pub name: String,
    pub output_folder: PathBuf,
    pub verified: bool,
    pub report: VerificationReport,
}

/// Best-effort raise of the process open-file-descriptor soft limit (`RLIMIT_NOFILE`)
/// on Unix (especially macOS, where the default soft limit is 256 and multi-shard
/// OpenWeight models quickly exhaust FDs). Returns the resulting soft limit if known.
#[cfg(unix)]
pub fn raise_nofile_limit(target: u64) -> Option<u64> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the valid `lim` struct on the stack.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return None;
    }
    let cur = lim.rlim_cur as u64;
    if cur >= target {
        return Some(cur);
    }

    // On macOS, `setrlimit(RLIMIT_NOFILE, ...)` fails with EINVAL if `rlim_cur` exceeds
    // `OPEN_MAX` (or `rlim_max` when finite), so clamp gracefully and retry.
    let hard_cap = if lim.rlim_max == libc::RLIM_INFINITY {
        target
    } else {
        target.min(lim.rlim_max as u64)
    };

    for candidate in [hard_cap, 10_240, 4_096] {
        if candidate <= cur {
            break;
        }
        let next = libc::rlimit {
            rlim_cur: candidate as libc::rlim_t,
            rlim_max: lim.rlim_max,
        };
        // SAFETY: `setrlimit` reads the valid `next` struct on the stack.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &next) } == 0 {
            return Some(candidate);
        }
    }
    Some(cur)
}

#[cfg(not(unix))]
pub fn raise_nofile_limit(_target: u64) -> Option<u64> {
    None
}

struct ManagedEntry {
    id: usize,
    name: String,
    infohash: String,
    magnet_uri: String,
    handle: Arc<ManagedTorrent>,
    announce_req: Option<AnnounceRequest>,
}

/// Shared runtime state for the running ModelTorrent daemon.
#[derive(Clone)]
pub struct DaemonState {
    started_at: Instant,
    cfg: DaemonConfig,
    engine: Arc<ModelTorrentEngine>,
    entries: Arc<RwLock<Vec<ManagedEntry>>>,
    /// Next torrent id; ids are never reused within a daemon run.
    next_id: Arc<AtomicUsize>,
}

impl DaemonState {
    /// Start the BitTorrent engine and optionally auto-seed all OpenWeight models in `models_dir`.
    pub async fn start(cfg: DaemonConfig) -> Result<Self> {
        if let Some(limit) = raise_nofile_limit(65_536) {
            tracing::info!("daemon RLIMIT_NOFILE soft limit: {limit}");
        }

        std::fs::create_dir_all(&cfg.models_dir).with_context(|| {
            format!(
                "failed to create models_dir {}",
                cfg.models_dir.display()
            )
        })?;

        let engine = ModelTorrentEngine::start(EngineConfig {
            output_dir: cfg.models_dir.clone(),
            persistence_dir: cfg.persistence_dir.clone(),
            disable_dht: cfg.disable_dht,
            disable_trackers: cfg.disable_trackers,
            enable_upnp: cfg.enable_upnp,
            listen_addr: Some(cfg.bt_listen_addr),
            download_limit_bps: cfg.download_limit_bps,
            upload_limit_bps: cfg.upload_limit_bps,
        })
        .await?;

        let state = Self {
            started_at: Instant::now(),
            cfg,
            engine: Arc::new(engine),
            entries: Arc::new(RwLock::new(Vec::new())),
            next_id: Arc::new(AtomicUsize::new(0)),
        };

        if state.cfg.auto_seed {
            let _ = state.scan_and_auto_seed().await;
        }

        Ok(state)
    }

    pub fn bt_listen_port(&self) -> Option<u16> {
        self.engine.listen_port()
    }

    /// Scan `models_dir` and auto-seed every subdirectory containing OpenWeight weights or `modeltorrent.json`.
    pub async fn scan_and_auto_seed(&self) -> Result<Vec<String>> {
        let mut newly_seeded = Vec::new();
        if !self.cfg.models_dir.exists() {
            return Ok(newly_seeded);
        }

        let mut candidates = Vec::new();
        for entry in std::fs::read_dir(&self.cfg.models_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if is_openweight_model_dir(&path) {
                candidates.push(path);
            }
        }
        candidates.sort();

        for dir in candidates {
            let dir_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("model")
                .to_string();

            // Skip if already managed by this daemon.
            let already_managed = {
                let guard = self.entries.read().unwrap();
                guard.iter().any(|e| e.name == dir_name)
            };
            if already_managed {
                continue;
            }

            let trackers = if self.cfg.disable_trackers {
                Vec::new()
            } else {
                crate::config::DEFAULT_TRACKERS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            };

            let (created, handle_opt) = match self
                .engine
                .create_and_optionally_seed(&dir, Some(&dir_name), trackers, None, None, true)
                .await
            {
                Ok(res) => res,
                Err(e) => {
                    tracing::warn!("auto-seed skipped '{}': {e}", dir.display());
                    continue;
                }
            };

            let Some(handle) = handle_opt else { continue };
            if let Err(e) =
                ModelTorrentEngine::wait_until_live(&handle, true, Duration::from_secs(60)).await
            {
                tracing::warn!("auto-seed '{}' failed to become live: {e}", dir.display());
                continue;
            }

            let announce_req = self.build_announce_req(&dir, &created);
            if let (Some(hub_url), Some(req)) = (&self.cfg.hub_url, &announce_req) {
                if let Ok(client) = HubClient::new(hub_url) {
                    if let Err(e) = client.announce(req).await {
                        tracing::warn!("hub announce failed for '{}': {e}", created.name);
                    }
                }
            }

            {
                let mut guard = self.entries.write().unwrap();
                let next_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                guard.push(ManagedEntry {
                    id: next_id,
                    name: created.name.clone(),
                    infohash: created.infohash.clone(),
                    magnet_uri: created.magnet_uri.clone(),
                    handle,
                    announce_req,
                });
            }
            newly_seeded.push(dir_name);
        }

        Ok(newly_seeded)
    }

    fn build_announce_req(
        &self,
        dir: &Path,
        created: &crate::engine::CreatedModelTorrent,
    ) -> Option<AnnounceRequest> {
        let manifest_opt = load_manifest(dir).ok().map(|(_, m)| m);
        let slug = created
            .name
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.', "-");
        let peer_addr = self
            .cfg
            .advertise_peer
            .clone()
            .or_else(|| self.bt_listen_port().map(|p| format!("127.0.0.1:{p}")));
        let torrent_b64 = if created.torrent_bytes.len() <= 1024 * 1024 {
            Some(base64::engine::general_purpose::STANDARD.encode(&created.torrent_bytes))
        } else {
            None
        };

        Some(AnnounceRequest {
            id: slug,
            name: created.name.clone(),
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
            size_bytes: manifest_opt.as_ref().map(|m| m.total_bytes).unwrap_or(0),
            infohash: created.infohash.clone(),
            magnet: created.magnet_uri.clone(),
            peer_addr,
            seeder_id: self.cfg.seeder_id.clone(),
            torrent_b64,
            ttl_secs: None,
        })
    }

    pub fn status_snapshot(&self) -> DaemonStatus {
        let guard = self.entries.read().unwrap();
        let torrents: Vec<DaemonTorrentInfo> = guard
            .iter()
            .map(|e| DaemonTorrentInfo {
                id: e.id,
                name: e.name.clone(),
                infohash: e.infohash.clone(),
                magnet_uri: e.magnet_uri.clone(),
                output_folder: e.handle.output_folder().to_path_buf(),
                stats: snapshot_stats(&e.handle),
            })
            .collect();

        DaemonStatus {
            ok: true,
            uptime_secs: self.started_at.elapsed().as_secs(),
            models_dir: self.cfg.models_dir.clone(),
            bt_listen_port: self.bt_listen_port(),
            hub_url: self.cfg.hub_url.clone(),
            torrent_count: torrents.len(),
            torrents,
        }
    }

    pub async fn stop(&self) {
        self.engine.session().stop().await;
    }
}

fn is_openweight_model_dir(dir: &Path) -> bool {
    if dir.join(crate::manifest::MANIFEST_FILENAME).exists() {
        return true;
    }
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if let Some(s) = e.file_name().to_str() {
                names.push(s.to_string());
            }
        }
    }
    detect_format(&names) != ModelFormat::Unknown
}

/// Build the local loopback control API router for the daemon. Every route requires a
/// loopback `Host`, no browser `Origin`, and `Authorization: Bearer <token>` (see `daemon_auth`).
pub fn build_daemon_router(state: DaemonState, token: String) -> Router {
    Router::new()
        .route("/v1/status", get(handle_status))
        .route("/v1/torrents/add", post(handle_add))
        .route("/v1/torrents/rescan", post(handle_rescan))
        .route("/v1/torrents/{id}", delete(handle_delete))
        .route("/v1/torrents/{id}/verify", get(handle_verify))
        .route("/v1/torrents/{id}/pause", post(handle_pause))
        .route("/v1/torrents/{id}/resume", post(handle_resume))
        .with_state(state)
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(token),
            crate::daemon_auth::require_auth,
        ))
}

/// Start the ModelTorrent daemon (engine + auto-seed + hub heartbeats + control API) until Ctrl-C.
pub async fn run_daemon(
    cfg: DaemonConfig,
    ready_file: Option<&Path>,
    as_json: bool,
) -> Result<()> {
    if !cfg.control_addr.ip().is_loopback() {
        return Err(crate::error::AppError::usage(format!(
            "refusing to bind unauthenticated daemon control API on non-loopback address {}; use 127.0.0.1 or [::1]",
            cfg.control_addr
        ))
        .into());
    }

    let token = crate::daemon_auth::server_token()?;
    let state = DaemonState::start(cfg.clone()).await?;
    let listener = tokio::net::TcpListener::bind(cfg.control_addr)
        .await
        .with_context(|| format!("failed to bind daemon control API on {}", cfg.control_addr))?;
    let bound_control = listener.local_addr()?;

    // Periodic Discovery Hub heartbeat task for all seeded models.
    let hb_state = state.clone();
    let hb_task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Some(hub_url) = &hb_state.cfg.hub_url {
                if let Ok(client) = HubClient::new(hub_url) {
                    let reqs: Vec<AnnounceRequest> = {
                        let guard = hb_state.entries.read().unwrap();
                        guard
                            .iter()
                            .filter_map(|e| e.announce_req.clone())
                            .collect()
                    };
                    for req in reqs {
                        let _ = client.announce(&req).await;
                    }
                }
            }
        }
    });

    let snap = state.status_snapshot();
    let ready_payload = serde_json::json!({
        "status": "running",
        "control_addr": bound_control.to_string(),
        "control_port": bound_control.port(),
        "bt_listen_port": snap.bt_listen_port,
        "models_dir": snap.models_dir,
        "auto_seeded_count": snap.torrent_count,
    });
    if let Some(rf) = ready_file {
        crate::config::atomic_write_bytes(
            rf,
            serde_json::to_string_pretty(&ready_payload)?.as_bytes(),
        )?;
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&ready_payload)?);
    } else {
        println!("ModelTorrent Daemon running:");
        println!("  Control API : http://{bound_control}");
        println!("  Models Dir  : {}", snap.models_dir.display());
        if let Some(p) = snap.bt_listen_port {
            println!("  BT Port     : {p}");
        }
        println!("  Auto-seeded : {} OpenWeight model(s)", snap.torrent_count);
        if let Some(hub) = &snap.hub_url {
            println!("  DiscoveryHub: {hub}");
        }
        println!("  Press Ctrl+C to stop daemon gracefully.");
    }

    let app = build_daemon_router(state.clone(), token);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("daemon control API error")?;

    hb_task.abort();
    state.stop().await;
    Ok(())
}

async fn handle_status(State(state): State<DaemonState>) -> Json<DaemonStatus> {
    Json(state.status_snapshot())
}

async fn handle_rescan(
    State(state): State<DaemonState>,
) -> std::result::Result<Json<RescanResponse>, (StatusCode, Json<serde_json::Value>)> {
    let newly_seeded = state.scan_and_auto_seed().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    let total_torrents = state.entries.read().unwrap().len();
    Ok(Json(RescanResponse {
        ok: true,
        newly_seeded,
        total_torrents,
    }))
}

async fn handle_add(
    State(state): State<DaemonState>,
    Json(req): Json<DaemonAddRequest>,
) -> std::result::Result<Json<DaemonAddResponse>, (StatusCode, Json<serde_json::Value>)> {
    let mut initial_peers = req.peers.clone();
    let mut resolved_bytes: Option<Vec<u8>> = None;
    let mut resolved_source = req.source.clone();
    let mut display_name = req.source.clone();
    let mut infohash = String::new();
    let mut magnet_uri = req.source.clone();

    if req.source.starts_with("magnet:") {
        if let Err(msg) = validate_magnet_uri(&req.source) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            ));
        }
    }

    let hub_url = req.hub_url.clone().or_else(|| state.cfg.hub_url.clone());
    let local_path = Path::new(&req.source);
    let is_direct = req.source.starts_with("magnet:")
        || req.source.starts_with("http://")
        || req.source.starts_with("https://")
        || local_path.is_file();

    if !is_direct {
        if let Some(hub) = &hub_url {
            let client = HubClient::new(hub).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
            })?;
            if let Some(found) = client.get_model(&req.source).await.map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
            })? {
                display_name = found.name.clone();
                infohash = found.infohash.clone();
                magnet_uri = found.magnet.clone();
                resolved_source = found.magnet.clone();
                for p in &found.peers {
                    if let Ok(sock) = p.parse::<SocketAddr>() {
                        if !initial_peers.contains(&sock) {
                            initial_peers.push(sock);
                        }
                    }
                }
                if let Some(b64) = &found.torrent_b64 {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        resolved_bytes = Some(bytes);
                    }
                }
            }
        }
    } else if local_path.is_file() {
        let bytes = std::fs::read(local_path).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
        if let Ok(insp) = crate::engine::inspect_torrent_bytes(&bytes) {
            display_name = insp.name;
            infohash = insp.infohash;
            magnet_uri = insp.magnet_uri;
        }
        resolved_bytes = Some(bytes);
    }

    let dl_opts = DownloadOptions {
        output_folder: None,
        only_files_regex: req.only_files_regex,
        overwrite: req.overwrite,
        paused: false,
        disable_trackers: state.cfg.disable_trackers,
        initial_peers,
        trackers: None,
    };

    let handle = if let Some(bytes) = resolved_bytes {
        state.engine.add_bytes(bytes, dl_opts).await
    } else {
        state.engine.add_source(&resolved_source, dl_opts).await
    }
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if infohash.is_empty() {
        infohash = handle.info_hash().as_string();
    }
    if !magnet_uri.starts_with("magnet:") {
        magnet_uri = crate::engine::build_magnet_uri(&infohash, Some(&display_name), &[]);
    }

    let output_folder = handle.output_folder().to_path_buf();
    if display_name.starts_with("magnet:") {
        if let Some(folder_name) = output_folder.file_name().and_then(|s| s.to_str()) {
            if !folder_name.is_empty() && folder_name != "." && folder_name != "/" {
                display_name = folder_name.to_string();
            }
        }
    }
    let stats = snapshot_stats(&handle);
    let id = {
        let mut guard = state.entries.write().unwrap();
        let next_id = state.next_id.fetch_add(1, Ordering::Relaxed);
        guard.push(ManagedEntry {
            id: next_id,
            name: display_name.clone(),
            infohash: infohash.clone(),
            magnet_uri: magnet_uri.clone(),
            handle,
            announce_req: None,
        });
        next_id
    };

    Ok(Json(DaemonAddResponse {
        ok: true,
        torrent: DaemonTorrentInfo {
            id,
            name: display_name,
            infohash,
            magnet_uri,
            output_folder,
            stats,
        },
    }))
}

type ApiError = (StatusCode, Json<serde_json::Value>);

/// Find torrent `id` (404 if absent). With `infohash`, refuse (409) if the id now names a
/// different torrent, so a stale client never pauses or deletes the wrong model.
fn lookup_entry(
    state: &DaemonState,
    id: usize,
    infohash: Option<&str>,
) -> std::result::Result<(Arc<ManagedTorrent>, String, String), ApiError> {
    let guard = state.entries.read().unwrap();
    let Some(e) = guard.iter().find(|e| e.id == id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("torrent id {id} not found") })),
        ));
    };
    if infohash.is_some_and(|h| !h.eq_ignore_ascii_case(&e.infohash)) {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("torrent id {id} is now {}; refresh and retry", e.name)
            })),
        ));
    }
    Ok((e.handle.clone(), e.name.clone(), e.infohash.clone()))
}

async fn handle_pause(
    State(state): State<DaemonState>,
    AxumPath(id): AxumPath<usize>,
    Query(query): Query<InfohashQuery>,
) -> std::result::Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let (handle, _, _) = lookup_entry(&state, id, query.infohash.as_deref())?;
    state
        .engine
        .session()
        .pause(&handle)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(serde_json::json!({ "ok": true, "id": id, "action": "paused" })))
}

async fn handle_resume(
    State(state): State<DaemonState>,
    AxumPath(id): AxumPath<usize>,
    Query(query): Query<InfohashQuery>,
) -> std::result::Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let (handle, _, _) = lookup_entry(&state, id, query.infohash.as_deref())?;
    state
        .engine
        .session()
        .unpause(&handle)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(serde_json::json!({ "ok": true, "id": id, "action": "resumed" })))
}

async fn handle_delete(
    State(state): State<DaemonState>,
    AxumPath(id): AxumPath<usize>,
    Query(query): Query<DeleteTorrentQuery>,
) -> std::result::Result<Json<DaemonDeleteResponse>, (StatusCode, Json<serde_json::Value>)> {
    let (handle, name, infohash) = lookup_entry(&state, id, query.infohash.as_deref())?;
    let rqbit_id = handle.id();

    state
        .engine
        .session()
        .delete(TorrentIdOrHash::Id(rqbit_id), query.delete_files)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    {
        let mut guard = state.entries.write().unwrap();
        guard.retain(|e| e.id != id);
    }

    Ok(Json(DaemonDeleteResponse {
        ok: true,
        id,
        name,
        infohash,
        deleted_files: query.delete_files,
    }))
}

async fn handle_verify(
    State(state): State<DaemonState>,
    AxumPath(id): AxumPath<usize>,
) -> std::result::Result<Json<DaemonVerifyResponse>, (StatusCode, Json<serde_json::Value>)> {
    let target = {
        let guard = state.entries.read().unwrap();
        guard
            .iter()
            .find(|e| e.id == id)
            .map(|e| (e.name.clone(), e.handle.output_folder().to_path_buf()))
    };
    let Some((name, output_folder)) = target else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("torrent id {id} not found") })),
        ));
    };

    let dir_clone = output_folder.clone();
    let report = tokio::task::spawn_blocking(move || verify_directory(&dir_clone))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("verify task failed: {e}") })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    let verified = report.is_ok();
    Ok(Json(DaemonVerifyResponse {
        ok: true,
        id,
        name,
        output_folder,
        verified,
        report,
    }))
}

/// HTTP client for talking to a locally running `modeltorrent daemon`.
#[derive(Clone)]
pub struct DaemonClient {
    base_url: String,
    http: reqwest::Client,
    /// Explicit token; `None` loads it per request (env or token file), loopback IP URLs only.
    token: Option<String>,
    /// For a caller-supplied (MCP) URL: the configured daemon URL it must match to get the token.
    trusted_url: Option<String>,
}

impl std::fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonClient").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

impl DaemonClient {
    /// Client that sends the local daemon token (`MODELTORRENT_DAEMON_TOKEN` or the token file).
    /// Use for the configured URL or one the user typed (`--addr`, `--daemon`).
    pub fn new(base_url: &str) -> Result<Self> {
        Self::build(base_url, None, None)
    }

    /// Client that sends an explicit token (e.g. a remote node's token over an SSH tunnel).
    pub fn with_token(base_url: &str, token: String) -> Result<Self> {
        Self::build(base_url, Some(token), None)
    }

    /// Client for a URL an MCP caller supplied: the local token is sent only if the URL has the
    /// same host and port as `configured_url`; otherwise requests fail before connecting.
    pub fn for_untrusted_url(base_url: &str, configured_url: &str) -> Result<Self> {
        Self::build(base_url, None, Some(crate::daemon_auth::pin_localhost(configured_url)))
    }

    fn build(base_url: &str, token: Option<String>, trusted_url: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("modeltorrent/0.1")
            // Never route the bearer token through HTTP_PROXY / ALL_PROXY.
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            base_url: crate::daemon_auth::pin_localhost(base_url),
            http,
            token,
            trusted_url,
        })
    }

    fn authed(&self, req: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        let token = match &self.token {
            Some(t) => t.clone(),
            None => {
                crate::daemon_auth::check_local_token_target(
                    &self.base_url,
                    self.trusted_url.as_deref(),
                )?;
                crate::daemon_auth::client_token()?
            }
        };
        Ok(req.bearer_auth(token))
    }

    pub async fn status(&self) -> Result<DaemonStatus> {
        let url = format!("{}/v1/status", self.base_url);
        let resp = self
            .authed(self.http.get(&url))?
            .send()
            .await
            .with_context(|| {
                format!(
                    "could not reach ModelTorrent daemon at {} (start it with `modeltorrent daemon start`)",
                    self.base_url
                )
            })?;
        decode_daemon_json(resp).await
    }

    pub async fn add_torrent(&self, req: &DaemonAddRequest) -> Result<DaemonAddResponse> {
        let url = format!("{}/v1/torrents/add", self.base_url);
        let resp = self
            .authed(self.http.post(&url))?
            .json(req)
            .send()
            .await
            .with_context(|| format!("failed to add torrent on daemon {}", self.base_url))?;
        decode_daemon_json(resp).await
    }

    /// Pause torrent `id`; with `infohash`, the daemon refuses (409) if `id` now names another torrent.
    pub async fn pause(&self, id: usize, infohash: Option<&str>) -> Result<serde_json::Value> {
        let url = format!("{}/v1/torrents/{id}/pause", self.base_url);
        let req = with_infohash(self.http.post(&url), infohash);
        let resp = self.authed(req)?.send().await?;
        decode_daemon_json(resp).await
    }

    /// Resume torrent `id`; `infohash` guards against a reused id as in [`Self::pause`].
    pub async fn resume(&self, id: usize, infohash: Option<&str>) -> Result<serde_json::Value> {
        let url = format!("{}/v1/torrents/{id}/resume", self.base_url);
        let req = with_infohash(self.http.post(&url), infohash);
        let resp = self.authed(req)?.send().await?;
        decode_daemon_json(resp).await
    }

    pub async fn rescan(&self) -> Result<RescanResponse> {
        let url = format!("{}/v1/torrents/rescan", self.base_url);
        let resp = self.authed(self.http.post(&url))?.send().await?;
        decode_daemon_json(resp).await
    }

    pub async fn delete_torrent(
        &self,
        id: usize,
        delete_files: bool,
        infohash: Option<&str>,
    ) -> Result<DaemonDeleteResponse> {
        let url = format!(
            "{}/v1/torrents/{id}?delete_files={delete_files}",
            self.base_url
        );
        let req = with_infohash(self.http.delete(&url), infohash);
        let resp = self.authed(req)?.send().await?;
        decode_daemon_json(resp).await
    }

    pub async fn verify_torrent(&self, id: usize) -> Result<DaemonVerifyResponse> {
        let url = format!("{}/v1/torrents/{id}/verify", self.base_url);
        let resp = self.authed(self.http.get(&url))?.send().await?;
        decode_daemon_json(resp).await
    }
}

/// Validate that a `magnet:` URI carries at least one well-formed BitTorrent v1 (`urn:btih:`)
/// or v2 (`urn:btmh:1220...`) infohash before handing it to `librqbit`.
pub fn validate_magnet_uri(uri: &str) -> std::result::Result<(), String> {
    let Some(query) = uri.strip_prefix("magnet:?") else {
        return Err("invalid magnet URI: must start with `magnet:?`".into());
    };
    let mut found_xt = false;
    for pair in query.split('&') {
        let Some(val) = pair.strip_prefix("xt=") else {
            continue;
        };
        if let Some(hash) = val.strip_prefix("urn:btih:") {
            let is_hex = hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit());
            let is_base32 = hash.len() == 32
                && hash
                    .bytes()
                    .all(|b| matches!(b.to_ascii_uppercase(), b'A'..=b'Z' | b'2'..=b'7'));
            if is_hex || is_base32 {
                found_xt = true;
            } else {
                return Err(format!(
                    "invalid magnet infohash `{hash}`: BitTorrent v1 `urn:btih:` must be 40 hex chars or 32 base32 chars"
                ));
            }
        } else if let Some(hash) = val.strip_prefix("urn:btmh:") {
            let is_v2 = hash.len() == 68
                && hash.starts_with("1220")
                && hash.bytes().all(|b| b.is_ascii_hexdigit());
            if is_v2 {
                found_xt = true;
            } else {
                return Err(format!(
                    "invalid magnet infohash `{hash}`: BitTorrent v2 `urn:btmh:` must be `1220` followed by 64 hex chars"
                ));
            }
        }
    }
    if !found_xt {
        return Err("invalid magnet URI: missing `xt=urn:btih:<hash>` or `xt=urn:btmh:1220<hash>`".into());
    }
    Ok(())
}

/// Add the `?infohash=` stale-id guard when the caller knows the torrent's infohash.
fn with_infohash(req: reqwest::RequestBuilder, infohash: Option<&str>) -> reqwest::RequestBuilder {
    match infohash {
        Some(h) => req.query(&[("infohash", h)]),
        None => req,
    }
}

async fn decode_daemon_json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp.json::<T>().await?);
    }
    let body = resp.text().await.unwrap_or_default();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::bail!(
            "daemon rejected the request (401): missing or invalid daemon token; clients read it from {} or {}",
            crate::daemon_auth::token_path().display(),
            crate::daemon_auth::TOKEN_ENV
        );
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) {
        if let Some(msg) = val.get("error").and_then(|e| e.as_str()) {
            anyhow::bail!("daemon error ({}): {msg}", status.as_u16());
        }
    }
    anyhow::bail!("daemon HTTP {} error: {}", status.as_u16(), body.trim());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_magnet_uri_accepts_v1_v2_and_rejects_malformed() {
        assert!(validate_magnet_uri(
            "magnet:?xt=urn:btih:cf0e8badfd27dedc8df2fff7c4c2699a7ceb67c5&dn=Qwen4"
        )
        .is_ok());
        assert!(validate_magnet_uri(
            "magnet:?xt=urn:btih:ABCDEFGHIJKLMNOPQRSTUVWXYZ234567&dn=Base32"
        )
        .is_ok());
        assert!(validate_magnet_uri(
            "magnet:?xt=urn:btmh:12205945a0826c0ea40e6f8a0b88f7ac73282461abbfefa191654a3911f72776ed95&dn=Kokoro"
        )
        .is_ok());
        let err = validate_magnet_uri("magnet:?xt=urn:btih:abc&dn=Test").unwrap_err();
        assert!(err.contains("40 hex chars"));
        assert!(validate_magnet_uri("magnet:?dn=NoHash").is_err());
    }

    #[test]
    fn raise_nofile_limit_meets_or_exceeds_floor() {
        #[cfg(unix)]
        {
            let lim = raise_nofile_limit(65_536).expect("unix getrlimit should succeed");
            assert!(lim >= 1024, "expected raised RLIMIT_NOFILE >= 1024, got {lim}");
        }
    }

    #[tokio::test]
    async fn daemon_delete_and_verify_endpoints_work() {
        let tmp = tempfile::tempdir().unwrap();
        let model_dir = tmp.path().join("demo-openweight");
        std::fs::create_dir_all(&model_dir).unwrap();
        let weight_path = model_dir.join("weights.gguf");
        let mut gguf = b"GGUF".to_vec();
        gguf.extend_from_slice(&[0u8; 64]);
        std::fs::write(&weight_path, &gguf).unwrap();

        let manifest = crate::manifest::build_manifest(
            &model_dir,
            &crate::manifest::ManifestBuildOptions {
                name: Some("demo-openweight".into()),
                license: Some("Apache-2.0".into()),
                family: Some("demo".into()),
                parameters: Some("1M".into()),
                quantization: Some("Q4_K_M".into()),
            },
        )
        .unwrap();
        crate::manifest::write_manifest(&model_dir, &manifest).unwrap();

        let state = DaemonState::start(DaemonConfig {
            models_dir: tmp.path().to_path_buf(),
            persistence_dir: None,
            control_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            bt_listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            disable_dht: true,
            disable_trackers: true,
            enable_upnp: false,
            auto_seed: true,
            hub_url: None,
            advertise_peer: None,
            seeder_id: None,
            download_limit_bps: None,
            upload_limit_bps: None,
        })
        .await
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let token = "t".repeat(64);
        let app = build_daemon_router(state.clone(), token.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = DaemonClient::with_token(&format!("http://{addr}"), token).unwrap();
        let st = client.status().await.unwrap();
        assert_eq!(st.torrent_count, 1);
        let id = st.torrents[0].id;

        // Verify endpoint checks SHA-256 manifest + GGUF header
        let ver = client.verify_torrent(id).await.unwrap();
        assert!(ver.ok);
        assert!(ver.verified);
        assert_eq!(ver.id, id);

        // Delete endpoint removes torrent from daemon while preserving files by default
        let del = client.delete_torrent(id, false, None).await.unwrap();
        assert!(del.ok);
        assert!(!del.deleted_files);
        assert!(weight_path.exists());

        let st_after = client.status().await.unwrap();
        assert_eq!(st_after.torrent_count, 0);

        server.abort();
        state.stop().await;
    }
}
