# stscp

A native, lightweight two-panel SFTP client in the style of WinSCP: your computer on the left, the
server on the right, with copy and move between them. Built with SwiftUI for macOS 13+; an
Ubuntu/Linux version (Rust + GTK 4) with the same features lives in [`linux/`](linux/README.md).

![stscp main window: local folder on the left, remote server on the right](macos/Resources/stscp.png)

## Features

- **Connections** through the system OpenSSH client: keys, ssh-agent or a password kept only in
  memory, import from `~/.ssh/config`, jump hosts.
- **Transfers**: F5/F6, drag and drop, parallel transfers, SHA-256 checked, folders as one `tar` stream, verified
  moves.
- **Files**: view (F3), edit with upload on save (F4), Quick View, Open Terminal on either side,
  permissions (chmod) from the right-click menu.
- **Server trash, versions and Undo**: deletes, renames, new folders, permission changes and
  overwritten files can be undone; every replaced server file keeps its old versions to compare and
  restore.
- **Tabs and several servers**: tabs with their own connections, copy straight from one server to
  another, send files to many servers at once with a preview.
- **File tools**: Compare & Sync folders, batch rename with a preview.
- **Optional assistant** (Claude or a local Ollama model): tasks in your own words, smart search,
  AI preview of files and logs, what takes space on the server, duplicates, what happened in the
  logs at a given time, name suggestions, error explanations. It never runs commands of its own,
  nothing changes before you approve it, and an exclusion list keeps chosen files away from it.


## Requirements

- macOS 13 Ventura or newer (Apple silicon or Intel).
- The system OpenSSH client (`ssh`, `scp`), which ships with macOS.
- A remote account with normal shell access (SFTP-only accounts are not supported).

## Installation

1. Download the latest `stscp-<version>.dmg` from the [Releases](../../releases) page.
2. Open the DMG and drag **stscp** into **Applications**.

The app is ad-hoc signed but **not notarized** by Apple, so Gatekeeper blocks the first launch.
Right-click **stscp** in Applications → **Open** → **Open** (or **System Settings → Privacy &
Security → Open Anyway**), or remove the quarantine attribute:

```bash
xattr -dr com.apple.quarantine /Applications/stscp.app
```

On Ubuntu, see [`linux/README.md`](linux/README.md).

## Building from source

The macOS app is in `macos/`, the Ubuntu port in `linux/`. `./run.sh` in the repository root builds
and launches the right one for the system.

The macOS app is a Swift Package executable (no Xcode project), Swift 6 tools, no external
dependencies. You need Xcode or the Command Line Tools (`xcode-select --install`). Run these in
`macos/`:

| Command | Result |
|---|---|
| `./run.sh` | build and launch |
| `swift build` / `swift build -c release` | build with SwiftPM |
| `scripts/build-app.sh` | `build/stscp.app` |
| `scripts/build-dmg.sh` | an ad-hoc signed DMG (not notarized) |
| `swift test`, `bash Tests/Scripts/test-launcher.sh` | regression tests |

## Security

Please do not report vulnerabilities in public issues. See [SECURITY.md](SECURITY.md).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
