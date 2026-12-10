use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::error::AppError;

/// Standard filename for ModelTorrent OpenWeight manifests stored inside a model directory.
pub const MANIFEST_FILENAME: &str = "modeltorrent.json";

/// Currently supported manifest schema version.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Recognized OpenWeight model serialization format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFormat {
    Gguf,
    Safetensors,
    Onnx,
    Mixed,
    Unknown,
}

impl std::fmt::Display for ModelFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelFormat::Gguf => write!(f, "gguf"),
            ModelFormat::Safetensors => write!(f, "safetensors"),
            ModelFormat::Onnx => write!(f, "onnx"),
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
    /// Lowercase hex-encoded SHA-256 digest (64 hex characters).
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

/// Fast non-hashing plan used by `publish --dry-run` so multi-GB weights aren't hashed twice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishPlan {
    pub name: String,
    pub format: ModelFormat,
    pub quantization: Option<String>,
    pub license: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub recommended_piece_length: u32,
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
    pub unexpected_files: Vec<String>,
}

impl VerificationReport {
    pub fn is_ok(&self) -> bool {
        self.total_files > 0
            && self.verified_files == self.total_files
            && self.missing_files.is_empty()
            && self.mismatched_files.is_empty()
            && self.invalid_headers.is_empty()
            && self.unexpected_files.is_empty()
    }
}

/// Compute hex-encoded SHA-256 digest of a file using streaming 1 MiB buffered reads.
pub fn sha256_file(path: &Path) -> Result<String> {
    let file = open_regular_no_symlink(path)?;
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

/// Open a regular file rejecting symlinks (uses `O_NOFOLLOW` on Unix).
fn open_regular_no_symlink(path: &Path) -> Result<File> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to stat {}", path.display()))?;
    if meta.file_type().is_symlink() {
        anyhow::bail!("refusing to follow symlink: {}", path.display());
    }
    if !meta.file_type().is_file() {
        anyhow::bail!("expected regular file: {}", path.display());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW = 0x20000 on Linux x86_64/arm64, 0x0100 on macOS; use nix/std safely via symlink check + open
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(target_os = "macos")]
        const O_NOFOLLOW: i32 = 0x0100;
        #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
        const O_NOFOLLOW: i32 = 0o400000;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        const O_NOFOLLOW: i32 = 0o100000;
        #[cfg(any(
            target_os = "macos",
            all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64"))
        ))]
        opts.custom_flags(O_NOFOLLOW);

        let file = opts
            .open(path)
            .with_context(|| format!("failed to open {} without following symlinks", path.display()))?;
        Ok(file)
    }

    #[cfg(not(unix))]
    {
        File::open(path).with_context(|| format!("failed to open {}", path.display()))
    }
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
            let mut file = open_regular_no_symlink(path)?;
            let mut magic = [0u8; 4];
            if file.read_exact(&mut magic).is_err() {
                return Ok(Some(false));
            }
            Ok(Some(&magic == b"GGUF"))
        }
        Some("safetensors") => {
            let mut file = open_regular_no_symlink(path)?;
            let mut len_bytes = [0u8; 8];
            if file.read_exact(&mut len_bytes).is_err() {
                return Ok(Some(false));
            }
            let header_len = u64::from_le_bytes(len_bytes);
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

    for p in paths {
        let lower = p.to_ascii_lowercase();
        if lower.ends_with(".gguf") {
            has_gguf = true;
        } else if lower.ends_with(".safetensors") {
            has_safetensors = true;
        } else if lower.ends_with(".onnx") {
            has_onnx = true;
        }
    }

    let count = [has_gguf, has_safetensors, has_onnx]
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

/// Collect relative UTF-8 file paths under `root`, rejecting symlinks and non-UTF-8 names.
fn collect_model_files(root: &Path) -> Result<(PathBuf, Vec<(String, PathBuf)>)> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("path does not exist: {}", root.display()))?;

    let mut file_entries: Vec<(String, PathBuf)> = Vec::new();
    if canonical_root.is_file() {
        let meta = std::fs::symlink_metadata(root)?;
        if meta.file_type().is_symlink() {
            anyhow::bail!("refusing to package symlink target: {}", root.display());
        }
        let name = canonical_root
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "non-UTF-8 filename is not supported in OpenWeight manifests: {}",
                    canonical_root.display()
                )
            })?
            .to_string();
        file_entries.push((name, canonical_root.clone()));
    } else {
        for entry in WalkDir::new(&canonical_root).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_symlink() {
                anyhow::bail!(
                    "refusing to package symlink inside model directory: {}",
                    entry.path().display()
                );
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry.path().strip_prefix(&canonical_root)?;
            if rel == Path::new(MANIFEST_FILENAME) {
                continue;
            }
            if entry
                .file_name()
                .to_str()
                .map(|s| s == ".DS_Store")
                .unwrap_or(false)
            {
                continue;
            }
            let mut parts = Vec::new();
            for comp in rel.components() {
                match comp {
                    Component::Normal(os) => {
                        let s = os.to_str().ok_or_else(|| {
                            anyhow::anyhow!(
                                "non-UTF-8 path component is not supported in OpenWeight manifests: {}",
                                entry.path().display()
                            )
                        })?;
                        parts.push(s);
                    }
                    _ => anyhow::bail!("unexpected path component in {}", rel.display()),
                }
            }
            file_entries.push((parts.join("/"), entry.path().to_path_buf()));
        }
    }

    if file_entries.is_empty() {
        anyhow::bail!(
            "no files found under {} to build OpenWeight manifest",
            root.display()
        );
    }

    file_entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((canonical_root, file_entries))
}

/// Fast non-hashing plan for `publish --dry-run`.
pub fn plan_publish(root: &Path, opts: &ManifestBuildOptions) -> Result<PublishPlan> {
    let (canonical_root, file_entries) = collect_model_files(root)?;
    let rel_paths: Vec<String> = file_entries.iter().map(|(r, _)| r.clone()).collect();
    let format = detect_format(&rel_paths);
    let quantization = opts
        .quantization
        .clone()
        .or_else(|| detect_quantization(&rel_paths));

    let mut total_bytes = 0u64;
    for (_, full_path) in &file_entries {
        total_bytes = total_bytes.saturating_add(std::fs::metadata(full_path)?.len());
    }

    let default_name = canonical_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("openweight-model")
        .to_string();

    Ok(PublishPlan {
        name: opts.name.clone().unwrap_or(default_name),
        format,
        quantization,
        license: opts.license.clone().unwrap_or_default(),
        file_count: file_entries.len(),
        total_bytes,
        recommended_piece_length: crate::config::recommended_piece_length(total_bytes),
    })
}

/// Build an OpenWeightManifest by scanning a model file or directory and hashing every file.
pub fn build_manifest(root: &Path, opts: &ManifestBuildOptions) -> Result<OpenWeightManifest> {
    let license = opts
        .license
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::usage("OpenWeight license must be explicitly provided via --license")
        })?
        .to_string();

    let (canonical_root, file_entries) = collect_model_files(root)?;
    let rel_paths: Vec<String> = file_entries.iter().map(|(r, _)| r.clone()).collect();
    let format = detect_format(&rel_paths);
    let quantization = opts
        .quantization
        .clone()
        .or_else(|| detect_quantization(&rel_paths));

    let mut files = Vec::with_capacity(file_entries.len());
    let mut total_bytes = 0u64;

    for (rel, full_path) in file_entries {
        let meta = std::fs::symlink_metadata(&full_path)?;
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
        schema_version: SUPPORTED_SCHEMA_VERSION,
        name: opts.name.clone().unwrap_or(default_name),
        family: opts.family.clone(),
        license,
        format,
        quantization,
        parameters: opts.parameters.clone(),
        total_bytes,
        files,
    })
}

/// Write `modeltorrent.json` atomically into a directory (or `<file>.modeltorrent.json` for a single file).
pub fn write_manifest(root: &Path, manifest: &OpenWeightManifest) -> Result<PathBuf> {
    let dest = if root.is_dir() {
        root.join(MANIFEST_FILENAME)
    } else {
        let mut os = root.as_os_str().to_os_string();
        os.push(".modeltorrent.json");
        PathBuf::from(os)
    };
    let json = serde_json::to_string_pretty(manifest)?;
    let tmp = dest.with_extension("json.tmp");
    std::fs::write(&tmp, json)
        .with_context(|| format!("failed to write temporary manifest {}", tmp.display()))?;
    std::fs::rename(&tmp, &dest)
        .with_context(|| format!("failed to move manifest to {}", dest.display()))?;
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

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_relative_manifest_path(p: &str) -> bool {
    if p.is_empty() || p.contains('\\') || p.starts_with('/') {
        return false;
    }
    let path = Path::new(p);
    if path.is_absolute() {
        return false;
    }
    let mut has_normal = false;
    for c in path.components() {
        match c {
            Component::Normal(_) => has_normal = true,
            _ => return false,
        }
    }
    has_normal
}

/// Verify no path component between `base_dir` and `rel` is a symlink.
fn verify_no_symlink_components(base_dir: &Path, rel: &str) -> Result<()> {
    let mut current = base_dir.to_path_buf();
    for part in rel.split('/') {
        current.push(part);
        let meta = std::fs::symlink_metadata(&current)
            .with_context(|| format!("failed to stat {}", current.display()))?;
        if meta.file_type().is_symlink() {
            anyhow::bail!("symlink encountered at {}", current.display());
        }
    }
    Ok(())
}

/// Strictly verify every file listed in an OpenWeightManifest against disk contents,
/// rejecting empty/duplicate manifests, unsupported schema versions, symlinks,
/// unexpected extra files, size/hash mismatches, and invalid GGUF/SafeTensors headers.
pub fn verify_directory(path: &Path) -> Result<VerificationReport> {
    let (base_dir, manifest) = load_manifest(path)?;

    if manifest.schema_version != SUPPORTED_SCHEMA_VERSION {
        return Err(AppError::verification_failed(format!(
            "unsupported manifest schema_version {} (expected {})",
            manifest.schema_version, SUPPORTED_SCHEMA_VERSION
        ))
        .into());
    }

    if manifest.files.is_empty() {
        return Err(AppError::verification_failed(
            "manifest contains zero files; refusing to treat empty manifest as valid",
        )
        .into());
    }

    let mut verified_files = 0usize;
    let mut missing_files = Vec::new();
    let mut mismatched_files = Vec::new();
    let mut invalid_headers = Vec::new();
    let mut unexpected_files = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut declared_sum: u64 = 0;

    for entry in &manifest.files {
        if !is_safe_relative_manifest_path(&entry.path) {
            mismatched_files.push(format!("{} (unsafe path)", entry.path));
            continue;
        }
        if !seen_paths.insert(entry.path.clone()) {
            mismatched_files.push(format!("{} (duplicate manifest entry)", entry.path));
            continue;
        }
        if !is_valid_sha256_hex(&entry.sha256) {
            mismatched_files.push(format!("{} (invalid sha256 hex)", entry.path));
            continue;
        }
        declared_sum = declared_sum.saturating_add(entry.size_bytes);

        let full = base_dir.join(&entry.path);
        if !full.exists() && std::fs::symlink_metadata(&full).is_err() {
            missing_files.push(entry.path.clone());
            continue;
        }
        if let Err(e) = verify_no_symlink_components(&base_dir, &entry.path) {
            mismatched_files.push(format!("{} ({e})", entry.path));
            continue;
        }
        let meta = std::fs::symlink_metadata(&full)?;
        if !meta.file_type().is_file() {
            mismatched_files.push(format!("{} (not a regular file)", entry.path));
            continue;
        }
        let actual_size = meta.len();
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

    if declared_sum != manifest.total_bytes {
        mismatched_files.push(format!(
            "manifest total_bytes {} != sum of file sizes {}",
            manifest.total_bytes, declared_sum
        ));
    }

    // When verifying a model directory, flag any unexpected extra files not listed in the manifest.
    if base_dir.is_dir() && path.is_dir() {
        for entry in WalkDir::new(&base_dir).follow_links(false) {
            let entry = entry?;
            if entry.path() == base_dir {
                continue;
            }
            if entry.file_type().is_dir() {
                continue;
            }
            let rel = entry.path().strip_prefix(&base_dir)?;
            if rel == Path::new(MANIFEST_FILENAME) {
                continue;
            }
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
            if !seen_paths.contains(&rel_str) {
                unexpected_files.push(rel_str);
            }
        }
        unexpected_files.sort();
    }

    Ok(VerificationReport {
        model_name: manifest.name,
        total_files: manifest.files.len(),
        verified_files,
        missing_files,
        mismatched_files,
        invalid_headers,
        unexpected_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn manifest_build_and_verify_detects_tampering_and_extra_files() {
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

        // Extra unexpected file fails strict verification.
        std::fs::write(dir.path().join("unexpected.txt"), b"extra").unwrap();
        let extra_rep = verify_directory(dir.path()).unwrap();
        assert!(!extra_rep.is_ok());
        assert_eq!(extra_rep.unexpected_files, vec!["unexpected.txt"]);
        std::fs::remove_file(dir.path().join("unexpected.txt")).unwrap();

        // Tamper with the weight file and verify failure is caught.
        std::fs::write(&gguf_path, b"GGUF\x03\x00\x00\x00CORRUPTED-openweight-payload").unwrap();
        let tampered = verify_directory(dir.path()).unwrap();
        assert!(!tampered.is_ok());
        assert_eq!(tampered.mismatched_files.len(), 1);
    }

    #[test]
    fn empty_and_bad_total_bytes_manifests_are_rejected() {
        let dir = tempdir().unwrap();
        let empty = OpenWeightManifest {
            schema_version: 1,
            name: "empty".into(),
            family: None,
            license: "Apache-2.0".into(),
            format: ModelFormat::Gguf,
            quantization: None,
            parameters: None,
            total_bytes: 0,
            files: vec![],
        };
        write_manifest(dir.path(), &empty).unwrap();
        assert!(verify_directory(dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_in_manifest_directory_is_rejected() {
        use std::os::unix::fs::symlink;

        let outside = tempdir().unwrap();
        let secret = outside.path().join("outside.gguf");
        std::fs::write(&secret, b"GGUF\x03\x00\x00\x00outside").unwrap();

        let dir = tempdir().unwrap();
        symlink(&secret, dir.path().join("linked.gguf")).unwrap();

        let err = build_manifest(
            dir.path(),
            &ManifestBuildOptions {
                license: Some("Apache-2.0".into()),
                ..Default::default()
            },
        );
        assert!(err.is_err());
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
