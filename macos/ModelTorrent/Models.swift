import Foundation

// Mirrors of the daemon's JSON (src/daemon.rs, src/engine.rs, src/manifest.rs).
// Decode with `JSONDecoder.daemon` (snake_case keys).

struct DaemonStatus: Decodable, Sendable, Equatable {
    var ok: Bool
    var uptimeSecs: UInt64
    var modelsDir: String
    var btListenPort: UInt16?
    var hubUrl: String?
    var torrentCount: Int
    var torrents: [Torrent]
}

struct Torrent: Decodable, Sendable, Equatable, Identifiable {
    /// Keyed by infohash: the daemon's numeric id resets when the daemon restarts.
    var id: String { infohash }
    var daemonID: Int
    var name: String
    var infohash: String
    var magnetUri: String
    var outputFolder: String
    var stats: TransferStats

    enum CodingKeys: String, CodingKey {
        case daemonID = "id", name, infohash, magnetUri, outputFolder, stats
    }

    /// Daemons before bdf903f report a magnet's name as the raw `magnet:` URI.
    /// Fall back to its `dn` parameter, then to the output folder's name.
    static func displayName(_ raw: String, folder: String) -> String {
        guard raw.hasPrefix("magnet:") else { return raw }
        let dn = URLComponents(string: raw)?.queryItems?.first { $0.name == "dn" }?.value
        if let dn, !dn.isEmpty { return dn }
        let last = URL(fileURLWithPath: folder).lastPathComponent
        return last.isEmpty || last == "/" ? raw : last
    }

    var fraction: Double {
        stats.totalBytes == 0 ? 0 : min(1, Double(stats.progressBytes) / Double(stats.totalBytes))
    }
    var phase: Phase { Phase(stats) }
}

extension Torrent {
    // In an extension so the memberwise init stays available.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        daemonID = try c.decode(Int.self, forKey: .daemonID)
        infohash = try c.decode(String.self, forKey: .infohash)
        magnetUri = try c.decode(String.self, forKey: .magnetUri)
        outputFolder = try c.decode(String.self, forKey: .outputFolder)
        stats = try c.decode(TransferStats.self, forKey: .stats)
        name = Torrent.displayName(try c.decode(String.self, forKey: .name), folder: outputFolder)
    }
}

struct TransferStats: Decodable, Sendable, Equatable {
    var state: TransferState
    var progressBytes: UInt64
    var totalBytes: UInt64
    var uploadedBytes: UInt64
    var downloadBps: UInt64   // bytes per second, despite the name
    var uploadBps: UInt64     // bytes per second
    var livePeers: UInt32
    var seenPeers: UInt32
    var finished: Bool
    var error: String?
}

/// `stats.state` is a free-form string on the Rust side; keep unknown values instead of failing.
enum TransferState: Decodable, Sendable, Equatable {
    case initializing, live, paused, error, unknown(String)

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        switch raw {
        case "initializing": self = .initializing
        case "live": self = .live
        case "paused": self = .paused
        case "error": self = .error
        default: self = .unknown(raw)
        }
    }
}

/// What the UI shows for a torrent. Same order of precedence as the TUI's state badge (src/tui.rs).
enum Phase: Equatable {
    case error, paused, checking, seeding, downloading, findingPeers, unknown(String)

    init(_ s: TransferStats) {
        switch s.state {
        case .error: self = .error
        case _ where s.error != nil: self = .error
        case .paused: self = .paused
        case .initializing: self = .checking
        case .live where s.finished: self = .seeding
        case .live where s.downloadBps > 0: self = .downloading
        case .live: self = .findingPeers
        case .unknown(let raw): self = .unknown(raw)
        }
    }

    var label: String {
        switch self {
        case .error: "Error"
        case .paused: "Paused"
        case .checking: "Checking"
        case .seeding: "Seeding"
        case .downloading: "Downloading"
        case .findingPeers: "Finding peers"
        case .unknown(let raw): raw.capitalized
        }
    }

    var symbol: String {
        switch self {
        case .error: "exclamationmark.triangle.fill"
        case .paused: "pause.circle.fill"
        case .checking: "magnifyingglass.circle.fill"
        case .seeding: "arrow.up.circle.fill"
        case .downloading: "arrow.down.circle.fill"
        case .findingPeers: "antenna.radiowaves.left.and.right.circle.fill"
        case .unknown: "questionmark.circle.fill"
        }
    }
}

/// Sidebar filters. Seeding means live and finished.
enum Filter: String, CaseIterable, Identifiable, Hashable {
    case all, downloading, seeding, paused
    var id: Self { self }

    var title: String { rawValue.capitalized }
    var symbol: String {
        switch self {
        case .all: "tray.full"
        case .downloading: "arrow.down.circle"
        case .seeding: "arrow.up.circle"
        case .paused: "pause.circle"
        }
    }

    func includes(_ t: Torrent) -> Bool {
        switch self {
        case .all: true
        case .downloading: !t.stats.finished && t.stats.state != .paused
        case .seeding: t.stats.state == .live && t.stats.finished
        case .paused: t.stats.state == .paused
        }
    }
}

// MARK: - Request and response bodies

struct AddRequest: Encodable, Sendable { var source: String }
struct AddResponse: Decodable, Sendable { var ok: Bool; var torrent: Torrent }
struct ErrorBody: Decodable, Sendable { var error: String }

struct VerifyResponse: Decodable, Sendable {
    var ok: Bool
    var verified: Bool
    var report: VerificationReport
}

struct VerificationReport: Decodable, Sendable, Equatable {
    var modelName: String
    var totalFiles: Int
    var verifiedFiles: Int
    var missingFiles: [String]
    var mismatchedFiles: [String]
    var invalidHeaders: [String]
    var unexpectedFiles: [String]

    /// One line for a badge tooltip, e.g. "2 mismatched, 1 missing".
    var problems: String {
        [("missing", missingFiles), ("mismatched", mismatchedFiles),
         ("invalid header", invalidHeaders), ("unexpected", unexpectedFiles)]
            .filter { !$0.1.isEmpty }
            .map { "\($0.1.count) \($0.0)" }
            .joined(separator: ", ")
    }
}

extension JSONDecoder {
    static var daemon: JSONDecoder {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return d
    }
}

// MARK: - Formatting (mirrors src/ui.rs and src/tui.rs)

enum Fmt {
    private static let units = ["B", "KiB", "MiB", "GiB", "TiB"]

    /// "4.68 GiB", same as Rust `format_bytes`.
    static func bytes(_ n: UInt64) -> String {
        guard n >= 1024 else { return "\(n) B" }
        var v = Double(n), i = 0
        while v >= 1024, i < units.count - 1 { v /= 1024; i += 1 }
        return String(format: "%.2f %@", v, units[i])
    }

    /// "38.00 MiB/s", same as Rust `format_speed`.
    static func speed(_ bps: UInt64) -> String { bytes(bps) + "/s" }

    /// Menu bar readout: "14.2M", "980K", "0". One decimal under 100, binary units.
    static func compactSpeed(_ bps: UInt64) -> String {
        guard bps >= 1024 else { return bps == 0 ? "0" : "\(bps)B" }
        var v = Double(bps), i = 0
        let letters = ["B", "K", "M", "G", "T"]
        while v >= 1024, i < letters.count - 1 { v /= 1024; i += 1 }
        return (v < 100 ? String(format: "%.1f", v) : String(format: "%.0f", v)) + letters[i]
    }

    /// Remaining time like the TUI: "45s", "12m 05s", "3h 07m", "2d 04h". nil when unknown.
    static func eta(remaining: UInt64, bps: UInt64) -> String? {
        guard bps > 0, remaining > 0 else { return nil }
        let s = remaining / bps
        switch s {
        case ..<60: return "\(s)s"
        case ..<3600: return String(format: "%llum %02llus", s / 60, s % 60)
        case ..<86_400: return String(format: "%lluh %02llum", s / 3600, (s % 3600) / 60)
        default: return String(format: "%llud %02lluh", s / 86_400, (s % 86_400) / 3600)
        }
    }

    static func eta(_ t: Torrent) -> String? {
        guard !t.stats.finished, t.stats.totalBytes > t.stats.progressBytes else { return nil }
        return eta(remaining: t.stats.totalBytes - t.stats.progressBytes, bps: t.stats.downloadBps)
    }

    static func uptime(_ secs: UInt64) -> String {
        let d = secs / 86_400, h = (secs % 86_400) / 3600, m = (secs % 3600) / 60
        return d > 0 ? "\(d)d \(h)h" : h > 0 ? "\(h)h \(m)m" : "\(m)m"
    }

    static func percent(_ f: Double) -> String { String(format: "%.1f%%", f * 100) }
}
