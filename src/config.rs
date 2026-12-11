use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Default public OpenWeight-friendly BitTorrent trackers (UDP & HTTPS).
pub const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "https://tracker.tamersunion.org:443/announce",
];

/// Default loopback port for the local `modeltorrent daemon` control API.
pub const DEFAULT_DAEMON_PORT: u16 = 7878;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically write `data` to `dest` via a unique same-directory temporary file created with
/// `O_CREAT | O_EXCL` (`create_new(true)`), preventing symlink clobbering and partial writes.
pub fn atomic_write_bytes(dest: &Path, data: &[u8]) -> Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let base_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("modeltorrent");
    let pid = std::process::id();

    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let tmp_path = parent.join(format!(".{base_name}.{pid}.{nanos}.{seq}.tmp"));

        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(mut file) => {
                if let Err(err) = file.write_all(data).and_then(|_| file.sync_all()) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(err).with_context(|| {
                        format!("failed to write temporary file {}", tmp_path.display())
                    });
                }
                drop(file);
                if let Err(err) = std::fs::rename(&tmp_path, dest) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(err).with_context(|| {
                        format!(
                            "failed to atomically move {} to {}",
                            tmp_path.display(),
                            dest.display()
                        )
                    });
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("failed to create temporary file {}", tmp_path.display())
                });
            }
        }
    }

    anyhow::bail!(
        "failed to allocate unique temporary file in {} after 64 attempts",
        parent.display()
    )
}

fn default_daemon_port() -> u16 {
    DEFAULT_DAEMON_PORT
}

/// Persistent configuration for ModelTorrent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Unified shared folder where OpenWeight models are stored, served, and auto-seeded.
    #[serde(alias = "download_dir")]
    pub models_dir: PathBuf,
    /// Directory for session persistence (fastresume, DHT state, local catalog).
    pub state_dir: PathBuf,
    /// Default trackers added when publishing new OpenWeight model torrents.
    pub trackers: Vec<String>,
    /// Additional community OpenWeight catalog feed URLs or local JSON paths.
    #[serde(default)]
    pub catalog_sources: Vec<String>,
    /// Optional default OpenWeight Discovery Hub URL (overridden by `--hub` / `MODELTORRENT_HUB`).
    #[serde(default)]
    pub default_hub: Option<String>,
    /// Optional default download rate cap (e.g. "50M").
    #[serde(default)]
    pub default_max_down: Option<String>,
    /// Optional default upload rate cap (e.g. "20M").
    #[serde(default)]
    pub default_max_up: Option<String>,
    /// Optional default target upload/download share ratio.
    #[serde(default)]
    pub default_ratio: Option<f64>,
    /// Loopback port for the local `modeltorrent daemon` control API.
    #[serde(default = "default_daemon_port")]
    pub daemon_port: u16,
}

impl AppConfig {
    /// Resolve platform-native XDG / macOS paths for ModelTorrent.
    pub fn default_paths() -> Self {
        let base_data = dirs::data_local_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));

        let models_dir = std::env::var_os("MODELTORRENT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .map(|h| h.join("ModelTorrent"))
                    .unwrap_or_else(|| base_data.join("modeltorrent").join("models"))
            });

        let state_dir = base_data.join("modeltorrent").join("state");

        Self {
            models_dir,
            state_dir,
            trackers: DEFAULT_TRACKERS.iter().map(|s| (*s).to_string()).collect(),
            catalog_sources: Vec::new(),
            default_hub: None,
            default_max_down: None,
            default_max_up: None,
            default_ratio: None,
            daemon_port: DEFAULT_DAEMON_PORT,
        }
    }

    /// Return the path to the config JSON file.
    pub fn config_file_path() -> PathBuf {
        dirs::config_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("modeltorrent")
            .join("config.json")
    }

    /// Return the path to the user's local catalog overrides/published entries.
    pub fn local_catalog_path(&self) -> PathBuf {
        self.state_dir.join("local_catalog.json")
    }

    /// Return the path to the BitTorrent session persistence directory (owned by `daemon`).
    pub fn session_persistence_dir(&self) -> PathBuf {
        self.state_dir.join("session")
    }

    /// Return the loopback control URL for the local daemon.
    pub fn daemon_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.daemon_port)
    }

    /// Load configuration from disk, falling back to defaults if not yet created.
    pub fn load() -> Result<Self> {
        let path = Self::config_file_path();
        if !path.exists() {
            return Ok(Self::default_paths());
        }
        Self::load_from(&path)
    }

    /// Load configuration from an explicit file path (applying `MODELTORRENT_DIR` env override if set).
    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let mut cfg: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse config file {}", path.display()))?;
        if let Some(env_dir) = std::env::var_os("MODELTORRENT_DIR") {
            cfg.models_dir = PathBuf::from(env_dir);
        }
        Ok(cfg)
    }

    /// Persist configuration to disk atomically.
    pub fn save(&self) -> Result<()> {
        let path = Self::config_file_path();
        self.save_to(&path)
    }

    /// Persist configuration to an explicit file path atomically.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        atomic_write_bytes(path, json.as_bytes())
    }
}

/// Resolve a model directory (and optionally its primary weight file) inside `models_dir`.
/// Rejects path traversal components (`..`, absolute paths, separators).
pub fn resolve_local_model(models_dir: &Path, name: &str) -> Result<(PathBuf, Option<PathBuf>)> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        anyhow::bail!("invalid model name '{name}': must be a single directory or filename inside models_dir");
    }

    let candidate = models_dir.join(trimmed);
    if !candidate.exists() {
        anyhow::bail!(
            "model '{trimmed}' not found in {}",
            models_dir.display()
        );
    }

    if candidate.is_file() {
        return Ok((candidate.clone(), Some(candidate)));
    }

    // Locate the largest recognized OpenWeight weight file (.gguf, .safetensors, .onnx) inside the dir.
    let mut best_weight: Option<(u64, PathBuf)> = None;
    for entry in walkdir::WalkDir::new(&candidate).follow_links(false) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("gguf" | "safetensors" | "onnx")) {
            let size = entry.metadata()?.len();
            if best_weight.as_ref().map(|(s, _)| size > *s).unwrap_or(true) {
                best_weight = Some((size, entry.path().to_path_buf()));
            }
        }
    }

    Ok((candidate, best_weight.map(|(_, p)| p)))
}

/// Choose an optimal BitTorrent piece size (power of two, bytes) for large OpenWeight models.
pub fn recommended_piece_length(total_bytes: u64) -> u32 {
    const KIB: u32 = 1024;
    const MIB: u32 = 1024 * KIB;
    const GIB: u64 = 1024 * 1024 * 1024;

    if total_bytes < 64 * 1024 * 1024 {
        256 * KIB
    } else if total_bytes < 512 * 1024 * 1024 {
        MIB
    } else if total_bytes < 4 * GIB {
        4 * MIB
    } else if total_bytes < 32 * GIB {
        8 * MIB
    } else {
        16 * MIB
    }
}

/// Parse a human-friendly rate string like "50M", "10MB", "500K", "1048576" into bytes/sec.
pub fn parse_rate_bps(input: &str) -> Result<u64> {
    let s = input.trim().to_ascii_uppercase();
    let s = s.trim_end_matches("/S").trim_end_matches("B");
    let (num_str, mult) = if let Some(n) = s.strip_suffix('G') {
        (n, 1024_u64 * 1024 * 1024)
    } else if let Some(n) = s.strip_suffix('M') {
        (n, 1024_u64 * 1024)
    } else if let Some(n) = s.strip_suffix('K') {
        (n, 1024_u64)
    } else {
        (s, 1_u64)
    };
    let val: f64 = num_str
        .trim()
        .parse()
        .with_context(|| format!("invalid rate value '{input}'"))?;
    if !val.is_finite() || val <= 0.0 {
        anyhow::bail!("rate must be a positive number, got '{input}'");
    }
    Ok((val * mult as f64) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn piece_length_scales_with_model_size() {
        assert_eq!(recommended_piece_length(10 * 1024 * 1024), 256 * 1024);
        assert_eq!(recommended_piece_length(200 * 1024 * 1024), 1024 * 1024);
        assert_eq!(
            recommended_piece_length(2 * 1024 * 1024 * 1024),
            4 * 1024 * 1024
        );
        assert_eq!(
            recommended_piece_length(16 * 1024 * 1024 * 1024),
            8 * 1024 * 1024
        );
        assert_eq!(
            recommended_piece_length(70 * 1024 * 1024 * 1024),
            16 * 1024 * 1024
        );
    }

    #[test]
    fn parse_rate_handles_units() {
        assert_eq!(parse_rate_bps("500K").unwrap(), 500 * 1024);
        assert_eq!(parse_rate_bps("10MB/s").unwrap(), 10 * 1024 * 1024);
        assert_eq!(parse_rate_bps("1.5M").unwrap(), (1.5 * 1024.0 * 1024.0) as u64);
        assert_eq!(parse_rate_bps("4096").unwrap(), 4096);
        assert!(parse_rate_bps("0").is_err());
        assert!(parse_rate_bps("-5M").is_err());
    }

    #[test]
    fn resolve_local_model_finds_primary_weight_and_blocks_traversal() {
        let dir = tempdir().unwrap();
        let m = dir.path().join("qwen-7b");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(m.join("config.json"), b"{}").unwrap();
        std::fs::write(m.join("qwen-7b-Q4_K_M.gguf"), b"GGUF\x03\x00\x00\x00weights").unwrap();

        let (root, weight) = resolve_local_model(dir.path(), "qwen-7b").unwrap();
        assert_eq!(root, m);
        assert_eq!(weight.unwrap(), m.join("qwen-7b-Q4_K_M.gguf"));

        assert!(resolve_local_model(dir.path(), ".").is_err());
        assert!(resolve_local_model(dir.path(), "../etc").is_err());
        assert!(resolve_local_model(dir.path(), "a/b").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_does_not_clobber_planted_tmp_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();

        let dest = dir.path().join("seed.json");
        symlink(&victim, dir.path().join("seed.tmp")).unwrap();

        atomic_write_bytes(&dest, br#"{"ok":true}"#).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&dest).unwrap(), br#"{"ok":true}"#);
    }
}
