import Charts
import SwiftUI

// Pieces shared by the menu bar popover and the main window. All content layer: no glass here
// except the buttons in DaemonDownView.

extension Phase {
    var color: Color {
        switch self {
        case .error: .red
        case .paused: .orange
        case .checking: .purple
        case .seeding: .green
        case .downloading: .accentColor
        case .findingPeers: .teal
        case .unknown: .gray
        }
    }
}

/// Thin progress bar that eases between poll updates.
struct ProgressBar: View {
    var fraction: Double
    var tint: Color
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        GeometryReader { g in
            ZStack(alignment: .leading) {
                Capsule().fill(.quaternary)
                Capsule().fill(tint.gradient)
                    .frame(width: fraction > 0 ? max(g.size.height, g.size.width * fraction) : 0)
            }
        }
        .frame(height: 5)
        .animation(reduceMotion ? nil : .smooth(duration: 0.9), value: fraction)
        .accessibilityElement()
        .accessibilityLabel("Progress")
        .accessibilityValue(Fmt.percent(fraction))
    }
}

struct VerifyBadgeView: View {
    var badge: VerifyBadge?

    var body: some View {
        switch badge {
        case .running:
            HStack(spacing: 4) { ProgressView().controlSize(.mini); Text("Verifying") }
                .font(.caption2).foregroundStyle(.secondary)
        case .passed:
            Label("Verified", systemImage: "checkmark.seal.fill")
                .font(.caption2.weight(.semibold)).foregroundStyle(.green)
                .help("Every file matches its SHA-256")
        case .noManifest:
            Label("No manifest", systemImage: "info.circle")
                .font(.caption2.weight(.medium)).foregroundStyle(.secondary)
                .help("This torrent has no modeltorrent.json manifest (BitTorrent piece hashes still passed).")
        case .failed(let why):
            Label("Verify failed", systemImage: "xmark.seal.fill")
                .font(.caption2.weight(.semibold)).foregroundStyle(.red)
                .help(why)
        case nil:
            EmptyView()
        }
    }
}

/// Download and upload bytes/s from the client-side history ring.
struct BandwidthChart: View {
    var samples: [Sample]
    var showAxes = true

    private struct Point: Identifiable {
        var id: String { "\(series)-\(time.timeIntervalSince1970)" }
        var time: Date, series: String, value: Double
    }

    var body: some View {
        let points = samples.flatMap {
            [Point(time: $0.time, series: "Download", value: $0.down), Point(time: $0.time, series: "Upload", value: $0.up)]
        }
        let peak = max(1024, samples.map { max($0.down, $0.up) }.max() ?? 0) * 1.15
        Chart(points) { p in
            AreaMark(x: .value("Time", p.time), y: .value("Speed", p.value), stacking: .unstacked)
                .foregroundStyle(by: .value("Direction", p.series))
                .opacity(0.22)
                .interpolationMethod(.monotone)
            LineMark(x: .value("Time", p.time), y: .value("Speed", p.value), series: .value("Direction", p.series))
                .foregroundStyle(by: .value("Direction", p.series))
                .lineStyle(StrokeStyle(lineWidth: 1.6))
                .interpolationMethod(.monotone)
        }
        .chartForegroundStyleScale(["Download": Color.accentColor, "Upload": Color.green])
        .chartLegend(.hidden)
        .chartYScale(domain: 0...peak)
        .chartXAxis(.hidden)
        .chartYAxis {
            if showAxes {
                AxisMarks(values: .automatic(desiredCount: 3)) { v in
                    AxisGridLine()
                    AxisValueLabel { if let d = v.as(Double.self) { Text(Fmt.compactSpeed(UInt64(d)) + "/s") } }
                }
            }
        }
        .accessibilityLabel("Bandwidth over the last two minutes")
        .accessibilityValue(samples.last.map { "Download \(Fmt.speed(UInt64($0.down))), upload \(Fmt.speed(UInt64($0.up)))" } ?? "No data yet")
    }
}

/// "Paste magnet or catalog id" field that calls POST /v1/torrents/add.
struct AddField: View {
    var store: DaemonStore
    @State private var text = ""
    @State private var busy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                TextField("Paste magnet or catalog id", text: $text)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(submit)
                if busy { ProgressView().controlSize(.small) }
                Button("Add", action: submit)
                    .disabled(text.trimmingCharacters(in: .whitespaces).isEmpty || busy)
            }
            if let notice = store.notice {
                Text(notice).font(.caption).foregroundStyle(.secondary).lineLimit(2).textSelection(.enabled)
            }
        }
    }

    private func submit() {
        let source = text
        busy = true
        Task {
            await store.add(source)
            busy = false
            if store.notice?.hasPrefix("Added") == true { text = "" }
        }
    }
}

/// Shown instead of data when the daemon can't be reached. Never shows zeros.
struct DaemonDownView: View {
    var store: DaemonStore
    var compact = false

    var body: some View {
        VStack(spacing: compact ? 8 : 12) {
            if store.connection == .connecting {
                ProgressView().controlSize(compact ? .small : .regular)
                Text("Connecting to \(store.node.name)…").foregroundStyle(.secondary)
            } else if store.refused {
                refused
            } else if store.node.isLocal {
                local
            } else {
                remote
            }
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: compact ? .infinity : 420)
        .padding(compact ? 12 : 32)
    }

    private var reason: String? {
        if case .offline(let why) = store.connection { return why }
        return nil
    }

    @ViewBuilder private var local: some View {
        Image(systemName: "bolt.horizontal.circle")
            .font(.system(size: compact ? 28 : 44, weight: .light)).foregroundStyle(.secondary)
        Text("The ModelTorrent daemon is not running").font(compact ? .headline : .title3.weight(.semibold))
        Text("Nothing is downloading or seeding. Could not reach \(store.node.baseURL.replacingOccurrences(of: "http://", with: "")).")
            .font(.callout).foregroundStyle(.secondary)
        if let reason { Text(reason).font(.caption).foregroundStyle(.tertiary) }

        if store.binaryURL != nil {
            GlassGroup {
                Button { store.startDaemon() } label: { Label("Start Daemon", systemImage: "power") }
                    .glassButton(prominent: true)
                    .controlSize(compact ? .regular : .large)
            }
        } else {
            Text("The modeltorrent command isn’t installed. Install it from the repository checkout:")
                .font(.callout).foregroundStyle(.secondary)
            CommandBox(command: "cargo install --path .")
        }
        if let err = store.launchError {
            Text(err).font(.caption.monospaced()).foregroundStyle(.red)
                .lineLimit(6).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    /// Something answered on the port but refused us; starting a daemon would not help.
    @ViewBuilder private var refused: some View {
        Image(systemName: "lock.trianglebadge.exclamationmark")
            .font(.system(size: compact ? 28 : 44, weight: .light)).foregroundStyle(.secondary)
        Text("\(store.node.name) refused the connection").font(compact ? .headline : .title3.weight(.semibold))
        if let reason { Text(reason).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
        Text(store.node.isLocal
             ? "The daemon is running. ModelTorrent reads its token from \(LocalDaemon.tokenURL.path) and retries every few seconds."
             : "The daemon answered but rejected the request. ModelTorrent reads its token over SSH and retries every few seconds.")
            .font(.caption).foregroundStyle(.tertiary)
    }

    @ViewBuilder private var remote: some View {
        Image(systemName: "network.slash")
            .font(.system(size: compact ? 28 : 44, weight: .light)).foregroundStyle(.secondary)
        Text("Can’t reach \(store.node.name)").font(compact ? .headline : .title3.weight(.semibold))
        Text(store.node.summary).font(.callout.monospaced()).foregroundStyle(.secondary)
        if let reason { Text(reason).font(.caption).foregroundStyle(.tertiary) }
        if store.node.ssh != nil {
            Text("ModelTorrent keeps retrying the SSH tunnel. If it connects but nothing answers, the daemon isn’t running on that Mac.")
                .font(.callout).foregroundStyle(.secondary)
            Button { Task { await store.startRemoteDaemon() } } label: {
                Label("Start Daemon on \(store.node.name) (experimental)", systemImage: "power")
            }
            .glassButton()
            .help("Runs ~/.local/bin/modeltorrent daemon start over SSH, detached with nohup")
            if let err = store.launchError {
                Text(err).font(.caption.monospaced()).foregroundStyle(.red).lineLimit(4).textSelection(.enabled)
            }
        } else {
            Text("Check that the daemon is running there and that your SSH tunnel is open:")
                .font(.callout).foregroundStyle(.secondary)
            CommandBox(command: "ssh -N -L \(URL(string: store.node.baseURL)?.port ?? 17878):127.0.0.1:7878 you@mac-studio")
        }
    }
}

/// Monospaced command with a copy button.
struct CommandBox: View {
    var command: String
    var body: some View {
        HStack(spacing: 8) {
            Text(command).font(.callout.monospaced()).textSelection(.enabled).lineLimit(1)
            Spacer(minLength: 0)
            Button { copy(command) } label: { Image(systemName: "doc.on.doc") }
                .buttonStyle(.borderless).help("Copy")
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}

func copy(_ s: String) {
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(s, forType: .string)
}

/// Accept dropped .torrent files.
extension View {
    func torrentDrop(_ store: DaemonStore) -> some View {
        dropDestination(for: URL.self) { urls, _ in
            guard !urls.isEmpty else { return false }
            Task { for u in urls { await store.addTorrentFile(u) } }
            return true
        }
    }
}
