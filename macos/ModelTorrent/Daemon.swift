import Foundation

/// HTTP client for the daemon's loopback JSON API. No auth exists on the daemon side.
struct DaemonClient: Sendable {
    let baseURL: URL
    /// Bearer token for daemons that require one. Kept in memory only; never logged or stored.
    var token: String? = nil

    enum Failure: LocalizedError {
        case http(Int, String?)
        case notDaemon
        case unauthorized(String?)
        case forbidden(String?)
        case conflict

        var errorDescription: String? {
            switch self {
            case .http(let code, let msg): msg ?? "The daemon answered HTTP \(code)."
            case .notDaemon: "Another program is answering on this port. It is not the ModelTorrent daemon."
            case .unauthorized(let msg): "Token rejected" + (msg.map { ": \($0)" } ?? ".")
            case .forbidden(let msg): "The daemon refused the request (403)" + (msg.map { ": \($0)" } ?? ".")
            case .conflict: "This torrent changed on the daemon; refresh and try again."
            }
        }
    }

    /// Short timeout for status and control calls so a hung daemon shows up quickly.
    private static let fast: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.timeoutIntervalForRequest = 3
        c.timeoutIntervalForResource = 10
        return URLSession(configuration: c)
    }()

    /// Adding can fetch a .torrent or resolve a catalog id first.
    private static let adding: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.timeoutIntervalForRequest = 120
        c.timeoutIntervalForResource = 120
        return URLSession(configuration: c)
    }()

    /// Verify hashes the whole model before answering; that can take minutes.
    private static let slow: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.timeoutIntervalForRequest = 3600
        c.timeoutIntervalForResource = 3600
        return URLSession(configuration: c)
    }()

    func status() async throws -> DaemonStatus {
        let data = try await send("v1/status")
        guard let s = try? JSONDecoder.daemon.decode(DaemonStatus.self, from: data), s.ok else {
            throw Failure.notDaemon
        }
        return s
    }

    func add(source: String) async throws -> Torrent {
        let body = try JSONEncoder().encode(AddRequest(source: source))
        let data = try await send("v1/torrents/add", method: "POST", body: body, session: Self.adding)
        return try JSONDecoder.daemon.decode(AddResponse.self, from: data).torrent
    }

    // Ids are reused and reset on restart, so id-based calls also send the infohash. Daemons that
    // check it answer 409 on a mismatch; older ones ignore the unknown query parameter.
    func pause(_ id: Int, infohash: String) async throws {
        _ = try await send("v1/torrents/\(id)/pause", method: "POST", query: [URLQueryItem(name: "infohash", value: infohash)])
    }
    func resume(_ id: Int, infohash: String) async throws {
        _ = try await send("v1/torrents/\(id)/resume", method: "POST", query: [URLQueryItem(name: "infohash", value: infohash)])
    }

    func remove(_ id: Int, infohash: String, deleteFiles: Bool) async throws {
        _ = try await send("v1/torrents/\(id)", method: "DELETE",
                           query: [URLQueryItem(name: "delete_files", value: deleteFiles ? "true" : "false"),
                                   URLQueryItem(name: "infohash", value: infohash)])
    }

    func verify(_ id: Int) async throws -> VerifyResponse {
        let data = try await send("v1/torrents/\(id)/verify", session: Self.slow)
        return try JSONDecoder.daemon.decode(VerifyResponse.self, from: data)
    }

    private func send(_ path: String, method: String = "GET", body: Data? = nil,
                      query: [URLQueryItem] = [], session: URLSession = fast) async throws -> Data {
        var url = baseURL.appending(path: path)
        if !query.isEmpty { url.append(queryItems: query) }
        var req = URLRequest(url: url)
        req.httpMethod = method
        // URLSession sends no Origin header; the daemon rejects requests that carry one.
        if let token { req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        if let body {
            req.httpBody = body
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, resp) = try await session.data(for: req)
        let code = (resp as? HTTPURLResponse)?.statusCode ?? -1
        guard (200..<300).contains(code) else {
            let msg = try? JSONDecoder().decode(ErrorBody.self, from: data).error
            if code == 401 { throw Failure.unauthorized(msg) }
            if code == 403 { throw Failure.forbidden(msg) }
            if code == 409 { throw Failure.conflict }
            throw Failure.http(code, msg)
        }
        return data
    }
}

/// Where the daemon is and how to start it on this Mac.
enum LocalDaemon {
    static let defaultPort = 7878

    /// `~/Library/Application Support/modeltorrent/config.json` (Rust: `dirs::config_dir()`).
    /// `MODELTORRENT_CONFIG` overrides it, as in the CLI (only visible when launched from a shell).
    static var configURL: URL {
        if let env = ProcessInfo.processInfo.environment["MODELTORRENT_CONFIG"], !env.isEmpty { return URL(filePath: env) }
        return FileManager.default.homeDirectoryForCurrentUser
            .appending(path: "Library/Application Support/modeltorrent/config.json")
    }

    /// `daemon.token` (mode 0600) next to config.json, written by daemons that require auth.
    static var tokenURL: URL { configURL.deletingLastPathComponent().appending(path: "daemon.token") }

    enum TokenError: LocalizedError {
        case unreadable(String)
        var errorDescription: String? {
            if case .unreadable(let path) = self { return "Can’t read daemon token at \(path)" }
            return nil
        }
    }

    /// nil when there is no token file (daemons without auth). Throws when it exists but can't be read.
    static func readToken(at url: URL = tokenURL) throws -> String? {
        guard FileManager.default.fileExists(atPath: url.path) else { return nil }
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { throw TokenError.unreadable(url.path) }
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return t.isEmpty ? nil : t
    }

    static var logURL: URL {
        FileManager.default.homeDirectoryForCurrentUser.appending(path: "Library/Logs/ModelTorrent/daemon.log")
    }

    /// `daemon_port` from the config file, else 7878.
    static func port(configAt url: URL = configURL) -> Int {
        struct Config: Decodable { var daemonPort: Int? }
        guard let data = try? Data(contentsOf: url),
              let port = try? JSONDecoder.daemon.decode(Config.self, from: data).daemonPort,
              (1...65535).contains(port) else { return defaultPort }
        return port
    }

    /// App bundle helper first, then ~/.local/bin, cargo and Homebrew installs. A GUI app has no shell PATH.
    static func binary() -> URL? {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return [
            Bundle.main.bundleURL.appending(path: "Contents/Helpers/modeltorrent"),
            home.appending(path: ".local/bin/modeltorrent"),
            home.appending(path: ".cargo/bin/modeltorrent"),
            URL(filePath: "/opt/homebrew/bin/modeltorrent"),
        ].first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    /// Runs `modeltorrent daemon start` in its own session so it outlives the app.
    /// Output goes to `logURL`. Returns the child's pid.
    static func start(_ binary: URL) throws -> pid_t {
        try FileManager.default.createDirectory(at: logURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        let fd = open(logURL.path, O_WRONLY | O_CREAT | O_APPEND, 0o644)
        guard fd >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        defer { close(fd) }

        var actions: posix_spawn_file_actions_t?
        posix_spawn_file_actions_init(&actions)
        defer { posix_spawn_file_actions_destroy(&actions) }
        posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0)
        posix_spawn_file_actions_adddup2(&actions, fd, 1)
        posix_spawn_file_actions_adddup2(&actions, fd, 2)

        var attr: posix_spawnattr_t?
        posix_spawnattr_init(&attr)
        defer { posix_spawnattr_destroy(&attr) }
        posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_SETSID))

        let args = [binary.path, "daemon", "start"]
        let argv: [UnsafeMutablePointer<CChar>?] = args.map { strdup($0) } + [nil]
        defer { argv.forEach { free($0) } }

        var pid: pid_t = 0
        let rc = posix_spawn(&pid, binary.path, &actions, &attr, argv, environ)
        guard rc == 0 else { throw POSIXError(.init(rawValue: rc) ?? .EIO) }
        return pid
    }

    /// Last lines of the daemon log, for start failures.
    static func logTail(lines: Int = 6) -> String? {
        guard let text = try? String(contentsOf: logURL, encoding: .utf8) else { return nil }
        let tail = text.split(separator: "\n").suffix(lines).joined(separator: "\n")
        return tail.isEmpty ? nil : tail
    }
}
