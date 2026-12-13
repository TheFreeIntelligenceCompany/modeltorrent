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
                    Label(n.name, systemImage: n.isLocal ? "laptopcomputer" : n.ssh != nil ? "lock.shield" : "server.rack").tag(n.id)
                }
            }
            .pickerStyle(.inline)
            Divider()
            Button("Manage Nodes…", action: manage)
        } label: {
            HStack(spacing: 8) {
                Image(systemName: store.node.isLocal ? "laptopcomputer" : store.node.ssh != nil ? "lock.shield" : "server.rack")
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
        case .offline: store.refused ? "Refused connection" : "Not reachable"
        }
    }
}

// MARK: - Transfers

private struct TorrentList: View {
    var store: DaemonStore
    var filter: Filter
    @State private var removing: Torrent?
    @State private var toOllama: Torrent?
    @State private var showAdd = false

    var body: some View {
        let rows = store.torrents.filter(filter.includes)
        Group {
            if !store.isOnline {
                DaemonDownView(store: store).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                VStack(spacing: 0) {
                    chartHeader
                    if let ep = store.ollamaEndpoint {
                        ollamaBanner(ep)
                    }
                    if rows.isEmpty {
                        ContentUnavailableView(emptyTitle, systemImage: filter.symbol,
                                               description: Text("Paste a magnet link with Add, or drop a .torrent file here."))
                            .frame(maxHeight: .infinity)
                    } else {
                        List(rows) { t in
                            TorrentRow(store: store, torrent: t, onRemove: { removing = t }, onOllama: { toOllama = t })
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
        .confirmationDialog(
            store.node.ssh != nil
                ? "Run “\(toOllama?.name ?? "")” on \(store.node.name) with Ollama?"
                : "Open “\(toOllama?.name ?? "")” with Ollama?",
            isPresented: Binding(get: { toOllama != nil }, set: { if !$0 { toOllama = nil } }),
            presenting: toOllama
        ) { t in
            Button(store.node.ssh != nil ? "Import and Forward" : "Import and Open") {
                Task { await store.openWithOllama(t) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { t in
            if store.node.ssh != nil {
                Text("Imports “\(Integrations.modelName(t.name))” into Ollama on \(store.node.name) (using extra disk space equal to the GGUF size) and forwards Ollama to a random local port on this Mac.")
            } else {
                let size = store.weights[t.infohash]?.gguf.map { Fmt.bytes(Integrations.fileSize($0)) } ?? "?"
                Text("Ollama copies the GGUF into its own model storage, so this uses about \(size) more disk space. Then Terminal opens with “ollama run \(Integrations.modelName(t.name))”.")
            }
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

    private func ollamaBanner(_ ep: OllamaEndpoint) -> some View {
        HStack(spacing: 10) {
            Image(systemName: "network").foregroundStyle(.green)
            VStack(alignment: .leading, spacing: 2) {
                Text("Ollama on \(ep.nodeName): \(ep.model)")
                    .font(.caption.weight(.semibold))
                Text("\(ep.baseURL)  ·  OpenAI: \(ep.openAIBaseURL)")
                    .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
            }
            Spacer()
            Button("Copy URL") { copy(ep.baseURL) }.controlSize(.small)
            Button("Copy /v1") { copy(ep.openAIBaseURL) }.controlSize(.small)
            Button("Stop") { store.stopRemoteOllama() }.controlSize(.small)
        }
        .padding(.horizontal, 20).padding(.vertical, 8)
        .background(.quaternary.opacity(0.45))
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
    var onOllama: () -> Void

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
                if let info = store.rowInfo[torrent.infohash] {
                    Text(info).font(.caption).foregroundStyle(.secondary).lineLimit(2).textSelection(.enabled)
                }
            }
            // Keep the slot when hidden so every row's bar ends at the same x.
            let canPause = phase != .error && !s.finished
            PauseButton(store: store, torrent: torrent)
                .opacity(canPause ? 1 : 0).disabled(!canPause).accessibilityHidden(!canPause)
            Menu {
                TorrentActions(store: store, torrent: torrent, onRemove: onRemove, onOllama: onOllama)
            } label: {
                Image(systemName: "ellipsis.circle")
            }
            .menuStyle(.button).buttonStyle(.borderless).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel("Actions for \(torrent.name)")
        }
        .padding(.vertical, 6)
        .contextMenu { TorrentActions(store: store, torrent: torrent, onRemove: onRemove, onOllama: onOllama) }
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
    var onOllama: () -> Void

    var body: some View {
        // Local-file actions only make sense for a daemon on this Mac; show them disabled otherwise.
        let local = store.node.isLocal
        let suffix = local ? "" : " (This Mac only)"
        let w = store.weights[torrent.infohash]
        Button("Reveal in Finder" + suffix) {
            NSWorkspace.shared.activateFileViewerSelecting([URL(filePath: torrent.outputFolder)])
        }
        .disabled(!local)
        Button("Copy Path") { copy(torrent.outputFolder) }
        if !local {
            Button("Copy llama-cli Command" + suffix) {}.disabled(true)
            if store.node.ssh != nil {
                let noFile = w == nil ? " (looking for model file…)" : " (no model file found)"
                switch store.remoteOllamaState {
                case .checking:
                    Button("Run on \(store.node.name) with Ollama (checking…)") {}.disabled(true)
                case .missing:
                    Button("Run on \(store.node.name) with Ollama (Ollama not installed)") {}.disabled(true)
                case .installed, .idle:
                    if w?.gguf != nil {
                        Button("Run on \(store.node.name) with Ollama…", action: onOllama)
                    } else {
                        Button("Run on \(store.node.name) with Ollama" + (w?.hasSafetensors == true ? " (needs a .gguf)" : noFile)) {}.disabled(true)
                    }
                }
            } else {
                Button("Open with Ollama" + suffix) {}.disabled(true)
            }
            Button("Open with LM Studio" + suffix) {}.disabled(true)
        } else {
            // Always list these; when they can't run, show them disabled with the reason.
            let noFile = w == nil ? " (looking for model file…)" : " (no model file on this Mac)"
            if let gguf = w?.gguf {
                Button("Copy llama-cli Command") { copy(DaemonStore.llamaCommand(gguf)) }
            } else {
                Button("Copy llama-cli Command" + noFile) {}.disabled(true)
            }
            if Integrations.ollama == nil {
                Button("Open with Ollama (Ollama not installed)") {}.disabled(true)
            } else if w?.gguf != nil {
                Button("Open with Ollama…", action: onOllama)
            } else {
                Button("Open with Ollama" + (w?.hasSafetensors == true ? " (needs a .gguf)" : noFile)) {}.disabled(true)
            }
            if Integrations.lms == nil && Integrations.lmStudioApp == nil {
                Button("Open with LM Studio (LM Studio not installed)") {}.disabled(true)
            } else if (w?.gguf != nil && (Integrations.lms != nil || Integrations.lmStudioApp != nil))
                        || (w?.hasSafetensors == true && Integrations.lmStudioApp != nil) {
                Button("Open with LM Studio") { Task { await store.openWithLMStudio(torrent) } }
            } else {
                Button("Open with LM Studio" + noFile) {}.disabled(true)
            }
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

            Section("Nodes") {
                ForEach(store.nodes) { n in
                    HStack {
                        Image(systemName: n.isLocal ? "laptopcomputer" : n.ssh != nil ? "lock.shield" : "server.rack")
                            .foregroundStyle(.secondary).frame(width: 20)
                        VStack(alignment: .leading) {
                            Text(n.name)
                            Text(n.summary).font(.caption.monospaced()).foregroundStyle(.secondary)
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
                if let ssh = store.node.ssh {
                    LabeledContent("Tunnel") {
                        Text(tunnelText).foregroundStyle(store.tunnel.state == .connected ? .green : .secondary)
                            .lineLimit(3).textSelection(.enabled)
                    }
                    .help("ssh \(ssh.tunnelArguments(localPort: store.tunnel.localPort ?? 0).joined(separator: " "))")
                }
            }

            AddNodeSection(store: store)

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

    private var tunnelText: String {
        switch store.tunnel.state {
        case .idle: "Not started"
        case .connecting: "Connecting through local port \(store.tunnel.localPort ?? 0)…"
        case .connected: "Connected through local port \(store.tunnel.localPort ?? 0)"
        case .failed(let why): "Failed: \(why). Retrying…"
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

/// Add an SSH node (the app runs the tunnel) or a direct URL for an already-forwarded port.
private struct AddNodeSection: View {
    var store: DaemonStore
    enum Kind: String, CaseIterable { case ssh = "SSH", url = "Direct URL" }
    @State private var kind = Kind.ssh
    @State private var name = ""
    @State private var host = ""
    @State private var user = ""
    @State private var sshPort = ""
    @State private var identity = ""
    @State private var remotePort = "7878"
    @State private var url = ""
    @State private var result: String?
    @State private var testing = false

    private var target: SSHTarget {
        SSHTarget(host: host.trimmingCharacters(in: .whitespaces), user: user.trimmingCharacters(in: .whitespaces),
                  port: Int(sshPort), identityFile: identity.isEmpty ? nil : identity,
                  remotePort: Int(remotePort) ?? 7878)
    }

    var body: some View {
        Section {
            Picker("Connect with", selection: $kind) {
                ForEach(Kind.allCases, id: \.self) { Text($0.rawValue) }
            }
            .pickerStyle(.segmented)
            TextField("Name", text: $name, prompt: Text("Mac Studio"))
            if kind == .ssh {
                TextField("Host", text: $host, prompt: Text("studio.local, 100.71.40.63 or an ~/.ssh/config alias"))
                TextField("User", text: $user, prompt: Text("Optional"))
                TextField("SSH port", text: $sshPort, prompt: Text("22"))
                LabeledContent("Identity file") {
                    HStack {
                        Text(identity.isEmpty ? "Default keys and ssh-agent" : identity)
                            .foregroundStyle(identity.isEmpty ? .secondary : .primary).lineLimit(1).truncationMode(.middle)
                        Button("Choose…", action: chooseKey)
                        if !identity.isEmpty { Button("Clear") { identity = "" } }
                    }
                }
                TextField("Daemon port on that Mac", text: $remotePort, prompt: Text("7878"))
            } else {
                TextField("Base URL", text: $url, prompt: Text("http://127.0.0.1:17878"))
                if let h = URL(string: url)?.host, !["127.0.0.1", "localhost", "::1"].contains(h) {
                    Text("This address is not on this Mac. The daemon’s API has no authentication, so use an SSH node instead of exposing the port.")
                        .font(.caption).foregroundStyle(.orange)
                }
            }
            HStack {
                if let result {
                    Text(result).font(.caption).foregroundStyle(result.hasPrefix("Connected") ? .green : .red)
                        .lineLimit(3).textSelection(.enabled)
                }
                Spacer()
                if testing { ProgressView().controlSize(.small) }
                Button("Test Connection", action: test).disabled(testing || (kind == .ssh ? host.isEmpty : url.isEmpty))
                Button("Add Node", action: add).disabled(kind == .ssh ? host.isEmpty : url.isEmpty)
            }
        } header: {
            Text("Add Node")
        } footer: {
            Text(kind == .ssh
                 ? "ModelTorrent opens an SSH tunnel to the daemon on that Mac, which only listens on 127.0.0.1. SSH runs without prompts, so use a key or ssh-agent; passwords won’t work. Host aliases from ~/.ssh/config work."
                 : "For a port you already forward yourself, for example: ssh -N -L 17878:127.0.0.1:7878 you@mac-studio. Never expose the daemon’s port to a network; it has no authentication.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private func chooseKey() {
        let panel = NSOpenPanel()
        panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".ssh")
        panel.showsHiddenFiles = true
        panel.canChooseDirectories = false
        panel.message = "Choose the private key for this Mac. ModelTorrent stores only its path."
        if panel.runModal() == .OK, let u = panel.url { identity = u.path }
    }

    private func test() {
        if kind == .ssh, let p = target.problem { result = p; return }
        testing = true
        result = nil
        Task {
            result = await store.testConnection(ssh: kind == .ssh ? target : nil, baseURL: url)
            testing = false
        }
    }

    private func add() {
        let err = kind == .ssh ? store.addSSHNode(name: name, target: target) : store.addNode(name: name, baseURL: url)
        if let err { result = err; return }
        result = "Added."
        name = ""; host = ""; user = ""; sshPort = ""; identity = ""; remotePort = "7878"; url = ""
    }
}
