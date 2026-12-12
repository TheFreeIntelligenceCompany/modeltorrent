use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::catalog::{is_placeholder_magnet, CatalogEntry, CatalogFeed, SearchFilter};

/// Default TTL (in seconds) for a live seeder announcement before it expires without a heartbeat.
pub const DEFAULT_ANNOUNCE_TTL_SECS: u64 = 180;
/// Maximum allowed `.torrent` payload (base64-encoded) stored on the discovery hub (2 MiB).
const MAX_TORRENT_B64_LEN: usize = 2 * 1024 * 1024;
/// Live seeders kept per listing on a curated hub, so announcers cannot inflate counts without bound.
const MAX_CURATED_SEEDERS: usize = 256;

/// Announcement sent by a live ModelTorrent seeder to an OpenWeight Discovery Hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnounceRequest {
    pub id: String,
    pub name: String,
    pub family: String,
    pub parameters: String,
    pub format: String,
    pub quantization: String,
    pub license: String,
    pub size_bytes: u64,
    pub infohash: String,
    pub magnet: String,
    /// Optional reachable peer address (e.g. "203.0.113.10:6881" or "127.0.0.1:16881").
    pub peer_addr: Option<String>,
    /// Optional unique seeder node identifier for deduplicating heartbeats.
    pub seeder_id: Option<String>,
    /// Optional base64-encoded `.torrent` metainfo bytes for instant magnetless bootstrap.
    pub torrent_b64: Option<String>,
    /// Optional TTL override in seconds (clamped to 15..=600).
    pub ttl_secs: Option<u64>,
}

/// Response returned by `POST /v1/announce`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnounceResponse {
    pub ok: bool,
    pub id: String,
    pub infohash: String,
    pub active_seeders: usize,
    pub ttl_secs: u64,
}

/// Live OpenWeight model record returned by the Discovery Hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    pub name: String,
    pub family: String,
    pub parameters: String,
    pub format: String,
    pub quantization: String,
    pub license: String,
    pub size_bytes: u64,
    pub infohash: String,
    pub magnet: String,
    pub seeders: usize,
    pub peers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub torrent_b64: Option<String>,
}

impl DiscoveredModel {
    pub fn to_catalog_entry(&self) -> CatalogEntry {
        CatalogEntry {
            id: self.id.clone(),
            name: self.name.clone(),
            family: self.family.clone(),
            parameters: self.parameters.clone(),
            format: self.format.clone(),
            quantization: self.quantization.clone(),
            license: self.license.clone(),
            size_bytes: self.size_bytes,
            magnet: Some(self.magnet.clone()),
            source_url: None,
            description: format!(
                "Live OpenWeight swarm ({} active seeder{}).",
                self.seeders,
                if self.seeders == 1 { "" } else { "s" }
            ),
            tags: vec![
                "openweight".into(),
                "live-hub".into(),
                self.family.to_ascii_lowercase(),
            ],
        }
    }
}

#[derive(Debug, Clone)]
struct LiveSeeder {
    peer_addr: Option<String>,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct HubRecord {
    id: String,
    name: String,
    family: String,
    parameters: String,
    format: String,
    quantization: String,
    license: String,
    size_bytes: u64,
    infohash: String,
    magnet: String,
    torrent_b64: Option<String>,
    seeders: HashMap<String, LiveSeeder>,
}

impl HubRecord {
    fn prune(&mut self, now: Instant) {
        self.seeders.retain(|_, s| s.expires_at > now);
    }

    fn to_discovered(&self, include_torrent: bool) -> DiscoveredModel {
        let mut peers: Vec<String> = self
            .seeders
            .values()
            .filter_map(|s| s.peer_addr.clone())
            .collect();
        peers.sort();
        peers.dedup();

        DiscoveredModel {
            id: self.id.clone(),
            name: self.name.clone(),
            family: self.family.clone(),
            parameters: self.parameters.clone(),
            format: self.format.clone(),
            quantization: self.quantization.clone(),
            license: self.license.clone(),
            size_bytes: self.size_bytes,
            infohash: self.infohash.clone(),
            magnet: self.magnet.clone(),
            seeders: self.seeders.len(),
            peers,
            torrent_b64: if include_torrent {
                self.torrent_b64.clone()
            } else {
                None
            },
        }
    }
}

/// One approved model in a curated hub's allowlist file (a JSON array of these).
/// In curated mode every listed field comes from here, never from the announcer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllowedModel {
    pub id: String,
    pub name: String,
    pub family: String,
    pub parameters: String,
    pub format: String,
    pub quantization: String,
    pub license: String,
    pub size_bytes: u64,
    pub infohash: String,
}

/// Shared in-memory state for the OpenWeight Discovery Hub.
#[derive(Debug, Default, Clone)]
pub struct HubState {
    records: Arc<RwLock<HashMap<String, HubRecord>>>,
    /// Curated mode: approved models keyed by lowercase infohash. `None` = open hub.
    allowlist: Option<Arc<HashMap<String, AllowedModel>>>,
}

impl HubState {
    pub fn new() -> Self {
        Self::default()
    }

    /// A curated hub that accepts announcements only for these infohashes.
    pub fn curated(models: Vec<AllowedModel>) -> Result<Self> {
        let mut map = HashMap::new();
        let mut ids = std::collections::HashSet::new();
        for m in models {
            let fmt = m.format.to_ascii_lowercase();
            anyhow::ensure!(matches!(fmt.as_str(), "gguf" | "safetensors" | "onnx" | "mixed"), "allowlist entry '{}' has unsupported format '{}'", m.id, m.format);
            anyhow::ensure!(ids.insert(m.id.trim().to_ascii_lowercase()), "duplicate id '{}' in allowlist (ids are case-insensitive)", m.id);
            let ih = m.infohash.trim().to_ascii_lowercase();
            anyhow::ensure!(
                ih.len() == 40 && ih.bytes().all(|b| b.is_ascii_hexdigit()),
                "allowlist entry '{}' has an invalid infohash (need 40 hex characters)",
                m.id
            );
            anyhow::ensure!(!m.id.trim().is_empty() && !m.license.trim().is_empty(), "allowlist entry for {ih} needs an id and a license");
            anyhow::ensure!(map.insert(ih.clone(), AllowedModel { infohash: ih.clone(), ..m }).is_none(), "duplicate infohash {ih} in allowlist");
        }
        Ok(Self { records: Default::default(), allowlist: Some(Arc::new(map)) })
    }

    fn prune_all(map: &mut HashMap<String, HubRecord>, now: Instant) {
        for rec in map.values_mut() {
            rec.prune(now);
        }
        map.retain(|_, rec| !rec.seeders.is_empty());
    }
}

#[derive(Debug, Deserialize, Default)]
struct SearchQueryParams {
    q: Option<String>,
    format: Option<String>,
    quant: Option<String>,
    family: Option<String>,
    license: Option<String>,
    max_size_gb: Option<f64>,
}

/// Build the `axum::Router` for the OpenWeight Discovery Hub.
pub fn build_hub_router(state: HubState) -> Router {
    Router::new()
        .route("/v1/health", get(handle_health))
        .route("/v1/announce", post(handle_announce))
        .route("/v1/models", get(handle_search))
        .route("/v1/models/{id}", get(handle_get_model))
        .route("/v1/catalog.json", get(handle_catalog_feed))
        .with_state(state)
}

/// Run the OpenWeight Discovery Hub HTTP server until Ctrl-C.
pub async fn serve_hub(
    listen_addr: SocketAddr,
    ready_file: Option<&std::path::Path>,
    allowlist: Option<&std::path::Path>,
    as_json: bool,
) -> Result<()> {
    let state = match allowlist {
        Some(path) => {
            let raw = std::fs::read(path).with_context(|| format!("failed to read allowlist {}", path.display()))?;
            let models: Vec<AllowedModel> = serde_json::from_slice(&raw).with_context(|| format!("allowlist {} is not a JSON array of models", path.display()))?;
            HubState::curated(models)?
        }
        None => HubState::new(),
    };
    let curated = state.allowlist.as_ref().map(|a| a.len());
    let listener = tokio::net::TcpListener::bind(listen_addr)
        .await
        .with_context(|| format!("failed to bind discovery hub on {listen_addr}"))?;
    let bound_addr = listener.local_addr()?;

    let mut payload = serde_json::json!({
        "status": "listening",
        "service": "modeltorrent-hub",
        "listen_addr": bound_addr.to_string(),
        "listen_port": bound_addr.port(),
    });
    if let Some(n) = curated {
        payload["curated_models"] = serde_json::json!(n);
    }
    if let Some(rf) = ready_file {
        crate::config::atomic_write_bytes(rf, serde_json::to_string_pretty(&payload)?.as_bytes())?;
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("ModelTorrent OpenWeight Discovery Hub listening on http://{bound_addr}");
        println!("  Health   : GET  http://{bound_addr}/v1/health");
        println!("  Search   : GET  http://{bound_addr}/v1/models?q=...");
        println!("  Announce : POST http://{bound_addr}/v1/announce");
        println!("  Catalog  : GET  http://{bound_addr}/v1/catalog.json");
        if let Some(n) = curated {
            println!("  Curated  : accepting announcements for {n} approved model(s) only");
        }
    }

    let app = build_hub_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            // Container platforms (Railway, Docker, systemd) stop services with SIGTERM.
            #[cfg(unix)]
            {
                let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("install SIGTERM handler");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("discovery hub server error")?;
    Ok(())
}

async fn handle_health(State(state): State<HubState>) -> Json<serde_json::Value> {
    let mut map = state.records.write().unwrap();
    HubState::prune_all(&mut map, Instant::now());
    let live_models = map.len();
    let live_seeders: usize = map.values().map(|r| r.seeders.len()).sum();
    Json(serde_json::json!({
        "ok": true,
        "service": "modeltorrent-hub",
        "live_models": live_models,
        "live_seeders": live_seeders,
    }))
}

async fn handle_announce(
    State(state): State<HubState>,
    Json(req): Json<AnnounceRequest>,
) -> std::result::Result<Json<AnnounceResponse>, (StatusCode, Json<serde_json::Value>)> {
    if req.id.trim().is_empty() || req.infohash.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "id and infohash are required" })),
        ));
    }
    if req.license.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "OpenWeight license is required" })),
        ));
    }
    let fmt = req.format.to_ascii_lowercase();
    if !matches!(fmt.as_str(), "gguf" | "safetensors" | "onnx" | "mixed") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("unsupported OpenWeight format '{}'", req.format) })),
        ));
    }
    if is_placeholder_magnet(&req.magnet) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "placeholder magnet infohashes are rejected" })),
        ));
    }
    if let Some(b64) = &req.torrent_b64 {
        if b64.len() > MAX_TORRENT_B64_LEN {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({ "error": "torrent_b64 exceeds 2 MiB limit" })),
            ));
        }
    }

    let ttl_secs = req
        .ttl_secs
        .unwrap_or(DEFAULT_ANNOUNCE_TTL_SECS)
        .clamp(15, 600);
    let now = Instant::now();
    let expires_at = now + Duration::from_secs(ttl_secs);
    let seeder_key = req
        .seeder_id
        .clone()
        .or_else(|| req.peer_addr.clone())
        .unwrap_or_else(|| format!("anon-{}", req.infohash.trim().to_ascii_lowercase()));

    // Curated mode: only approved infohashes, and the listing comes from the allowlist
    // (canonical magnet, no announcer-supplied .torrent), so a seeder can add itself but
    // cannot rename, relicense or swap the files behind an approved model.
    let approved = match &state.allowlist {
        None => None,
        Some(list) => match list.get(&req.infohash.trim().to_ascii_lowercase()) {
            Some(m) => Some(m.clone()),
            None => {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "this hub lists approved models only; this infohash is not approved" })),
                ))
            }
        },
    };

    let mut map = state.records.write().unwrap();
    HubState::prune_all(&mut map, now);

    if let Some(m) = approved {
        let rec = map.entry(m.id.to_ascii_lowercase()).or_insert_with(|| HubRecord {
            id: m.id.clone(),
            name: m.name.clone(),
            family: m.family.clone(),
            parameters: m.parameters.clone(),
            format: m.format.clone(),
            quantization: m.quantization.clone(),
            license: m.license.clone(),
            size_bytes: m.size_bytes,
            infohash: m.infohash.clone(),
            magnet: format!("magnet:?xt=urn:btih:{}", m.infohash),
            torrent_b64: None,
            seeders: HashMap::new(),
        });
        // Only a real socket address is passed on to clients; anything else is dropped.
        let peer_addr = req.peer_addr.as_deref().and_then(|p| p.trim().parse::<SocketAddr>().ok()).map(|a| a.to_string());
        if rec.seeders.len() >= MAX_CURATED_SEEDERS && !rec.seeders.contains_key(&seeder_key) {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({ "error": "this listing has the maximum number of live seeders" })),
            ));
        }
        rec.seeders.insert(seeder_key, LiveSeeder { peer_addr, expires_at });
        return Ok(Json(AnnounceResponse {
            ok: true,
            id: rec.id.clone(),
            infohash: rec.infohash.clone(),
            active_seeders: rec.seeders.len(),
            ttl_secs,
        }));
    }

    let key = req.id.to_ascii_lowercase();
    let rec = map.entry(key).or_insert_with(|| HubRecord {
        id: req.id.clone(),
        name: req.name.clone(),
        family: req.family.clone(),
        parameters: req.parameters.clone(),
        format: req.format.clone(),
        quantization: req.quantization.clone(),
        license: req.license.clone(),
        size_bytes: req.size_bytes,
        infohash: req.infohash.clone(),
        magnet: req.magnet.clone(),
        torrent_b64: req.torrent_b64.clone(),
        seeders: HashMap::new(),
    });

    if rec.torrent_b64.is_none() && req.torrent_b64.is_some() {
        rec.torrent_b64 = req.torrent_b64.clone();
    }
    rec.seeders.insert(
        seeder_key,
        LiveSeeder {
            peer_addr: req.peer_addr,
            expires_at,
        },
    );
    let active_seeders = rec.seeders.len();

    Ok(Json(AnnounceResponse {
        ok: true,
        id: rec.id.clone(),
        infohash: rec.infohash.clone(),
        active_seeders,
        ttl_secs,
    }))
}

async fn handle_search(
    State(state): State<HubState>,
    Query(params): Query<SearchQueryParams>,
) -> Json<Vec<DiscoveredModel>> {
    let mut map = state.records.write().unwrap();
    HubState::prune_all(&mut map, Instant::now());

    let tokens: Vec<String> = params
        .q
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut out: Vec<DiscoveredModel> = map
        .values()
        .filter(|r| {
            if let Some(fmt) = &params.format {
                if !r.format.eq_ignore_ascii_case(fmt) {
                    return false;
                }
            }
            if let Some(q) = &params.quant {
                if !r.quantization.to_ascii_lowercase().contains(&q.to_ascii_lowercase()) {
                    return false;
                }
            }
            if let Some(fam) = &params.family {
                if !r.family.eq_ignore_ascii_case(fam) {
                    return false;
                }
            }
            if let Some(lic) = &params.license {
                if !r.license.to_ascii_lowercase().contains(&lic.to_ascii_lowercase()) {
                    return false;
                }
            }
            if let Some(max_gb) = params.max_size_gb {
                let max_bytes = (max_gb * 1024.0 * 1024.0 * 1024.0) as u64;
                if r.size_bytes > max_bytes {
                    return false;
                }
            }
            if !tokens.is_empty() {
                let hay = format!(
                    "{} {} {} {} {} {} {}",
                    r.id, r.name, r.family, r.parameters, r.format, r.quantization, r.license
                )
                .to_ascii_lowercase();
                if !tokens.iter().all(|t| hay.contains(t)) {
                    return false;
                }
            }
            true
        })
        .map(|r| r.to_discovered(false))
        .collect();

    out.sort_by(|a, b| b.seeders.cmp(&a.seeders).then_with(|| a.id.cmp(&b.id)));
    Json(out)
}

async fn handle_get_model(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
) -> std::result::Result<Json<DiscoveredModel>, StatusCode> {
    let mut map = state.records.write().unwrap();
    HubState::prune_all(&mut map, Instant::now());
    let needle = id.trim().to_ascii_lowercase();
    if let Some(rec) = map.get(&needle) {
        return Ok(Json(rec.to_discovered(true)));
    }
    if let Some(rec) = map
        .values()
        .find(|r| r.infohash.eq_ignore_ascii_case(&needle))
    {
        return Ok(Json(rec.to_discovered(true)));
    }
    Err(StatusCode::NOT_FOUND)
}

async fn handle_catalog_feed(State(state): State<HubState>) -> Json<CatalogFeed> {
    let mut map = state.records.write().unwrap();
    HubState::prune_all(&mut map, Instant::now());
    let models = map
        .values()
        .map(|r| r.to_discovered(false).to_catalog_entry())
        .collect();
    Json(CatalogFeed {
        name: "modeltorrent-live-hub".into(),
        version: 1,
        models,
    })
}

/// HTTP client for announcing to and querying a ModelTorrent OpenWeight Discovery Hub.
#[derive(Debug, Clone)]
pub struct HubClient {
    base_url: String,
    http: reqwest::Client,
}

impl HubClient {
    pub fn new(base_url: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("modeltorrent/0.1")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
        })
    }

    pub async fn announce(&self, req: &AnnounceRequest) -> Result<AnnounceResponse> {
        let url = format!("{}/v1/announce", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(req)
            .send()
            .await
            .with_context(|| format!("failed to announce to discovery hub {url}"))?
            .error_for_status()
            .with_context(|| format!("discovery hub {url} rejected announce"))?
            .json::<AnnounceResponse>()
            .await?;
        Ok(resp)
    }

    pub async fn search(&self, filter: &SearchFilter) -> Result<Vec<DiscoveredModel>> {
        let url = format!("{}/v1/models", self.base_url);
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(q) = &filter.query {
            query.push(("q", q.clone()));
        }
        if let Some(f) = &filter.format {
            query.push(("format", f.clone()));
        }
        if let Some(q) = &filter.quantization {
            query.push(("quant", q.clone()));
        }
        if let Some(f) = &filter.family {
            query.push(("family", f.clone()));
        }
        if let Some(l) = &filter.license {
            query.push(("license", l.clone()));
        }
        if let Some(m) = filter.max_size_gb {
            query.push(("max_size_gb", m.to_string()));
        }

        let resp = self
            .http
            .get(&url)
            .query(&query)
            .send()
            .await
            .with_context(|| format!("failed to query discovery hub {url}"))?
            .error_for_status()
            .with_context(|| format!("discovery hub {url} returned error"))?
            .json::<Vec<DiscoveredModel>>()
            .await?;
        Ok(resp)
    }

    pub async fn get_model(&self, id: &str) -> Result<Option<DiscoveredModel>> {
        let url = format!("{}/v1/models/{id}", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("failed to query discovery hub {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let model = resp
            .error_for_status()?
            .json::<DiscoveredModel>()
            .await?;
        Ok(Some(model))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hub_announce_search_and_deduplicate_seeders() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_hub_router(HubState::new());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = HubClient::new(&format!("http://{addr}")).unwrap();
        let req1 = AnnounceRequest {
            id: "tiny-qwen-0.5b".into(),
            name: "Tiny Qwen 0.5B OpenWeight".into(),
            family: "qwen".into(),
            parameters: "0.5B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "Apache-2.0".into(),
            size_bytes: 2_097_152,
            infohash: "0123456789abcdef0123456789abcdef01234567".into(),
            magnet: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            peer_addr: Some("10.0.0.1:6881".into()),
            seeder_id: Some("node-1".into()),
            torrent_b64: None,
            ttl_secs: Some(60),
        };
        let r1 = client.announce(&req1).await.unwrap();
        assert_eq!(r1.active_seeders, 1);

        let mut req2 = req1.clone();
        req2.peer_addr = Some("10.0.0.2:6882".into());
        req2.seeder_id = Some("node-2".into());
        let r2 = client.announce(&req2).await.unwrap();
        assert_eq!(r2.active_seeders, 2);

        let found = client
            .search(&SearchFilter {
                query: Some("qwen".into()),
                format: Some("gguf".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].seeders, 2);
        assert_eq!(found[0].peers.len(), 2);

        let single = client.get_model("tiny-qwen-0.5b").await.unwrap().unwrap();
        assert_eq!(single.seeders, 2);

        server.abort();
    }

    #[tokio::test]
    async fn curated_hub_rejects_unapproved_and_keeps_canonical_listing() {
        let ih = "0123456789abcdef0123456789abcdef01234567";
        let state = HubState::curated(vec![AllowedModel {
            id: "qwen-0.5b".into(),
            name: "Qwen 0.5B".into(),
            family: "qwen".into(),
            parameters: "0.5B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "Apache-2.0".into(),
            size_bytes: 1,
            infohash: ih.to_ascii_uppercase(),
        }])
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, build_hub_router(state)).await;
        });
        let client = HubClient::new(&format!("http://{addr}")).unwrap();

        let forged = AnnounceRequest {
            id: "renamed".into(),
            name: "Totally Different".into(),
            family: "x".into(),
            parameters: "1B".into(),
            format: "gguf".into(),
            quantization: "Q8_0".into(),
            license: "MIT".into(),
            size_bytes: 9,
            infohash: ih.into(),
            magnet: format!("magnet:?xt=urn:btih:{ih}&tr=http://evil.example/announce"),
            peer_addr: Some("10.0.0.1:6881".into()),
            seeder_id: Some("node-1".into()),
            torrent_b64: Some("ZXZpbA==".into()),
            ttl_secs: Some(60),
        };
        assert_eq!(client.announce(&forged).await.unwrap().id, "qwen-0.5b");
        let got = client.get_model("qwen-0.5b").await.unwrap().unwrap();
        assert_eq!(got.name, "Qwen 0.5B");
        assert_eq!(got.license, "Apache-2.0");
        assert_eq!(got.magnet, format!("magnet:?xt=urn:btih:{ih}"));
        assert!(got.torrent_b64.is_none());
        assert!(client.get_model("renamed").await.unwrap().is_none());

        let other_ih = "89abcdef0123456789abcdef0123456789abcdef";
        let mut other = forged.clone();
        other.infohash = other_ih.into();
        other.magnet = format!("magnet:?xt=urn:btih:{other_ih}");
        let res = reqwest::Client::new().post(format!("http://{addr}/v1/announce")).json(&other).send().await.unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::FORBIDDEN);

        let mut junk_peer = forged.clone();
        junk_peer.seeder_id = Some("node-2".into());
        junk_peer.peer_addr = Some("\u{1b}[31mnot-an-address".into());
        assert_eq!(client.announce(&junk_peer).await.unwrap().active_seeders, 2);
        assert_eq!(client.get_model("qwen-0.5b").await.unwrap().unwrap().peers, vec!["10.0.0.1:6881".to_string()]);

        assert!(HubState::curated(vec![AllowedModel { infohash: "nothex".into(), ..got_allowed() }]).is_err());
        assert!(HubState::curated(vec![AllowedModel { format: "exe".into(), ..got_allowed() }]).is_err());
        assert!(HubState::curated(vec![got_allowed(), AllowedModel { id: "A".into(), infohash: "b".repeat(40), ..got_allowed() }]).is_err());
        server.abort();
    }

    fn got_allowed() -> AllowedModel {
        AllowedModel {
            id: "a".into(), name: "a".into(), family: "a".into(), parameters: "1B".into(), format: "gguf".into(),
            quantization: "Q4".into(), license: "MIT".into(), size_bytes: 1, infohash: "a".repeat(40),
        }
    }
}
