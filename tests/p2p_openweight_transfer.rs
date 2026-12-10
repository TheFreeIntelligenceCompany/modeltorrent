use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use modeltorrent::engine::{
    inspect_torrent_bytes, snapshot_stats, DownloadOptions, EngineConfig, ModelTorrentEngine,
};
use modeltorrent::manifest::{
    build_manifest, verify_directory, write_manifest, ManifestBuildOptions,
};
use tempfile::tempdir;

fn make_openweight_model(parent: &std::path::Path, name: &str, seed_byte: u8) -> std::path::PathBuf {
    let model_dir = parent.join(name);
    std::fs::create_dir_all(&model_dir).unwrap();

    // Synthetic GGUF weight file (~768 KiB) with valid GGUF magic header.
    let mut gguf_payload = b"GGUF\x03\x00\x00\x00".to_vec();
    for i in 0..(96 * 1024u32) {
        let val = i.wrapping_add(seed_byte as u32);
        gguf_payload.extend_from_slice(&val.to_le_bytes());
    }
    std::fs::write(model_dir.join(format!("{name}-Q4_K_M.gguf")), &gguf_payload).unwrap();
    // Shared filename `config.json` across models to verify zero directory collisions!
    std::fs::write(
        model_dir.join("config.json"),
        format!(r#"{{"model":"{name}","openweight":true,"license":"Apache-2.0"}}"#),
    )
    .unwrap();

    let manifest = build_manifest(
        &model_dir,
        &ManifestBuildOptions {
            name: Some(name.into()),
            family: Some("llama".into()),
            license: Some("Apache-2.0".into()),
            quantization: None,
            parameters: Some("1B".into()),
        },
    )
    .unwrap();
    write_manifest(&model_dir, &manifest).unwrap();
    model_dir
}

/// Full end-to-end BitTorrent peer-to-peer transfer test of TWO distinct OpenWeight models
/// downloaded into the SAME shared parent output directory:
/// 1. Verifies explicit `wait_until_live` readiness before leechers connect.
/// 2. Verifies per-torrent subdirectory isolation (no `config.json` / `modeltorrent.json` collision).
/// 3. Verifies strict SHA-256 + GGUF header + exact-membership manifest verification on BOTH models.
#[tokio::test]
async fn end_to_end_two_openweight_models_p2p_without_collision() {
    let seed_root = tempdir().unwrap();
    let model_a = make_openweight_model(seed_root.path(), "openweight-alpha-1b", 1);
    let model_b = make_openweight_model(seed_root.path(), "openweight-beta-1b", 2);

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
        .listen_port()
        .expect("seeder should bind an ephemeral TCP port");
    let seeder_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), seeder_port);

    let (created_a, handle_a) = seeder
        .create_and_optionally_seed(
            &model_a,
            Some("openweight-alpha-1b"),
            vec![],
            Some(64 * 1024),
            None,
            true,
        )
        .await
        .unwrap();
    let (created_b, handle_b) = seeder
        .create_and_optionally_seed(
            &model_b,
            Some("openweight-beta-1b"),
            vec![],
            Some(64 * 1024),
            None,
            true,
        )
        .await
        .unwrap();

    ModelTorrentEngine::wait_until_live(handle_a.as_ref().unwrap(), true, Duration::from_secs(15))
        .await
        .unwrap();
    ModelTorrentEngine::wait_until_live(handle_b.as_ref().unwrap(), true, Duration::from_secs(15))
        .await
        .unwrap();

    let inspection_a = inspect_torrent_bytes(&created_a.torrent_bytes).unwrap();
    assert_eq!(inspection_a.name, "openweight-alpha-1b");
    assert_eq!(inspection_a.files.len(), 3);

    // Download BOTH models into the SAME shared output directory using default per-torrent isolation (`output_folder: None`).
    let shared_download_dir = tempdir().unwrap();
    let leecher = ModelTorrentEngine::start(EngineConfig {
        output_dir: shared_download_dir.path().to_path_buf(),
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

    let leech_a = leecher
        .add_bytes(
            created_a.torrent_bytes.clone(),
            DownloadOptions {
                output_folder: None,
                overwrite: false,
                disable_trackers: true,
                initial_peers: vec![seeder_addr],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let leech_b = leecher
        .add_bytes(
            created_b.torrent_bytes.clone(),
            DownloadOptions {
                output_folder: None,
                overwrite: false,
                disable_trackers: true,
                initial_peers: vec![seeder_addr],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let dir_a = leech_a.output_folder().to_path_buf();
    let dir_b = leech_b.output_folder().to_path_buf();
    assert_ne!(
        dir_a, dir_b,
        "distinct multi-file OpenWeight torrents must download into separate subdirectories"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let sa = snapshot_stats(&leech_a);
        let sb = snapshot_stats(&leech_b);
        if let Some(err) = sa.error.or(sb.error) {
            panic!("leecher error: {err}");
        }
        if sa.finished && sb.finished {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for localhost OpenWeight P2P transfers"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    leecher.stop().await;
    seeder.stop().await;

    let rep_a = verify_directory(&dir_a).unwrap();
    assert!(rep_a.is_ok(), "model A verification failed: {rep_a:?}");
    assert_eq!(rep_a.verified_files, 2);

    let rep_b = verify_directory(&dir_b).unwrap();
    assert!(rep_b.is_ok(), "model B verification failed: {rep_b:?}");
    assert_eq!(rep_b.verified_files, 2);
}
