use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

/// Standard filename for ModelTorrent OpenWeight manifests stored inside a model directory.
pub const MANIFEST_FILENAME: &str = "modeltorrent.json";

/// Recognized OpenWeight model serialization format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFormat {
    Gguf,
    Safetensors,
    Onnx,
    PyTorch,
    Mixed,
    Unknown,
}

impl std::fmt::Display for ModelFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelFormat::Gguf => write!(f, "gguf"),
            ModelFormat::Safetensors => write!(f, "safetensors"),
            ModelFormat::Onnx => write!(f, "onnx"),
            ModelFormat::PyTorch => write!(f, "pytorch"),
            ModelFormat::Mixed => write!(f, "mixed"),
            ModelFormat::Unknown => write!(f, "unknown"),
        }
    }
}

/// Cryptographic entry for a single file in an OpenWeight model package.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestFile {
    /// Relative POSIX-style path from the model root.
    pub path: String,
    /// Exact file size in bytes.
    pub size_bytes: u64,
    /// Hex-encoded SHA-256 digest.
    pub sha256: String,
    /// Whether the file passed format header sanity checks (e.g., GGUF magic bytes or SafeTensors header).
    pub header_valid: Option<bool>,
}

/// OpenWeight model manifest written alongside weights for cryptographic verification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenWeightManifest {
    pub schema_version: u32,
    pub name: String,
    pub family: Option<String>,
    pub license: String,
    pub format: ModelFormat,
    pub quantization: Option<String>,
    pub parameters: Option<String>,
    pub total_bytes: u64,
    pub files: Vec<ManifestFile>,
}

/// Metadata overrides supplied by the publisher when generating a manifest.
#[derive(Debug, Clone, Default)]
pub struct ManifestBuildOptions {
    pub name: Option<String>,
    pub family: Option<String>,
    pub license: Option<String>,
    pub quantization: Option<String>,
    pub parameters: Option<String>,
}

/// Outcome of verifying a local OpenWeight model directory against its manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationReport {
    pub model_name: String,
    pub total_files: usize,
    pub verified_files: usize,
    pub missing_files: Vec<String>,
    pub mismatched_files: Vec<String>,
    pub invalid_headers: Vec<String>,
}

impl VerificationReport {
    pub fn is_ok(&self) -> bool {
        self.missing_files.is_empty()
            && self.mismatched_files.is_empty()
            && self.invalid_headers.is_empty()
    }
}

/// Compute hex-encoded SHA-256 digest of a file using streaming 1 MiB buffered reads.
pub fn sha256_file(path: &Path) -> Result<String> {
    let file =
        File::open(path).with_context(|| format!("failed to open {} for hashing", path.display()))?;
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Validate magic headers of known OpenWeight model formats (GGUF and SafeTensors).
/// Returns `Some(true)` if valid, `Some(false)` if corrupted/invalid, or `None` for non-weight files.
pub fn check_weight_header(path: &Path) -> Result<Option<bool>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("gguf") => {
            let mut file = File::open(path)?;
            let mut magic = [0u8; 4];
            if file.read_exact(&mut magic).is_err() {
                return Ok(Some(false));
            }
            // GGUF files always begin with ASCII "GGUF".
            Ok(Some(&magic == b"GGUF"))
        }
        Some("safetensors") => {
            let mut file = File::open(path)?;
            let mut len_bytes = [0u8; 8];
            if file.read_exact(&mut len_bytes).is_err() {
                return Ok(Some(false));
            }
            let header_len = u64::from_le_bytes(len_bytes);
            // SafeTensors JSON header must be non-zero and reasonably bounded (< 100 MiB).
            if header_len == 0 || header_len > 100 * 1024 * 1024 {
                return Ok(Some(false));
            }
            let mut header_buf = vec![0u8; header_len as usize];
            if file.read_exact(&mut header_buf).is_err() {
                return Ok(Some(false));
            }
            let valid_json = serde_json::from_slice::<serde_json::Value>(&header_buf)
                .map(|v| v.is_object())
                .unwrap_or(false);
            Ok(Some(valid_json))
        }
        _ => Ok(None),
    }
}

/// Infer the OpenWeight model format from a list of relative file paths.
pub fn detect_format(paths: &[String]) -> ModelFormat {
    let mut has_gguf = false;
    let mut has_safetensors = false;
    let mut has_onnx = false;
    let mut has_pytorch = false;

    for p in paths {
        let lower = p.to_ascii_lowercase();
        if lower.ends_with(".gguf") {
            has_gguf = true;
        } else if lower.ends_with(".safetensors") {
            has_safetensors = true;
        } else if lower.ends_with(".onnx") {
            has_onnx = true;
        } else if lower.ends_with(".bin") || lower.ends_with(".pt") || lower.ends_with(".pth") {
            has_pytorch = true;
        }
    }

    let count = [has_gguf, has_safetensors, has_onnx, has_pytorch]
        .into_iter()
        .filter(|b| *b)
        .count();

    if count > 1 {
        ModelFormat::Mixed
    } else if has_gguf {
        ModelFormat::Gguf
    } else if has_safetensors {
        ModelFormat::Safetensors
    } else if has_onnx {
        ModelFormat::Onnx
    } else if has_pytorch {
        ModelFormat::PyTorch
    } else {
        ModelFormat::Unknown
    }
}

/// Attempt to detect common quantization tags (e.g., Q4_K_M, Q8_0, FP8, BF16) from filenames.
pub fn detect_quantization(paths: &[String]) -> Option<String> {
    const KNOWN_QUANTS: &[&str] = &[
        "Q2_K", "Q3_K_S", "Q3_K_M", "Q3_K_L", "Q4_0", "Q4_K_S", "Q4_K_M", "Q5_0", "Q5_K_S",
        "Q5_K_M", "Q6_K", "Q8_0", "IQ2_XS", "IQ3_M", "IQ4_XS", "FP8", "BF16", "FP16", "F16",
        "AWQ", "GPTQ", "EXL2",
    ];
    for p in paths {
        let upper = p.to_ascii_uppercase();
        for q in KNOWN_QUANTS {
            if upper.contains(q) {
                return Some((*q).to_string());
            }
        }
    }
    None
}

/// Build an OpenWeightManifest by scanning a model file or directory and hashing every file.
pub fn build_manifest(root: &Path, opts: &ManifestBuildOptions) -> Result<OpenWeightManifest> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("path does not exist: {}", root.display()))?;

    let mut file_entries: Vec<(String, PathBuf)> = Vec::new();
    if canonical_root.is_file() {
        let name = canonical_root
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid file name")?
            .to_string();
        file_entries.push((name, canonical_root.clone()));
    } else {
        for entry in WalkDir::new(&canonical_root).follow_links(false) {
            let entry = entry?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry.path().strip_prefix(&canonical_root)?;
            // Skip any existing manifest file so it does not hash itself.
            if rel == Path::new(MANIFEST_FILENAME) {
                continue;
            }
            // Skip hidden OS metadata files such as .DS_Store.
            if entry
                .file_name()
                .to_str()
                .map(|s| s == ".DS_Store")
                .unwrap_or(false)
            {
                continue;
            }
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            file_entries.push((rel_str, entry.path().to_path_buf()));
        }
    }

    if file_entries.is_empty() {
        anyhow::bail!(
            "no files found under {} to build OpenWeight manifest",
            root.display()
        );
    }

    file_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let rel_paths: Vec<String> = file_entries.iter().map(|(r, _)| r.clone()).collect();
    let format = detect_format(&rel_paths);
    let quantization = opts
        .quantization
        .clone()
        .or_else(|| detect_quantization(&rel_paths));

    let mut files = Vec::with_capacity(file_entries.len());
    let mut total_bytes = 0u64;

    for (rel, full_path) in file_entries {
        let meta = std::fs::metadata(&full_path)?;
        let size_bytes = meta.len();
        total_bytes = total_bytes.saturating_add(size_bytes);
        let sha256 = sha256_file(&full_path)?;
        let header_valid = check_weight_header(&full_path)?;
        files.push(ManifestFile {
            path: rel,
            size_bytes,
            sha256,
            header_valid,
        });
    }

    let default_name = canonical_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("openweight-model")
        .to_string();

    Ok(OpenWeightManifest {
        schema_version: 1,
        name: opts.name.clone().unwrap_or(default_name),
        family: opts.family.clone(),
        license: opts
            .license
            .clone()
            .unwrap_or_else(|| "Apache-2.0".to_string()),
        format,
        quantization,
        parameters: opts.parameters.clone(),
        total_bytes,
        files,
    })
}

/// Write `modeltorrent.json` into a directory (or `<file>.modeltorrent.json` for a single file).
pub fn write_manifest(root: &Path, manifest: &OpenWeightManifest) -> Result<PathBuf> {
    let dest = if root.is_dir() {
        root.join(MANIFEST_FILENAME)
    } else {
        let mut os = root.as_os_str().to_os_string();
        os.push(".modeltorrent.json");
        PathBuf::from(os)
    };
    let json = serde_json::to_string_pretty(manifest)?;
    std::fs::write(&dest, json)
        .with_context(|| format!("failed to write manifest to {}", dest.display()))?;
    Ok(dest)
}

/// Load a manifest from a directory or explicit manifest JSON file.
pub fn load_manifest(path: &Path) -> Result<(PathBuf, OpenWeightManifest)> {
    let (base_dir, manifest_path) = if path.is_dir() {
        (path.to_path_buf(), path.join(MANIFEST_FILENAME))
    } else if path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.ends_with(".json"))
        .unwrap_or(false)
    {
        let base = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (base, path.to_path_buf())
    } else {
        let mut os = path.as_os_str().to_os_string();
        os.push(".modeltorrent.json");
        let base = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (base, PathBuf::from(os))
    };

    let raw = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("manifest not found at {}", manifest_path.display()))?;
    let manifest: OpenWeightManifest = serde_json::from_str(&raw)
        .with_context(|| format!("invalid manifest JSON at {}", manifest_path.display()))?;
    Ok((base_dir, manifest))
}

/// Verify every file listed in an OpenWeightManifest against disk contents and weight headers.
pub fn verify_directory(path: &Path) -> Result<VerificationReport> {
    let (base_dir, manifest) = load_manifest(path)?;
    let mut verified_files = 0usize;
    let mut missing_files = Vec::new();
    let mut mismatched_files = Vec::new();
    let mut invalid_headers = Vec::new();

    for entry in &manifest.files {
        // Prevent path traversal from untrusted manifests.
        if entry.path.contains("..") || Path::new(&entry.path).is_absolute() {
            mismatched_files.push(format!("{} (unsafe path)", entry.path));
            continue;
        }
        let full = base_dir.join(&entry.path);
        if !full.exists() {
            missing_files.push(entry.path.clone());
            continue;
        }
        let actual_size = std::fs::metadata(&full)?.len();
        if actual_size != entry.size_bytes {
            mismatched_files.push(format!(
                "{} (size {} != expected {})",
                entry.path, actual_size, entry.size_bytes
            ));
            continue;
        }
        let actual_hash = sha256_file(&full)?;
        if actual_hash != entry.sha256 {
            mismatched_files.push(format!("{} (sha256 mismatch)", entry.path));
            continue;
        }
        if let Some(false) = check_weight_header(&full)? {
            invalid_headers.push(entry.path.clone());
            continue;
        }
        verified_files += 1;
    }

    Ok(VerificationReport {
        model_name: manifest.name,
        total_files: manifest.files.len(),
        verified_files,
        missing_files,
        mismatched_files,
        invalid_headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn manifest_build_and_verify_detects_tampering() {
        let dir = tempdir().unwrap();
        let gguf_path = dir.path().join("demo-7b-Q4_K_M.gguf");
        std::fs::write(&gguf_path, b"GGUF\x03\x00\x00\x00synthetic-openweight-payload").unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"architectures":["LlamaForCausalLM"]}"#,
        )
        .unwrap();

        let manifest = build_manifest(
            dir.path(),
            &ManifestBuildOptions {
                name: Some("demo-openweight-7b".into()),
                family: Some("llama".into()),
                license: Some("Apache-2.0".into()),
                quantization: None,
                parameters: Some("7B".into()),
            },
        )
        .unwrap();

        assert_eq!(manifest.format, ModelFormat::Gguf);
        assert_eq!(manifest.quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.files[1].header_valid, Some(true));

        write_manifest(dir.path(), &manifest).unwrap();

        let report = verify_directory(dir.path()).unwrap();
        assert!(report.is_ok());
        assert_eq!(report.verified_files, 2);

        // Tamper with the weight file and verify failure is caught.
        std::fs::write(&gguf_path, b"GGUF\x03\x00\x00\x00CORRUPTED-openweight-payload").unwrap();
        let tampered = verify_directory(dir.path()).unwrap();
        assert!(!tampered.is_ok());
        assert_eq!(tampered.mismatched_files.len(), 1);
    }

    #[test]
    fn safetensors_header_validation_works() {
        let dir = tempdir().unwrap();
        let st_path = dir.path().join("model.safetensors");
        let header = br#"{"__metadata__":{"format":"pt"}}"#;
        let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(header);
        bytes.extend_from_slice(&[0u8; 16]);
        std::fs::write(&st_path, bytes).unwrap();
        assert_eq!(check_weight_header(&st_path).unwrap(), Some(true));

        let bad_path = dir.path().join("bad.safetensors");
        std::fs::write(&bad_path, b"not-a-safetensor").unwrap();
        assert_eq!(check_weight_header(&bad_path).unwrap(), Some(false));
    }
}
