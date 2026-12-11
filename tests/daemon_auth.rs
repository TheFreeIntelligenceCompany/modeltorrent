//! Control API hardening: loopback Host check, browser (Origin / Sec-Fetch-Site) rejection,
//! bearer-token auth, and the on-disk token file rules.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use modeltorrent::daemon::{build_daemon_router, DaemonClient, DaemonConfig, DaemonState};
use modeltorrent::daemon_auth::{load_or_create_token, read_token_file};
use modeltorrent::manifest::{build_manifest, write_manifest, ManifestBuildOptions};
use tempfile::tempdir;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Harness {
    addr: SocketAddr,
    weight_path: PathBuf,
    state: DaemonState,
    server: tokio::task::JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

async fn start_daemon() -> Harness {
    let tmp = tempdir().unwrap();
    let model_dir = tmp.path().join("auth-openweight");
    std::fs::create_dir_all(&model_dir).unwrap();
    let weight_path = model_dir.join("weights.gguf");
    let mut gguf = b"GGUF".to_vec();
    gguf.extend_from_slice(&[0u8; 64]);
    std::fs::write(&weight_path, &gguf).unwrap();
    let manifest = build_manifest(
        &model_dir,
        &ManifestBuildOptions {
            name: Some("auth-openweight".into()),
            license: Some("Apache-2.0".into()),
            family: None,
            parameters: None,
            quantization: None,
        },
    )
    .unwrap();
    write_manifest(&model_dir, &manifest).unwrap();

    let state = DaemonState::start(DaemonConfig {
        models_dir: tmp.path().to_path_buf(),
        persistence_dir: None,
        control_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        bt_listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        disable_dht: true,
        disable_trackers: true,
        enable_upnp: false,
        auto_seed: true,
        hub_url: None,
        advertise_peer: None,
        seeder_id: None,
        download_limit_bps: None,
        upload_limit_bps: None,
    })
    .await
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_daemon_router(state.clone(), TOKEN.to_string());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Harness {
        addr,
        weight_path,
        state,
        server,
        _tmp: tmp,
    }
}

/// Send a raw HTTP request (full control over Host / version) and return the status code.
async fn raw_status(addr: SocketAddr, request: String) -> u16 {
    tokio::task::spawn_blocking(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf).unwrap();
        let line = String::from_utf8_lossy(&buf[..n]).to_string();
        line.split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or_else(|| panic!("bad status line: {line:?}"))
    })
    .await
    .unwrap()
}

fn get_status(host: &str, extra: &str) -> String {
    format!(
        "GET /v1/status HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n"
    )
}

fn bearer() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

#[tokio::test]
async fn control_api_requires_loopback_host_no_browser_and_bearer_token() {
    let h = start_daemon().await;
    let a = h.addr;
    let host = a.to_string();

    // Token checks (401)
    assert_eq!(raw_status(a, get_status(&host, "")).await, 401, "missing token");
    assert_eq!(
        raw_status(a, get_status(&host, "Authorization: Bearer wrong\r\n")).await,
        401,
        "wrong token"
    );
    let truncated = format!("Authorization: Bearer {}\r\n", &TOKEN[..63]);
    assert_eq!(raw_status(a, get_status(&host, &truncated)).await, 401, "prefix token");
    assert_eq!(raw_status(a, get_status(&host, &bearer())).await, 200, "correct token");

    // Loopback Host forms are accepted
    for ok_host in [
        "127.0.0.1".to_string(),
        format!("127.0.0.1:{}", a.port()),
        "localhost".to_string(),
        format!("LocalHost:{}", a.port()),
        "[::1]".to_string(),
        format!("[::1]:{}", a.port()),
    ] {
        assert_eq!(
            raw_status(a, get_status(&ok_host, &bearer())).await,
            200,
            "host {ok_host}"
        );
    }

    // Non-loopback Host (DNS rebinding) is refused even with the right token (403)
    for bad_host in [
        "evil.example".to_string(),
        format!("evil.example:{}", a.port()),
        "localhost.evil.example".to_string(),
        "127.0.0.1.evil.example".to_string(),
        "0.0.0.0".to_string(),
        "192.168.1.10".to_string(),
        "[::ffff:127.0.0.1]".to_string(),
        "localhost.".to_string(),
        "127.0.0.1:abc".to_string(),
    ] {
        assert_eq!(
            raw_status(a, get_status(&bad_host, &bearer())).await,
            403,
            "host {bad_host:?}"
        );
    }
    assert_eq!(
        raw_status(
            a,
            format!(
                "GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: evil.example\r\n{}Connection: close\r\n\r\n",
                bearer()
            )
        )
        .await,
        403,
        "duplicate Host headers"
    );

    // HTTP/1.0 without a Host header is refused
    assert_eq!(
        raw_status(
            a,
            format!("GET /v1/status HTTP/1.0\r\n{}\r\n", bearer())
        )
        .await,
        403,
        "HTTP/1.0 with no Host"
    );

    // Browser requests are refused (403), with or without a token
    assert_eq!(
        raw_status(a, get_status(&host, "Origin: https://evil.example\r\n")).await,
        403,
        "evil origin, no token"
    );
    assert_eq!(
        raw_status(
            a,
            get_status(&host, &format!("Origin: https://evil.example\r\n{}", bearer()))
        )
        .await,
        403,
        "evil origin with correct token"
    );
    assert_eq!(
        raw_status(a, get_status(&host, &format!("Origin: null\r\n{}", bearer()))).await,
        403,
        "null origin"
    );
    assert_eq!(
        raw_status(
            a,
            get_status(&host, &format!("Sec-Fetch-Site: cross-site\r\n{}", bearer()))
        )
        .await,
        403,
        "cross-site fetch metadata"
    );
    assert_eq!(
        raw_status(
            a,
            get_status(&host, &format!("Sec-Fetch-Site: none\r\n{}", bearer()))
        )
        .await,
        200,
        "Sec-Fetch-Site: none (user-typed URL) is allowed with token"
    );

    // Rich 403 / 401 bodies use the daemon's JSON error shape
    let resp = reqwest::Client::new()
        .get(format!("http://{a}/v1/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["error"].is_string());

    // Unauthenticated DELETE ... ?delete_files=true is refused and files survive
    let client = DaemonClient::with_token(&format!("http://{a}"), TOKEN.to_string()).unwrap();
    let st = client.status().await.unwrap();
    assert_eq!(st.torrent_count, 1);
    let id = st.torrents[0].id;
    let del = reqwest::Client::new()
        .delete(format!("http://{a}/v1/torrents/{id}?delete_files=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status().as_u16(), 401);
    let del_rebind = raw_status(
        a,
        format!(
            "DELETE /v1/torrents/{id}?delete_files=true HTTP/1.1\r\nHost: attacker.example:{}\r\nConnection: close\r\n\r\n",
            a.port()
        ),
    )
    .await;
    assert_eq!(del_rebind, 403);
    assert!(h.weight_path.exists(), "model files must survive unauthenticated DELETE");
    assert_eq!(client.status().await.unwrap().torrent_count, 1);

    // Every route is behind the middleware
    for (method, path) in [
        ("POST", "/v1/torrents/add".to_string()),
        ("POST", "/v1/torrents/rescan".to_string()),
        ("GET", format!("/v1/torrents/{id}/verify")),
        ("POST", format!("/v1/torrents/{id}/pause")),
        ("POST", format!("/v1/torrents/{id}/resume")),
        ("GET", "/v1/does-not-exist".to_string()),
    ] {
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(raw_status(a, req).await, 401, "{method} {path}");
    }

    // A client with the wrong token gets a clear error
    let bad = DaemonClient::with_token(&format!("http://{a}"), "f".repeat(64)).unwrap();
    let err = bad.status().await.unwrap_err().to_string();
    assert!(err.contains("401"), "{err}");

    h.server.abort();
    h.state.stop().await;
}

#[cfg(unix)]
fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn token_file_is_created_0600_reused_and_insecure_files_refused() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    let path = tmp.path().join("nested").join("daemon.token");

    let t1 = load_or_create_token(&path).unwrap();
    assert_eq!(t1.len(), 64);
    assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(mode_of(&path), 0o600);
    // No leftover temp files next to the token.
    let siblings: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(siblings.len(), 1);

    // Reused on next start; readable by clients.
    assert_eq!(load_or_create_token(&path).unwrap(), t1);
    assert_eq!(read_token_file(&path).unwrap(), t1);

    // Two fresh tokens differ.
    let other = load_or_create_token(&tmp.path().join("other.token")).unwrap();
    assert_ne!(other, t1);

    // Group/world-readable token is refused (not silently fixed or used).
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = read_token_file(&path).unwrap_err().to_string();
    assert!(err.contains("permissions"), "{err}");
    let err = load_or_create_token(&path).unwrap_err().to_string();
    assert!(err.contains("permissions"), "{err}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(read_token_file(&path).is_err());

    // A symlinked token file is refused even if the target is 0600.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = tmp.path().join("link.token");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let err = read_token_file(&link).unwrap_err().to_string();
    assert!(err.contains("symlink"), "{err}");
    assert!(load_or_create_token(&link).is_err());

    // Empty / garbage token file is refused.
    let short = tmp.path().join("short.token");
    std::fs::write(&short, "abc").unwrap();
    std::fs::set_permissions(&short, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(read_token_file(&short).is_err());

    // Missing file error names the path.
    let missing = tmp.path().join("missing.token");
    let err = read_token_file(&missing).unwrap_err().to_string();
    assert!(err.contains(&missing.display().to_string()), "{err}");
}

#[cfg(unix)]
#[test]
fn cli_daemon_status_works_end_to_end_with_auto_loaded_token() {
    use std::process::{Command, Stdio};

    let home = tempdir().unwrap();
    let models = home.path().join("models");
    std::fs::create_dir_all(&models).unwrap();
    let ready = home.path().join("ready.json");
    let bin = assert_cmd::cargo::cargo_bin("modeltorrent");

    let with_env = |cmd: &mut Command, home: &Path| {
        cmd.env("HOME", home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("MODELTORRENT_CONFIG")
            .env_remove("MODELTORRENT_DAEMON_URL")
            .env_remove("MODELTORRENT_DAEMON_TOKEN")
            .env("MODELTORRENT_DIR", &models);
    };

    let mut start = Command::new(&bin);
    start.args([
        "daemon",
        "start",
        "--listen",
        "127.0.0.1:0",
        "--bt-port",
        "0",
        "--no-dht",
        "--no-trackers",
        "--no-upnp",
        "--ready-file",
        ready.to_str().unwrap(),
    ]);
    with_env(&mut start, home.path());
    let mut child = start.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !ready.exists() {
        assert!(std::time::Instant::now() < deadline, "daemon never became ready");
        if let Some(code) = child.try_wait().unwrap() {
            panic!("daemon exited early: {code}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let ready_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&ready).unwrap()).unwrap();
    let port = ready_json["control_port"].as_u64().unwrap();
    let url = format!("http://127.0.0.1:{port}");
    assert!(
        !std::fs::read_to_string(&ready).unwrap().contains("token\""),
        "ready file must not include the token"
    );

    let result = std::panic::catch_unwind(|| {
        // The token lives next to config.json (dirs::config_dir()/modeltorrent/daemon.token).
        let cfg_dir = if cfg!(target_os = "macos") {
            home.path().join("Library/Application Support/modeltorrent")
        } else {
            home.path().join(".config/modeltorrent")
        };
        let token_path = cfg_dir.join("daemon.token");
        assert_eq!(mode_of(&token_path), 0o600);
        let token = std::fs::read_to_string(&token_path).unwrap();

        let mut status = Command::new(&bin);
        status.args(["--json", "daemon", "--addr", &url, "status"]);
        with_env(&mut status, home.path());
        let out = status.output().unwrap();
        assert!(
            out.status.success(),
            "daemon status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let st: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(st["ok"], true);
        assert!(!String::from_utf8_lossy(&out.stdout).contains(token.trim()));

        // A client whose HOME has no token gets a clear error naming the token path.
        let other_home = tempdir().unwrap();
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", &url, "status"]);
        with_env(&mut status, other_home.path());
        let out = status.output().unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("daemon.token"), "{stderr}");
        assert!(stderr.contains("running"), "{stderr}");

        // MODELTORRENT_DAEMON_TOKEN override works for clients.
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", &url, "status"]);
        with_env(&mut status, other_home.path());
        status.env("MODELTORRENT_DAEMON_TOKEN", token.trim());
        assert!(status.output().unwrap().status.success());

        // The auto-loaded token is never sent to a non-loopback URL.
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", "http://203.0.113.1:7878", "status"]);
        with_env(&mut status, home.path());
        let out = status.output().unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("loopback"), "{stderr}");
    });

    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
