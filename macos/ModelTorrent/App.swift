import SwiftUI
import UserNotifications

@main
struct ModelTorrentApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var store: DaemonStore

    init() {
        let store = DaemonStore()
        store.start()
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { store.shutdown() }
        }
        _store = State(initialValue: store)
    }

    var body: some Scene {
        MenuBarExtra {
            MenuBarView(store: store)
        } label: {
            MenuBarLabel(store: store)
        }
        .menuBarExtraStyle(.window)

        Window("ModelTorrent", id: "main") {
            MainWindow(store: store)
        }
        .defaultSize(width: 940, height: 640)
    }
}

@MainActor final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    /// Set by the menu bar label, which has SwiftUI's openWindow action.
    @MainActor static var openMain: (() -> Void)?

    func applicationDidFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
        Notifier.requestAuthorization()
    }

    /// Opening the app again (Finder, Spotlight, `open`) shows the main window.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if !hasVisibleWindows { Self.openMain?() }
        return true
    }

    // Show banners even while the window is frontmost.
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        [.banner, .sound]
    }
}

@MainActor
func showMainWindow(_ openWindow: OpenWindowAction) {
    NSApp.setActivationPolicy(.regular)
    NSApp.activate()
    openWindow(id: "main")
}

/// Live readout while data moves, a quiet icon when idle, a dotted icon when unreachable.
struct MenuBarLabel: View {
    var store: DaemonStore
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        label.onAppear { AppDelegate.openMain = { [openWindow] in showMainWindow(openWindow) } }
    }

    @ViewBuilder private var label: some View {
        if !store.isOnline {
            Image(systemName: store.connection == .connecting ? "arrow.down.circle" : "arrow.down.circle.dotted")
                .accessibilityLabel("ModelTorrent: daemon unreachable")
        } else if store.totalDown > 0 || store.totalUp > 0 {
            HStack(spacing: 3) {
                Image(systemName: "arrow.up.arrow.down.circle.fill")
                Text("↓ \(Fmt.compactSpeed(store.totalDown)) ↑ \(Fmt.compactSpeed(store.totalUp))")
                    .monospacedDigit()
            }
            .accessibilityLabel("ModelTorrent: down \(Fmt.speed(store.totalDown)), up \(Fmt.speed(store.totalUp))")
        } else {
            Image(systemName: "arrow.down.circle")
                .accessibilityLabel("ModelTorrent: idle")
        }
    }
}

// MARK: - Popover

struct MenuBarView: View {
    var store: DaemonStore
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            if store.isOnline {
                throughput
                transfers
                AddField(store: store)
            } else {
                DaemonDownView(store: store, compact: true)
                    .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            Divider()
            footer
        }
        .padding(14)
        .frame(width: 340)
        .torrentDrop(store)
        .onAppear { store.surface(visible: true) }
        .onDisappear { store.surface(visible: false) }
    }

    private var header: some View {
        HStack(spacing: 8) {
            Circle().fill(store.isOnline ? Color.green : store.connection == .connecting ? .orange : .red)
                .frame(width: 8, height: 8)
                .accessibilityHidden(true)
            Text("ModelTorrent").font(.headline)
            Spacer()
            Text(subtitle).font(.callout).foregroundStyle(.secondary).lineLimit(1)
        }
    }

    private var subtitle: String {
        let up = store.status.map { " · up \(Fmt.uptime($0.uptimeSecs))" } ?? ""
        return store.isOnline ? store.node.name + up : "\(store.node.name) · not running"
    }

    private var throughput: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                rate("Download", "arrow.down", store.totalDown, .accentColor)
                Spacer()
                rate("Upload", "arrow.up", store.totalUp, .green)
            }
            BandwidthChart(samples: store.history, showAxes: false).frame(height: 40)
            let seeding = store.count(.seeding)
            Text("\(store.livePeers) peers · \(store.torrents.count) models · \(seeding) seeding")
                .font(.caption).foregroundStyle(.secondary).monospacedDigit()
        }
        .padding(12)
        .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private func rate(_ title: String, _ symbol: String, _ bps: UInt64, _ tint: Color) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Label(title, systemImage: symbol).font(.caption.weight(.medium)).foregroundStyle(tint)
            Text(Fmt.speed(bps)).font(.title3.weight(.semibold)).monospacedDigit().contentTransition(.numericText())
        }
        .accessibilityElement(children: .combine)
    }

    private var transfers: some View {
        let active = store.active
        return VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Active transfers").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                Spacer()
                Text("\(active.count)").font(.caption).foregroundStyle(.secondary)
            }
            if active.isEmpty {
                Text(store.torrents.isEmpty ? "No models yet. Paste a magnet link to start."
                                            : "Nothing downloading. \(store.count(.seeding)) models seeding.")
                    .font(.callout).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 6)
            }
            ForEach(active.prefix(4)) { t in PopoverRow(store: store, torrent: t) }
            if active.count > 4 {
                Button("Show all \(active.count) in window") { showMainWindow(openWindow) }
                    .buttonStyle(.link).font(.caption)
            }
        }
    }

    private var footer: some View {
        HStack {
            Button { showMainWindow(openWindow) } label: { Label("Open Window", systemImage: "macwindow") }
            Spacer()
            if store.canStopDaemon {
                Button("Stop Daemon") { store.stopDaemon() }
            }
            Button("Quit") { NSApp.terminate(nil) }.keyboardShortcut("q")
        }
        .controlSize(.regular)
    }
}

private struct PopoverRow: View {
    var store: DaemonStore
    var torrent: Torrent

    var body: some View {
        let phase = torrent.phase
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Text(torrent.name).font(.callout.weight(.medium)).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 4)
                if phase != .error {
                    PauseButton(store: store, torrent: torrent)
                }
            }
            ProgressBar(fraction: torrent.fraction, tint: phase.color)
            Text(meta(phase)).font(.caption).foregroundStyle(phase == .error ? .red : .secondary)
                .monospacedDigit().lineLimit(1)
        }
    }

    private func meta(_ phase: Phase) -> String {
        if let err = store.rowError[torrent.infohash] ?? torrent.stats.error { return err }
        let pct = Fmt.percent(torrent.fraction)
        switch phase {
        case .downloading:
            return "\(pct) · \(Fmt.speed(torrent.stats.downloadBps))" + (Fmt.eta(torrent).map { " · \($0) left" } ?? "")
        default:
            return "\(phase.label) · \(pct)"
        }
    }
}

struct PauseButton: View {
    var store: DaemonStore
    var torrent: Torrent

    var body: some View {
        let paused = torrent.stats.state == .paused
        Button {
            Task { await store.togglePause(torrent) }
        } label: {
            Image(systemName: paused ? "play.fill" : "pause.fill")
        }
        .buttonStyle(.borderless)
        .help(paused ? "Resume" : "Pause")
        .accessibilityLabel("\(paused ? "Resume" : "Pause") \(torrent.name)")
    }
}
