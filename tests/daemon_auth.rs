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
    // HTTP/1.1 absolute-form target with no Host header: the URI authority alone is not enough.
    assert_eq!(
        raw_status(
            a,
            format!(
                "GET http://127.0.0.1:{}/v1/status HTTP/1.1\r\n{}Connection: close\r\n\r\n",
                a.port(),
                bearer()
            )
        )
        .await,
        403,
        "HTTP/1.1 absolute-form with no Host"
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
    // A pre-existing file with the old PID-based temp name must not be unlinked.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let decoy = path
        .parent()
        .unwrap()
        .join(format!(".daemon.token.{}.tmp", std::process::id()));
    std::fs::write(&decoy, "not mine").unwrap();

    let t1 = load_or_create_token(&path).unwrap();
    assert_eq!(t1.len(), 64);
    assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(mode_of(&path), 0o600);
    assert_eq!(std::fs::read_to_string(&decoy).unwrap(), "not mine");
    // No leftover temp files next to the token (only the token and the decoy).
    let siblings: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(siblings.len(), 2);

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

    // An over-long token file is refused, not silently truncated.
    let long = tmp.path().join("long.token");
    std::fs::write(&long, "a".repeat(5000)).unwrap();
    std::fs::set_permissions(&long, std::fs::Permissions::from_mode(0o600)).unwrap();
    let err = read_token_file(&long).unwrap_err().to_string();
    assert!(err.contains("too long"), "{err}");
    let long = tmp.path().join("long2.token");
    std::fs::write(&long, "a".repeat(300)).unwrap();
    std::fs::set_permissions(&long, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(read_token_file(&long).is_err());

    // A FIFO at the token path is refused promptly instead of hanging the open.
    let fifo = tmp.path().join("fifo.token");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let fifo2 = fifo.clone();
    std::thread::spawn(move || {
        let _ = tx.send(read_token_file(&fifo2).map_err(|e| e.to_string()));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reading a FIFO token file hung");
    assert!(res.unwrap_err().contains("regular file"));

    // Missing file error names the path.
    let missing = tmp.path().join("missing.token");
    let err = read_token_file(&missing).unwrap_err().to_string();
    assert!(err.contains(&missing.display().to_string()), "{err}");
}

#[cfg(unix)]
fn cli_env(cmd: &mut std::process::Command, home: &Path) {
    cmd.env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("MODELTORRENT_CONFIG")
        .env_remove("MODELTORRENT_DAEMON_URL")
        .env_remove("MODELTORRENT_DAEMON_TOKEN")
        .env("MODELTORRENT_DIR", home.join("models"));
}

/// Start `modeltorrent daemon start` on a free port with `HOME=home`; returns the child and its URL.
#[cfg(unix)]
fn spawn_cli_daemon(home: &Path, extra_env: &[(&str, &str)]) -> (std::process::Child, String) {
    use std::process::{Command, Stdio};

    std::fs::create_dir_all(home.join("models")).unwrap();
    let ready = home.join("ready.json");
    let mut start = Command::new(assert_cmd::cargo::cargo_bin("modeltorrent"));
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
    cli_env(&mut start, home);
    for (k, v) in extra_env {
        start.env(k, v);
    }
    let mut child = start.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !ready.exists() {
        if std::time::Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            panic!("daemon never became ready");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let raw = std::fs::read_to_string(&ready).unwrap();
    assert!(!raw.contains("token\""), "ready file must not include the token");
    let ready_json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let port = ready_json["control_port"].as_u64().unwrap();
    (child, format!("http://127.0.0.1:{port}"))
}

#[cfg(unix)]
fn default_token_path(home: &Path) -> PathBuf {
    let cfg_dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/modeltorrent")
    } else {
        home.join(".config/modeltorrent")
    };
    cfg_dir.join("daemon.token")
}

#[cfg(unix)]
fn run_with_cleanup(child: &mut std::process::Child, f: impl FnOnce() + std::panic::UnwindSafe) {
    let result = std::panic::catch_unwind(f);
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[cfg(unix)]
#[test]
fn cli_daemon_status_works_end_to_end_with_auto_loaded_token() {
    use std::process::Command;

    let home = tempdir().unwrap();
    let bin = assert_cmd::cargo::cargo_bin("modeltorrent");
    let (mut child, url) = spawn_cli_daemon(home.path(), &[]);
    // A proxy that is not listening: a client that honored HTTP_PROXY would fail.
    let dead_proxy = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };

    run_with_cleanup(&mut child, || {
        // The token lives next to config.json (dirs::config_dir()/modeltorrent/daemon.token).
        let token_path = default_token_path(home.path());
        assert_eq!(mode_of(&token_path), 0o600);
        let token = std::fs::read_to_string(&token_path).unwrap();

        let mut status = Command::new(&bin);
        status.args(["--json", "daemon", "--addr", &url, "status"]);
        cli_env(&mut status, home.path());
        for k in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            status.env(k, &dead_proxy);
        }
        status.env_remove("NO_PROXY").env_remove("no_proxy");
        let out = status.output().unwrap();
        assert!(
            out.status.success(),
            "daemon status failed (proxy env must be ignored): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let st: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(st["ok"], true);
        assert!(!String::from_utf8_lossy(&out.stdout).contains(token.trim()));

        // A client whose HOME has no token gets a clear error naming the token path.
        let other_home = tempdir().unwrap();
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", &url, "status"]);
        cli_env(&mut status, other_home.path());
        let out = status.output().unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("daemon.token"), "{stderr}");
        assert!(stderr.contains("running"), "{stderr}");

        // MODELTORRENT_DAEMON_TOKEN override works for clients.
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", &url, "status"]);
        cli_env(&mut status, other_home.path());
        status.env("MODELTORRENT_DAEMON_TOKEN", token.trim());
        assert!(status.output().unwrap().status.success());

        // The auto-loaded token is never sent to a non-loopback URL.
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", "http://203.0.113.1:7878", "status"]);
        cli_env(&mut status, home.path());
        let out = status.output().unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("loopback"), "{stderr}");
    });
}

/// With `--config` / `MODELTORRENT_CONFIG`, the token sits next to that config file, and the
/// daemon and clients agree on it; the default token is neither created nor used.
#[cfg(unix)]
#[test]
fn custom_config_gets_its_own_token_next_to_the_config_file() {
    use std::process::Command;

    let home = tempdir().unwrap();
    let custom_dir = home.path().join("custom");
    std::fs::create_dir_all(&custom_dir).unwrap();
    let custom_cfg = custom_dir.join("config.json");
    let bin = assert_cmd::cargo::cargo_bin("modeltorrent");
    let (mut child, url) =
        spawn_cli_daemon(home.path(), &[("MODELTORRENT_CONFIG", custom_cfg.to_str().unwrap())]);

    run_with_cleanup(&mut child, || {
        let custom_token = custom_dir.join("daemon.token");
        assert_eq!(mode_of(&custom_token), 0o600);
        assert!(!default_token_path(home.path()).exists(), "default token must not be created");

        // `--config` on the client resolves the same token.
        let mut status = Command::new(&bin);
        status.args(["--config", custom_cfg.to_str().unwrap(), "daemon", "--addr", &url, "status"]);
        cli_env(&mut status, home.path());
        let out = status.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

        // Without the custom config, the client looks at the default path and fails.
        let mut status = Command::new(&bin);
        status.args(["daemon", "--addr", &url, "status"]);
        cli_env(&mut status, home.path());
        let out = status.output().unwrap();
        assert!(!out.status.success());
    });
}

/// macOS ACLs can grant access beyond the mode bits; inherited ACLs are stripped on create,
/// and a token file with ACL entries is refused.
#[cfg(target_os = "macos")]
#[test]
fn token_file_acls_are_stripped_and_refused_on_macos() {
    use std::process::Command;

    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("acl-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let ok = Command::new("chmod")
        .args(["+a", "everyone allow read,file_inherit", dir.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(ok.success());
    // Sanity: a plain file created in this dir inherits the ACL.
    let probe = dir.join("probe");
    std::fs::write(&probe, "x").unwrap();
    let ls = |p: &Path| {
        String::from_utf8(Command::new("ls").arg("-le").arg(p).output().unwrap().stdout).unwrap()
    };
    assert!(ls(&probe).contains("everyone allow read"), "{}", ls(&probe));

    let path = dir.join("daemon.token");
    let t1 = load_or_create_token(&path).unwrap();
    let listing = ls(&path);
    assert!(!listing.contains("allow"), "token kept an inherited ACL: {listing}");
    assert_eq!(read_token_file(&path).unwrap(), t1);

    let ok = Command::new("chmod")
        .args(["+a", "everyone allow read", path.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(ok.success());
    let err = read_token_file(&path).unwrap_err().to_string();
    assert!(err.contains("ACL"), "{err}");
    assert!(err.contains(&path.display().to_string()), "{err}");
}

#[test]
fn client_sends_auto_token_only_to_trusted_loopback_ip_targets() {
    use modeltorrent::daemon_auth::is_loopback_url;

    // Only IP literals count; `localhost` is pinned to 127.0.0.1 by the client instead.
    assert!(is_loopback_url("http://127.0.0.1:7878"));
    assert!(is_loopback_url("http://[::1]:7878/"));
    assert!(!is_loopback_url("http://localhost:7878"));
    let c = DaemonClient::new("http://LocalHost:7878/").unwrap();
    assert!(format!("{c:?}").contains("http://127.0.0.1:7878"), "{c:?}");
}

#[tokio::test]
async fn mcp_supplied_url_on_another_port_never_receives_the_token() {
    // A listener owned by "someone else" on a different loopback port.
    let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    squatter.set_nonblocking(true).unwrap();
    let port = squatter.local_addr().unwrap().port();
    let configured = format!("http://127.0.0.1:{}", if port == 7878 { 7879 } else { 7878 });

    let client =
        DaemonClient::for_untrusted_url(&format!("http://127.0.0.1:{port}"), &configured).unwrap();
    let err = client.status().await.unwrap_err().to_string();
    assert!(err.contains("configured daemon"), "{err}");
    assert!(
        matches!(squatter.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "the client must not connect to a non-configured port"
    );
    // Same port but another loopback address (another user could bind 127.0.0.2) is refused too.
    let client = DaemonClient::for_untrusted_url("http://127.0.0.2:7878", "http://127.0.0.1:7878")
        .unwrap();
    assert!(client.status().await.is_err());
}

#[tokio::test]
async fn torrent_ids_are_never_reused_and_infohash_guard_returns_409() {
    let h = start_daemon().await;
    let client = DaemonClient::with_token(&format!("http://{}", h.addr), TOKEN.to_string()).unwrap();
    let st = client.status().await.unwrap();
    assert_eq!(st.torrent_count, 1);
    let first = st.torrents[0].clone();

    // Remove the highest id, then re-add (rescan re-seeds the same model dir).
    client.delete_torrent(first.id, false, Some(&first.infohash)).await.unwrap();
    assert_eq!(client.status().await.unwrap().torrent_count, 0);
    client.rescan().await.unwrap();
    let st = client.status().await.unwrap();
    assert_eq!(st.torrent_count, 1);
    let second = st.torrents[0].clone();
    assert_ne!(second.id, first.id, "torrent id was reused after removal");

    // A stale client (wrong infohash) is refused with 409 and files are untouched.
    let wrong = "00".repeat(20);
    let resp = reqwest::Client::new()
        .delete(format!(
            "http://{}/v1/torrents/{}?delete_files=true&infohash={wrong}",
            h.addr, second.id
        ))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["error"],
        format!("torrent id {} is now {}; refresh and retry", second.id, second.name)
    );
    assert!(h.weight_path.exists(), "a 409 DELETE must not touch files");
    assert_eq!(client.status().await.unwrap().torrent_count, 1);

    for err in [
        client.pause(second.id, Some(&wrong)).await.unwrap_err(),
        client.resume(second.id, Some(&wrong)).await.unwrap_err(),
        client.delete_torrent(second.id, true, Some(&wrong)).await.unwrap_err(),
    ] {
        assert!(err.to_string().contains("409"), "{err}");
    }
    assert!(h.weight_path.exists());

    // The matching infohash (any case) and no infohash both still work.
    let upper = second.infohash.to_ascii_uppercase();
    client.pause(second.id, Some(&upper)).await.unwrap();
    client.resume(second.id, None).await.unwrap();

    h.server.abort();
    h.state.stop().await;
}
