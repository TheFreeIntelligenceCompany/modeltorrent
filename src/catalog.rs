use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Maximum remote catalog response size (10 MiB) to guard against oversized feeds.
const MAX_CATALOG_BYTES: usize = 10 * 1024 * 1024;

/// A single OpenWeight model entry in the ModelTorrent discovery catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Unique slug identifier (e.g., "qwen2.5-coder-32b-instruct-q4_k_m").
    pub id: String,
    /// Human-readable OpenWeight model name.
    pub name: String,
    /// Model family (e.g., "llama", "qwen", "deepseek", "mistral", "gemma", "whisper").
    pub family: String,
    /// Parameter count string (e.g., "7B", "70B", "671B-MoE").
    pub parameters: String,
    /// Weight serialization format ("gguf", "safetensors", "onnx").
    pub format: String,
    /// Quantization scheme ("Q4_K_M", "Q8_0", "BF16", "FP8", etc.).
    pub quantization: String,
    /// OpenWeight license identifier ("Apache-2.0", "MIT", "Llama-3.3-Community", "Gemma").
    pub license: String,
    /// Total download size in bytes.
    pub size_bytes: u64,
    /// Verified magnet URI or `.torrent` URL/path. `None` indicates a metadata-only directory listing
    /// until a verified community swarm or local publish provides a real infohash.
    #[serde(default)]
    pub magnet: Option<String>,
    /// Optional upstream OpenWeight source URL (e.g. Hugging Face repo).
    pub source_url: Option<String>,
    /// Short description of the OpenWeight model.
    pub description: String,
    /// Searchable tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl CatalogEntry {
    /// Returns true if this catalog entry has a verified, non-placeholder magnet/torrent source.
    pub fn is_downloadable(&self) -> bool {
        self.magnet
            .as_deref()
            .map(|m| !m.trim().is_empty() && !is_placeholder_magnet(m))
            .unwrap_or(false)
    }

    /// Validate structural integrity and OpenWeight metadata requirements.
    pub fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            anyhow::bail!("catalog entry has empty id");
        }
        if self.license.trim().is_empty() {
            anyhow::bail!("catalog entry '{}' is missing an OpenWeight license", self.id);
        }
        let fmt = self.format.to_ascii_lowercase();
        if !matches!(fmt.as_str(), "gguf" | "safetensors" | "onnx" | "mixed") {
            anyhow::bail!(
                "catalog entry '{}' has unsupported OpenWeight format '{}'",
                self.id,
                self.format
            );
        }
        if let Some(m) = &self.magnet {
            if is_placeholder_magnet(m) {
                anyhow::bail!(
                    "catalog entry '{}' contains a synthetic placeholder infohash",
                    self.id
                );
            }
        }
        Ok(())
    }
}

/// Detect obviously synthetic placeholder infohashes (e.g., 40 identical hex digits).
pub fn is_placeholder_magnet(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("magnet:?xt=urn:btih:") {
        let hash = rest.split('&').next().unwrap_or("");
        if hash.len() == 40 {
            let first = hash.as_bytes()[0];
            if hash.bytes().all(|b| b == first) {
                return true;
            }
        }
    }
    false
}

/// Filter parameters for searching the OpenWeight catalog.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub query: Option<String>,
    pub format: Option<String>,
    pub quantization: Option<String>,
    pub family: Option<String>,
    pub license: Option<String>,
    pub max_size_gb: Option<f64>,
}

/// Container for serializable community OpenWeight catalogs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFeed {
    pub name: String,
    pub version: u32,
    pub models: Vec<CatalogEntry>,
}

/// In-memory merged OpenWeight model catalog (built-in directory + local published + community feeds).
#[derive(Debug, Clone, Default)]
pub struct ModelCatalog {
    entries: Vec<CatalogEntry>,
}

impl ModelCatalog {
    /// Create a catalog pre-populated with curated OpenWeight model directory metadata.
    ///
    /// Built-in entries carry verified upstream OpenWeight metadata (`magnet: None`) so `search`
    /// and `info` work out of the box without fake infohashes; real swarms are supplied via
    /// community feeds (`modeltorrent catalog add`) or local `modeltorrent publish --register`.
    pub fn builtin() -> Self {
        Self {
            entries: builtin_openweight_entries(),
        }
    }

    /// Validate and merge additional entries into the catalog, overriding entries with the same `id`.
    pub fn merge(&mut self, incoming: Vec<CatalogEntry>) -> Result<()> {
        for entry in &incoming {
            entry.validate()?;
        }

        let mut by_id: HashMap<String, usize> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i))
            .collect();

        for entry in incoming {
            if let Some(&idx) = by_id.get(&entry.id) {
                self.entries[idx] = entry;
            } else {
                by_id.insert(entry.id.clone(), self.entries.len());
                self.entries.push(entry);
            }
        }
        Ok(())
    }

    /// Load a local JSON catalog file (either `CatalogFeed` or `Vec<CatalogEntry>`).
    pub fn load_file(&mut self, path: &Path) -> Result<usize> {
        if !path.exists() {
            return Ok(0);
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read catalog file {}", path.display()))?;
        let entries = parse_catalog_json(&raw)
            .with_context(|| format!("failed to parse catalog JSON {}", path.display()))?;
        let count = entries.len();
        self.merge(entries)?;
        Ok(count)
    }

    /// Fetch and merge a remote HTTPS OpenWeight catalog feed with strict timeout & size bounds.
    pub async fn load_url(&mut self, url: &str) -> Result<usize> {
        let client = reqwest::Client::builder()
            .user_agent("modeltorrent/0.1")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;

        let mut resp = client
            .get(url)
            .send()
            .await
            .with_context(|| format!("failed to fetch catalog from {url}"))?
            .error_for_status()
            .with_context(|| format!("HTTP error fetching catalog from {url}"))?;

        if let Some(len) = resp.content_length() {
            if len as usize > MAX_CATALOG_BYTES {
                anyhow::bail!(
                    "remote catalog at {url} exceeds maximum allowed size of {MAX_CATALOG_BYTES} bytes"
                );
            }
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if buf.len().saturating_add(chunk.len()) > MAX_CATALOG_BYTES {
                anyhow::bail!(
                    "remote catalog at {url} exceeded maximum allowed size of {MAX_CATALOG_BYTES} bytes"
                );
            }
            buf.extend_from_slice(&chunk);
        }

        let body = String::from_utf8(buf)
            .with_context(|| format!("remote catalog at {url} is not valid UTF-8"))?;
        let entries = parse_catalog_json(&body)
            .with_context(|| format!("invalid catalog JSON from {url}"))?;
        let count = entries.len();
        self.merge(entries)?;
        Ok(count)
    }

    /// Load from either an HTTP(S) URL or a local filesystem path.
    pub async fn load_source(&mut self, source: &str) -> Result<usize> {
        if source.starts_with("http://") || source.starts_with("https://") {
            self.load_url(source).await
        } else {
            let p = Path::new(source);
            if !p.exists() {
                anyhow::bail!("catalog file not found: {source}");
            }
            self.load_file(p)
        }
    }

    /// Return all entries in the catalog.
    pub fn all(&self) -> &[CatalogEntry] {
        &self.entries
    }

    /// Find an entry by exact ID (case-insensitive).
    pub fn get(&self, id: &str) -> Option<&CatalogEntry> {
        let needle = id.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .find(|e| e.id.to_ascii_lowercase() == needle)
    }

    /// Search and filter OpenWeight models with relevance ranking.
    pub fn search(&self, filter: &SearchFilter) -> Vec<&CatalogEntry> {
        let q_tokens: Vec<String> = filter
            .query
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();

        let mut scored: Vec<(u32, &CatalogEntry)> = self
            .entries
            .iter()
            .filter(|e| {
                if let Some(fmt) = &filter.format {
                    if !e.format.eq_ignore_ascii_case(fmt) {
                        return false;
                    }
                }
                if let Some(quant) = &filter.quantization {
                    if !e
                        .quantization
                        .to_ascii_lowercase()
                        .contains(&quant.to_ascii_lowercase())
                    {
                        return false;
                    }
                }
                if let Some(fam) = &filter.family {
                    if !e.family.eq_ignore_ascii_case(fam) {
                        return false;
                    }
                }
                if let Some(lic) = &filter.license {
                    if !e
                        .license
                        .to_ascii_lowercase()
                        .contains(&lic.to_ascii_lowercase())
                    {
                        return false;
                    }
                }
                if let Some(max_gb) = filter.max_size_gb {
                    let max_bytes = (max_gb * 1024.0 * 1024.0 * 1024.0) as u64;
                    if e.size_bytes > max_bytes {
                        return false;
                    }
                }
                true
            })
            .filter_map(|e| {
                if q_tokens.is_empty() {
                    return Some((1, e));
                }
                let haystack = format!(
                    "{} {} {} {} {} {} {} {}",
                    e.id,
                    e.name,
                    e.family,
                    e.parameters,
                    e.format,
                    e.quantization,
                    e.description,
                    e.tags.join(" ")
                )
                .to_ascii_lowercase();

                if !q_tokens.iter().all(|tok| haystack.contains(tok)) {
                    return None;
                }

                let mut score = 1u32;
                for tok in &q_tokens {
                    if e.id.to_ascii_lowercase().contains(tok) {
                        score += 5;
                    }
                    if e.name.to_ascii_lowercase().contains(tok) {
                        score += 4;
                    }
                    if e.family.eq_ignore_ascii_case(tok) {
                        score += 3;
                    }
                }
                Some((score, e))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        scored.into_iter().map(|(_, e)| e).collect()
    }
}

/// Atomically append or update a single entry in the user's local catalog JSON file.
/// Propagates parse errors instead of overwriting a corrupted local catalog.
pub fn upsert_local_entry(path: &Path, entry: CatalogEntry) -> Result<()> {
    entry.validate()?;

    let mut entries = if path.exists() {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read local catalog {}", path.display()))?;
        parse_catalog_json(&raw)
            .with_context(|| format!("local catalog {} is malformed; refusing to overwrite", path.display()))?
    } else {
        Vec::new()
    };

    if let Some(existing) = entries.iter_mut().find(|e| e.id == entry.id) {
        *existing = entry;
    } else {
        entries.push(entry);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let feed = CatalogFeed {
        name: "local-openweight-catalog".to_string(),
        version: 1,
        models: entries,
    };
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&feed)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn parse_catalog_json(raw: &str) -> Result<Vec<CatalogEntry>> {
    if let Ok(feed) = serde_json::from_str::<CatalogFeed>(raw) {
        return Ok(feed.models);
    }
    let list: Vec<CatalogEntry> = serde_json::from_str(raw)?;
    Ok(list)
}

fn builtin_openweight_entries() -> Vec<CatalogEntry> {
    vec![
        CatalogEntry {
            id: "llama-3.3-70b-instruct-q4_k_m".into(),
            name: "Llama 3.3 70B Instruct (OpenWeight GGUF)".into(),
            family: "llama".into(),
            parameters: "70B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "Llama-3.3-Community".into(),
            size_bytes: 42_520_000_000,
            magnet: None,
            source_url: Some("https://huggingface.co/meta-llama/Llama-3.3-70B-Instruct".into()),
            description: "Meta Llama 3.3 70B instruction-tuned OpenWeight model quantized to Q4_K_M GGUF.".into(),
            tags: vec!["chat".into(), "instruct".into(), "openweight".into(), "llama".into()],
        },
        CatalogEntry {
            id: "qwen2.5-coder-32b-instruct-q4_k_m".into(),
            name: "Qwen 2.5 Coder 32B Instruct (OpenWeight GGUF)".into(),
            family: "qwen".into(),
            parameters: "32B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "Apache-2.0".into(),
            size_bytes: 19_850_000_000,
            magnet: None,
            source_url: Some("https://huggingface.co/Qwen/Qwen2.5-Coder-32B-Instruct-GGUF".into()),
            description: "Apache-2.0 OpenWeight coding specialist model in Q4_K_M GGUF.".into(),
            tags: vec!["code".into(), "instruct".into(), "openweight".into(), "apache-2.0".into()],
        },
        CatalogEntry {
            id: "deepseek-r1-distill-qwen-14b-q4_k_m".into(),
            name: "DeepSeek-R1 Distill Qwen 14B (OpenWeight GGUF)".into(),
            family: "deepseek".into(),
            parameters: "14B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "MIT".into(),
            size_bytes: 8_990_000_000,
            magnet: None,
            source_url: Some("https://huggingface.co/deepseek-ai/DeepSeek-R1-Distill-Qwen-14B".into()),
            description: "MIT-licensed OpenWeight reasoning model distilled from DeepSeek-R1.".into(),
            tags: vec!["reasoning".into(), "math".into(), "openweight".into(), "mit".into()],
        },
        CatalogEntry {
            id: "mistral-small-24b-instruct-bf16".into(),
            name: "Mistral Small 24B Instruct (OpenWeight SafeTensors)".into(),
            family: "mistral".into(),
            parameters: "24B".into(),
            format: "safetensors".into(),
            quantization: "BF16".into(),
            license: "Apache-2.0".into(),
            size_bytes: 47_200_000_000,
            magnet: None,
            source_url: Some("https://huggingface.co/mistralai/Mistral-Small-24B-Instruct-2501".into()),
            description: "Full-precision BF16 Apache-2.0 OpenWeight SafeTensors checkpoint.".into(),
            tags: vec!["chat".into(), "multilingual".into(), "openweight".into(), "safetensors".into()],
        },
        CatalogEntry {
            id: "gemma-3-12b-it-q4_k_m".into(),
            name: "Gemma 3 12B Instruct (OpenWeight GGUF)".into(),
            family: "gemma".into(),
            parameters: "12B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "Gemma".into(),
            size_bytes: 7_300_000_000,
            magnet: None,
            source_url: Some("https://huggingface.co/google/gemma-3-12b-it".into()),
            description: "Google Gemma 3 12B multimodal OpenWeight model quantized to Q4_K_M.".into(),
            tags: vec!["vision".into(), "chat".into(), "openweight".into(), "gemma".into()],
        },
        CatalogEntry {
            id: "whisper-large-v3-turbo-safetensors".into(),
            name: "Whisper Large v3 Turbo (OpenWeight SafeTensors)".into(),
            family: "whisper".into(),
            parameters: "809M".into(),
            format: "safetensors".into(),
            quantization: "FP16".into(),
            license: "MIT".into(),
            size_bytes: 1_620_000_000,
            magnet: None,
            source_url: Some("https://huggingface.co/openai/whisper-large-v3-turbo".into()),
            description: "Fast multilingual OpenWeight speech recognition model under MIT license.".into(),
            tags: vec!["audio".into(), "asr".into(), "speech".into(), "openweight".into()],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn search_filters_by_query_format_quant_and_size() {
        let catalog = ModelCatalog::builtin();
        let results = catalog.search(&SearchFilter {
            query: Some("qwen coder".into()),
            format: Some("gguf".into()),
            quantization: Some("Q4_K_M".into()),
            max_size_gb: Some(25.0),
            ..Default::default()
        });
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "qwen2.5-coder-32b-instruct-q4_k_m");
    }

    #[test]
    fn placeholder_magnet_is_rejected() {
        let bad = CatalogEntry {
            id: "bad-entry".into(),
            name: "Bad".into(),
            family: "llama".into(),
            parameters: "7B".into(),
            format: "gguf".into(),
            quantization: "Q4_K_M".into(),
            license: "Apache-2.0".into(),
            size_bytes: 1000,
            magnet: Some("magnet:?xt=urn:btih:1111111111111111111111111111111111111111".into()),
            source_url: None,
            description: "Synthetic placeholder".into(),
            tags: vec![],
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn local_catalog_upsert_and_merge_preserves_corrupt_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("local_catalog.json");
        let custom = CatalogEntry {
            id: "my-custom-openweight-3b".into(),
            name: "My Custom OpenWeight 3B".into(),
            family: "custom".into(),
            parameters: "3B".into(),
            format: "gguf".into(),
            quantization: "Q8_0".into(),
            license: "Apache-2.0".into(),
            size_bytes: 3_200_000_000,
            magnet: Some("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into()),
            source_url: None,
            description: "Local OpenWeight test model.".into(),
            tags: vec!["openweight".into(), "local".into()],
        };
        upsert_local_entry(&path, custom.clone()).unwrap();

        let mut catalog = ModelCatalog::builtin();
        let loaded = catalog.load_file(&path).unwrap();
        assert_eq!(loaded, 1);
        assert!(catalog.get("my-custom-openweight-3b").unwrap().is_downloadable());

        // Malformed local catalog must error rather than overwrite.
        std::fs::write(&path, "{broken json").unwrap();
        assert!(upsert_local_entry(&path, custom).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken json");
    }
}
