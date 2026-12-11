# Swift research for the ModelTorrent macOS app

Date: 2026-12-11. Scope: what we need to know to build a SwiftUI menu bar extra plus main window, styled with Liquid Glass, on top of the existing Rust daemon.

How facts are labeled: "Verified" means I read Apple documentation or built and inspected it on this laptop (macOS 15.x, Xcode 26.3, SDK macOS 26.2). "Not verified" means it comes from general knowledge or secondary sources and needs a check on a macOS 26 machine. Liquid Glass compiles here but cannot render here, so nothing visual is verified.

## 0. Summary and recommendations

1. Deployment target: macOS 15.0, built with the Xcode 26 SDK. Use `if #available(macOS 26, *)` around glass APIs and fall back to materials. Reason: the dev laptop runs macOS 15, and everything else we need (MenuBarExtra, `Window`, `@Observable`, Charts, SMAppService) exists on 14 or earlier.
2. Project setup: XcodeGen (`project.yml`, already installed at `/opt/homebrew/bin/xcodegen`) plus `xcodebuild`. A spike built an ad-hoc signed `.app` from the command line with this setup (section 4).
3. Distribution: do not use the App Sandbox. Sign with Developer ID, enable the hardened runtime, notarize. The app talks to a local daemon, reads the user's config, and the daemon writes a multi-gigabyte model folder the user chooses.
4. Daemon: the app should talk to the existing HTTP API on `127.0.0.1:7878` and not link any Rust. Starting the daemon from the app is a separate decision (section 4.4); for the first version, detect and show "daemon not running" with a Start button that runs the bundled or installed `modeltorrent daemon start`.
5. Concurrency: one `@MainActor @Observable` store that owns a polling `Task`. Network decoding happens off the main actor in `Sendable` structs.
6. Glass usage: let system components (toolbar, sidebar, split view, `.buttonStyle(.glass)`) provide glass. Add custom `glassEffect` only to a few floating controls. Do not put glass on list rows, charts, or cards of content.

## 1. The daemon API the app will call

All from `src/daemon.rs` in this repo.

- Routes: `GET /v1/status`, `POST /v1/torrents/add`, `POST /v1/torrents/rescan`, `POST /v1/torrents/{id}/pause`, `POST /v1/torrents/{id}/resume` (`src/daemon.rs:366-371`). There is no delete route and no auth.
- The daemon refuses to bind a non-loopback address (`src/daemon.rs:463-468`, message "refusing to bind unauthenticated daemon control API").
- Default port 7878 (`default_daemon_port`, `src/config.rs:85`; `DEFAULT_DAEMON_PORT`). The CLI also honors `MODELTORRENT_DAEMON_URL` (`src/cli.rs:439`). The app should read the port from config, not hard-code it.
- Config file: `dirs::config_dir()/modeltorrent/config.json` (`src/config.rs:150-155`). On macOS `dirs::config_dir()` is `~/Library/Application Support`, so the path is `~/Library/Application Support/modeltorrent/config.json`. Not verified on this machine (I did not run the binary).
- `DaemonStatus` fields: `ok`, `uptime_secs`, `models_dir`, `bt_listen_port` (optional), `hub_url` (optional), `torrent_count`, `torrents[]` (`src/daemon.rs:72-80`).
- `DaemonTorrentInfo`: `id` (usize), `name`, `infohash`, `magnet_uri`, `output_folder`, `stats` (`src/daemon.rs:61-68`).
- `TransferSnapshot`: `state` (string), `progress_bytes`, `total_bytes`, `uploaded_bytes`, `download_bps`, `upload_bps`, `live_peers`, `seen_peers`, `finished`, `error` (optional) (`src/engine.rs:93-104`). `state` is one of `"initializing"`, `"live"`, `"paused"`, `"error"` (`src/engine.rs:424-428`). Use a Swift enum with an `unknown` fallback, since the Rust side uses a free-form string.
- Errors are `{ "error": "<message>" }` with HTTP 400, 404, 500 or 502 (`src/daemon.rs`, for example the add handler maps failures to `BAD_REQUEST`).
- Rates are bytes per second, derived from librqbit's megabit figure (`src/engine.rs:432-433`).
- Note: the status response has no per-torrent "seeding" flag. Seeding is `state == "live" && finished`. Derive it in Swift.

Swift `Codable` mapping: the JSON keys are snake_case. Use `JSONDecoder.keyDecodingStrategy = .convertFromSnakeCase`. `PathBuf` encodes as a string.

## 2. Liquid Glass on macOS 26

### 2.1 What Apple says (verified, HIG "Materials" and "Adopting Liquid Glass")

Sources: [HIG Materials](https://developer.apple.com/design/human-interface-guidelines/materials), [Adopting Liquid Glass](https://developer.apple.com/documentation/technologyoverviews/adopting-liquid-glass), [Applying Liquid Glass to custom views](https://developer.apple.com/documentation/swiftui/applying-liquid-glass-to-custom-views).

- "Liquid Glass forms a distinct functional layer for controls and navigation elements — like tab bars and sidebars — that floats above the content layer."
- "Don't use Liquid Glass in the content layer." Use standard materials for content-layer elements such as app backgrounds. The one exception is transient interactive controls such as sliders and toggles.
- "Use Liquid Glass effects sparingly" on custom controls. "Limit these effects to the most important functional elements in your app."
- Two variants: `regular` (blurs and adjusts luminosity; use when there is a lot of text, as in alerts, sidebars, popovers) and `clear` (highly translucent; only for components over media-rich backgrounds, with a dimming layer of about 35% black if the content behind is bright). For ModelTorrent, always use `regular`. There is no media background.
- The system adapts glass when people choose a preferred look or turn on accessibility settings that reduce transparency or increase contrast. Standard components adapt automatically. Custom elements, colors and animations must be tested with these settings.
- "Reduce your use of custom backgrounds in controls and navigation elements" (split views, toolbars, `NavigationSplitView`, title bar). Custom backgrounds interfere with the scroll edge effect and glass.
- "Avoid overcrowding or layering Liquid Glass elements on top of each other" (glass on glass). A WWDC25 design lab summary says the same: [Apple forums summary](https://developer.apple.com/forums/thread/791070).
- Group custom glass in a `GlassEffectContainer` for rendering performance and morphing.
- Building with the latest SDK and running on the latest OS gives standard components the new look with no code change.
- Opt-out key: `UIDesignRequiresCompatibility` in Info.plist keeps the pre-26 look when built with the new SDK. We should not set it.
- Color: "Be judicious with your use of color in controls"; use system colors or define light, dark, and increased-contrast variants.

### 2.2 The APIs (verified from Apple docs through ctx7 `/websites/developer_apple_swiftui`)

```swift
// Basic glass on a custom view. Default glass is .regular, default shape is Capsule.
Text("Seeding").padding().glassEffect()
Text("Seeding").padding().glassEffect(.regular, in: .rect(cornerRadius: 16))

// Variants and modifiers on Glass
.glassEffect(.regular.tint(.green).interactive(), in: .circle)   // tint = emphasis; interactive = press feedback
```

Signature: `func glassEffect(_ glass: Glass = .regular, in shape: some Shape = DefaultGlassEffectShape()) -> some View`. `interactive()` and `tint(_:)` are chained on `Glass`. I verified the signature and default; the `tint`/`interactive` chain is from the same Apple page set and the Apple doc text for `glass(_:)` ("specifying a tint or variant") but I did not see a code sample for `interactive()` in the fetched pages. Not verified in a compile on macOS 26.

Grouping and morphing:

```swift
@Namespace private var ns
@State private var expanded = false

GlassEffectContainer(spacing: 12) {          // spacing = distance at which shapes start to blend
    HStack(spacing: 12) {
        Button("Pause") { }.buttonStyle(.glass).glassEffectID("pause", in: ns)
        if expanded {
            Button("Rescan") { }.buttonStyle(.glass).glassEffectID("rescan", in: ns)
        }
    }
}
.animation(.bouncy, value: expanded)         // morph happens when the view tree changes inside an animation
```

- `glassEffectID(_:in:)`: `nonisolated func glassEffectID(_ id: (some Hashable & Sendable)?, in namespace: Namespace.ID) -> some View`. Used with `GlassEffectContainer` so shapes animate into each other (verified).
- `glassEffectUnion(id:namespace:)`: views with the same id, shape and variant merge into one glass shape (verified). Useful for a segmented set of buttons that should read as one capsule.
- `GlassEffectContainer` is Apple's recommended way to combine custom glass for performance ("Adopting Liquid Glass").

Buttons:

```swift
Button("Add model") { }.buttonStyle(.glass)             // secondary
Button("Add model") { }.buttonStyle(.glassProminent)    // primary; tinted with accent color
Button("Add model") { }.buttonStyle(.glass(.clear))     // verified in docs; we will not use .clear
```

`.glass`, `.glassProminent` and `.glass(_:)` are `PrimitiveButtonStyle` members (verified). They are macOS 26 only, so wrap them (section 3).

### 2.3 What the system gives for free (verified, "Adopting Liquid Glass")

When the app is built with Xcode 26 and runs on macOS 26, these become glass with no code:

- `NavigationSplitView` sidebar (floating sidebar glass), `NavigationStack`, window toolbars and toolbar item groups, sheets, popovers, menus, alerts, standard controls (`Toggle`, `Slider`, `Picker`, `Button`), the macOS title bar.
- The `MenuBarExtra` `.window` popover uses the system popover appearance. Whether it picks up glass automatically is not verified; test on macOS 26.
- Scroll edge effect: toolbars and system bars blur and fade content scrolling beneath them. Control it with `scrollEdgeEffectStyle(_:for:)` (`.soft`, `.hard`, `.automatic`; listed in the Apple page's link set). For a custom bar, register it with `safeAreaBar(edge:alignment:spacing:content:)`.
- Toolbar grouping: items in the same `ToolbarItemGroup` share one glass background. Separate with `ToolbarSpacer(.fixed)` and hide the shared background of a single item with `.sharedBackgroundVisibility(.hidden)` (verified in docs). Hide the toolbar item, not the view inside it, or an empty glass blob remains.
- `backgroundExtensionEffect()`: mirrors and blurs adjacent content under a sidebar or inspector so content looks edge to edge. Aimed at hero images. For ModelTorrent it is optional; use it only if the detail pane has a header image or gradient.
- Concentric corners: `ConcentricRectangle` and `Shape.rect(corners:isUniform:)` so inner shapes match window corner radius.
- Inspector: `.inspector(isPresented:)` for a trailing detail panel.

### 2.4 Accessibility

- Reduce Transparency and Increase Contrast: standard components adapt (Apple, above). For custom glass we need no special code, since `glassEffect` is a system effect, but our fallback material path (`.regularMaterial`) also adapts on its own. What we must avoid is drawing our own semi-transparent fills under text. Read the environment value only if we draw custom backgrounds:

```swift
@Environment(\.accessibilityReduceTransparency) private var reduceTransparency
@Environment(\.colorSchemeContrast) private var contrast         // .standard / .increased
@Environment(\.accessibilityReduceMotion) private var reduceMotion
```

- Reduce Motion: skip the `glassEffectID` morph animations when `reduceMotion` is true (use `nil` animation).
- Never rely on tint alone for state (paused, error, seeding). Pair color with an SF Symbol and text.
- Give every icon-only toolbar button a label (`Button("Pause", systemImage: "pause.fill")` plus `.labelStyle(.iconOnly)`), as Apple requests.
- Test matrix to run on a macOS 26 machine: light and dark, Reduce Transparency, Increase Contrast, Reduce Motion, and the System Settings "Liquid Glass: Clear / Tinted" preference (macOS 26.1 and later; existence of that setting is not verified here).

### 2.5 Design rules for this app

- Content layer (torrent list rows, bandwidth chart, details): standard backgrounds, no glass.
- Navigation and control layer (sidebar, toolbar, filter/segmented control, floating add button, status pill in the menu bar popover header): glass, via system components first.
- Maximum of one `GlassEffectContainer` per screen with a handful of items.
- Never nest glass in glass (for example a `.glass` button inside a glass card inside the popover). In the menu bar popover, the popover itself is the glass; inside it, use plain content and one prominent button.

## 3. Availability and back-deploying to macOS 15

Facts (verified by building the spike with deployment target 15.0 against SDK 26.2):

- Code that references `glassEffect`, `GlassEffectContainer`, `.glass` button styles compiles against the 26 SDK but must sit behind `#available(macOS 26, *)` when the deployment target is lower. The compiler enforces this.
- `LSMinimumSystemVersion` is written as 15.0 into Info.plist by Xcode.

Pattern: one small modifier set, used everywhere, so `#available` appears in one file.

```swift
struct AdaptiveGlass: ViewModifier {
    var cornerRadius: CGFloat = 16
    func body(content: Content) -> some View {
        if #available(macOS 26, *) {
            content.glassEffect(.regular, in: .rect(cornerRadius: cornerRadius))
        } else {
            content.background(.regularMaterial, in: RoundedRectangle(cornerRadius: cornerRadius))
        }
    }
}
extension View { func adaptiveGlass(cornerRadius: CGFloat = 16) -> some View { modifier(AdaptiveGlass(cornerRadius: cornerRadius)) } }

struct AdaptiveButtonStyle: ViewModifier {
    var prominent = false
    func body(content: Content) -> some View {
        if #available(macOS 26, *) {
            if prominent { content.buttonStyle(.glassProminent) } else { content.buttonStyle(.glass) }
        } else {
            if prominent { content.buttonStyle(.borderedProminent) } else { content.buttonStyle(.bordered) }
        }
    }
}

// Container: on 26 it is GlassEffectContainer, on 15 it is a plain stack-friendly passthrough.
struct AdaptiveGlassContainer<Content: View>: View {
    var spacing: CGFloat = 12
    @ViewBuilder var content: () -> Content
    var body: some View {
        if #available(macOS 26, *) { GlassEffectContainer(spacing: spacing, content: content) }
        else { content() }
    }
}
```

The `AdaptiveGlass` modifier and `#available` branch compiled in the spike (Swift 6 language mode, target 15.0). The button-style and container wrappers are written from the API signatures and have not been compiled; compile them first.

`glassEffectID` also needs a wrapper (`if #available` returning `content.glassEffectID(id, in: ns)` else `content`).

Other availability facts used in this plan (from memory of Apple docs unless marked; the spike used the ones marked "compiled"):

| API | Minimum macOS |
|---|---|
| `MenuBarExtra`, `.menuBarExtraStyle(.window)` | 13 (verified, Apple doc says 13.0) |
| `Window` scene, `openWindow` | 13 (verified) |
| `SMAppService` | 13 |
| Swift Charts (`Chart`, `LineMark`) | 13 (compiled in spike at 15) |
| `@Observable` (Observation) | 14 (compiled in spike) |
| `NSApp.activate()` without arguments | 14 (compiled) |
| `defaultLaunchBehavior`, `containerBackground(_:for: .window)` | 15 (not verified) |
| `glassEffect` and glass button styles, `ToolbarSpacer`, `backgroundExtensionEffect`, `scrollEdgeEffectStyle` | 26 |

Deployment target recommendation: macOS 15.0.

- Why not 26.0: the dev laptop is macOS 15 and cannot run the app at all. We would only compile-check.
- Why not 14 or 13: no extra market worth the added fallbacks (`activate()`, window APIs). Raise or lower later by editing one line; the `#available` wrappers do not change.
- On macOS 15 the app looks like a normal Sequoia app with material backgrounds. That is the intended fallback, and it is how we can run and test the logic here.

## 4. Menu bar extra, window, activation, login item

### 4.1 One app with both scenes (compiled in the spike)

```swift
@main
struct ModelTorrentApp: App {
    @State private var store = DaemonStore()

    var body: some Scene {
        MenuBarExtra {
            MenuBarContent(store: store)           // fixed-size SwiftUI view
        } label: {
            Label("ModelTorrent", systemImage: store.menuBarSymbol)
        }
        .menuBarExtraStyle(.window)                // popover-like window; macOS 13+ (verified)

        Window("ModelTorrent", id: "main") {       // single-instance window; openWindow(id:) brings it forward if open
            MainWindow(store: store)
        }
        .defaultSize(width: 980, height: 640)
    }
}
```

Notes:
- `Window` (not `WindowGroup`) is the right scene: one main window, no "New Window" command. Apple's doc says `openWindow` on an already open `Window` brings it to the front and ids must be unique across `Window` and `WindowGroup` (verified).
- The `.window` style renders a popover-like panel with normal control styling. The default `.menu` style would stack controls like a dropdown menu (secondary report: see Sources).
- Give the popover content a fixed width (about 320 pt) and a height that fits; the panel sizes to its content.
- The menu bar label can be a dynamic symbol (for example `arrow.down.circle` when downloading, `externaldrive.badge.checkmark` when idle seeding, `exclamationmark.triangle` when the daemon is offline). Text labels in the menu bar (like a speed readout) are possible via `Text` in the label; keep them short.
- Hide the extra from the menu bar with `MenuBarExtra(isInserted: $binding)` if we add a setting.

### 4.2 Dock icon only while the window is open

Set `LSUIElement = YES` in Info.plist so the app launches as an accessory (no Dock icon, no app menu). Info.plist is read at launch, so no code is needed for the initial state (verified in spike: `LSUIElement => 1` in the built plist; behavior at runtime not observed).

When the user opens the main window, switch to a regular app so the window comes to the front and the Dock icon appears. When the last main window closes, switch back.

```swift
@MainActor
enum Activation {
    static func showMainWindow(_ open: () -> Void) {
        NSApp.setActivationPolicy(.regular)   // Dock icon + menu bar + window can become key
        NSApp.activate()                      // macOS 14+; activate(ignoringOtherApps:) is deprecated
        open()                                // openWindow(id: "main")
    }
}

// In the main window's view, or an NSApplicationDelegate:
.onReceive(NotificationCenter.default.publisher(for: NSWindow.willCloseNotification)) { note in
    guard let w = note.object as? NSWindow, w.identifier?.rawValue.contains("main") == true else { return }
    // Closing is not finished yet; check after the run loop turn.
    DispatchQueue.main.async {
        let anyMain = NSApp.windows.contains { $0.isVisible && $0.canBecomeMain && $0.identifier?.rawValue.contains("main") == true }
        if !anyMain { NSApp.setActivationPolicy(.accessory) }
    }
}
```

Known problems (secondary sources, all not verified on this laptop because I did not run the GUI):
- An accessory app has trouble bringing a window to the front; a window opened from the menu bar can appear behind other apps. Setting the policy to `.regular` before opening is the common fix. Sources: [Apple forums 836619](https://developer.apple.com/forums/thread/836619), [Apple forums 832795](https://developer.apple.com/forums/thread/832795), [Peter Steinberger on settings from menu bar apps](https://steipete.me/posts/2025/showing-settings-from-macos-menu-bar-items/).
- Reverting to `.accessory` on a short timer instead of after the window closes drops the window behind others. Revert only after close.
- Window identifier matching: SwiftUI sets the NSWindow identifier from the scene id, but the exact string (for example `main-AppWindow-1`) is an implementation detail. Match with `contains("main")` or tag the window with an `NSViewRepresentable` that sets `window.identifier`. Verify by printing `NSApp.windows.map(\.identifier)` once.
- The menu bar popover is itself a window (an `NSPanel`); exclude it from the "any window visible" check, which `canBecomeMain` does.
- `SettingsLink` and `openSettings()` are unreliable from `MenuBarExtra`. Avoid a Settings scene for v1: put settings in a sidebar section of the main window.
- A forum report says Command-H can terminate an app that has a `Window` plus `MenuBarExtra` ([forum 713625](https://developer.apple.com/forums/thread/713625), FB11447959, 2022). Test on 15 and 26. If it reproduces, set `applicationShouldTerminateAfterLastWindowClosed` to false through an `NSApplicationDelegateAdaptor`.
- Do not call `setActivationPolicy` in `App.init`; use `LSUIElement` for the launch state.

### 4.3 Launch at login (SMAppService)

```swift
import ServiceManagement

@MainActor
@Observable
final class LoginItem {
    var status: SMAppService.Status { SMAppService.mainApp.status }   // .enabled, .notRegistered, .requiresApproval, .notFound
    func set(_ on: Bool) throws {
        if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
    }
}
```

- No helper bundle or Info.plist key is needed for `mainApp` (macOS 13+). Registration works for an unsandboxed app. It is more reliable when the app is in `/Applications`; a build in DerivedData may fail or register the wrong path (not verified).
- Handle `.requiresApproval`: show a hint and a button that opens System Settings > General > Login Items with `SMAppService.openSystemSettingsLoginItems()`.
- Read the status when the settings view appears, since the user can change it in System Settings at any time.
- `register()` throws; show the error text in the UI.

### 4.4 The daemon: who starts it

Options:

| Option | What happens | Cost |
|---|---|---|
| A. App only talks to an already running daemon | Show "Daemon not running" with a copyable command (`modeltorrent daemon start`) | Simplest. Users must run the CLI. |
| B. App starts `modeltorrent daemon start` with `Process` | Daemon dies with the app unless detached; need to track the child | Moderate; daemon lifetime tied to app |
| C. App registers the bundled binary as a launch agent with `SMAppService.agent(plistName:)` | launchd keeps the daemon alive across app quits and logins | Best behavior; needs a plist in `Contents/Library/LaunchAgents` and the binary in the bundle. Not verified. |

Recommendation: A for the first build (zero integration risk), then C. Do not choose B: a child process that dies when the menu bar app quits defeats the "keep seeding" purpose of the daemon.

Daemon start flags worth exposing later are in `src/cli.rs:447-470` (`--listen`, `--bt-port` default 6881, `--hub`, `--no-auto-seed`).

## 5. Project setup without hand-editing `.xcodeproj`

### 5.1 Comparison

| Option | Produces a `.app`? | Notes |
|---|---|---|
| SwiftPM executable only | No. `swift build` yields a bare Mach-O. You must write a shell script that creates `Contents/MacOS`, copies the binary, writes Info.plist, and runs `codesign`. | Fine for logic tests (`swift test`). No asset catalog compile, no entitlements wiring. |
| XcodeGen + `xcodebuild` | Yes | One `project.yml`; generates `.xcodeproj`; handles Info.plist, entitlements, signing settings, asset catalogs, embedding resources. Installed here. |
| Tuist | Yes | Heavier (Swift manifests, its own cache and CLI). Not installed. Not worth it for one target. |

Recommendation: XcodeGen. Commit `project.yml`, add `*.xcodeproj` to `.gitignore`. Optionally split non-UI code (API client, models, store) into a local Swift package so `swift test` can run it without Xcode; defer unless we write many tests.

### 5.2 What was verified

I built this on the laptop (no cargo, no daemon): a SwiftUI app with a `MenuBarExtra`, a `Window`, an `@Observable` poller, a Charts sparkline, and the `AdaptiveGlass` modifier, at deployment target 15.0, Swift 6 language mode. `xcodegen generate` then `xcodebuild ... build` produced `MTSpike.app` with an ad-hoc signature. The generated Info.plist had `LSUIElement = 1`, `LSMinimumSystemVersion = 15.0`, `DTSDKName = macosx26.2`, and the ATS entry. I did not launch the app. Spike lives at `/private/tmp/claude-501/s/494593710767/scratchpad/spike` (scratch only; not a deliverable).

`project.yml` used (this is the working file):

```yaml
name: ModelTorrent
options:
  bundleIdPrefix: ai.modeltorrent        # TBD: real reverse-DNS prefix
  deploymentTarget:
    macOS: "15.0"
settings:
  base:
    SWIFT_VERSION: "6.0"
    ENABLE_HARDENED_RUNTIME: YES
    CODE_SIGN_IDENTITY: "-"              # ad-hoc for local builds; replace with Developer ID for release
    CODE_SIGN_STYLE: Manual
targets:
  ModelTorrent:
    type: application
    platform: macOS
    sources: [Sources]
    info:
      path: Sources/Info.plist
      properties:
        LSUIElement: true
        CFBundleDisplayName: ModelTorrent
        NSAppTransportSecurity:
          NSAllowsLocalNetworking: true
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: ai.modeltorrent.app   # TBD
        GENERATE_INFOPLIST_FILE: NO
```

Command line build:

```sh
xcodegen generate
xcodebuild -project ModelTorrent.xcodeproj -scheme ModelTorrent \
  -derivedDataPath build -quiet build
open build/Build/Products/Debug/ModelTorrent.app
```

Observed warnings: xcodebuild prints "Using the first of multiple matching destinations" and an fsevents warning. Both were harmless. (Add `-destination 'platform=macOS'` to silence the first.)

### 5.3 Signing, sandbox, entitlements

Not verified (general knowledge); confirm before release.

- Local development: ad-hoc signing (`-`) is enough to run on this Mac.
- Release outside the Mac App Store: Developer ID Application certificate, hardened runtime on, notarize with `notarytool`, staple. Needs a paid Apple Developer account (TBD whether the team has one).
- App Sandbox: recommend off.
  - The sandboxed app's "config dir" is inside its container, so it would not see `~/Library/Application Support/modeltorrent/config.json` that the CLI writes.
  - The daemon's `models_dir` (default `~/ModelTorrent`) is outside the container; a sandboxed app needs user-selected folder grants and security-scoped bookmarks to open it in Finder or read sizes.
  - Outgoing connections to `127.0.0.1:7878` need `com.apple.security.network.client`; a bundled daemon that listens needs `com.apple.security.network.server`; a child process launched from a sandboxed app inherits the sandbox and must be signed with `com.apple.security.inherit`.
  - Mac App Store review of a BitTorrent client that spawns a daemon would also be a risk. Not researched.
- ATS: Apple exempts IP address literals from App Transport Security, so `http://127.0.0.1:7878` should work without an exception. `NSAllowsLocalNetworking` is in the spike plist as a cheap safeguard. If we ever use `localhost`, keep that key. Not verified at runtime.
- If we bundle the Rust binary: put it at `Contents/MacOS/modeltorrent` or `Contents/Helpers/`, sign it with the same identity and hardened runtime (nested code must be signed individually, inside-out, before the app), and use a "Run Script" build phase or XcodeGen `postBuildScripts` to copy it. The Rust binary must be built separately (`cargo build --release`), which we do not do on this laptop. Universal binary: Rust builds per architecture, so `lipo` is needed. TBD.
- App icon: Icon Composer produces the layered `.icon` format for macOS 26 ("Adopting Liquid Glass"); an asset-catalog fallback is needed for macOS 15. Not researched in detail.

## 6. Swift 6 strict concurrency for the polling client

Goal: poll `GET /v1/status` about once a second while the UI is visible, never block the main thread, cancel cleanly, and work in Swift 6 language mode (the spike compiled under `SWIFT_VERSION 6.0`).

```swift
// Models: plain value types, Sendable, decoded off the main actor.
struct DaemonStatus: Decodable, Sendable, Equatable {
    var ok: Bool
    var uptimeSecs: UInt64
    var modelsDir: String
    var btListenPort: UInt16?
    var hubUrl: String?
    var torrentCount: Int
    var torrents: [TorrentInfo]
}
struct TorrentInfo: Decodable, Sendable, Equatable, Identifiable {
    var id: Int
    var name: String
    var infohash: String
    var magnetUri: String
    var outputFolder: String
    var stats: Stats
    struct Stats: Decodable, Sendable, Equatable {
        var state: String                  // "initializing" | "live" | "paused" | "error"
        var progressBytes: UInt64
        var totalBytes: UInt64
        var uploadedBytes: UInt64
        var downloadBps: UInt64
        var uploadBps: UInt64
        var livePeers: UInt32
        var seenPeers: UInt32
        var finished: Bool
        var error: String?
    }
}

// The client is an actor-free Sendable struct; URLSession is Sendable.
struct DaemonClient: Sendable {
    let baseURL: URL
    var session: URLSession = .shared
    private static let decoder: JSONDecoder = { let d = JSONDecoder(); d.keyDecodingStrategy = .convertFromSnakeCase; return d }()

    func status() async throws -> DaemonStatus {
        let (data, resp) = try await session.data(from: baseURL.appending(path: "v1/status"))
        try Self.check(resp, data)
        return try Self.decoder.decode(DaemonStatus.self, from: data)
    }
    func pause(_ id: Int) async throws { try await post("v1/torrents/\(id)/pause") }
    func resume(_ id: Int) async throws { try await post("v1/torrents/\(id)/resume") }

    private func post(_ path: String) async throws {
        var req = URLRequest(url: baseURL.appending(path: path)); req.httpMethod = "POST"
        let (data, resp) = try await session.data(for: req)
        try Self.check(resp, data)
    }
    private static func check(_ resp: URLResponse, _ data: Data) throws {
        guard let http = resp as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
            let msg = (try? JSONDecoder().decode([String: String].self, from: data))?["error"]
            throw DaemonError.http((resp as? HTTPURLResponse)?.statusCode ?? -1, msg)
        }
    }
}
enum DaemonError: Error { case http(Int, String?) }

@MainActor
@Observable
final class DaemonStore {
    private(set) var status: DaemonStatus?
    private(set) var connection: Connection = .connecting
    private(set) var history: [Sample] = []          // ring buffer for the sparkline
    enum Connection: Equatable { case connecting, online, offline(String) }
    struct Sample: Identifiable, Sendable { let id = UUID(); let t: Date; let down: Double; let up: Double }

    private let client: DaemonClient
    private var pollTask: Task<Void, Never>?
    init(client: DaemonClient) { self.client = client }

    func startPolling(every interval: Duration = .seconds(1)) {
        guard pollTask == nil else { return }
        pollTask = Task { [weak self] in                 // inherits @MainActor; awaits suspend, not block
            while !Task.isCancelled {
                guard let self else { return }
                await self.refresh()
                try? await Task.sleep(for: interval)     // throws CancellationError on cancel; we exit via the loop check
            }
        }
    }
    func stopPolling() { pollTask?.cancel(); pollTask = nil }

    func refresh() async {
        do {
            let s = try await client.status()            // network + decode run off the main actor (nonisolated async)
            status = s; connection = .online
            let down = Double(s.torrents.reduce(0) { $0 + $1.stats.downloadBps })
            let up = Double(s.torrents.reduce(0) { $0 + $1.stats.uploadBps })
            history.append(.init(t: .now, down: down, up: up))
            if history.count > 120 { history.removeFirst(history.count - 120) }
        } catch is CancellationError {
            // stopping; keep last state
        } catch {
            connection = .offline(error.localizedDescription)   // keep last `status` so the UI can show stale data dimmed
        }
    }

    func pause(_ id: Int) async { await act { try await $0.pause(id) } }
    func resume(_ id: Int) async { await act { try await $0.resume(id) } }
    private func act(_ f: (DaemonClient) async throws -> Void) async {
        do { try await f(client); await refresh() } catch { connection = .offline(error.localizedDescription) }
    }
}
```

The poller shape (`@MainActor @Observable` class, a stored `Task`, `Task.sleep(for:)`, `URLSession.data(from:)`) is what the spike compiled in Swift 6 mode. The full client above (snake case decoding, actions, errors) has not been compiled; compile it before relying on it.

Rules and reasons:
- Swift 6 language mode makes data races compile errors. Keep models as `Sendable` value types, keep UI state on `@MainActor`.
- `@Observable` classes should be `@MainActor` so SwiftUI reads and writes are on one thread. `@Observable` replaces `ObservableObject`; do not mix.
- Do not hold the `Task` in a `Task.detached`; a plain `Task {}` in a `@MainActor` method inherits main-actor isolation. Network I/O does not block the main thread because `URLSession.data` suspends.
- Start and stop with the visible UI, not at app launch only. In the menu bar popover use `.onAppear { store.startPolling() }` and `.onDisappear { store.stopPolling() }`. The main window and popover can both exist; use a reference count or one shared poller that runs while either is visible, or just keep one poller running at 2 s when nothing is visible (needed for the menu bar symbol). Decision: single store, 1 s when the window or popover is visible, 5 s otherwise. TBD.
- Cancellation: `Task.sleep` throws on cancel; `URLSession` async APIs throw `URLError(.cancelled)` (not `CancellationError`). Handle both, and do not show an "offline" error when cancelled by us.
- Do not use `Timer` plus callbacks; it needs `@Sendable` and isolation workarounds.
- Backoff: when `connection` is `.offline`, poll every 3 to 5 s, not 1 s, and show a clear "Daemon not running" empty state.
- Timeouts: set `URLSessionConfiguration.ephemeral` with `timeoutIntervalForRequest = 3` so a hung daemon is reported quickly.
- Idle detection: the daemon has no event stream or websocket; polling is the only option. Check `src/daemon.rs` before assuming otherwise (I found no SSE or websocket route).
- Inspect `JSONDecoder` behavior with `UInt64` byte counts: fine up to 2^53 when read as `Double`, but `Decodable` into `UInt64` is exact. Models are large; byte totals above 2^53 are not realistic.
- Preview and tests: make `DaemonClient` take a `URLSession` configured with a `URLProtocol` stub, or hide it behind a small `protocol StatusProviding: Sendable` so SwiftUI previews and tests can feed fixtures. Previews must not hit the network.

## 7. Swift Charts bandwidth sparkline

Swift Charts needs macOS 13; compiled at target 15 in the spike.

```swift
import Charts

struct Sparkline: View {
    let samples: [DaemonStore.Sample]
    var body: some View {
        Chart {
            ForEach(samples) { s in
                AreaMark(x: .value("Time", s.t), y: .value("Download", s.down))
                    .foregroundStyle(.linearGradient(colors: [.accentColor.opacity(0.35), .clear], startPoint: .top, endPoint: .bottom))
                    .interpolationMethod(.monotone)
                LineMark(x: .value("Time", s.t), y: .value("Download", s.down))
                    .interpolationMethod(.monotone)
                    .foregroundStyle(Color.accentColor)
            }
        }
        .chartXAxis(.hidden)                    // verified signature: chartXAxis(_ visibility: Visibility)
        .chartYAxis(.hidden)
        .chartYScale(domain: 0...max(1, (samples.map(\.down).max() ?? 1) * 1.2))   // avoid a flat scale jumping on every sample
        .frame(height: 36)
        .accessibilityLabel("Download speed over the last two minutes")
        .accessibilityValue(samples.last.map { ByteCountFormatter.string(fromByteCount: Int64($0.down), countStyle: .binary) + " per second" } ?? "no data")
    }
}
```

Notes:
- Keep the sample window small (120 points at 1 s = 2 minutes) so redraw is cheap.
- Use `ByteCountFormatter` or `Measurement` style formatting for labels; Charts' own axis formatting shows raw bytes.
- Put the chart on a standard background, not a glass card (HIG: content layer). A plain `.background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 8))` or no background is enough.
- Two series (download and up) with different colors need a legend or labels; for the sparkline use one series per chart or `foregroundStyle(by: .value("Direction", ...))` plus `.chartLegend(.hidden)`, and spell out values in text nearby so color is not the only signal.
- Samples taken in the app only exist while the app runs. The daemon provides only instantaneous rates, so history starts empty at launch. Do not imply long-term data.
- On macOS 15 vs 26 Charts renders the same; no `#available` needed.

## 8. Gotchas

1. Cannot see glass on this laptop. macOS 15 renders our fallback path only. Visual QA of glass needs a macOS 26 machine or VM (TBD which). Do not claim the glass UI works from a build here.
2. `#available(macOS 26, *)` is needed around every glass symbol; missing one is a compile error (good), but a `buttonStyle` branch inside a `body` that returns different view types needs `@ViewBuilder` or a `ViewModifier` (section 3 uses modifiers).
3. Glass on glass. A `.glass` button inside a glass-backed popover or card looks muddy. Keep one glass layer per region.
4. Custom backgrounds under toolbars or split views fight the system glass and the scroll edge effect. Remove them.
5. Menu bar popover size. The `.window` style sizes to content; a `List` or `ScrollView` with no fixed height may collapse or grow oddly. Give a `.frame(width:height:)`.
6. Menu bar popover dismissal: it closes when focus leaves. Opening the main window from it will dismiss the popover; that is expected.
7. Activation: windows opened from an accessory app appear behind others unless the policy is `.regular` first (section 4.2). Revert to `.accessory` only after close.
8. Quitting: with `LSUIElement`, there is no app menu to quit. Add a Quit button in the popover (`NSApp.terminate(nil)`) and `.keyboardShortcut("q")`.
9. Closing the main window should not quit the app (menu bar app keeps running). Do not use `applicationShouldTerminateAfterLastWindowClosed = true`.
10. `NSApp.activate(ignoringOtherApps:)` is deprecated; use `NSApp.activate()` (macOS 14+).
11. `SettingsLink` and the Settings scene are unreliable from a menu bar extra. Put settings inside the main window.
12. SMAppService: status can be `.requiresApproval`; the app may need to live in `/Applications`; DerivedData builds are unreliable for login items (not verified).
13. Sandbox: leaving it off is a deliberate choice (section 5.3). If someone enables it later, config lookup, folder access, and child processes break.
14. Daemon port: read `daemon_port` from `config.json`; the CLI also respects `MODELTORRENT_DAEMON_URL`. The user may run the daemon with `--listen` on another port, so make the base URL a setting.
15. No auth on the control API. Any local process can pause or add torrents. This is by design on loopback (`src/daemon.rs:463-468`); the app should not expose anything beyond loopback.
16. No delete endpoint, no remove, no file list, no log or event stream. UI actions beyond add, pause, resume, rescan need Rust changes. The UI should not draw buttons for them.
17. `state` is a free string; new values would break a strict enum. Decode with an `unknown` fallback.
18. A torrent is "seeding" when `state == "live" && finished`; "downloading" when live and not finished; there is no explicit flag. Show `error` text from `stats.error`.
19. Polling cost: `status` returns all torrents each time; with hundreds of models the payload grows. Not measured. Poll slower when hidden.
20. `Task` cancellation raises `URLError(.cancelled)`, not always `CancellationError`.
21. Swift 6 language mode: `NotificationCenter` closures, `NSApp` calls, and `SMAppService` calls must be on `@MainActor`; mark helpers accordingly.
22. Xcode on this laptop prints harmless warnings (fsevents, multiple destinations). Builds still succeeded.
23. Info.plist: do not set `UIDesignRequiresCompatibility` (it would turn glass off on macOS 26).
24. Do not run the Rust build or daemon on this laptop. For app development, point the client at a fixture server or a stub `URLProtocol`; real daemon runs happen on the Mac Studio per repo working agreements, and then port 7878 is on the Studio (not reachable from the laptop's `127.0.0.1`) unless forwarded, for example `ssh -L 7878:127.0.0.1:7878 <studio>`. TBD.
25. Icons: SF Symbols availability varies by OS version; check each symbol exists on macOS 15 (`externaldrive.badge.checkmark` and similar names). Not verified.
26. Notarization and the bundled Rust binary: each nested executable must be signed with hardened runtime before the app is signed.

## 9. Open items (TBD)

- Real bundle id and Apple Developer team.
- Whether to bundle the Rust binary or require a separate install (section 4.4, 5.3).
- A macOS 26 machine or VM for visual checks of glass and the menu bar popover.
- Runtime check of activation behavior (section 4.2) on macOS 15 and 26: the spike was built, not launched.
- Whether `.window`-style `MenuBarExtra` picks up glass automatically on 26.
- Poll cadence when nothing is visible.
- App icon format (Icon Composer `.icon` plus fallback).

## Sources

- Apple, HIG Materials: https://developer.apple.com/design/human-interface-guidelines/materials (fetched as .md)
- Apple, Adopting Liquid Glass: https://developer.apple.com/documentation/technologyoverviews/adopting-liquid-glass (fetched as .md)
- Apple, Applying Liquid Glass to custom views: https://developer.apple.com/documentation/swiftui/applying-liquid-glass-to-custom-views (page body did not load; API facts taken from ctx7 pages for `glassEffect(_:in:)`, `glassEffectID(_:in:)`, `glassEffectUnion(id:namespace:)`, `glass(_:)`)
- ctx7 library `/websites/developer_apple_swiftui` (Apple SwiftUI documentation mirror): `glassEffect`, `glassEffectID`, `glassEffectUnion`, `glass(_:)`, `MenuBarExtraStyle.window`, `menuBarExtraStyle(_:)`, `openWindow`, `Window`, `chartXAxis(_:)`, `sharedBackgroundVisibility(_:)`, `backgroundExtensionEffect(isEnabled:)`
- WWDC25 design lab summary: https://developer.apple.com/forums/thread/791070
- Menu bar activation issues: https://developer.apple.com/forums/thread/836619, https://developer.apple.com/forums/thread/832795, https://steipete.me/posts/2025/showing-settings-from-macos-menu-bar-items/, https://developer.apple.com/forums/thread/713625
- Rust code: `src/daemon.rs`, `src/engine.rs`, `src/config.rs`, `src/cli.rs` in this repo
- XcodeGen (ctx7 `/yonaskolb/xcodegen`): library located; spec used in section 5.2 was validated by running `xcodegen generate`, not by reading the docs
