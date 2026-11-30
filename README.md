# Stscp

A native, lightweight two-panel SFTP client in the style of WinSCP: your computer on the left, the
server on the right, with copy and move between them. Built with SwiftUI for macOS 13+; an
Ubuntu/Linux version (Rust + GTK 4) with the same features.

![Stscp main window: local folder on the left, remote server on the right](mac/Resources/stscp.png)

## Features

- **Connections** through the system OpenSSH client: keys, ssh-agent or a password kept only in
  memory, import from `~/.ssh/config`, jump hosts.
- **Transfers**: F5/F6, drag and drop, parallel transfers, folders as one `tar` stream, verified
  moves.
- **Files**: view (F3), edit with upload on save (F4), Quick View, Open Terminal on either side,
  permissions (chmod) from the right-click menu.
- **Server trash and Undo**: deletes on the server can be undone, like renames, new folders and permission changes.
- **File tools**: Compare & Sync folders, batch rename with a preview.
- **Optional assistant** (Claude or a local Ollama model): tasks in your own words, smart search,
  AI preview of files and logs, what takes space on the server, duplicates, what happened in the
  logs at a given time, name suggestions, error explanations. It never runs commands of its own,
  nothing changes before you approve it, and an exclusion list keeps chosen files away from it.


## Requirements

**macOS**

- macOS 13 Ventura or newer (Apple silicon or Intel).
- The system OpenSSH client (`ssh`, `scp`), which ships with macOS.

**Ubuntu / Linux**

- Ubuntu 22.04 or newer, Debian 12 or newer, or another Debian-based distribution with GTK 4.6+
  (amd64 or arm64).
- `libgtk-4-1` (4.6+), `openssh-client` (8.4+), `tar` and `glib-networking` (TLS for the optional
  Claude assistant; preinstalled on Ubuntu desktops). `apt` installs them with the package.

**Both**

- A remote account with normal shell access (SFTP-only accounts are not supported).

## Installation

### macOS

1. Download the latest `Stscp-<version>.dmg` from the [Releases](../../releases) page.
2. Open the DMG and drag **Stscp** into **Applications**.

The app is ad-hoc signed but **not notarized** by Apple, so Gatekeeper blocks the first launch.
Right-click **Stscp** in Applications → **Open** → **Open** (or **System Settings → Privacy &
Security → Open Anyway**), or remove the quarantine attribute:

```bash
xattr -dr com.apple.quarantine /Applications/Stscp.app
```

### Ubuntu / Linux

Download `stscp_<version>_<arch>.deb` from the [Releases](../../releases) page for your
architecture (`dpkg --print-architecture` shows it: `amd64` for Intel/AMD, `arm64` for ARM, e.g.
Ubuntu in a VM on an Apple silicon Mac) and install it with `apt`, which also pulls in the
dependencies:

```bash
sudo apt install ./stscp_0.1.2_amd64.deb     # or ..._arm64.deb
```

It installs `/usr/bin/stscp`, a desktop entry (Stscp in the applications menu) and the icon. Saved
sites are kept in `~/.config/stscp/sites.json`; to move sites from a Mac, copy its `sites.json`
there (identity-file paths may need editing).

## Building from source

The two builds live side by side: `mac/` (SwiftUI) and `linux/` (Rust + GTK 4). `./run.sh` in the
repository root builds and launches the one for the current system.

### macOS

`mac/` is a Swift Package executable (no Xcode project), Swift 6 tools, no external dependencies.
You need Xcode or the Command Line Tools (`xcode-select --install`). Run the commands in `mac/`:

| Command | Result |
|---|---|
| `./run.sh` | build and launch |
| `swift build` / `swift build -c release` | build with SwiftPM |
| `scripts/build-app.sh` | `mac/build/Stscp.app` |
| `scripts/build-dmg.sh` | an ad-hoc signed DMG in `mac/build/` (not notarized) |
| `swift test`, `bash Tests/Scripts/test-launcher.sh` | regression tests |

### Ubuntu / Linux

`linux/` is a Cargo project (Rust 1.80+, GTK 4.6+). Install the toolchain and the GTK
development files, then build and test it:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
sudo apt install build-essential libgtk-4-dev pkg-config
cd linux && cargo build --release      # binary: linux/target/release/stscp
cargo test                             # regression tests (SSH stubbed, no server needed)
```

## Security

Please do not report vulnerabilities in public issues. See [SECURITY.md](SECURITY.md).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
