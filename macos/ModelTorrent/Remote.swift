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

    /// `ssh -N … -L <local>:127.0.0.1:<remote> user@host`, as an argument array (no shell).
    func tunnelArguments(localPort: Int) -> [String] {
        ["-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15"] + commonArguments
            + ["-L", "\(localPort):127.0.0.1:\(remotePort)", destination]
    }

    /// Experimental: start the remote daemon detached. The remote command is a fixed string.
    var startDaemonArguments: [String] {
        commonArguments + [destination,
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

    var baseURL: URL? { localPort.map { URL(string: "http://127.0.0.1:\($0)")! } }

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
    }

    /// The first successful status call through the tunnel proves it works.
    func markConnected() {
        if state == .connecting { state = .connected }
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
        let err = Pipe()
        p.standardError = err
        p.terminationHandler = { [weak self] proc in
            let text = String(data: err.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            let code = proc.terminationStatus
            Task { @MainActor in self?.exited(proc, code: code, stderr: text) }
        }
        do {
            try p.run()
            process = p
            localPort = port
            state = .connecting
        } catch {
            state = .failed(error.localizedDescription)
        }
    }

    private func exited(_ p: Process, code: Int32, stderr: String) {
        guard p === process, target != nil else { return }   // stopped on purpose, or replaced
        process = nil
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

enum RemoteDaemon {
    /// Remote command that prints the daemon token: macOS location first, then Linux.
    static let catTokenCommand =
        #"cat "$HOME/Library/Application Support/modeltorrent/daemon.token" 2>/dev/null || cat "$HOME/.config/modeltorrent/daemon.token" 2>/dev/null"#

    /// Reads the remote token over ssh with the node's identity. nil if none (daemon without auth) or ssh failed.
    static func token(_ target: SSHTarget) async -> String? {
        await withCheckedContinuation { cont in
            let p = Process()
            p.executableURL = URL(filePath: "/usr/bin/ssh")
            p.arguments = target.commonArguments + [target.destination, catTokenCommand]
            p.standardInput = FileHandle.nullDevice
            p.standardError = FileHandle.nullDevice
            let out = Pipe()
            p.standardOutput = out
            p.terminationHandler = { proc in
                let text = String(data: out.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8)?
                    .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                cont.resume(returning: proc.terminationStatus == 0 && !text.isEmpty ? text : nil)
            }
            do { try p.run() } catch { cont.resume(returning: nil) }
        }
    }

    /// Runs the detached start command over ssh and returns ssh's error text, if any.
    static func start(_ target: SSHTarget) async -> String? {
        await withCheckedContinuation { cont in
            let p = Process()
            p.executableURL = URL(filePath: "/usr/bin/ssh")
            p.arguments = target.startDaemonArguments
            p.standardInput = FileHandle.nullDevice
            p.standardOutput = FileHandle.nullDevice
            let err = Pipe()
            p.standardError = err
            p.terminationHandler = { proc in
                let text = String(data: err.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
                cont.resume(returning: proc.terminationStatus == 0 ? nil : (text.isEmpty ? "ssh failed." : text))
            }
            do { try p.run() } catch { cont.resume(returning: error.localizedDescription) }
        }
    }
}
