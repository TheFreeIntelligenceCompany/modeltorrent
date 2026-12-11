use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use modeltorrent::daemon::{
    build_daemon_router, DaemonAddRequest, DaemonClient, DaemonConfig, DaemonState,
};
use modeltorrent::hub::{build_hub_router, HubState};
use modeltorrent::manifest::{
    build_manifest, verify_directory, write_manifest, ManifestBuildOptions,
};
use tempfile::tempdir;

const TOKEN: &str = "test-daemon-token-0123456789abcdef0123456789";

/// Full end-to-end test of:
/// 1. Live Discovery Hub (`hub_router`)
/// 2. Seeder Daemon auto-seeding an OpenWeight model dropped into `models_dir` and announcing to the Hub
/// 3. Leecher Daemon receiving `POST /v1/torrents/add` with ONLY the Hub model ID,
///    downloading over real BitTorrent from Seeder Daemon, and passing SHA-256 + GGUF verification!
#[tokio::test]
async fn daemon_auto_seeds_announces_to_hub_and_serves_second_daemon() {
    // 1. Start Discovery Hub on ephemeral port.
    let hub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub_listener.local_addr().unwrap();
    let hub_url = format!("http://{hub_addr}");
    let hub_task = tokio::spawn(async move {
        let _ = axum::serve(hub_listener, build_hub_router(HubState::new())).await;
    });

    // 2. Drop an OpenWeight GGUF model into seeder's `models_dir`.
    let seed_models_dir = tempdir().unwrap();
    let model_dir = seed_models_dir.path().join("auto-seeded-qwen-0.5b");
    std::fs::create_dir_all(&model_dir).unwrap();
    let mut gguf = b"GGUF\x03\x00\x00\x00".to_vec();
    for i in 0..(64 * 1024u32) {
        gguf.extend_from_slice(&i.to_le_bytes());
    }
    std::fs::write(model_dir.join("qwen-0.5b-Q4_K_M.gguf"), &gguf).unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"openweight":true}"#).unwrap();

    let manifest = build_manifest(
        &model_dir,
        &ManifestBuildOptions {
            name: Some("auto-seeded-qwen-0.5b".into()),
            family: Some("qwen".into()),
            license: Some("Apache-2.0".into()),
            quantization: None,
            parameters: Some("0.5B".into()),
        },
    )
    .unwrap();
    write_manifest(&model_dir, &manifest).unwrap();

    // 3. Start Seeder Daemon (auto_seed = true, announces to Hub).
    let seeder_state = DaemonState::start(DaemonConfig {
        models_dir: seed_models_dir.path().to_path_buf(),
        persistence_dir: None,
        control_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        bt_listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        disable_dht: true,
        disable_trackers: true,
        enable_upnp: false,
        auto_seed: true,
        hub_url: Some(hub_url.clone()),
        advertise_peer: None, // defaults to 127.0.0.1:<bt_listen_port>
        seeder_id: Some("seeder-daemon".into()),
        download_limit_bps: None,
        upload_limit_bps: None,
    })
    .await
    .unwrap();

    let seeder_ctrl_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seeder_ctrl_addr = seeder_ctrl_listener.local_addr().unwrap();
    let seeder_http = tokio::spawn({
        let s = seeder_state.clone();
        async move {
            let _ = axum::serve(seeder_ctrl_listener, build_daemon_router(s, TOKEN.to_string())).await;
        }
    });

    let seeder_client = DaemonClient::with_token(&format!("http://{seeder_ctrl_addr}"), TOKEN.to_string()).unwrap();
    let seeder_status = seeder_client.status().await.unwrap();
    assert_eq!(seeder_status.torrent_count, 1);
    assert_eq!(seeder_status.torrents[0].name, "auto-seeded-qwen-0.5b");
    assert!(seeder_status.torrents[0].stats.finished);

    // 4. Start Leecher Daemon on a clean `models_dir` and queue download by Hub ID!
    let leech_models_dir = tempdir().unwrap();
    let leech_state = DaemonState::start(DaemonConfig {
        models_dir: leech_models_dir.path().to_path_buf(),
        persistence_dir: None,
        control_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        bt_listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        disable_dht: true,
        disable_trackers: true,
        enable_upnp: false,
        auto_seed: false,
        hub_url: Some(hub_url.clone()),
        advertise_peer: None,
        seeder_id: Some("leecher-daemon".into()),
        download_limit_bps: None,
        upload_limit_bps: None,
    })
    .await
    .unwrap();

    let leech_ctrl_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let leech_ctrl_addr = leech_ctrl_listener.local_addr().unwrap();
    let leech_http = tokio::spawn({
        let s = leech_state.clone();
        async move {
            let _ = axum::serve(leech_ctrl_listener, build_daemon_router(s, TOKEN.to_string())).await;
        }
    });

    let leech_client = DaemonClient::with_token(&format!("http://{leech_ctrl_addr}"), TOKEN.to_string()).unwrap();
    let added = leech_client
        .add_torrent(&DaemonAddRequest {
            source: "auto-seeded-qwen-0.5b".into(),
            hub_url: Some(hub_url.clone()),
            only_files_regex: None,
            peers: vec![],
            overwrite: false,
        })
        .await
        .unwrap();
    assert!(added.ok);
    let output_dir = added.torrent.output_folder.clone();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let st = leech_client.status().await.unwrap();
        assert_eq!(st.torrent_count, 1);
        if st.torrents[0].stats.finished {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for daemon-to-daemon OpenWeight transfer"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Pause/resume smoke check on the leecher daemon.
    leech_client.pause(0, None).await.unwrap();
    leech_client.resume(0, None).await.unwrap();

    leech_http.abort();
    seeder_http.abort();
    hub_task.abort();
    leech_state.stop().await;
    seeder_state.stop().await;

    let report = verify_directory(&output_dir).unwrap();
    assert!(report.is_ok(), "daemon download verification failed: {report:?}");
    assert_eq!(report.verified_files, 2);
}
