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

    /// The local token only goes to a daemon on this Mac, even when MODELTORRENT_DAEMON_URL points elsewhere.
    static func isLoopback(_ url: URL?) -> Bool {
        guard let host = url?.host()?.trimmingCharacters(in: CharacterSet(charactersIn: "[]")).lowercased() else { return false }
        if host == "localhost" || host == "::1" { return true }
        var addr = in_addr()
        return inet_pton(AF_INET, host, &addr) == 1 && UInt32(bigEndian: addr.s_addr) >> 24 == 127
    }
}

/// Bearer tokens per node. A read that finishes after the user switched nodes is dropped, so it
/// can't overwrite the token of the node now selected.
struct TokenCache {
    private var byNode: [UUID: String?] = [:]
    func token(for node: UUID) -> String?? { byNode[node] }
    mutating func store(_ token: String?, for node: UUID, selected: UUID) {
        if node == selected { byNode[node] = .some(token) }
    }
    mutating func clear() { byNode = [:] }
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
    case noManifest
    case failed(String)
}

enum RemoteOllamaState: Equatable {
    case idle
    case checking
    case installed(String)
    case missing
}

struct OllamaEndpoint: Equatable, Sendable {
    var nodeID: UUID
    var nodeName: String
    var model: String
    var localPort: Int
    var baseURL: String { "http://127.0.0.1:\(localPort)" }
    var openAIBaseURL: String { "\(baseURL)/v1" }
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
    /// Our unreaped child. Only `reapChild` reaps it and clears this in the same step, so a PID we
    /// signal is always still ours (a zombie keeps its PID until reaped).
    private(set) var launchedPID: pid_t?
    private var stopSent: pid_t?
    private(set) var launchError: String?
    var binaryURL: URL? { LocalDaemon.binary() }

    /// The SSH tunnel for the selected node, when it is an SSH node.
    let tunnel = Tunnel()
    /// Dedicated SSH tunnel forwarding a remote node's Ollama (127.0.0.1:11434) to a random local port.
    let ollamaTunnel = Tunnel()
    private(set) var remoteOllamaState: RemoteOllamaState = .idle
    private(set) var ollamaEndpoint: OllamaEndpoint?

    // Polling
    private var visibleSurfaces = 0
    private var failures = 0
    private var pollTask: Task<Void, Never>?
    private var scanning: Set<String> = []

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
        if let ssh = node.ssh {
            tunnel.start(ssh)
            probeRemoteOllama(for: node)
        }
    }

    /// Called when the app quits: end the ssh process this app started.
    func shutdown() { Tunnel.stopAll() }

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
    var canStopDaemon: Bool { node.isLocal && launchedPID != nil && launchedPID != stopSent }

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
        reapChild()
        let node = self.node
        if let ssh = node.ssh {
            if tunnel.state == .idle { tunnel.start(ssh) }
            if let probe = tunnel.probeURL, await Self.probe(probe) { tunnel.markConnected(probe) }
            guard node.id == selectedNodeID else { return }
            if tunnel.baseURL == nil {
                failures += 1
                if case .failed(let why) = tunnel.state { connection = .offline(why) }
                else if failures >= 4 { connection = .offline("The tunnel opened, but no daemon answered on port \(ssh.remotePort).") }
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
            } else {
                connection = .offline(error.localizedDescription)
            }
        }
    }

    /// Tokenless status call: did a daemon answer here? A 401 counts (it wants the token we haven't sent yet).
    private static func probe(_ url: URL) async -> Bool {
        do { _ = try await DaemonClient(baseURL: url).status(); return true }
        catch DaemonClient.Failure.unauthorized { return true }
        catch { return false }
    }

    private func apply(_ new: DaemonStatus) {
        let old = Dictionary((status?.torrents ?? []).map { ($0.infohash, $0) }, uniquingKeysWith: { a, _ in a })
        // A finished transition only counts when we saw the torrent unfinished on this node.
        for t in new.torrents where t.stats.finished && old[t.infohash]?.stats.finished == false {
            Notifier.post(id: t.infohash, title: "Download finished", body: t.name)
            Task { await self.verify(t, notify: true) }
        }
        if node.isLocal || node.ssh != nil {
            let ssh = node.ssh
            for t in new.torrents where t.stats.finished && !scanning.contains(t.infohash)
                && (old[t.infohash]?.stats.finished != true || weights[t.infohash] == nil) {
                scanning.insert(t.infohash)
                let (nodeID, folder, name, hash) = (selectedNodeID, t.outputFolder, t.name, t.infohash)
                Task {
                    let w: Integrations.Weights
                    if let ssh {
                        w = await RemoteOllama.scanWeights(ssh, folder: folder, name: name)
                    } else {
                        w = await Task.detached { Integrations.scan(folder, name: name) }.value
                    }
                    scanning.remove(hash)
                    if nodeID == selectedNodeID { weights[hash] = w }
                }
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
        tokens.clear()
        failures = 0
        tunnel.stop()
        ollamaTunnel.stop()
        ollamaEndpoint = nil
        remoteOllamaState = .idle
        if let ssh = node.ssh {
            tunnel.start(ssh)
            probeRemoteOllama(for: node)
        }
        connection = .connecting
        restartPolling()
    }

    private func probeRemoteOllama(for targetNode: Node) {
        guard let ssh = targetNode.ssh else { remoteOllamaState = .idle; return }
        let nodeID = targetNode.id
        remoteOllamaState = .checking
        Task {
            let path = await RemoteOllama.probeInstalled(ssh)
            guard nodeID == selectedNodeID else { return }
            remoteOllamaState = path.map { .installed($0) } ?? .missing
        }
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
        // One deadline for the tunnel and the token read; cancelling ends both ssh processes.
        let work = Task { await Self.probeThrough(t, ssh) }
        let timer = Task { try? await Task.sleep(for: .seconds(15)); work.cancel() }
        defer { timer.cancel() }
        return await work.value ?? "Failed: Timed out after 15 seconds."
    }

    private static func probeThrough(_ t: Tunnel, _ ssh: SSHTarget) async -> String? {
        while !Task.isCancelled {
            if case .failed(let why) = t.state { return "Failed: \(why)" }
            if let u = t.probeURL, await probe(u) { t.markConnected(u) }
            if let u = t.baseURL {
                let remoteToken = await RemoteDaemon.token(ssh)
                guard !Task.isCancelled else { return nil }
                do {
                    let s = try await DaemonClient(baseURL: u, token: remoteToken).status()
                    return "Connected: \(s.torrentCount) torrent(s), up \(Fmt.uptime(s.uptimeSecs))."
                } catch { return "Failed: \(error.localizedDescription)" }
            }
            try? await Task.sleep(for: .seconds(1))
        }
        return nil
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
    private var tokens = TokenCache()

    private var baseURL: URL? { node.ssh != nil ? tunnel.baseURL : URL(string: node.baseURL) }

    private func loadToken(_ node: Node) async throws -> String? {
        let t: String?
        if node.isLocal { t = Node.isLoopback(URL(string: node.baseURL)) ? try LocalDaemon.readToken() : nil }
        else if let ssh = node.ssh { t = await RemoteDaemon.token(ssh) }
        else { t = nil }   // direct URL: no token source; a 401 explains itself
        tokens.store(t, for: node.id, selected: selectedNodeID)
        return t
    }

    /// Runs a daemon call with the token; on 401 re-reads the token and retries once.
    private func call<T>(_ op: (DaemonClient) async throws -> T) async throws -> T {
        guard let url = baseURL else { throw DaemonClient.Failure.http(-1, "Not connected to \(node.name).") }
        let node = self.node
        let token: String? = if let cached = tokens.token(for: node.id) { cached } else { try await loadToken(node) }
        do {
            return try await op(DaemonClient(baseURL: url, token: token))
        } catch DaemonClient.Failure.unauthorized {
            return try await op(DaemonClient(baseURL: url, token: try await loadToken(node)))
        }
    }

    /// The daemon's id changes across restarts, so always read it from the latest status.
    private func currentID(_ infohash: String) -> Int? {
        status?.torrents.first { $0.infohash == infohash }?.daemonID
    }

    func togglePause(_ t: Torrent) async {
        guard let id = currentID(t.infohash) else { return }
        let h = t.infohash
        await run(h) {
            if t.stats.state == .paused { try await self.call { try await $0.resume(id, infohash: h) } }
            else { try await self.call { try await $0.pause(id, infohash: h) } }
        }
    }

    func setAllPaused(_ paused: Bool) async {
        let nodeID = selectedNodeID
        for t in torrents where (t.stats.state == .paused) != paused && !t.stats.finished {
            guard nodeID == selectedNodeID else { return }
            await togglePause(t)
        }
    }

    func remove(_ t: Torrent, deleteFiles: Bool) async {
        let nodeID = selectedNodeID
        await refresh()   // re-resolve the id right before deleting: ids are reused
        guard nodeID == selectedNodeID, let id = currentID(t.infohash) else { return }
        let h = t.infohash
        await run(h) { try await self.call { try await $0.remove(id, infohash: h, deleteFiles: deleteFiles) } }
    }

    nonisolated static func isMissingManifest(_ error: Error) -> Bool {
        if case DaemonClient.Failure.http(400, let msg) = error,
           msg?.localizedCaseInsensitiveContains("manifest not found") == true {
            return true
        }
        return false
    }

    func verify(_ t: Torrent, notify: Bool = false) async {
        guard let id = currentID(t.infohash) else { return }
        let nodeID = selectedNodeID
        verifyBadge[t.infohash] = .running
        do {
            let r = try await call { try await $0.verify(id) }
            guard nodeID == selectedNodeID else { return }
            verifyBadge[t.infohash] = r.verified ? .passed : .failed(r.report.problems)
            if notify {
                Notifier.post(id: t.infohash,
                              title: r.verified ? "Downloaded and verified" : "Downloaded, but verification failed",
                              body: r.verified ? t.name : "\(t.name): \(r.report.problems)")
            }
        } catch {
            guard nodeID == selectedNodeID else { return }
            if Self.isMissingManifest(error) {
                verifyBadge[t.infohash] = notify ? nil : .noManifest
            } else {
                verifyBadge[t.infohash] = .failed(error.localizedDescription)
            }
        }
    }

    /// Source is a magnet, a .torrent URL or path, or a catalog / hub model id.
    func add(_ source: String) async {
        let s = source.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !s.isEmpty else { return }
        let nodeID = selectedNodeID
        do {
            let t = try await call { try await $0.add(source: s) }
            guard nodeID == selectedNodeID else { return }
            notice = "Added \(t.name)"
            await refresh()
        } catch {
            guard nodeID == selectedNodeID else { return }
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
        let nodeID = selectedNodeID
        do {
            try await op()
            guard nodeID == selectedNodeID else { return }
            rowError[infohash] = nil
        } catch {
            guard nodeID == selectedNodeID else { return }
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
            stopSent = nil
            connection = .connecting
            failures = 0
            restartPolling()
            // If it dies right away (port taken, bad config), show why.
            Task {
                try? await Task.sleep(for: .seconds(3))
                if launchedPID == pid, stopSent != pid, reapChild() {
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
        let nodeID = selectedNodeID
        let error = await RemoteDaemon.start(ssh)
        guard nodeID == selectedNodeID else { return }
        launchError = error
        failures = 0
        restartPolling()
    }

    /// SIGINT, not SIGTERM: the daemon only shuts down cleanly on Ctrl-C.
    func stopDaemon() {
        guard canStopDaemon, !reapChild(), let pid = launchedPID else { return }
        kill(pid, SIGINT)   // still unreaped, so this PID is still our child
        stopSent = pid
        restartPolling()
    }

    /// The one place that reaps the daemon child. Returns true when it had exited.
    @discardableResult
    private func reapChild() -> Bool {
        guard let pid = launchedPID else { return false }
        var status: Int32 = 0
        guard waitpid(pid, &status, WNOHANG) == pid else { return false }
        launchedPID = nil
        stopSent = nil
        return true
    }

    // MARK: Other apps

    func openWithOllama(_ t: Torrent) async {
        if node.ssh != nil {
            await openWithRemoteOllama(t)
            return
        }
        guard let gguf = weights[t.infohash]?.gguf else { return }
        rowInfo[t.infohash] = "Importing into Ollama…"
        do {
            try await Integrations.openWithOllama(gguf: gguf, name: t.name)
            rowInfo[t.infohash] = "Opened in Ollama as \(Integrations.modelName(t.name))"
        } catch {
            rowInfo[t.infohash] = "Ollama: \(error.localizedDescription)"
        }
    }

    func openWithRemoteOllama(_ t: Torrent) async {
        guard let ssh = node.ssh, let gguf = weights[t.infohash]?.gguf else { return }
        let nodeID = selectedNodeID
        let nodeName = node.name
        let ollamaPath: String
        if case .installed(let p) = remoteOllamaState {
            ollamaPath = p
        } else if let p = await RemoteOllama.probeInstalled(ssh) {
            guard nodeID == selectedNodeID else { return }
            remoteOllamaState = .installed(p)
            ollamaPath = p
        } else {
            guard nodeID == selectedNodeID else { return }
            remoteOllamaState = .missing
            rowInfo[t.infohash] = "Ollama is not installed on \(nodeName)."
            return
        }

        rowInfo[t.infohash] = "Starting Ollama & importing on \(nodeName)…"
        do {
            let model = try await RemoteOllama.ensureAndImport(ssh, ollama: ollamaPath, gguf: gguf, name: t.name)
            guard nodeID == selectedNodeID else { return }
            rowInfo[t.infohash] = "Forwarding Ollama from \(nodeName)…"
            ollamaTunnel.start(ssh, remotePort: RemoteOllama.defaultPort)
            var readyPort: Int?
            for _ in 0..<20 {
                guard nodeID == selectedNodeID else { ollamaTunnel.stop(); return }
                if case .failed(let why) = ollamaTunnel.state {
                    throw NSError(domain: "ModelTorrent", code: 1, userInfo: [NSLocalizedDescriptionKey: why])
                }
                if let probe = ollamaTunnel.probeURL, let port = ollamaTunnel.localPort,
                   await RemoteOllama.probeEndpoint(probe) {
                    ollamaTunnel.markConnected(probe)
                    readyPort = port
                    break
                }
                try? await Task.sleep(for: .milliseconds(500))
            }
            guard nodeID == selectedNodeID else { ollamaTunnel.stop(); return }
            guard let port = readyPort else {
                ollamaTunnel.stop()
                throw NSError(domain: "ModelTorrent", code: 1,
                              userInfo: [NSLocalizedDescriptionKey: "Timed out waiting for forwarded Ollama endpoint."])
            }
            let ep = OllamaEndpoint(nodeID: nodeID, nodeName: nodeName, model: model, localPort: port)
            ollamaEndpoint = ep
            rowInfo[t.infohash] = "Serving \(model) via \(ep.baseURL) (OpenAI: \(ep.openAIBaseURL))"
        } catch {
            guard nodeID == selectedNodeID else { return }
            rowInfo[t.infohash] = "Remote Ollama: \(error.localizedDescription)"
        }
    }

    func stopRemoteOllama() {
        ollamaTunnel.stop()
        ollamaEndpoint = nil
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
        "llama-cli -m " + Integrations.shellQuote(path)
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
