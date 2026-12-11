import ServiceManagement
import SwiftUI

enum SidebarItem: Hashable {
    case filter(Filter)
    case settings
}

struct MainWindow: View {
    var store: DaemonStore
    @State private var selection: SidebarItem? = .filter(.all)

    var body: some View {
        NavigationSplitView {
            Sidebar(store: store, selection: $selection)
                .navigationSplitViewColumnWidth(min: 200, ideal: 220, max: 280)
        } detail: {
            switch selection ?? .filter(.all) {
            case .filter(let f): TorrentList(store: store, filter: f)
            case .settings: SettingsView(store: store)
            }
        }
        .frame(minWidth: 760, minHeight: 480)
        .onAppear {
            store.surface(visible: true)
            NSApp.setActivationPolicy(.regular)
            NSApp.activate()
        }
        .onDisappear {
            store.surface(visible: false)
            NSApp.setActivationPolicy(.accessory)   // back to menu-bar-only once the window closes
        }
    }
}

// MARK: - Sidebar

private struct Sidebar: View {
    var store: DaemonStore
    @Binding var selection: SidebarItem?

    var body: some View {
        List(selection: $selection) {
            Section("Transfers") {
                ForEach(Filter.allCases) { f in
                    Label(f.title, systemImage: f.symbol)
                        .badge(store.isOnline ? store.count(f) : 0)
                        .tag(SidebarItem.filter(f))
                }
            }
            Section {
                Label("Settings", systemImage: "gearshape").tag(SidebarItem.settings)
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            NodeSwitcher(store: store) { selection = .settings }
                .padding(10)
        }
    }
}

/// Picks which daemon the app talks to.
private struct NodeSwitcher: View {
    var store: DaemonStore
    var manage: () -> Void

    var body: some View {
        Menu {
            Picker("Node", selection: Binding(get: { store.selectedNodeID }, set: { store.select($0) })) {
                ForEach(store.nodes) { n in
                    Label(n.name, systemImage: n.isLocal ? "laptopcomputer" : "server.rack").tag(n.id)
                }
            }
            .pickerStyle(.inline)
            Divider()
            Button("Manage Nodes…", action: manage)
        } label: {
            HStack(spacing: 8) {
                Image(systemName: store.node.isLocal ? "laptopcomputer" : "server.rack")
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text(store.node.name).font(.callout.weight(.medium)).lineLimit(1)
                    HStack(spacing: 4) {
                        Circle().fill(dotColor).frame(width: 6, height: 6)
                        Text(statusText).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                Spacer(minLength: 0)
                Image(systemName: "chevron.up.chevron.down").font(.caption).foregroundStyle(.secondary)
            }
            .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .accessibilityLabel("Node: \(store.node.name), \(statusText)")
    }

    private var dotColor: Color {
        switch store.connection {
        case .online: .green
        case .connecting: .orange
        case .offline: .red
        }
    }

    private var statusText: String {
        switch store.connection {
        case .online: store.status.map { "Running · up \(Fmt.uptime($0.uptimeSecs))" } ?? "Running"
        case .connecting: "Connecting…"
        case .offline: "Not reachable"
        }
    }
}

// MARK: - Transfers

private struct TorrentList: View {
    var store: DaemonStore
    var filter: Filter
    @State private var removing: Torrent?
    @State private var showAdd = false

    var body: some View {
        let rows = store.torrents.filter(filter.includes)
        Group {
            if !store.isOnline {
                DaemonDownView(store: store).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                VStack(spacing: 0) {
                    chartHeader
                    if rows.isEmpty {
                        ContentUnavailableView(emptyTitle, systemImage: filter.symbol,
                                               description: Text("Paste a magnet link with Add, or drop a .torrent file here."))
                            .frame(maxHeight: .infinity)
                    } else {
                        List(rows) { t in
                            TorrentRow(store: store, torrent: t, onRemove: { removing = t })
                        }
                        .listStyle(.inset)
                        .scrollContentBackground(.hidden)
                    }
                }
            }
        }
        .navigationTitle(filter.title)
        .navigationSubtitle(store.node.name)
        .torrentDrop(store)
        .toolbar {
            ToolbarItemGroup {
                if store.isOnline {
                    let anyRunning = store.torrents.contains { !$0.stats.finished && $0.stats.state != .paused }
                    Button {
                        Task { await store.setAllPaused(anyRunning) }
                    } label: {
                        Label(anyRunning ? "Pause All" : "Resume All", systemImage: anyRunning ? "pause" : "play")
                    }
                    .disabled(!store.torrents.contains { !$0.stats.finished })
                    .help(anyRunning ? "Pause every unfinished download" : "Resume every paused download")

                    Button { showAdd = true } label: { Label("Add", systemImage: "plus") }
                        .help("Add a magnet link or catalog id")
                        .popover(isPresented: $showAdd, arrowEdge: .bottom) {
                            AddField(store: store).padding(14).frame(width: 380)
                        }
                }
            }
        }
        .confirmationDialog("Remove “\(removing?.name ?? "")”?", isPresented: Binding(
            get: { removing != nil }, set: { if !$0 { removing = nil } }
        ), presenting: removing) { t in
            Button("Remove from List") { Task { await store.remove(t, deleteFiles: false) } }
            Button("Remove and Delete Files", role: .destructive) { Task { await store.remove(t, deleteFiles: true) } }
            Button("Cancel", role: .cancel) {}
        } message: { t in
            Text("The daemon stops downloading and seeding it. The files in \(t.outputFolder) stay on disk unless you choose Delete Files, which can’t be undone.")
        }
    }

    private var emptyTitle: String {
        switch filter {
        case .all: "No models yet"
        case .downloading: "Nothing downloading"
        case .seeding: "Nothing seeding"
        case .paused: "Nothing paused"
        }
    }

    private var chartHeader: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 18) {
                stat("Download", "arrow.down", Fmt.speed(store.totalDown), .accentColor)
                stat("Upload", "arrow.up", Fmt.speed(store.totalUp), .green)
                stat("Peers", "person.2", "\(store.livePeers)", .secondary)
                Spacer()
                Text("Last 2 minutes").font(.caption).foregroundStyle(.tertiary)
            }
            BandwidthChart(samples: store.history).frame(height: 110)
        }
        .padding(.horizontal, 20).padding(.top, 14).padding(.bottom, 10)
    }

    private func stat(_ title: String, _ symbol: String, _ value: String, _ tint: Color) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Label(title, systemImage: symbol).font(.caption.weight(.medium)).foregroundStyle(tint)
            Text(value).font(.title3.weight(.semibold)).monospacedDigit().contentTransition(.numericText())
        }
        .accessibilityElement(children: .combine)
    }
}

private struct TorrentRow: View {
    var store: DaemonStore
    var torrent: Torrent
    var onRemove: () -> Void

    var body: some View {
        let phase = torrent.phase
        let s = torrent.stats
        HStack(alignment: .center, spacing: 12) {
            Image(systemName: phase.symbol)
                .font(.title2).foregroundStyle(phase.color)
                .frame(width: 26)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 8) {
                    Text(torrent.name).font(.body.weight(.medium)).lineLimit(1).truncationMode(.middle)
                    VerifyBadgeView(badge: store.verifyBadge[torrent.infohash])
                    Spacer(minLength: 8)
                    Text(phase.label).font(.caption.weight(.medium)).foregroundStyle(phase.color)
                }
                ProgressBar(fraction: torrent.fraction, tint: phase.color)
                HStack {
                    Text("\(Fmt.bytes(s.progressBytes)) of \(Fmt.bytes(s.totalBytes)) · \(Fmt.percent(torrent.fraction))")
                    Spacer()
                    Text(detail(phase))
                }
                .font(.caption).foregroundStyle(.secondary).monospacedDigit().lineLimit(1)
                if let err = store.rowError[torrent.infohash] ?? s.error {
                    Text(err).font(.caption).foregroundStyle(.red).lineLimit(2).textSelection(.enabled)
                }
            }
            if phase != .error && !s.finished {
                PauseButton(store: store, torrent: torrent)
            }
            Menu {
                TorrentActions(store: store, torrent: torrent, onRemove: onRemove)
            } label: {
                Image(systemName: "ellipsis.circle")
            }
            .menuStyle(.button).buttonStyle(.borderless).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel("Actions for \(torrent.name)")
        }
        .padding(.vertical, 6)
        .contextMenu { TorrentActions(store: store, torrent: torrent, onRemove: onRemove) }
    }

    private func detail(_ phase: Phase) -> String {
        let s = torrent.stats
        let peers = "\(s.livePeers) peers"
        switch phase {
        case .seeding:
            return "↑ \(Fmt.speed(s.uploadBps)) · \(Fmt.bytes(s.uploadedBytes)) uploaded · \(peers)"
        case .downloading, .findingPeers, .checking:
            let eta = Fmt.eta(torrent).map { " · ETA \($0)" } ?? ""
            return "↓ \(Fmt.speed(s.downloadBps)) ↑ \(Fmt.speed(s.uploadBps)) · \(peers)\(eta)"
        default:
            return peers
        }
    }
}

private struct TorrentActions: View {
    var store: DaemonStore
    var torrent: Torrent
    var onRemove: () -> Void

    var body: some View {
        let local = store.node.isLocal
        if local {
            Button("Reveal in Finder") {
                NSWorkspace.shared.activateFileViewerSelecting([URL(filePath: torrent.outputFolder)])
            }
        }
        Button("Copy Path") { copy(torrent.outputFolder) }
        if local, let gguf = store.ggufPath[torrent.infohash] {
            Button("Copy llama-cli Command") { copy(DaemonStore.llamaCommand(gguf)) }
        }
        Button("Copy Magnet Link") { copy(torrent.magnetUri) }
        Divider()
        Button("Verify SHA-256") { Task { await store.verify(torrent) } }
            .disabled(store.verifyBadge[torrent.infohash] == .running)
        if torrent.phase != .error && !torrent.stats.finished {
            Button(torrent.stats.state == .paused ? "Resume" : "Pause") { Task { await store.togglePause(torrent) } }
        }
        Divider()
        Button("Remove…", role: .destructive, action: onRemove)
    }
}

// MARK: - Settings

private struct SettingsView: View {
    var store: DaemonStore
    @State private var loginStatus = SMAppService.mainApp.status
    @State private var loginError: String?
    @State private var newName = ""
    @State private var newURL = ""
    @State private var nodeError: String?

    var body: some View {
        Form {
            Section("General") {
                Toggle("Launch at Login", isOn: Binding(
                    get: { loginStatus == .enabled || loginStatus == .requiresApproval },
                    set: { setLogin($0) }))
                if loginStatus == .requiresApproval {
                    HStack {
                        Text("Approve ModelTorrent in System Settings → General → Login Items.").foregroundStyle(.secondary)
                        Button("Open Login Items") { SMAppService.openSystemSettingsLoginItems() }
                    }
                }
                if let loginError { Text(loginError).foregroundStyle(.red).font(.caption) }
            }

            Section {
                ForEach(store.nodes) { n in
                    HStack {
                        Image(systemName: n.isLocal ? "laptopcomputer" : "server.rack").foregroundStyle(.secondary)
                        VStack(alignment: .leading) {
                            Text(n.name)
                            Text(n.baseURL).font(.caption.monospaced()).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if n.id == store.selectedNodeID {
                            Text("Current").font(.caption).foregroundStyle(.secondary)
                        } else {
                            Button("Use") { store.select(n.id) }
                        }
                        if !n.isLocal {
                            Button(role: .destructive) { store.removeNode(n.id) } label: { Image(systemName: "trash") }
                                .buttonStyle(.borderless).help("Remove \(n.name)")
                        }
                    }
                }
                HStack {
                    TextField("Name", text: $newName).frame(maxWidth: 140)
                    TextField("Base URL, e.g. http://127.0.0.1:17878", text: $newURL)
                    Button("Add Node") {
                        nodeError = store.addNode(name: newName, baseURL: newURL)
                        if nodeError == nil { newName = ""; newURL = "" }
                    }
                    .disabled(newURL.isEmpty)
                }
                if let nodeError { Text(nodeError).foregroundStyle(.red).font(.caption) }
                if let host = URL(string: newURL)?.host, !["127.0.0.1", "localhost", "::1"].contains(host) {
                    Text("This address is not on this Mac. The daemon’s API has no authentication, so reach other Macs through an SSH tunnel instead of exposing the port.")
                        .font(.caption).foregroundStyle(.orange)
                }
            } header: {
                Text("Nodes")
            } footer: {
                VStack(alignment: .leading, spacing: 6) {
                    Text("To watch another Mac, such as a Mac Studio, forward its daemon port to this Mac over SSH and add the forwarded address as a node. The daemon only listens on 127.0.0.1 and has no authentication, so never expose its port to a network.")
                    CommandBox(command: "ssh -N -L 17878:127.0.0.1:7878 you@mac-studio")
                }
                .font(.caption).foregroundStyle(.secondary)
            }

            Section("Daemon on This Mac") {
                LabeledContent("Control port", value: "\(store.localPort)")
                LabeledContent("Config file", value: LocalDaemon.configURL.path)
                LabeledContent("Command", value: store.binaryURL?.path ?? "Not found")
                LabeledContent("Log", value: LocalDaemon.logURL.path)
                if store.node.isLocal, let s = store.status, store.isOnline {
                    LabeledContent("Uptime", value: Fmt.uptime(s.uptimeSecs))
                    LabeledContent("Models folder", value: s.modelsDir)
                    LabeledContent("BitTorrent port", value: s.btListenPort.map(String.init) ?? "None")
                    LabeledContent("Hub", value: s.hubUrl ?? "None")
                }
                if store.canStopDaemon {
                    Button("Stop Daemon") { store.stopDaemon() }
                        .help("Sends Ctrl-C (SIGINT) to the daemon this app started")
                } else if store.node.isLocal && !store.isOnline && store.binaryURL != nil {
                    Button("Start Daemon") { store.startDaemon() }
                }
            }

            Section("Polling") {
                LabeledContent("While a window or the menu is open", value: "Every 1 second")
                LabeledContent("In the background", value: "Every 5 seconds")
                LabeledContent("While unreachable", value: "Backs off to every 10 seconds")
                LabeledContent("Now", value: "Every \(store.pollInterval.components.seconds) s")
            }
        }
        .formStyle(.grouped)
        .navigationTitle("Settings")
        .onAppear {
            loginStatus = SMAppService.mainApp.status
            store.reloadConfig()
        }
    }

    private func setLogin(_ on: Bool) {
        loginError = nil
        do {
            if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
        } catch {
            loginError = error.localizedDescription
        }
        loginStatus = SMAppService.mainApp.status
    }
}
