import XCTest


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

    func testMagnetNameFallsBackToDnThenFolder() {
        let m = "magnet:?xt=urn:btih:cf0e8badfd27dedc8df2fff7c4c2699a7ceb67c5&dn=Qwen4-35B-A3B&tr=udp%3A%2F%2Fx"
        XCTAssertEqual(Torrent.displayName(m, folder: "/m/other"), "Qwen4-35B-A3B")
        XCTAssertEqual(Torrent.displayName("magnet:?xt=urn:btih:abc", folder: "/m/GLM-5.3-Flash"), "GLM-5.3-Flash")
        XCTAssertEqual(Torrent.displayName("Plain", folder: "/m/x"), "Plain")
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
        let w = Integrations.scan(dir.path, name: "anything")
        XCTAssertTrue(try XCTUnwrap(w.gguf).hasSuffix("model-00001-of-00002.gguf"), "later shards don't count")
        XCTAssertFalse(w.hasSafetensors)
    }

    func testLlamaCommandIsSingleQuoted() {
        XCTAssertEqual(DaemonStore.llamaCommand("/a b/m.gguf"), "llama-cli -m '/a b/m.gguf'")
        // $() and backticks stay literal inside single quotes; a ' closes, escapes and reopens.
        XCTAssertEqual(DaemonStore.llamaCommand("/m/$(rm -rf ~)`x`.gguf"), "llama-cli -m '/m/$(rm -rf ~)`x`.gguf'")
        XCTAssertEqual(DaemonStore.llamaCommand("/m/it's.gguf"), #"llama-cli -m '/m/it'\''s.gguf'"#)
    }

    func testGGUFSelection() {
        let quants = ["/m/Qwen-7B-Q8_0.gguf", "/m/Qwen-7B-Q4_K_M.gguf", "/m/sub/aaa.gguf"]
        XCTAssertEqual(Integrations.pickGGUF(quants, name: "Qwen-7B-Q4_K_M"), "/m/Qwen-7B-Q4_K_M.gguf", "matches the torrent name, not the alphabetically first")
        XCTAssertNil(Integrations.pickGGUF(quants, name: "Qwen-7B"), "ambiguous: hide the action")
        XCTAssertEqual(Integrations.pickGGUF(["/m/only.gguf"], name: "other"), "/m/only.gguf")
        XCTAssertNil(Integrations.pickGGUF([], name: "x"))
        let split = ["/m/big-00002-of-00003.gguf", "/m/big-00001-of-00003.gguf", "/m/big-00003-of-00003.gguf"]
        XCTAssertEqual(Integrations.pickGGUF(split, name: "unrelated"), "/m/big-00001-of-00003.gguf")
        XCTAssertEqual(Integrations.pickGGUF(["/m/a-Q4.gguf", "/m/llama-3-8b-Q4.gguf"], name: "Llama 3 8B"), "/m/llama-3-8b-Q4.gguf")
    }

    @MainActor func testTokenCacheIsPerNode() {
        let a = UUID(), b = UUID()
        var c = TokenCache()
        c.store("token-b", for: b, selected: b)
        c.store("token-a", for: a, selected: b)   // A's read finished after the switch to B
        XCTAssertEqual(c.token(for: b), .some("token-b"))
        XCTAssertTrue(c.token(for: a) == nil, "a late read for another node is dropped")
        c.store(nil, for: a, selected: a)
        XCTAssertEqual(c.token(for: a), .some(nil), "no token is cached as no token, not as unread")
        XCTAssertEqual(c.token(for: b), .some("token-b"))
    }

    func testLocalTokenOnlyForLoopback() {
        XCTAssertTrue(Node.isLoopback(URL(string: "http://127.0.0.1:7878")))
        XCTAssertTrue(Node.isLoopback(URL(string: "http://localhost:7878")))
        XCTAssertTrue(Node.isLoopback(URL(string: "http://[::1]:7878")))
        XCTAssertFalse(Node.isLoopback(URL(string: "http://10.0.0.5:7878")))
        XCTAssertFalse(Node.isLoopback(URL(string: "http://127.0.0.1.evil.com:7878")))
    }

    func testSSHArgumentsAndFreePort() throws {
        let t = SSHTarget(host: "studio", user: "agent", port: 2222, identityFile: "/k/id key", remotePort: 7979)
        XCTAssertNil(t.problem)
        XCTAssertEqual(t.tunnelArguments(localPort: 50001), [
            "-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15",
            "-o", "GatewayPorts=no", "-o", "ForkAfterAuthentication=no",
            "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-i", "/k/id key", "-p", "2222",
            "-L", "127.0.0.1:50001:127.0.0.1:7979", "--", "agent@studio"])
        let alias = SSHTarget(host: "mac-studio")
        XCTAssertEqual(alias.tunnelArguments(localPort: 1).suffix(4), ["-L", "127.0.0.1:1:127.0.0.1:7878", "--", "mac-studio"])
        XCTAssertEqual(Array(alias.startDaemonArguments.suffix(3).prefix(2)), ["--", "mac-studio"])
        XCTAssertEqual(Array(RemoteDaemon.tokenArguments(alias).suffix(3).prefix(2)), ["--", "mac-studio"])
        XCTAssertNotNil(SSHTarget(host: "-oProxyCommand=x").problem, "no option injection through the host")
        XCTAssertNotNil(SSHTarget(host: "h", user: "-oProxyCommand=x").problem)
        XCTAssertNotNil(SSHTarget(host: "a b").problem)
        XCTAssertNotNil(SSHTarget(host: "h", user: "x;rm").problem)

        let port = try XCTUnwrap(Ports.free())
        XCTAssertTrue((1024...65535).contains(port))
    }

    func testOllamaHelpers() {
        XCTAssertEqual(try? Integrations.modelfile(gguf: "/m/a b.gguf"), "FROM /m/a b.gguf\n")
        XCTAssertThrowsError(try Integrations.modelfile(gguf: "/m/a.gguf\nSYSTEM evil"))
        XCTAssertThrowsError(try Integrations.modelfile(gguf: "/m/a.gguf\rx"))
        XCTAssertThrowsError(try Integrations.modelfile(gguf: "/m/a.gguf\r\nx"))
        XCTAssertEqual(Integrations.modelName("Qwen2.5-7B-Instruct-GGUF-Q4_K_M"), "qwen2.5-7b-instruct-gguf-q4_k_m")
        XCTAssertEqual(Integrations.modelName("  Llama 3 (8B)!! "), "llama-3-8b")
        XCTAssertEqual(Integrations.modelName("模型"), "model")
        XCTAssertEqual(Integrations.shellQuote("it's"), "'it'\\''s'")
        let script = Integrations.terminalScript(ollama: "/opt/homebrew/bin/ollama", model: "o'k\"x")
        // shell: '/opt/homebrew/bin/ollama' 'run' 'o'\''k"x'  then AppleScript-escaped: \ and \"
        XCTAssertTrue(script.contains(#"do script "'/opt/homebrew/bin/ollama' 'run' 'o'\\''k\"x'""#), script)
    }

    func testTokenReading() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let f = dir.appending(path: "daemon.token")
        XCTAssertNil(try LocalDaemon.readToken(at: f), "no file: daemon without auth, send no header")
        try Data("abc123\n".utf8).write(to: f)
        XCTAssertEqual(try LocalDaemon.readToken(at: f), "abc123")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: f.path)
        if getuid() != 0 { XCTAssertThrowsError(try LocalDaemon.readToken(at: f)) }
        XCTAssertTrue(RemoteDaemon.catTokenCommand.contains("Library/Application Support/modeltorrent/daemon.token"))
        XCTAssertTrue(RemoteDaemon.catTokenCommand.contains(".config/modeltorrent/daemon.token"))
    }

    func testRemoteOllamaAndMissingManifest() throws {
        let target = SSHTarget(host: "mac-studio", user: "agent", remotePort: 7878)
        XCTAssertEqual(
            target.tunnelArguments(localPort: 54321, remotePort: RemoteOllama.defaultPort).suffix(4),
            ["-L", "127.0.0.1:54321:127.0.0.1:11434", "--", "agent@mac-studio"]
        )

        let scan = RemoteOllama.scanCommand(folder: "/Volumes/FreePiBackup/Model's Dir")
        XCTAssertTrue(scan.contains("'/Volumes/FreePiBackup/Model'\\''s Dir'"), scan)

        let cmd = try RemoteOllama.ensureAndImportCommand(
            ollama: "/opt/homebrew/bin/ollama",
            gguf: "/Volumes/FreePiBackup/ModelTorrent/Qwen4-35B-A3B-GGUF/qwen4.gguf",
            model: "qwen4-35b-a3b-gguf"
        )
        XCTAssertTrue(cmd.contains("127.0.0.1:11434/api/tags"))
        XCTAssertTrue(cmd.contains("'/opt/homebrew/bin/ollama' create 'qwen4-35b-a3b-gguf' -f \"$tmp\""))
        XCTAssertThrowsError(try RemoteOllama.ensureAndImportCommand(ollama: "/usr/bin/ollama", gguf: "/m/a.gguf\nSYSTEM x", model: "m"))

        XCTAssertTrue(DaemonStore.isMissingManifest(DaemonClient.Failure.http(400, "manifest not found at /x/modeltorrent.json")))
        XCTAssertFalse(DaemonStore.isMissingManifest(DaemonClient.Failure.http(400, "checksum mismatch")))
        XCTAssertFalse(DaemonStore.isMissingManifest(DaemonClient.Failure.http(404, "manifest not found")))
    }
}
