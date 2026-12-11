import AppKit
import Foundation
import Observation
import UserNotifications

/// A daemon the app can talk to. "This Mac" is built in. Others are either an SSH node, where the
/// app owns the tunnel, or a direct base URL for a port the user already forwarded.
struct Node: Codable, Identifiable, Hashable, Sendable {
    var id: UUID
    var name: String
    var baseURL: String            // This Mac and direct-URL nodes
    var ssh: SSHTarget? = nil      // SSH nodes; the URL comes from the tunnel

    var summary: String { ssh.map { "ssh \($0.destination) → :\($0.remotePort)" } ?? baseURL }

    static let localID = UUID(uuidString: "00000000-0000-0000-0000-000000000000")!
    /// `MODELTORRENT_DAEMON_URL` wins, as in the CLI and TUI (only visible when launched from a shell).
    static func local(port: Int) -> Node {
        let env = ProcessInfo.processInfo.environment["MODELTORRENT_DAEMON_URL"]
        return Node(id: localID, name: "This Mac", baseURL: env ?? "http://127.0.0.1:\(port)")
    }
    var isLocal: Bool { id == Self.localID }
}

struct Sample: Identifiable, Sendable {
    var id: Date { time }
    var time: Date
    var down: Double
    var up: Double
}

enum VerifyBadge: Equatable {
    case running
    case passed
    case failed(String)
}

@MainActor
@Observable
final class DaemonStore {
    enum Connection: Equatable { case connecting, online, offline(String) }

    private(set) var status: DaemonStatus?
    private(set) var connection: Connection = .connecting
    /// Offline because something answered but refused us (bad token, 403, not the daemon),
    /// as opposed to nothing listening. Starting another daemon would not help then.
    private(set) var refused = false
    private(set) var history: [Sample] = []
    static let historyLength = 120

    /// Per-row state, keyed by infohash.
    private(set) var verifyBadge: [String: VerifyBadge] = [:]
    private(set) var rowError: [String: String] = [:]
    private(set) var weights: [String: Integrations.Weights] = [:]
    /// Progress or result of Open with Ollama / LM Studio.
    private(set) var rowInfo: [String: String] = [:]

    /// Transient message for the add field and drop target.
    var notice: String?

    // Nodes
    private(set) var remoteNodes: [Node] = []
    private(set) var selectedNodeID: UUID = Node.localID
    /// Read from the daemon's config file at launch and whenever Settings opens.
    private(set) var localPort = LocalDaemon.port()
    var nodes: [Node] { [Node.local(port: localPort)] + remoteNodes }
    func reloadConfig() { localPort = LocalDaemon.port() }
    var node: Node { nodes.first { $0.id == selectedNodeID } ?? nodes[0] }

    // Daemon process (This Mac only)
    private(set) var launchedPID: pid_t?
    private(set) var launchError: String?
    var binaryURL: URL? { LocalDaemon.binary() }

    /// The SSH tunnel for the selected node, when it is an SSH node.
    let tunnel = Tunnel()

    // Polling
    private var visibleSurfaces = 0
    private var failures = 0
    private var pollTask: Task<Void, Never>?

    /// 1 s while the window or popover is visible, 5 s otherwise, backing off to 10 s while unreachable.
    var pollInterval: Duration {
        if failures > 0 { return .seconds(min(10, 2 + failures)) }
        return visibleSurfaces > 0 ? .seconds(1) : .seconds(5)
    }

    private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        if let data = defaults.data(forKey: "nodes"),
           let saved = try? JSONDecoder().decode([Node].self, from: data) {
            remoteNodes = saved
        }
        if let raw = defaults.string(forKey: "selectedNode"), let id = UUID(uuidString: raw),
           remoteNodes.contains(where: { $0.id == id }) {
            selectedNodeID = id
        }
        if let ssh = node.ssh { tunnel.start(ssh) }
    }

    /// Called when the app quits: end the ssh process this app started.
    func shutdown() { tunnel.stop() }

    // MARK: Derived values

    var torrents: [Torrent] { status?.torrents ?? [] }
    var isOnline: Bool { connection == .online }
    var totalDown: UInt64 { torrents.reduce(0) { $0 + $1.stats.downloadBps } }
    var totalUp: UInt64 { torrents.reduce(0) { $0 + $1.stats.uploadBps } }
    var livePeers: UInt32 { torrents.reduce(0) { $0 + $1.stats.livePeers } }
    /// Not finished, or errored: what the popover lists.
    var active: [Torrent] { torrents.filter { !$0.stats.finished || $0.phase == .error }.reversed() }
    func count(_ f: Filter) -> Int { torrents.filter(f.includes).count }

    /// True when the app started the daemon itself and that process is still alive.
    var canStopDaemon: Bool { node.isLocal && launchedPID.map(LocalDaemon.isRunning) == true }

    // MARK: Polling

    func start() {
        guard pollTask == nil else { return }
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                await self.refresh()
                try? await Task.sleep(for: self.pollInterval)
            }
        }
    }

    private func restartPolling() {
        pollTask?.cancel()
        pollTask = nil
        start()
    }

    /// Call from onAppear/onDisappear of the window and the popover.
    func surface(visible: Bool) {
        let wasHidden = visibleSurfaces == 0
        visibleSurfaces = max(0, visibleSurfaces + (visible ? 1 : -1))
        if visible && wasHidden { restartPolling() }
    }

    func refresh() async {
        let node = self.node
        if let ssh = node.ssh {
            if tunnel.state == .idle { tunnel.start(ssh) }
            if tunnel.baseURL == nil {
                failures += 1
                if case .failed(let why) = tunnel.state { connection = .offline(why) }
                return
            }
        } else if URL(string: node.baseURL) == nil {
            connection = .offline("“\(node.baseURL)” is not a valid URL.")
            return
        }
        do {
            let s = try await call { try await $0.status() }
            guard node.id == selectedNodeID else { return }   // node switched mid-request
            apply(s)
            if node.ssh != nil { tunnel.markConnected() }
            refused = false
            connection = .online
            failures = 0
        } catch is CancellationError {
        } catch let e as URLError where e.code == .cancelled {
        } catch {
            guard node.id == selectedNodeID else { return }
            failures += 1
            refused = error is DaemonClient.Failure || error is LocalDaemon.TokenError
            if node.ssh != nil, case .failed(let why) = tunnel.state {
                connection = .offline(why)
            } else if node.ssh != nil, tunnel.state == .connecting, failures < 4 {
                connection = .connecting   // ssh is still setting up the forward
            } else {
                connection = .offline(error.localizedDescription)
            }
        }
    }

    private func apply(_ new: DaemonStatus) {
        let old = Dictionary((status?.torrents ?? []).map { ($0.infohash, $0) }, uniquingKeysWith: { a, _ in a })
        // A finished transition only counts when we saw the torrent unfinished on this node.
        for t in new.torrents where t.stats.finished && old[t.infohash]?.stats.finished == false {
            Notifier.post(id: t.infohash, title: "Download finished", body: t.name)
            Task { await self.verify(t, notify: true) }
        }
        if node.isLocal {
            for t in new.torrents where t.stats.finished && (old[t.infohash]?.stats.finished != true || weights[t.infohash] == nil) {
                weights[t.infohash] = Integrations.scan(t.outputFolder)
            }
        }
        if status != new { status = new }
        history.append(Sample(time: .now, down: Double(totalDown), up: Double(totalUp)))
        if history.count > Self.historyLength { history.removeFirst(history.count - Self.historyLength) }
    }

    // MARK: Nodes

    func select(_ id: UUID) {
        guard id != selectedNodeID else { return }
        selectedNodeID = id
        defaults.set(id.uuidString, forKey: "selectedNode")
        status = nil
        history = []
        verifyBadge = [:]
        rowError = [:]
        weights = [:]
        rowInfo = [:]
        token = nil
        tokenLoaded = false
        failures = 0
        tunnel.stop()
        if let ssh = node.ssh { tunnel.start(ssh) }
        connection = .connecting
        restartPolling()
    }

    /// Returns an error message, or nil on success.
    func addNode(name: String, baseURL: String) -> String? {
        let trimmed = baseURL.trimmingCharacters(in: .whitespaces)
        guard let url = URL(string: trimmed), ["http", "https"].contains(url.scheme ?? ""), url.host != nil else {
            return "Enter a base URL such as http://127.0.0.1:17878"
        }
        let label = name.trimmingCharacters(in: .whitespaces)
        remoteNodes.append(Node(id: UUID(), name: label.isEmpty ? (url.host ?? trimmed) : label, baseURL: trimmed))
        saveNodes()
        return nil
    }

    func addSSHNode(name: String, target: SSHTarget) -> String? {
        if let problem = target.problem { return problem }
        let label = name.trimmingCharacters(in: .whitespaces)
        remoteNodes.append(Node(id: UUID(), name: label.isEmpty ? target.host : label, baseURL: "", ssh: target))
        saveNodes()
        return nil
    }

    /// Opens a throwaway tunnel (for SSH) and calls GET /v1/status. Returns a one-line result.
    func testConnection(ssh: SSHTarget?, baseURL: String) async -> String {
        guard let ssh else {
            guard let u = URL(string: baseURL) else { return "Not a valid URL." }
            do { let s = try await DaemonClient(baseURL: u, token: nil).status(); return "Connected: \(s.torrentCount) torrent(s), up \(Fmt.uptime(s.uptimeSecs))." }
            catch { return "Failed: \(error.localizedDescription)" }
        }
        let t = Tunnel()
        t.start(ssh)
        defer { t.stop() }
        let remoteToken = await RemoteDaemon.token(ssh)
        var last = "Timed out after 15 seconds."
        for _ in 0..<15 {
            if case .failed(let why) = t.state { return "Failed: \(why)" }
            if let u = t.baseURL, let s = try? await DaemonClient(baseURL: u, token: remoteToken).status() {
                return "Connected: \(s.torrentCount) torrent(s), up \(Fmt.uptime(s.uptimeSecs))."
            }
            last = t.state == .connecting ? "The tunnel opened, but no daemon answered on port \(ssh.remotePort)." : last
            try? await Task.sleep(for: .seconds(1))
        }
        return "Failed: \(last)"
    }

    func removeNode(_ id: UUID) {
        remoteNodes.removeAll { $0.id == id }
        saveNodes()
        if id == selectedNodeID { select(Node.localID) }
    }

    private func saveNodes() {
        defaults.set(try? JSONEncoder().encode(remoteNodes), forKey: "nodes")
    }

    // MARK: Actions

    /// Bearer token for the selected node, in memory only. Read once per connection, again after a 401.
    private var token: String?
    private var tokenLoaded = false

    private var baseURL: URL? { node.ssh != nil ? tunnel.baseURL : URL(string: node.baseURL) }

    private func loadToken(_ node: Node) async throws {
        if node.isLocal { token = try LocalDaemon.readToken() }
        else if let ssh = node.ssh { token = await RemoteDaemon.token(ssh) }
        else { token = nil }   // direct URL: no token source; a 401 explains itself
        tokenLoaded = true
    }

    /// Runs a daemon call with the token; on 401 re-reads the token and retries once.
    private func call<T>(_ op: (DaemonClient) async throws -> T) async throws -> T {
        guard let url = baseURL else { throw DaemonClient.Failure.http(-1, "Not connected to \(node.name).") }
        let node = self.node
        if !tokenLoaded { try await loadToken(node) }
        do {
            return try await op(DaemonClient(baseURL: url, token: token))
        } catch DaemonClient.Failure.unauthorized {
            try await loadToken(node)
            return try await op(DaemonClient(baseURL: url, token: token))
        }
    }

    /// The daemon's id changes across restarts, so always read it from the latest status.
    private func currentID(_ infohash: String) -> Int? {
        status?.torrents.first { $0.infohash == infohash }?.daemonID
    }

    func togglePause(_ t: Torrent) async {
        guard let id = currentID(t.infohash) else { return }
        await run(t.infohash) {
            if t.stats.state == .paused { try await self.call { try await $0.resume(id) } }
            else { try await self.call { try await $0.pause(id) } }
        }
    }

    func setAllPaused(_ paused: Bool) async {
        for t in torrents where (t.stats.state == .paused) != paused && !t.stats.finished {
            await togglePause(t)
        }
    }

    func remove(_ t: Torrent, deleteFiles: Bool) async {
        guard let id = currentID(t.infohash) else { return }
        await run(t.infohash) { try await self.call { try await $0.remove(id, deleteFiles: deleteFiles) } }
    }

    func verify(_ t: Torrent, notify: Bool = false) async {
        guard let id = currentID(t.infohash) else { return }
        verifyBadge[t.infohash] = .running
        do {
            let r = try await call { try await $0.verify(id) }
            verifyBadge[t.infohash] = r.verified ? .passed : .failed(r.report.problems)
            if notify {
                Notifier.post(id: t.infohash,
                              title: r.verified ? "Downloaded and verified" : "Downloaded, but verification failed",
                              body: r.verified ? t.name : "\(t.name): \(r.report.problems)")
            }
        } catch {
            verifyBadge[t.infohash] = .failed(error.localizedDescription)
        }
    }

    /// Source is a magnet, a .torrent URL or path, or a catalog / hub model id.
    func add(_ source: String) async {
        let s = source.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !s.isEmpty else { return }
        do {
            let t = try await call { try await $0.add(source: s) }
            notice = "Added \(t.name)"
            await refresh()
        } catch {
            notice = error.localizedDescription
        }
    }

    /// A dropped .torrent file. The daemon reads the path itself, so only This Mac can use it.
    func addTorrentFile(_ url: URL) async {
        guard url.pathExtension.lowercased() == "torrent" else {
            notice = "Drop a .torrent file."
            return
        }
        guard node.isLocal else {
            notice = "\(node.name) can’t read files on this Mac. Paste a magnet link instead."
            return
        }
        await add(url.path)
    }

    private func run(_ infohash: String, _ op: () async throws -> Void) async {
        do {
            try await op()
            rowError[infohash] = nil
        } catch {
            rowError[infohash] = error.localizedDescription
        }
        await refresh()
    }

    // MARK: Daemon process

    func startDaemon() {
        guard let bin = binaryURL else { return }
        launchError = nil
        do {
            let pid = try LocalDaemon.start(bin)
            launchedPID = pid
            connection = .connecting
            failures = 0
            restartPolling()
            // If it dies right away (port taken, bad config), show why.
            Task {
                try? await Task.sleep(for: .seconds(3))
                if !LocalDaemon.isRunning(pid), launchedPID == pid {
                    launchedPID = nil
                    launchError = LocalDaemon.logTail() ?? "The daemon exited right after starting."
                }
            }
        } catch {
            launchError = error.localizedDescription
        }
    }

    /// Experimental: `ssh host 'nohup ~/.local/bin/modeltorrent daemon start &'` for SSH nodes.
    func startRemoteDaemon() async {
        guard let ssh = node.ssh else { return }
        launchError = await RemoteDaemon.start(ssh)
        failures = 0
        restartPolling()
    }

    /// SIGINT, not SIGTERM: the daemon only shuts down cleanly on Ctrl-C.
    func stopDaemon() {
        guard canStopDaemon, let pid = launchedPID else { return }
        kill(pid, SIGINT)
        launchedPID = nil
        restartPolling()
    }

    // MARK: Other apps (This Mac only)

    func openWithOllama(_ t: Torrent) async {
        guard let gguf = weights[t.infohash]?.gguf else { return }
        rowInfo[t.infohash] = "Importing into Ollama…"
        do {
            try await Integrations.openWithOllama(gguf: gguf, name: t.name)
            rowInfo[t.infohash] = "Opened in Ollama as \(Integrations.modelName(t.name))"
        } catch {
            rowInfo[t.infohash] = "Ollama: \(error.localizedDescription)"
        }
    }

    func openWithLMStudio(_ t: Torrent) async {
        let w = weights[t.infohash]
        rowInfo[t.infohash] = "Opening in LM Studio…"
        do {
            let tip = try await Integrations.openWithLMStudio(gguf: w?.gguf, folder: t.outputFolder, name: t.name)
            rowInfo[t.infohash] = tip ?? "Linked into LM Studio"
        } catch {
            rowInfo[t.infohash] = "LM Studio: \(error.localizedDescription)"
        }
    }

    // MARK: Files

    nonisolated static func llamaCommand(_ path: String) -> String {
        "llama-cli -m \"\(path.replacingOccurrences(of: "\"", with: "\\\""))\""
    }
}

/// Local notifications for finished downloads.
enum Notifier {
    static func requestAuthorization() {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { _, _ in }
    }

    /// Same id replaces the earlier "finished" banner with the verify result.
    static func post(id: String, title: String, body: String) {
        let c = UNMutableNotificationContent()
        c.title = title
        c.body = body
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: id, content: c, trigger: nil))
    }
}
