import XCTest
@testable import ModelTorrent

/// JSON shapes from docs/macos-app/integration-spike.md (hand-written from the Rust structs,
/// not captured from a running daemon).
final class ModelTests: XCTestCase {
    static let statusJSON = """
    {
      "ok": true, "uptime_secs": 123, "models_dir": "/Users/me/ModelTorrent",
      "bt_listen_port": 6881, "hub_url": null, "torrent_count": 2,
      "torrents": [
        { "id": 0, "name": "qwen2.5-coder-32b-q4", "infohash": "0123abcd",
          "magnet_uri": "magnet:?xt=urn:btih:0123abcd&dn=qwen",
          "output_folder": "/Users/me/ModelTorrent/qwen2.5-coder-32b-q4",
          "stats": { "state": "live", "progress_bytes": 123456, "total_bytes": 987654321,
                     "uploaded_bytes": 5555, "download_bps": 1048576, "upload_bps": 0,
                     "live_peers": 3, "seen_peers": 10, "finished": false, "error": null } },
        { "id": 4, "name": "future", "infohash": "ffff",
          "magnet_uri": "magnet:?xt=urn:btih:ffff", "output_folder": "/x",
          "stats": { "state": "moving_storage", "progress_bytes": 0, "total_bytes": 0,
                     "uploaded_bytes": 0, "download_bps": 0, "upload_bps": 0,
                     "live_peers": 0, "seen_peers": 0, "finished": false, "error": null } }
      ]
    }
    """

    func testDecodesStatus() throws {
        let s = try JSONDecoder.daemon.decode(DaemonStatus.self, from: Data(Self.statusJSON.utf8))
        XCTAssertTrue(s.ok)
        XCTAssertEqual(s.uptimeSecs, 123)
        XCTAssertEqual(s.btListenPort, 6881)
        XCTAssertNil(s.hubUrl)
        XCTAssertEqual(s.torrents.count, 2)
        let t = s.torrents[0]
        XCTAssertEqual(t.id, "0123abcd", "rows are keyed by infohash")
        XCTAssertEqual(t.daemonID, 0)
        XCTAssertEqual(t.outputFolder, "/Users/me/ModelTorrent/qwen2.5-coder-32b-q4")
        XCTAssertEqual(t.stats.state, .live)
        XCTAssertEqual(t.stats.downloadBps, 1_048_576)
        XCTAssertEqual(s.torrents[1].stats.state, .unknown("moving_storage"))
        XCTAssertEqual(s.torrents[1].phase, .unknown("moving_storage"))
    }

    func testDecodesVerifyAndAddResponses() throws {
        let verify = """
        { "ok": true, "id": 0, "name": "m", "output_folder": "/m", "verified": false,
          "report": { "model_name": "m", "total_files": 3, "verified_files": 1,
                      "missing_files": ["a.gguf"], "mismatched_files": ["b.gguf", "c.gguf"],
                      "invalid_headers": [], "unexpected_files": [] } }
        """
        let v = try JSONDecoder.daemon.decode(VerifyResponse.self, from: Data(verify.utf8))
        XCTAssertFalse(v.verified)
        XCTAssertEqual(v.report.problems, "1 missing, 2 mismatched")

        let status = try JSONSerialization.jsonObject(with: Data(Self.statusJSON.utf8)) as! [String: Any]
        let torrent = (status["torrents"] as! [Any])[0]
        let add = try JSONSerialization.data(withJSONObject: ["ok": true, "torrent": torrent])
        XCTAssertEqual(try JSONDecoder.daemon.decode(AddResponse.self, from: add).torrent.name, "qwen2.5-coder-32b-q4")

        let err = try JSONDecoder().decode(ErrorBody.self, from: Data(#"{"error":"torrent id 7 not found"}"#.utf8))
        XCTAssertEqual(err.error, "torrent id 7 not found")
    }

    func testPhaseMapping() {
        func stats(_ state: TransferState, finished: Bool = false, down: UInt64 = 0, error: String? = nil) -> TransferStats {
            TransferStats(state: state, progressBytes: 0, totalBytes: 10, uploadedBytes: 0, downloadBps: down,
                          uploadBps: 0, livePeers: 0, seenPeers: 0, finished: finished, error: error)
        }
        XCTAssertEqual(Phase(stats(.live, finished: true)), .seeding)
        XCTAssertEqual(Phase(stats(.live, down: 5)), .downloading)
        XCTAssertEqual(Phase(stats(.live)), .findingPeers)
        XCTAssertEqual(Phase(stats(.paused)), .paused)
        XCTAssertEqual(Phase(stats(.initializing)), .checking)
        XCTAssertEqual(Phase(stats(.error)), .error)
        XCTAssertEqual(Phase(stats(.live, finished: true, error: "disk full")), .error, "error text wins")

        func torrent(_ s: TransferStats) -> Torrent {
            Torrent(daemonID: 0, name: "n", infohash: "h", magnetUri: "", outputFolder: "", stats: s)
        }
        let seeding = torrent(stats(.live, finished: true))
        XCTAssertTrue(Filter.seeding.includes(seeding))
        XCTAssertFalse(Filter.downloading.includes(seeding))
        XCTAssertFalse(Filter.seeding.includes(torrent(stats(.paused, finished: true))), "seeding means live and finished")
        XCTAssertTrue(Filter.paused.includes(torrent(stats(.paused))))
        XCTAssertFalse(Filter.downloading.includes(torrent(stats(.paused))))
        XCTAssertTrue(Filter.downloading.includes(torrent(stats(.initializing))))
    }

    func testSpeedFormatting() {
        XCTAssertEqual(Fmt.bytes(0), "0 B")
        XCTAssertEqual(Fmt.bytes(1023), "1023 B")
        XCTAssertEqual(Fmt.bytes(1024), "1.00 KiB")
        XCTAssertEqual(Fmt.speed(38 * 1024 * 1024), "38.00 MiB/s")
        XCTAssertEqual(Fmt.compactSpeed(0), "0")
        XCTAssertEqual(Fmt.compactSpeed(512), "512B")
        XCTAssertEqual(Fmt.compactSpeed(14_889_779), "14.2M")
        XCTAssertEqual(Fmt.compactSpeed(3_250_586), "3.1M")
        XCTAssertEqual(Fmt.compactSpeed(500 * 1024), "500K")
    }

    func testETA() {
        XCTAssertNil(Fmt.eta(remaining: 100, bps: 0), "no speed, no ETA")
        XCTAssertNil(Fmt.eta(remaining: 0, bps: 10))
        XCTAssertEqual(Fmt.eta(remaining: 50, bps: 10), "5s")
        XCTAssertEqual(Fmt.eta(remaining: 725, bps: 1), "12m 05s")
        XCTAssertEqual(Fmt.eta(remaining: 3 * 3600 + 7 * 60, bps: 1), "3h 07m")
        XCTAssertEqual(Fmt.eta(remaining: 2 * 86_400 + 4 * 3600, bps: 1), "2d 04h")
    }

    func testConfigPortAndLlamaCommand() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let cfg = dir.appending(path: "config.json")
        XCTAssertEqual(LocalDaemon.port(configAt: cfg), 7878, "missing file falls back to the default")
        try Data(#"{"models_dir":"/m","state_dir":"/s","trackers":[],"daemon_port":9123}"#.utf8).write(to: cfg)
        XCTAssertEqual(LocalDaemon.port(configAt: cfg), 9123)

        try Data().write(to: dir.appending(path: "model-00002-of-00002.gguf"))
        try Data().write(to: dir.appending(path: "model-00001-of-00002.gguf"))
        let gguf = try XCTUnwrap(DaemonStore.findGGUF(in: dir.path))
        XCTAssertTrue(gguf.hasSuffix("model-00001-of-00002.gguf"))
        XCTAssertEqual(DaemonStore.llamaCommand("/a b/m.gguf"), #"llama-cli -m "/a b/m.gguf""#)
    }
}
