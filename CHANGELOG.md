# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).


## [Unreleased]

## [0.2.0] - 2026-12-05

### Added

- Several servers:
  - tabs (⌘T);
  - copy from server to server (⌘⇧X);
  - send to several servers at once (⌘⇧U);
  - list of all commands (⌘⇧P).
- Safety on the server:
  - old versions of replaced files (⌘⇧V), and Undo now reverses overwrites;
  - SHA-256 check after every transfer.
- Activity summary with tips (the model only on a button press).
- Keyboard selection in the file panels on macOS (↑/↓, ⇧↑/⇧↓).

### Changed

- Lighter window: icon-only toolbar, one ✦ AI menu, F3–F8 button bar hidden by default.
- New lowercase name `stscp`; the old `Stscp` settings folder is renamed on first start.
- The macOS app moved to `macos/`; `./run.sh` in the root picks the build for the system.
- Shorter Settings and README; full descriptions are in `docs/`.

## [0.1.2] - 2026-11-30

### Added

- Ubuntu/Linux port (Rust + GTK 4) with the same features and a `.deb` package.
- AI assistant (Claude or Ollama):
  - command bar (⌘K);
  - smart search (⌘⇧F);
  - AI preview: summarize, explain, compare, review (⇧F3);
  - error explanations;
  - cleanup plans and duplicates;
  - logs from a time window;
  - name suggestions;
  - Never send to the AI list.
- Safety on the server:
  - trash instead of `rm`;
  - Undo for every change.
- File tools:
  - Compare & Sync (⌘⇧C);
  - batch rename (⇧F2);
  - Quick View (⌘Y);
  - edit with upload on save (F4);
  - permissions (chmod);
  - `~/.ssh/config` import;
  - ProxyJump.
- Choice of terminal app.
- Faster transfers (AES-GCM, larger SFTP buffers).

### Changed

- Secrets are also hidden inside longer lines before text goes to the model.

### Fixed

- Files larger than 256 KiB arrived empty (SFTP buffer now 255 KiB).

## [0.1.1] - 2026-11-18

### Added

- Open Terminal (⌥⌘T): opens Terminal in the active panel's folder, or an SSH shell in the
  current remote folder that reuses the existing connection without asking for the password again.
- View in Editor (F3): opens the selected file in a configurable editor (TextEdit by default);
  remote files are opened as a temporary read-only copy.
- Settings window (⌘,) for the editor, the number of parallel transfers and folder compression.
- Up to four transfers run in parallel (three by default).
- Folders are transferred as a single `tar` stream, which is much faster for many small files,
  with optional gzip compression. Servers without `tar` fall back to `scp -r`.

### Changed

- Symbolic links inside transferred folders are now copied as links instead of being followed.

### Fixed

- Dragging files between the local and remote panels starts the transfer again.

## [0.1.0] - 2026-11-15

### Added

- Two-pane SwiftUI SFTP client: local file browser and remote browser over SSH.
- SSH key / ssh-agent authentication using a shared OpenSSH ControlMaster connection.
- Upload and download via `scp` with a transfer queue and progress reporting.
- Remote and local mkdir, rename and delete; drag and drop between panes.
- Saved site profiles in `~/Library/Application Support/Stscp/sites.json`.
- Password authentication per site. The password is kept in memory for the current app
  session only and is never saved to disk or the Keychain.
