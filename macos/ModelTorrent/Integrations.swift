import AppKit
import Foundation

/// "Open with Ollama" and "Open with LM Studio". Commands run as argument arrays; the only string
/// that goes through a shell is the Terminal line, built by `terminalScript` with explicit quoting.
///
/// Behavior relied on (checked 2026-12-11):
/// - Ollama: `ollama create <name> -f <Modelfile>` with `FROM <path.gguf>` uploads the GGUF into
///   Ollama's own blob store (cmd/cmd.go createBlob), so it uses the file's size again on disk.
/// - LM Studio: `lms import <file>` moves the file by default; `-l/--symbolic-link` links it,
///   `--user-repo` skips prompts, `-y` skips confirmations (lms import --help, lmstudio-ai/docs import.md).
enum Integrations {
    struct Weights: Equatable, Sendable {
        var gguf: String?            // the model's .gguf (first shard of a split model); nil when none or ambiguous
        var hasSafetensors: Bool
    }

    /// Slow on big folders: call off the main actor.
    nonisolated static func scan(_ folder: String, name: String) -> Weights {
        guard let e = FileManager.default.enumerator(at: URL(filePath: folder), includingPropertiesForKeys: nil,
                                                      options: [.skipsHiddenFiles]) else { return Weights(gguf: nil, hasSafetensors: false) }
        var ggufs: [String] = []
        var safetensors = false
        for case let u as URL in e {
            switch u.pathExtension.lowercased() {
            case "gguf": ggufs.append(u.path)
            case "safetensors": safetensors = true
            default: break
            }
        }
        return Weights(gguf: pickGGUF(ggufs, name: name), hasSafetensors: safetensors)
    }

    /// The one .gguf to open: the only one, else the one named like the torrent. Later shards of a
    /// split model (-0000N-of-) don't count. nil when it's ambiguous, so the actions stay hidden.
    nonisolated static func pickGGUF(_ paths: [String], name: String) -> String? {
        func key(_ s: String) -> String { String(s.lowercased().filter { $0.isLetter || $0.isNumber }) }
        func stem(_ p: String) -> String {
            let base = URL(filePath: p).deletingPathExtension().lastPathComponent
            return base.replacing(/-\d{5}-of-\d{5}$/, with: "")
        }
        let firsts = paths.filter { p in
            guard let m = p.firstMatch(of: /-(\d{5})-of-\d{5}\.gguf$/.ignoresCase()) else { return true }
            return Int(m.1) == 1
        }.sorted()
        if firsts.count == 1 { return firsts[0] }
        let n = key(name)
        guard !n.isEmpty else { return nil }
        let exact = firsts.filter { key(stem($0)) == n }
        if exact.count == 1 { return exact[0] }
        let containing = firsts.filter { key(stem($0)).contains(n) }
        return containing.count == 1 ? containing[0] : nil
    }

    // MARK: Locating the tools

    private static var home: URL { FileManager.default.homeDirectoryForCurrentUser }

    static var ollama: URL? {
        [URL(filePath: "/opt/homebrew/bin/ollama"), URL(filePath: "/usr/local/bin/ollama"),
         home.appending(path: ".ollama/bin/ollama"),
         URL(filePath: "/Applications/Ollama.app/Contents/Resources/ollama")]
            .first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    static var lms: URL? {
        let u = home.appending(path: ".lmstudio/bin/lms")
        return FileManager.default.isExecutableFile(atPath: u.path) ? u : nil
    }

    static var lmStudioApp: URL? {
        NSWorkspace.shared.urlForApplication(withBundleIdentifier: "ai.elementlabs.lmstudio")
            ?? [URL(filePath: "/Applications/LM Studio.app"), home.appending(path: "Applications/LM Studio.app")]
                .first { FileManager.default.fileExists(atPath: $0.path) }
    }

    // MARK: Pure helpers (unit tested)

    /// Ollama model names: lowercase letters, digits, '.', '_' and '-'.
    nonisolated static func modelName(_ raw: String) -> String {
        var out = ""
        for ch in raw.lowercased() {
            if ch.isASCII && (ch.isLetter || ch.isNumber || ch == "." || ch == "_") { out.append(ch) }
            else if !out.hasSuffix("-") { out.append("-") }
        }
        let trimmed = out.trimmingCharacters(in: CharacterSet(charactersIn: "-._"))
        return trimmed.isEmpty ? "model" : String(trimmed.prefix(60))
    }

    /// A line break in the path would add Modelfile instructions, so refuse it.
    nonisolated static func modelfile(gguf: String) throws -> String {
        guard !gguf.contains(where: { $0 == "\n" || $0 == "\r" || $0 == "\r\n" }) else {
            throw NSError(domain: "ModelTorrent", code: 1,
                          userInfo: [NSLocalizedDescriptionKey: "The file name has a line break. Rename it and try again."])
        }
        return "FROM \(gguf)\n"
    }

    /// POSIX single-quoting: 'it'\''s'.
    nonisolated static func shellQuote(_ s: String) -> String {
        "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    /// AppleScript that opens Terminal running `ollama run <name>`. The shell line is single-quoted
    /// per argument, then escaped for an AppleScript string literal.
    nonisolated static func terminalScript(ollama: String, model: String) -> String {
        let line = [ollama, "run", model].map(shellQuote).joined(separator: " ")
        let literal = line.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
        return "tell application \"Terminal\"\nactivate\ndo script \"\(literal)\"\nend tell"
    }

    // MARK: Running

    /// Runs a tool and returns its combined output, or throws with the last lines of it.
    static func run(_ exe: URL, _ args: [String]) async throws -> String {
        let r = try await Subprocess.run(exe, args, merge: true)
        if r.status == 0 { return r.out }
        let tail = r.out.split(separator: "\n").suffix(3).joined(separator: "\n")
        throw NSError(domain: "ModelTorrent", code: Int(r.status),
                      userInfo: [NSLocalizedDescriptionKey: tail.isEmpty ? "\(exe.lastPathComponent) failed" : tail])
    }

    /// Creates the Ollama model from the GGUF, then opens Terminal with `ollama run`.
    static func openWithOllama(gguf: String, name: String) async throws {
        guard let ollama else { throw CocoaError(.fileNoSuchFile) }
        let dir = FileManager.default.temporaryDirectory.appending(path: "modeltorrent-ollama-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appending(path: "Modelfile")
        try modelfile(gguf: gguf).write(to: file, atomically: true, encoding: .utf8)
        let model = modelName(name)
        _ = try await run(ollama, ["create", model, "-f", file.path])
        _ = try await run(URL(filePath: "/usr/bin/osascript"), ["-e", terminalScript(ollama: ollama.path, model: model)])
    }

    /// Links a GGUF into LM Studio with `lms import -l`, then opens LM Studio.
    /// Without `lms`, or for a safetensors folder, opens LM Studio and reveals the files instead.
    /// Returns a tip to show when it used the fallback.
    static func openWithLMStudio(gguf: String?, folder: String, name: String) async throws -> String? {
        if let gguf, let lms {
            _ = try await run(lms, ["import", "-y", "-l", "--user-repo", "modeltorrent/\(modelName(name))", gguf])
            if let app = lmStudioApp { _ = try await run(URL(filePath: "/usr/bin/open"), ["-a", app.path]) }
            return nil
        }
        if let app = lmStudioApp { _ = try await run(URL(filePath: "/usr/bin/open"), ["-a", app.path]) }
        NSWorkspace.shared.activateFileViewerSelecting([URL(filePath: gguf ?? folder)])
        return gguf == nil
            ? "LM Studio opened. It loads models from its own models folder; link this folder there to use it."
            : "LM Studio opened. Install its command line tool (lms) so ModelTorrent can link models in for you."
    }

    static func fileSize(_ path: String) -> UInt64 {
        ((try? FileManager.default.attributesOfItem(atPath: path))?[.size] as? NSNumber)?.uint64Value ?? 0
    }
}
