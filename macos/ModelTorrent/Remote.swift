import Foundation
import Observation

/// A remote Mac reached through an SSH tunnel the app owns. Stored in UserDefaults; holds no secrets
/// (the identity file is a path; keys stay in ~/.ssh or the ssh-agent).
struct SSHTarget: Codable, Hashable, Sendable {
    var host: String            // hostname, IP or a ~/.ssh/config alias
    var user: String = ""       // empty: ssh decides (config or current user)
    var port: Int? = nil
    var identityFile: String? = nil
    var remotePort: Int = 7878  // daemon control port on the remote Mac

    var destination: String { user.isEmpty ? host : "\(user)@\(host)" }

    /// Returns a problem, or nil when the fields are safe to pass to ssh.
    var problem: String? {
        let bad = CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "@'\"`$;|&"))
        if host.isEmpty { return "Enter a host." }
        if host.hasPrefix("-") || host.rangeOfCharacter(from: bad) != nil { return "The host can’t contain spaces, quotes or @." }
        if user.hasPrefix("-") || user.rangeOfCharacter(from: bad) != nil { return "The user name can’t contain spaces, quotes or @." }
        if let port, !(1...65535).contains(port) { return "The SSH port must be 1–65535." }
        if !(1...65535).contains(remotePort) { return "The daemon port must be 1–65535." }
        return nil
    }

    /// Options shared by the tunnel and remote commands. BatchMode: never prompt for a password.
    var commonArguments: [String] {
        var a = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]
        if let identityFile, !identityFile.isEmpty { a += ["-i", identityFile] }
        if let port { a += ["-p", String(port)] }
        return a
    }

    /// `ssh -N … -L 127.0.0.1:<local>:127.0.0.1:<remote> -- user@host`, as an argument array (no shell).
    /// The forward listens on loopback only; no -f, so ssh stays our child.
    func tunnelArguments(localPort: Int) -> [String] {
        ["-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15",
         "-o", "GatewayPorts=no", "-o", "ForkAfterAuthentication=no"] + commonArguments
            + ["-L", "127.0.0.1:\(localPort):127.0.0.1:\(remotePort)", "--", destination]
    }

    /// Experimental: start the remote daemon detached. The remote command is a fixed string.
    var startDaemonArguments: [String] {
        commonArguments + ["--", destination,
            "nohup ~/.local/bin/modeltorrent daemon start > ~/Library/Logs/modeltorrent-daemon.log 2>&1 < /dev/null &"]
    }
}

enum Ports {
    /// A free loopback TCP port, chosen by the kernel.
    static func free() -> Int? {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let ok = withUnsafeMutablePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, len) == 0 && getsockname(fd, $0, &len) == 0
            }
        }
        return ok ? Int(UInt16(bigEndian: addr.sin_port)) : nil
    }
}

/// One `ssh -N -L` process owned by the app. Reconnects with backoff until stopped.
@MainActor
@Observable
final class Tunnel {
    enum State: Equatable { case idle, connecting, connected, failed(String) }

    private(set) var state: State = .idle
    private(set) var localPort: Int?
    private var target: SSHTarget?
    private var process: Process?
    private var attempts = 0
    private var retry: Task<Void, Never>?

    /// Every tunnel with a live ssh process, so quitting the app can end them all.
    private static var running: [ObjectIdentifier: Tunnel] = [:]
    static func stopAll() { Array(running.values).forEach { $0.stop() } }

    private var url: URL? {
        guard process?.isRunning == true, let localPort else { return nil }
        return URL(string: "http://127.0.0.1:\(localPort)")!
    }
    /// Only usable (and only gets the token) after a probe through the forward answered while ssh was alive.
    var baseURL: URL? { state == .connected ? url : nil }
    /// Where to send the tokenless probe while ssh is setting up the forward.
    var probeURL: URL? { state == .connecting ? url : nil }

    func start(_ target: SSHTarget) {
        stop()
        self.target = target
        attempts = 0
        launch()
    }

    /// Terminates only the ssh process this tunnel started.
    func stop() {
        retry?.cancel()
        retry = nil
        target = nil
        if let p = process, p.isRunning { p.terminate() }
        process = nil
        localPort = nil
        state = .idle
        Self.running[ObjectIdentifier(self)] = nil
    }

    /// Call when a probe sent to `probed` got a daemon answer. Ignored if the tunnel moved on since.
    func markConnected(_ probed: URL) {
        guard state == .connecting, probed == probeURL else { return }
        state = .connected
        attempts = 0
    }

    private func launch() {
        guard let target else { return }
        if let problem = target.problem { state = .failed(problem); return }
        guard let port = Ports.free() else { state = .failed("No free local port."); return }
        let p = Process()
        p.executableURL = URL(filePath: "/usr/bin/ssh")
        p.arguments = target.tunnelArguments(localPort: port)
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = FileHandle.nullDevice
        let err = PipeTail()
        p.standardError = err.pipe
        p.terminationHandler = { [weak self] proc in
            let text = err.finish()
            let code = proc.terminationStatus
            Task { @MainActor in self?.exited(proc, code: code, stderr: text) }
        }
        do {
            try p.run()
            process = p
            localPort = port
            state = .connecting
            Self.running[ObjectIdentifier(self)] = self
        } catch {
            state = .failed(error.localizedDescription)
        }
    }

    private func exited(_ p: Process, code: Int32, stderr: String) {
        guard p === process, target != nil else { return }   // stopped on purpose, or replaced
        process = nil
        localPort = nil
        Self.running[ObjectIdentifier(self)] = nil
        let reason = stderr.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("Warning: Permanently added") }.last
        state = .failed(reason ?? "ssh exited with status \(code).")
        attempts += 1
        let delay: Int = min(60, 1 << min(attempts, 6))   // 2, 4, 8 … 60 s
        retry = Task { [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled else { return }
            self?.launch()
        }
    }
}

/// Drains a pipe as data arrives, so the child never blocks on a full pipe, and keeps only the last `limit` bytes.
final class PipeTail: @unchecked Sendable {
    let pipe = Pipe()
    private let lock = NSLock()
    private var data = Data()
    private let limit: Int

    init(limit: Int = 64 * 1024) {
        self.limit = limit
        pipe.fileHandleForReading.readabilityHandler = { [weak self] h in
            let d = h.availableData
            if d.isEmpty { h.readabilityHandler = nil } else { self?.append(d) }
        }
    }

    private func append(_ d: Data) {
        lock.lock(); defer { lock.unlock() }
        data.append(d)
        if data.count > limit { data.removeFirst(data.count - limit) }
    }

    /// Call once the process has exited: stops draining and returns what was kept.
    func finish() -> String {
        let h = pipe.fileHandleForReading
        h.readabilityHandler = nil
        append(h.readDataToEndOfFile())
        lock.lock(); defer { lock.unlock() }
        return String(decoding: data, as: UTF8.self)
    }
}

enum Subprocess {
    struct Result: Sendable { var status: Int32; var out: String; var err: String }

    /// Runs a program to completion with stdout and stderr drained (stderr folded into `out` when `merge`).
    /// Cancelling the calling task terminates the program.
    static func run(_ exe: URL, _ args: [String], merge: Bool = false) async throws -> Result {
        nonisolated(unsafe) let p = Process()
        p.executableURL = exe
        p.arguments = args
        p.standardInput = FileHandle.nullDevice
        let out = PipeTail(), err = merge ? out : PipeTail()
        p.standardOutput = out.pipe
        p.standardError = err.pipe
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { cont in
                p.terminationHandler = { proc in
                    cont.resume(returning: Result(status: proc.terminationStatus, out: out.finish(), err: merge ? "" : err.finish()))
                }
                do {
                    try p.run()
                    if Task.isCancelled { p.terminate() }
                } catch { cont.resume(throwing: error) }
            }
        } onCancel: {
            if p.isRunning { p.terminate() }
        }
    }
}

enum RemoteDaemon {
    /// Remote command that prints the daemon token: macOS location first, then Linux.
    static let catTokenCommand =
        #"cat "$HOME/Library/Application Support/modeltorrent/daemon.token" 2>/dev/null || cat "$HOME/.config/modeltorrent/daemon.token" 2>/dev/null"#

    static func tokenArguments(_ target: SSHTarget) -> [String] {
        target.commonArguments + ["--", target.destination, catTokenCommand]
    }

    /// Reads the remote token over ssh with the node's identity. nil if none (daemon without auth) or ssh failed.
    static func token(_ target: SSHTarget) async -> String? {
        guard target.problem == nil,
              let r = try? await Subprocess.run(URL(filePath: "/usr/bin/ssh"), tokenArguments(target)),
              r.status == 0 else { return nil }
        let text = r.out.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    /// Runs the detached start command over ssh and returns ssh's error text, if any.
    static func start(_ target: SSHTarget) async -> String? {
        if let problem = target.problem { return problem }
        do {
            let r = try await Subprocess.run(URL(filePath: "/usr/bin/ssh"), target.startDaemonArguments)
            if r.status == 0 { return nil }
            let text = r.err.trimmingCharacters(in: .whitespacesAndNewlines)
            return text.isEmpty ? "ssh failed." : text
        } catch {
            return error.localizedDescription
        }
    }
}
