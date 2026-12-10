use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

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

/// Default public OpenWeight-friendly BitTorrent trackers (UDP & HTTPS).
pub const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "https://tracker.tamersunion.org:443/announce",
];

/// Persistent configuration for ModelTorrent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Default directory where downloaded OpenWeight models are stored.
    pub download_dir: PathBuf,
    /// Directory for session persistence (fastresume, DHT state, local catalog).
    pub state_dir: PathBuf,
    /// Default trackers added when publishing new OpenWeight model torrents.
    pub trackers: Vec<String>,
    /// Additional community OpenWeight catalog feed URLs or local JSON paths.
    pub catalog_sources: Vec<String>,
}

impl AppConfig {
    /// Resolve platform-native XDG / macOS paths for ModelTorrent.
    pub fn default_paths() -> Self {
        let base_data = dirs::data_local_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));

        let download_dir = dirs::download_dir()
            .map(|d| d.join("modeltorrent"))
            .unwrap_or_else(|| base_data.join("modeltorrent").join("models"));

        let state_dir = base_data.join("modeltorrent").join("state");

        Self {
            download_dir,
            state_dir,
            trackers: DEFAULT_TRACKERS.iter().map(|s| (*s).to_string()).collect(),
            catalog_sources: Vec::new(),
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

    /// Return the path to the BitTorrent session persistence directory.
    pub fn session_persistence_dir(&self) -> PathBuf {
        self.state_dir.join("session")
    }

    /// Load configuration from disk, falling back to defaults if not yet created.
    pub fn load() -> Result<Self> {
        let path = Self::config_file_path();
        if !path.exists() {
            return Ok(Self::default_paths());
        }
        Self::load_from(&path)
    }

    /// Load configuration from an explicit file path.
    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let cfg: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse config file {}", path.display()))?;
        Ok(cfg)
    }

    /// Persist configuration to disk.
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

/// Choose an optimal BitTorrent piece size (power of two, bytes) for large OpenWeight models.
///
/// OpenWeight checkpoints range from a few hundred MB to 400+ GB; larger piece sizes keep
/// `.torrent` metadata compact while preserving fast parallel verification and streaming.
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

    #[cfg(unix)]
    #[test]
    fn atomic_write_does_not_clobber_planted_tmp_symlink() {
        use std::os::unix::fs::symlink;
        use tempfile::tempdir;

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
