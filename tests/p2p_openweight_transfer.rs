use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use modeltorrent::engine::{
    inspect_torrent_bytes, snapshot_stats, DownloadOptions, EngineConfig, ModelTorrentEngine,
};
use modeltorrent::manifest::{
    build_manifest, verify_directory, write_manifest, ManifestBuildOptions,
};
use tempfile::tempdir;

/// Full end-to-end BitTorrent peer-to-peer transfer test of a synthetic OpenWeight model:
/// 1. Builds a multi-file OpenWeight GGUF + config.json package with a SHA-256 manifest.
/// 2. Creates a .torrent and starts a local seeder (`ModelTorrentEngine`) on an ephemeral port.
/// 3. Starts a second `ModelTorrentEngine` leecher connecting directly to the local seeder.
/// 4. Downloads all pieces over real BitTorrent wire protocol and verifies SHA-256 + GGUF header!
#[tokio::test]
async fn end_to_end_openweight_p2p_transfer_and_verify() {
    let seed_root = tempdir().unwrap();
    let model_dir = seed_root.path().join("openweight-nano-1b");
    std::fs::create_dir_all(&model_dir).unwrap();

    // Synthetic GGUF weight file (~1.5 MiB) with valid GGUF magic header.
    let mut gguf_payload = b"GGUF\x03\x00\x00\x00".to_vec();
    for i in 0..(192 * 1024u32) {
        gguf_payload.extend_from_slice(&i.to_le_bytes());
    }
    std::fs::write(model_dir.join("openweight-nano-1b-Q4_K_M.gguf"), &gguf_payload).unwrap();
    std::fs::write(
        model_dir.join("config.json"),
        r#"{"model_type":"llama","openweight":true,"license":"Apache-2.0"}"#,
    )
    .unwrap();

    // Generate OpenWeight SHA-256 manifest inside the model directory.
    let manifest = build_manifest(
        &model_dir,
        &ManifestBuildOptions {
            name: Some("openweight-nano-1b".into()),
            family: Some("llama".into()),
            license: Some("Apache-2.0".into()),
            quantization: None,
            parameters: Some("1B".into()),
        },
    )
    .unwrap();
    write_manifest(&model_dir, &manifest).unwrap();

    // Start Seeder on localhost ephemeral port (no DHT/trackers needed for deterministic P2P test).
    let seeder = ModelTorrentEngine::start(EngineConfig {
        output_dir: seed_root.path().to_path_buf(),
        persistence_dir: None,
        disable_dht: true,
        disable_trackers: true,
        enable_upnp: false,
        listen_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
        download_limit_bps: None,
        upload_limit_bps: None,
    })
    .await
    .unwrap();

    let seeder_port = seeder
        .tcp_listen_port()
        .expect("seeder should bind an ephemeral TCP port");
    let seeder_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), seeder_port);

    let torrent_file = seed_root.path().join("openweight-nano-1b.torrent");
    let (created, _seed_handle) = seeder
        .create_and_optionally_seed(
            &model_dir,
            Some("openweight-nano-1b"),
            vec![],
            Some(64 * 1024),
            Some(&torrent_file),
            true,
        )
        .await
        .unwrap();

    // Inspect the generated .torrent bytes to verify metainfo parsing.
    let inspection = inspect_torrent_bytes(&created.torrent_bytes).unwrap();
    assert_eq!(inspection.name, "openweight-nano-1b");
    assert_eq!(inspection.infohash, created.infohash);
    assert_eq!(inspection.files.len(), 3); // gguf + config.json + modeltorrent.json

    // Start Leecher on a separate temp directory and ephemeral port.
    let leech_root = tempdir().unwrap();
    let leecher = ModelTorrentEngine::start(EngineConfig {
        output_dir: leech_root.path().to_path_buf(),
        persistence_dir: None,
        disable_dht: true,
        disable_trackers: true,
        enable_upnp: false,
        listen_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
        download_limit_bps: None,
        upload_limit_bps: None,
    })
    .await
    .unwrap();

    let leech_handle = leecher
        .add_bytes(
            created.torrent_bytes.clone(),
            DownloadOptions {
                output_folder: Some(leech_root.path().to_path_buf()),
                overwrite: true,
                disable_trackers: true,
                initial_peers: vec![seeder_addr],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Wait up to 30 seconds for the localhost BitTorrent transfer to finish.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let snap = snapshot_stats(&leech_handle);
        if let Some(err) = snap.error {
            panic!("leecher error: {err}");
        }
        if snap.finished {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for localhost OpenWeight P2P transfer (progress {}/{})",
            snap.progress_bytes,
            snap.total_bytes
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    leecher.stop().await;
    seeder.stop().await;

    // Locate downloaded model directory (librqbit may place files directly in output_dir or in a subdir).
    let downloaded_dir = if leech_root.path().join("modeltorrent.json").exists() {
        leech_root.path().to_path_buf()
    } else {
        leech_root.path().join("openweight-nano-1b")
    };

    let report = verify_directory(&downloaded_dir).unwrap();
    assert!(report.is_ok(), "verification failed: {report:?}");
    assert_eq!(report.verified_files, 2);
}
