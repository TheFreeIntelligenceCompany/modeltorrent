use std::net::TcpListener;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{tool, tool_router, ErrorData, ServiceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::catalog::{upsert_local_entry, CatalogEntry, ModelCatalog, SearchFilter};
use crate::config::{resolve_local_model, AppConfig};
use crate::daemon::{DaemonAddRequest, DaemonClient};
use crate::docs::{build_schema, render_guide_text};
use crate::engine::{inspect_torrent_bytes, EngineConfig, ModelTorrentEngine};
use crate::hub::HubClient;
use crate::manifest::{
    build_manifest, plan_publish, verify_directory, write_manifest, ManifestBuildOptions,
    ModelFormat,
};

/// Summary of an MCP tool exposed by `modeltorrent mcp serve`.
#[derive(Debug, Clone, Serialize)]
pub struct McpToolSummary {
    pub name: &'static str,
    pub read_only: bool,
    pub description: &'static str,
}

/// Static list of all MCP tools exposed by ModelTorrent (also embedded in `modeltorrent schema`).
pub fn mcp_tool_catalog() -> Vec<McpToolSummary> {
    vec![
        McpToolSummary {
            name: "search_openweight_models",
            read_only: true,
            description: "Search the OpenWeight model catalog by query, family, format (gguf/safetensors/onnx), quantization, license, or max size in GiB.",
        },
        McpToolSummary {
            name: "inspect_openweight_model",
            read_only: true,
            description: "Inspect an OpenWeight catalog model ID, local .torrent file, or magnet URI without downloading.",
        },
        McpToolSummary {
            name: "list_local_models",
            read_only: true,
            description: "List locally downloaded OpenWeight models and whether each contains a modeltorrent.json manifest.",
        },
        McpToolSummary {
            name: "verify_openweight_model",
            read_only: true,
            description: "Strictly verify a downloaded OpenWeight model directory against its modeltorrent.json SHA-256 manifest and GGUF/SafeTensors headers.",
        },
        McpToolSummary {
            name: "plan_publish_openweight_model",
            read_only: true,
            description: "Preview publishing a local OpenWeight model directory (format, quantization, file count, size, recommended piece size) without hashing or writing files.",
        },
        McpToolSummary {
            name: "publish_openweight_model",
            read_only: false,
            description: "Package a local OpenWeight model directory into modeltorrent.json (SHA-256 manifest) and a .torrent file (requires explicit OpenWeight license).",
        },
        McpToolSummary {
            name: "catalog_status",
            read_only: true,
            description: "Inspect configured OpenWeight catalog feeds, local catalog path, and total indexed model count.",
        },
        McpToolSummary {
            name: "doctor",
            read_only: true,
            description: "Run ModelTorrent environment, config, catalog, and local BitTorrent TCP socket diagnostics.",
        },
        McpToolSummary {
            name: "get_cli_guide",
            read_only: true,
            description: "Return the full self-documenting ModelTorrent CLI quickstart cookbook and machine-readable command/exit-code schema.",
        },
        McpToolSummary {
            name: "get_model_path",
            read_only: true,
            description: "Resolve the local filesystem directory and primary weight file (.gguf/.safetensors/.onnx) for a model inside models_dir.",
        },
        McpToolSummary {
            name: "daemon_status",
            read_only: true,
            description: "Query the running ModelTorrent background daemon for active swarms, speeds, peer counts, and transfer progress.",
        },
        McpToolSummary {
            name: "daemon_download_model",
            read_only: false,
            description: "Queue an asynchronous OpenWeight model download in the running ModelTorrent daemon (from magnet, .torrent, or Discovery Hub ID).",
        },
        McpToolSummary {
            name: "daemon_control_transfer",
            read_only: false,
            description: "Control the running ModelTorrent daemon: pause or resume a torrent by ID, or rescan models_dir to auto-seed new models.",
        },
    ]
}

/// Generate ready-to-paste MCP client configuration JSON for Claude Desktop, Cursor, Codex, and Antigravity.
pub fn mcp_client_config_snippet(command: &str, config_path: Option<&Path>) -> serde_json::Value {
    let mut args = Vec::new();
    if let Some(p) = config_path {
        args.push("--config".to_string());
        args.push(p.to_string_lossy().into_owned());
    }
    args.push("mcp".to_string());
    args.push("serve".to_string());

    serde_json::json!({
        "mcpServers": {
            "modeltorrent": {
                "command": command,
                "args": args
            }
        }
    })
}

#[derive(Debug, Clone)]
pub struct ModelTorrentMcp {
    cfg: AppConfig,
    cfg_path: Option<PathBuf>,
}

impl ModelTorrentMcp {
    pub fn new(cfg: AppConfig, cfg_path: Option<PathBuf>) -> Self {
        Self { cfg, cfg_path }
    }

    async fn load_catalog(&self, extra_sources: &[String]) -> Result<ModelCatalog, ErrorData> {
        let mut catalog = ModelCatalog::builtin();
        let local_path = self.cfg.local_catalog_path();
        if local_path.exists() {
            catalog
                .load_file(&local_path)
                .map_err(|e| ErrorData::internal_error(format!("failed to load local catalog: {e}"), None))?;
        }
        for src in &self.cfg.catalog_sources {
            if let Err(err) = catalog.load_source(src).await {
                tracing::warn!("failed to load configured catalog source '{src}': {err}");
            }
        }
        for src in extra_sources {
            catalog.load_source(src).await.map_err(|e| {
                ErrorData::invalid_params(format!("failed to load catalog source '{src}': {e}"), None)
            })?;
        }
        Ok(catalog)
    }
}

fn json_result<T: Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| ErrorData::internal_error(format!("serialization error: {e}"), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SearchParams {
    /// Free-text search query matching ID, name, family, tags, or description.
    pub query: Option<String>,
    /// Filter by OpenWeight format (e.g. "gguf", "safetensors", "onnx").
    pub format: Option<String>,
    /// Filter by quantization (e.g. "Q4_K_M", "Q8_0", "BF16", "FP8").
    pub quantization: Option<String>,
    /// Filter by model family (e.g. "llama", "qwen", "deepseek", "mistral", "gemma", "whisper").
    pub family: Option<String>,
    /// Filter by OpenWeight license substring (e.g. "Apache-2.0", "MIT").
    pub license: Option<String>,
    /// Maximum model size in GiB.
    pub max_size_gb: Option<f64>,
    /// Optional additional catalog JSON URLs or local file paths to include.
    #[serde(default)]
    pub catalog_sources: Vec<String>,
    /// Optional live OpenWeight Discovery Hub URL (e.g. "http://127.0.0.1:8787") to query active swarms.
    pub hub_url: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InspectParams {
    /// OpenWeight catalog model ID, local .torrent file path, or magnet URI.
    pub source: String,
    /// Optional additional catalog JSON URLs or local file paths to resolve IDs.
    #[serde(default)]
    pub catalog_sources: Vec<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ListLocalParams {
    /// Optional directory override (defaults to configured download_dir).
    pub dir: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerifyParams {
    /// Path to a downloaded OpenWeight model directory or modeltorrent.json file.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PlanPublishParams {
    /// Path to a local OpenWeight model directory or single weight file.
    pub path: String,
    /// OpenWeight license identifier (e.g. "Apache-2.0", "MIT").
    pub license: String,
    /// Optional display name override.
    pub name: Option<String>,
    /// Optional model family (e.g. "qwen", "llama").
    pub family: Option<String>,
    /// Optional quantization override.
    pub quantization: Option<String>,
    /// Optional parameter count (e.g. "7B").
    pub parameters: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PublishParams {
    /// Path to a local OpenWeight model directory or single weight file.
    pub path: String,
    /// OpenWeight license identifier (required, e.g. "Apache-2.0", "MIT").
    pub license: String,
    /// Optional output path for the generated .torrent file.
    pub output_torrent: Option<String>,
    /// Optional display name override.
    pub name: Option<String>,
    /// Optional model family (e.g. "qwen", "llama").
    pub family: Option<String>,
    /// Optional quantization override.
    pub quantization: Option<String>,
    /// Optional parameter count (e.g. "7B").
    pub parameters: Option<String>,
    /// Optional custom piece size in bytes (power of two >= 16384).
    pub piece_size: Option<u32>,
    /// If true, omit default public trackers.
    #[serde(default)]
    pub no_default_trackers: bool,
    /// If true, register the published OpenWeight model in the local catalog.
    #[serde(default)]
    pub register: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelPathParams {
    /// Model directory or filename inside models_dir.
    pub name: String,
    /// Optional models_dir override.
    pub models_dir: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DaemonUrlParams {
    /// Optional daemon control URL override (defaults to http://127.0.0.1:<daemon_port>).
    pub daemon_url: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DaemonDownloadParams {
    /// Magnet URI, local .torrent file, HTTP(S) .torrent URL, or Discovery Hub model ID.
    pub source: String,
    /// Optional Discovery Hub URL override.
    pub hub_url: Option<String>,
    /// Optional regex to selectively download matching files.
    pub only_files_regex: Option<String>,
    /// Optional explicit initial peers ("ip:port").
    #[serde(default)]
    pub peers: Vec<String>,
    /// Optional daemon control URL override.
    pub daemon_url: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DaemonControlParams {
    /// Action: "pause", "resume", or "rescan".
    pub action: String,
    /// Numeric torrent ID (required for "pause" and "resume").
    pub id: Option<usize>,
    /// Optional infohash of that torrent (from daemon_status); the daemon refuses the action
    /// if the ID now names a different torrent.
    pub infohash: Option<String>,
    /// Optional daemon control URL override.
    pub daemon_url: Option<String>,
}

#[tool_router(server_handler)]
impl ModelTorrentMcp {
    #[tool(
        name = "search_openweight_models",
        description = "Search the OpenWeight model catalog or a live Discovery Hub (--hub) by query, family, format (gguf/safetensors/onnx), quantization, license, or max size in GiB."
    )]
    async fn search_openweight_models(
        &self,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let filter = SearchFilter {
            query: params.query,
            format: params.format,
            quantization: params.quantization,
            family: params.family,
            license: params.license,
            max_size_gb: params.max_size_gb,
        };
        if let Some(hub_url) = &params.hub_url {
            let client = HubClient::new(hub_url)
                .map_err(|e| ErrorData::invalid_params(format!("invalid hub_url: {e}"), None))?;
            let live = client.search(&filter).await.map_err(|e| {
                ErrorData::internal_error(format!("failed to query discovery hub: {e}"), None)
            })?;
            return json_result(&serde_json::json!({
                "source": "discovery_hub",
                "hub_url": hub_url,
                "count": live.len(),
                "models": live,
            }));
        }
        let catalog = self.load_catalog(&params.catalog_sources).await?;
        let results = catalog.search(&filter);
        json_result(&serde_json::json!({
            "source": "catalog",
            "count": results.len(),
            "models": results,
        }))
    }

    #[tool(
        name = "inspect_openweight_model",
        description = "Inspect an OpenWeight catalog model ID, local .torrent file, or magnet URI without downloading."
    )]
    async fn inspect_openweight_model(
        &self,
        Parameters(params): Parameters<InspectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let candidate = Path::new(&params.source);
        if candidate.is_file() {
            let bytes = std::fs::read(candidate).map_err(|e| {
                ErrorData::invalid_params(format!("failed to read {}: {e}", candidate.display()), None)
            })?;
            let inspection = inspect_torrent_bytes(&bytes).map_err(|e| {
                ErrorData::invalid_params(format!("invalid .torrent file: {e}"), None)
            })?;
            return json_result(&serde_json::json!({
                "kind": "torrent",
                "torrent": inspection,
            }));
        }

        let catalog = self.load_catalog(&params.catalog_sources).await?;
        if let Some(entry) = catalog.get(&params.source) {
            return json_result(&serde_json::json!({
                "kind": "catalog_entry",
                "downloadable": entry.is_downloadable(),
                "entry": entry,
            }));
        }

        if params.source.starts_with("magnet:") {
            return json_result(&serde_json::json!({
                "kind": "magnet",
                "uri": params.source,
            }));
        }

        Err(ErrorData::invalid_params(
            format!(
                "could not find OpenWeight model ID or .torrent file '{}'",
                params.source
            ),
            None,
        ))
    }

    #[tool(
        name = "list_local_models",
        description = "List locally downloaded OpenWeight models and whether each contains a modeltorrent.json manifest."
    )]
    async fn list_local_models(
        &self,
        Parameters(params): Parameters<ListLocalParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let dir = params
            .dir
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cfg.models_dir.clone());
        let mut items = Vec::new();
        if dir.exists() {
            let entries = std::fs::read_dir(&dir).map_err(|e| {
                ErrorData::internal_error(format!("failed to read {}: {e}", dir.display()), None)
            })?;
            for entry in entries {
                let entry = entry.map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                let path = entry.path();
                let meta = entry.metadata().map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let has_manifest =
                    path.is_dir() && path.join(crate::manifest::MANIFEST_FILENAME).exists();
                items.push(serde_json::json!({
                    "name": name,
                    "path": path,
                    "is_dir": meta.is_dir(),
                    "has_manifest": has_manifest,
                }));
            }
        }
        json_result(&serde_json::json!({
            "download_dir": dir,
            "count": items.len(),
            "models": items,
        }))
    }

    #[tool(
        name = "verify_openweight_model",
        description = "Strictly verify a downloaded OpenWeight model directory against its modeltorrent.json SHA-256 manifest and GGUF/SafeTensors headers."
    )]
    async fn verify_openweight_model(
        &self,
        Parameters(params): Parameters<VerifyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = PathBuf::from(&params.path);
        if !path.exists() {
            return Err(ErrorData::invalid_params(
                format!("path not found: {}", path.display()),
                None,
            ));
        }
        let report = tokio::task::spawn_blocking(move || verify_directory(&path))
            .await
            .map_err(|e| ErrorData::internal_error(format!("verification worker panicked: {e}"), None))?
            .map_err(|e| ErrorData::invalid_params(format!("verification error: {e}"), None))?;

        json_result(&serde_json::json!({
            "ok": report.is_ok(),
            "report": report,
        }))
    }

    #[tool(
        name = "plan_publish_openweight_model",
        description = "Preview publishing a local OpenWeight model directory (format, quantization, file count, size, recommended piece size) without hashing or writing files."
    )]
    async fn plan_publish_openweight_model(
        &self,
        Parameters(params): Parameters<PlanPublishParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = PathBuf::from(&params.path);
        if !path.exists() {
            return Err(ErrorData::invalid_params(
                format!("path not found: {}", path.display()),
                None,
            ));
        }
        let opts = ManifestBuildOptions {
            name: params.name,
            family: params.family,
            license: Some(params.license),
            quantization: params.quantization,
            parameters: params.parameters,
        };
        let plan = tokio::task::spawn_blocking(move || plan_publish(&path, &opts))
            .await
            .map_err(|e| ErrorData::internal_error(format!("plan worker panicked: {e}"), None))?
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;

        json_result(&plan)
    }

    #[tool(
        name = "publish_openweight_model",
        description = "Package a local OpenWeight model directory into modeltorrent.json (SHA-256 manifest) and a .torrent file (requires explicit OpenWeight license)."
    )]
    async fn publish_openweight_model(
        &self,
        Parameters(params): Parameters<PublishParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if params.license.trim().is_empty() {
            return Err(ErrorData::invalid_params(
                "license must be a non-empty OpenWeight license identifier",
                None,
            ));
        }
        let path = PathBuf::from(&params.path);
        if !path.exists() {
            return Err(ErrorData::invalid_params(
                format!("path not found: {}", path.display()),
                None,
            ));
        }
        let canonical = path
            .canonicalize()
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;

        let opts = ManifestBuildOptions {
            name: params.name.clone(),
            family: params.family.clone(),
            license: Some(params.license.clone()),
            quantization: params.quantization.clone(),
            parameters: params.parameters.clone(),
        };

        let m_path = canonical.clone();
        let manifest = tokio::task::spawn_blocking(move || build_manifest(&m_path, &opts))
            .await
            .map_err(|e| ErrorData::internal_error(format!("manifest worker panicked: {e}"), None))?
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;

        if manifest.format == ModelFormat::Unknown {
            return Err(ErrorData::invalid_params(
                "no recognized OpenWeight model weights (.gguf, .safetensors, .onnx) found",
                None,
            ));
        }

        write_manifest(&canonical, &manifest)
            .map_err(|e| ErrorData::internal_error(format!("failed to write manifest: {e}"), None))?;

        let trackers = if params.no_default_trackers {
            Vec::new()
        } else {
            self.cfg.trackers.clone()
        };

        let default_name = params
            .name
            .clone()
            .or_else(|| {
                canonical
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "openweight-model".to_string());

        let torrent_out = params
            .output_torrent
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                canonical
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(format!("{default_name}.torrent"))
            });

        let session_root = canonical
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let engine = ModelTorrentEngine::start(EngineConfig {
            output_dir: session_root,
            persistence_dir: None,
            disable_dht: true,
            disable_trackers: true,
            enable_upnp: false,
            listen_addr: None,
            download_limit_bps: None,
            upload_limit_bps: None,
        })
        .await
        .map_err(|e| ErrorData::internal_error(format!("failed to start engine: {e}"), None))?;

        let (created, _) = engine
            .create_and_optionally_seed(
                &canonical,
                params.name.as_deref(),
                trackers,
                params.piece_size,
                Some(&torrent_out),
                false,
            )
            .await
            .map_err(|e| ErrorData::invalid_params(format!("failed to create torrent: {e}"), None))?;

        engine.stop().await;

        if params.register {
            let slug = created
                .name
                .to_ascii_lowercase()
                .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.', "-");
            let entry = CatalogEntry {
                id: slug,
                name: created.name.clone(),
                family: params.family.unwrap_or_else(|| "custom".into()),
                parameters: params.parameters.unwrap_or_else(|| "unknown".into()),
                format: manifest.format.to_string(),
                quantization: manifest
                    .quantization
                    .clone()
                    .or(params.quantization)
                    .unwrap_or_else(|| "unknown".into()),
                license: params.license,
                size_bytes: manifest.total_bytes,
                magnet: Some(created.magnet_uri.clone()),
                source_url: None,
                description: "Locally published OpenWeight model.".into(),
                tags: vec!["openweight".into(), "local".into()],
            };
            upsert_local_entry(&self.cfg.local_catalog_path(), entry).map_err(|e| {
                ErrorData::internal_error(format!("failed to register in local catalog: {e}"), None)
            })?;
        }

        json_result(&serde_json::json!({
            "status": "published",
            "torrent": created,
            "manifest": manifest,
        }))
    }

    #[tool(
        name = "catalog_status",
        description = "Inspect configured OpenWeight catalog feeds, local catalog path, and total indexed model count."
    )]
    async fn catalog_status(&self) -> Result<CallToolResult, ErrorData> {
        let catalog = self.load_catalog(&[]).await?;
        json_result(&serde_json::json!({
            "total_models": catalog.all().len(),
            "local_catalog": self.cfg.local_catalog_path(),
            "sources": self.cfg.catalog_sources,
        }))
    }

    #[tool(
        name = "doctor",
        description = "Run ModelTorrent environment, config, catalog, and local BitTorrent TCP socket diagnostics."
    )]
    async fn doctor(&self) -> Result<CallToolResult, ErrorData> {
        let tcp_bind_ok = TcpListener::bind(("127.0.0.1", 0)).is_ok();
        let catalog = self.load_catalog(&[]).await?;
        let config_file = self
            .cfg_path
            .clone()
            .unwrap_or_else(AppConfig::config_file_path);

        json_result(&serde_json::json!({
            "ok": tcp_bind_ok,
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "config_path": config_file,
            "models_dir": self.cfg.models_dir,
            "download_dir": self.cfg.models_dir,
            "state_dir": self.cfg.state_dir,
            "default_hub": self.cfg.default_hub,
            "daemon_port": self.cfg.daemon_port,
            "indexed_openweight_models": catalog.all().len(),
            "default_trackers": self.cfg.trackers.len(),
            "tcp_bind_ok": tcp_bind_ok,
        }))
    }

    #[tool(
        name = "get_cli_guide",
        description = "Return the full self-documenting ModelTorrent CLI quickstart cookbook and machine-readable command/exit-code schema."
    )]
    async fn get_cli_guide(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&serde_json::json!({
            "guide": render_guide_text(),
            "schema": build_schema(),
        }))
    }

    #[tool(
        name = "get_model_path",
        description = "Resolve the local filesystem directory and primary weight file (.gguf/.safetensors/.onnx) for a model inside models_dir."
    )]
    async fn get_model_path(
        &self,
        Parameters(params): Parameters<ModelPathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let base = params
            .models_dir
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cfg.models_dir.clone());
        let (model_dir, primary_weight) = resolve_local_model(&base, &params.name)
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        json_result(&serde_json::json!({
            "name": params.name,
            "model_dir": model_dir,
            "primary_weight": primary_weight,
        }))
    }

    #[tool(
        name = "daemon_status",
        description = "Query the running ModelTorrent background daemon for active swarms, speeds, peer counts, and transfer progress."
    )]
    async fn daemon_status(
        &self,
        Parameters(params): Parameters<DaemonUrlParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = params.daemon_url.unwrap_or_else(|| self.cfg.daemon_url());
        let client = DaemonClient::for_untrusted_url(&url, &self.cfg.daemon_url())
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let st = client
            .status()
            .await
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        json_result(&st)
    }

    #[tool(
        name = "daemon_download_model",
        description = "Queue an asynchronous OpenWeight model download in the running ModelTorrent daemon (from magnet, .torrent, or Discovery Hub ID)."
    )]
    async fn daemon_download_model(
        &self,
        Parameters(params): Parameters<DaemonDownloadParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = params.daemon_url.unwrap_or_else(|| self.cfg.daemon_url());
        let client = DaemonClient::for_untrusted_url(&url, &self.cfg.daemon_url())
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let mut parsed_peers = Vec::new();
        for p in &params.peers {
            let sock = p.parse().map_err(|_| {
                ErrorData::invalid_params(format!("invalid peer SocketAddr '{p}'"), None)
            })?;
            parsed_peers.push(sock);
        }
        let resp = client
            .add_torrent(&DaemonAddRequest {
                source: params.source,
                hub_url: params.hub_url.or_else(|| self.cfg.default_hub.clone()),
                only_files_regex: params.only_files_regex,
                peers: parsed_peers,
                overwrite: false,
            })
            .await
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        json_result(&resp)
    }

    #[tool(
        name = "daemon_control_transfer",
        description = "Control the running ModelTorrent daemon: pause or resume a torrent by ID, or rescan models_dir to auto-seed new models."
    )]
    async fn daemon_control_transfer(
        &self,
        Parameters(params): Parameters<DaemonControlParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = params.daemon_url.unwrap_or_else(|| self.cfg.daemon_url());
        let client = DaemonClient::for_untrusted_url(&url, &self.cfg.daemon_url())
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        match params.action.as_str() {
            "pause" => {
                let id = params.id.ok_or_else(|| {
                    ErrorData::invalid_params("id is required for action 'pause'", None)
                })?;
                let resp = client
                    .pause(id, params.infohash.as_deref())
                    .await
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                json_result(&resp)
            }
            "resume" => {
                let id = params.id.ok_or_else(|| {
                    ErrorData::invalid_params("id is required for action 'resume'", None)
                })?;
                let resp = client
                    .resume(id, params.infohash.as_deref())
                    .await
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                json_result(&resp)
            }
            "rescan" => {
                let resp = client
                    .rescan()
                    .await
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                json_result(&resp)
            }
            other => Err(ErrorData::invalid_params(
                format!("unknown daemon action '{other}' (expected pause, resume, or rescan)"),
                None,
            )),
        }
    }
}

/// Start the ModelTorrent MCP server over stdio (JSON-RPC 2.0).
pub async fn serve_stdio(cfg: AppConfig, cfg_path: Option<PathBuf>) -> Result<()> {
    let handler = ModelTorrentMcp::new(cfg, cfg_path);
    let service = handler
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| anyhow::anyhow!("failed to start ModelTorrent MCP stdio server: {e}"))?;
    service.waiting().await?;
    Ok(())
}
