# ModelTorrent for macOS

A menu bar app and window for the `modeltorrent` daemon. It is a thin client for
the daemon's loopback JSON API and has no third-party dependencies.

![Transfers](docs/screenshots/window-transfers.png)

## Build

Requires Xcode 26 (the macOS 26 SDK, for Liquid Glass) and XcodeGen. The app runs on macOS 15 and later.

```sh
cd macos
xcodegen generate
xcodebuild -scheme ModelTorrent -configuration Debug -destination 'platform=macOS' \
  -derivedDataPath build build
open build/Build/Products/Debug/ModelTorrent.app
```

The app runs as a menu bar extra (`LSUIElement`). Opening the app a second
time, or choosing **Open Window** in the menu bar popover, shows the main window.

## Tests

The test bundle compiles the model, client, SSH and integration sources directly
and runs without a host app, so `xctest` works over SSH:

```sh
xcodebuild build-for-testing -scheme ModelTorrent -configuration Debug \
  -destination 'platform=macOS' -derivedDataPath build
xcrun xctest build/Build/Products/Debug/ModelTorrentTests.xctest
```

## How it finds the daemon

- **This Mac**: `http://127.0.0.1:<daemon_port>`, where the port comes from
  `~/Library/Application Support/modeltorrent/config.json` (default 7878).
  If `daemon.token` exists next to `config.json`, its contents are sent as
  `Authorization: Bearer …`. The token is kept in memory only.
- **SSH nodes**: the app runs
  `/usr/bin/ssh -N -L <free port>:127.0.0.1:<remote port> user@host` itself, with
  `BatchMode=yes`. Use a key in ssh-agent or an identity file; `~/.ssh/config`
  host aliases work. The app reads the remote token over the same SSH connection
  (the macOS path first, then `~/.config/modeltorrent/daemon.token`).
- **Direct URL nodes**: for a tunnel you manage yourself. Do not expose the
  daemon API to a network.

**Start Daemon** looks for `modeltorrent` in `Contents/Helpers`, `~/.local/bin`,
`~/.cargo/bin`, and `/opt/homebrew/bin`, in that order. It runs
`modeltorrent daemon start` detached and logs to
`~/Library/Logs/ModelTorrent/daemon.log`.

Environment overrides for development: `MODELTORRENT_DAEMON_URL` (the This Mac
URL) and `MODELTORRENT_CONFIG` (the config path).

## Design notes

- Liquid Glass (`glassEffect`, `GlassEffectContainer`, `.glass` button styles)
  is used only on the control layer: popover controls, the Start Daemon button
  and the add field. Content rows stay opaque. On macOS 15 these fall back to
  materials. With Reduce Transparency the app uses solid fills, and with
  Increase Contrast it adds strokes.
- Polling runs every 1 s while the window or popover is visible and every 5 s
  otherwise, and backs off while the daemon is unreachable. Rows are keyed by
  infohash because daemon ids reset when the daemon restarts.
- When a torrent finishes, the app posts a notification and runs Verify SHA-256.
- The **Open with Ollama** and **Open with LM Studio** actions appear only for
  finished local GGUF models. Ollama copies the GGUF into its own blob store,
  and the app warns about the size first. LM Studio is imported with
  `lms import -l` (a symlink), so the file stays where it is.

## Screenshots

These were taken on macOS 15 against a mock daemon, except
`window-ssh-node-real-daemon.png`, which shows a real scratch daemon on another
Mac reached through an app-managed SSH node. Because they were taken on macOS 15,
they show the material fallback, not Liquid Glass.
