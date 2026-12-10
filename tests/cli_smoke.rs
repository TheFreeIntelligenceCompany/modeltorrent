use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::tempdir;

#[test]
fn cli_search_publish_info_verify_flow() {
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

    // 1. Search built-in OpenWeight catalog
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "search", "qwen", "--format", "gguf"])
        .assert()
        .success()
        .stdout(predicate::str::contains("qwen2.5-coder-32b-instruct-q4_k_m"));

    // 2. Publish local OpenWeight model (creates modeltorrent.json + .torrent)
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
            "--license",
            "Apache-2.0",
            "--no-default-trackers",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("magnet:?xt=urn:btih:"));

    assert!(torrent_out.exists());
    assert!(model_dir.join("modeltorrent.json").exists());

    // 3. Inspect the generated .torrent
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

    // 4. Verify the OpenWeight model directory against modeltorrent.json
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
}
