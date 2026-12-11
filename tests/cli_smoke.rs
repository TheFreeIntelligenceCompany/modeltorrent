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

    let schema_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "schema"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let schema_json: serde_json::Value = serde_json::from_slice(&schema_out).unwrap();
    assert_eq!(schema_json["name"], "modeltorrent");
    assert!(schema_json["mcp_tools"].as_array().unwrap().len() >= 9);

    // Filtered schema for a single command
    let get_schema_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["schema", "--command", "get"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let get_schema: serde_json::Value = serde_json::from_slice(&get_schema_out).unwrap();
    assert_eq!(get_schema["name"], "get");
    assert!(!get_schema["args"].as_array().unwrap().is_empty());

    // MCP introspection commands (`mcp tools --json` and `mcp config`)
    let mcp_tools_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["mcp", "tools", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let mcp_tools: serde_json::Value = serde_json::from_slice(&mcp_tools_out).unwrap();
    assert_eq!(mcp_tools.as_array().unwrap().len(), 13);

    // Config set/show + path + rm flow
    let models_lib = tmp.path().join("library");
    let lib_model = models_lib.join("demo-lib-model");
    std::fs::create_dir_all(&lib_model).unwrap();
    std::fs::write(lib_model.join("demo-Q4_K_M.gguf"), b"GGUF\x03\x00\x00\x00lib").unwrap();

    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "config",
            "set",
            "models-dir",
            models_lib.to_str().unwrap(),
        ])
        .assert()
        .success();

    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "path",
            "demo-lib-model",
            "--weight",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-Q4_K_M.gguf"));

    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "rm",
            "demo-lib-model",
            "--json",
        ])
        .assert()
        .success();
    assert!(!lib_model.exists());

    // `rm .` must never delete models_dir itself
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "rm", "."])
        .assert()
        .code(4);
    assert!(models_lib.exists());

    // Unauthenticated daemon control API must refuse non-loopback bind (exit code 2)
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "daemon",
            "start",
            "--listen",
            "0.0.0.0:7878",
        ])
        .assert()
        .code(2);

    let mcp_cfg_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["mcp", "config"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let mcp_cfg: serde_json::Value = serde_json::from_slice(&mcp_cfg_out).unwrap();
    assert_eq!(mcp_cfg["mcpServers"]["modeltorrent"]["command"], "modeltorrent");

    // Shell completion generation
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["completion", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#compdef modeltorrent"));

    let doc_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--config", cfg_path.to_str().unwrap(), "doctor", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc_json: serde_json::Value = serde_json::from_slice(&doc_out).unwrap();
    assert_eq!(doc_json["tcp_bind_ok"], true);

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

    // 3. Dry-run publish (fast, writes nothing, single valid JSON doc)
    let torrent_out = tmp.path().join("tiny-openweight.torrent");
    let dry_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "publish",
            model_dir.to_str().unwrap(),
            "--license",
            "Apache-2.0",
            "--output",
            torrent_out.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let dry_json: serde_json::Value = serde_json::from_slice(&dry_out).unwrap();
    assert_eq!(dry_json["dry_run"], true);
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

    // 7. Tampering triggers exit code 3 + ONE SINGLE valid JSON document with embedded report details
    std::fs::write(
        model_dir.join("tiny-Q4_K_M.gguf"),
        b"GGUF\x03\x00\x00\x00TAMPERED-openweight-weights",
    )
    .unwrap();
    let fail_out = Command::cargo_bin("modeltorrent")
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
        .get_output()
        .stdout
        .clone();
    let fail_json: serde_json::Value = serde_json::from_slice(&fail_out)
        .expect("failed verify --json must emit exactly one valid JSON document");
    assert_eq!(fail_json["error"]["code"], "verification_failed");
    assert_eq!(fail_json["error"]["exit_code"], 3);
    assert!(fail_json["error"]["details"]["mismatched_files"].is_array());

    // 8. Missing model ID triggers exit code 4 (not_found) + valid single JSON doc
    let nf_out = Command::cargo_bin("modeltorrent")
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
        .get_output()
        .stdout
        .clone();
    let nf_json: serde_json::Value = serde_json::from_slice(&nf_out).unwrap();
    assert_eq!(nf_json["error"]["code"], "not_found");

    // 9. Clap usage error with --json emits valid single JSON doc + exit code 2
    let usage_out = Command::cargo_bin("modeltorrent")
        .unwrap()
        .args(["--json", "get", "a.torrent", "--ndjson"])
        .assert()
        .code(2)
        .get_output()
        .stdout
        .clone();
    let usage_json: serde_json::Value = serde_json::from_slice(&usage_out).unwrap();
    assert_eq!(usage_json["error"]["code"], "usage_error");

    // 10. Combining --only and --verify fails fast with usage error (exit 2)
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "get",
            torrent_out.to_str().unwrap(),
            "--only",
            "Q4_K_M",
            "--verify",
        ])
        .assert()
        .code(2);

    // 11. Metadata-only built-in catalog entry fails fast with exit 4 (no hanging on fake magnet)
    Command::cargo_bin("modeltorrent")
        .unwrap()
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "get",
            "qwen2.5-coder-32b-instruct-q4_k_m",
        ])
        .assert()
        .code(4);
}
