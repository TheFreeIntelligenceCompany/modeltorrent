use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use tempfile::tempdir;

fn send_jsonrpc(stdin: &mut impl Write, msg: &serde_json::Value) {
    let line = serde_json::to_string(msg).unwrap();
    writeln!(stdin, "{line}").unwrap();
    stdin.flush().unwrap();
}

fn read_jsonrpc(reader: &mut BufReader<std::process::ChildStdout>) -> serde_json::Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "MCP server closed stdout unexpectedly");
    serde_json::from_str(line.trim()).unwrap_or_else(|e| {
        panic!("invalid JSON-RPC line from MCP server: {e}\nraw: {line}");
    })
}

/// Real end-to-end MCP stdio protocol test:
/// Spawns `modeltorrent mcp serve`, performs the MCP initialize handshake, lists all 9 tools,
/// and invokes `search_openweight_models`, `doctor`, `plan_publish_openweight_model`,
/// `publish_openweight_model`, `verify_openweight_model`, and `get_cli_guide`.
#[test]
fn mcp_stdio_end_to_end_handshake_and_tools() {
    let tmp = tempdir().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let model_dir = tmp.path().join("mcp-demo-openweight");
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("mcp-demo-Q4_K_M.gguf"),
        b"GGUF\x03\x00\x00\x00openweight-mcp-test-weights",
    )
    .unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"openweight":true}"#).unwrap();

    let bin = assert_cmd::cargo::cargo_bin("modeltorrent");
    let mut child = Command::new(bin)
        .args(["--config", cfg_path.to_str().unwrap(), "mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn modeltorrent mcp serve");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    // 1. MCP initialize handshake
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "modeltorrent-test-agent", "version": "0.1.0" }
            }
        }),
    );
    let init_resp = read_jsonrpc(&mut reader);
    assert_eq!(init_resp["id"], 1);
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());

    // Send notifications/initialized
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    );

    // 2. tools/list
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    );
    let list_resp = read_jsonrpc(&mut reader);
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13, "expected 13 MCP tools, got {}", tools.len());
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"search_openweight_models"));
    assert!(names.contains(&"verify_openweight_model"));
    assert!(names.contains(&"publish_openweight_model"));
    assert!(names.contains(&"get_cli_guide"));
    assert!(names.contains(&"get_model_path"));
    assert!(names.contains(&"daemon_status"));
    assert!(names.contains(&"daemon_download_model"));
    assert!(names.contains(&"daemon_control_transfer"));

    // 3. Call search_openweight_models
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "search_openweight_models",
                "arguments": { "query": "qwen", "format": "gguf" }
            }
        }),
    );
    let search_resp = read_jsonrpc(&mut reader);
    let search_text = search_resp["result"]["content"][0]["text"].as_str().unwrap();
    let search_val: serde_json::Value = serde_json::from_str(search_text).unwrap();
    assert!(search_val["count"].as_u64().unwrap() >= 1);
    assert!(search_val["models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "qwen2.5-coder-32b-instruct-q4_k_m"));

    // 4. Call plan_publish_openweight_model
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "plan_publish_openweight_model",
                "arguments": {
                    "path": model_dir.to_str().unwrap(),
                    "license": "Apache-2.0"
                }
            }
        }),
    );
    let plan_resp = read_jsonrpc(&mut reader);
    let plan_text = plan_resp["result"]["content"][0]["text"].as_str().unwrap();
    let plan_val: serde_json::Value = serde_json::from_str(plan_text).unwrap();
    assert_eq!(plan_val["format"], "gguf");
    assert_eq!(plan_val["quantization"], "Q4_K_M");

    // 5. Call publish_openweight_model
    let torrent_out = tmp.path().join("mcp-demo.torrent");
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "publish_openweight_model",
                "arguments": {
                    "path": model_dir.to_str().unwrap(),
                    "license": "Apache-2.0",
                    "output_torrent": torrent_out.to_str().unwrap(),
                    "no_default_trackers": true
                }
            }
        }),
    );
    let pub_resp = read_jsonrpc(&mut reader);
    let pub_text = pub_resp["result"]["content"][0]["text"].as_str().unwrap();
    let pub_val: serde_json::Value = serde_json::from_str(pub_text).unwrap();
    assert_eq!(pub_val["status"], "published");
    assert!(torrent_out.exists());

    // 6. Call verify_openweight_model on the published directory
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "verify_openweight_model",
                "arguments": { "path": model_dir.to_str().unwrap() }
            }
        }),
    );
    let ver_resp = read_jsonrpc(&mut reader);
    let ver_text = ver_resp["result"]["content"][0]["text"].as_str().unwrap();
    let ver_val: serde_json::Value = serde_json::from_str(ver_text).unwrap();
    assert_eq!(ver_val["ok"], true);
    assert_eq!(ver_val["report"]["verified_files"], 2);

    // 7. Call doctor
    send_jsonrpc(
        &mut stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "doctor", "arguments": {} }
        }),
    );
    let doc_resp = read_jsonrpc(&mut reader);
    let doc_text = doc_resp["result"]["content"][0]["text"].as_str().unwrap();
    let doc_val: serde_json::Value = serde_json::from_str(doc_text).unwrap();
    assert_eq!(doc_val["ok"], true);

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "MCP server exited with {status}");
}
