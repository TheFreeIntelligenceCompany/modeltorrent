use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::tempdir;

#[test]
fn cli_search_publish_info_verify_and_self_docs_flow() {
    let tmp = tempdir().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let model_dir = tmp.path().join("tiny-openweight");
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("tiny-Q4_K_M.gguf"),
        b"GGUF\x03\x00\x00\x00hello-openweight-weights",
    )
    .unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"openweight":true}"#).unwrap();

    // 1. Self-documenting commands: guide, schema, doctor
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "guide"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DISCOVER OPENWEIGHT MODELS"));

    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "schema"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"verification_failed\""));

    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "doctor", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"tcp_bind_ok\": true"));

    // 2. Search built-in OpenWeight catalog
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "search",
            "qwen",
            "--format",
            "gguf",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("qwen2.5-coder-32b-instruct-q4_k_m"));

    // 3. Dry-run publish (writes nothing)
    let torrent_out = tmp.path().join("tiny-openweight.torrent");
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "publish",
            model_dir.to_str().unwrap(),
            "--output",
            torrent_out.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"dry_run\": true"));
    assert!(!torrent_out.exists());

    // 4. Real publish (creates modeltorrent.json + .torrent)
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "publish",
            model_dir.to_str().unwrap(),
            "--output",
            torrent_out.to_str().unwrap(),
            "--license",
            "Apache-2.0",
            "--no-default-trackers",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("magnet:?xt=urn:btih:"));

    assert!(torrent_out.exists());
    assert!(model_dir.join("modeltorrent.json").exists());

    // 5. Inspect the generated .torrent
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "info",
            torrent_out.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("tiny-Q4_K_M.gguf"));

    // 6. Verify passes (exit code 0)
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "verify",
            model_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Verification [PASS]"));

    // 7. Tampering triggers deterministic exit code 3 (verification_failed) + JSON error
    std::fs::write(
        model_dir.join("tiny-Q4_K_M.gguf"),
        b"GGUF\x03\x00\x00\x00TAMPERED-openweight-weights",
    )
    .unwrap();
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "verify",
            model_dir.to_str().unwrap(),
        ])
        .assert()
        .code(3)
        .stdout(predicate::str::contains("\"code\": \"verification_failed\""));

    // 8. Missing model ID triggers deterministic exit code 4 (not_found)
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "info",
            "nonexistent-openweight-model",
        ])
        .assert()
        .code(4)
        .stdout(predicate::str::contains("\"code\": \"not_found\""));
}
