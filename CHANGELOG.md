# Changelog

## [Unreleased]

## [0.1.2] - 2026-11-30

### Added

- Explain button for failed connections, operations and transfers: common OpenSSH and scp errors
  get a built-in cause and fix offline; others can be explained by the chosen model.
- Smart search (⌘⇧F on macOS, Ctrl+Shift+F on Linux): describe files on the server, such as
  "files larger than 500 MB changed yesterday". The model fills in search fields, Stscp shows the
  resulting `find` command and runs it read-only only after you accept it; the matches fill the
  remote panel, ready to select and drag. `find` searches now also filter by size.
- AI preview (⇧F3 on macOS, Shift+F3 on Linux): summarize a log (latest errors first), explain a
  configuration file, or compare the local and remote version of a file in plain words. At most
  48 KB per file is sent, binary files and private keys are refused, and secret values are hidden.
- AI exclusion list (Settings > Never send to the AI), e.g. `~/.ssh`, `*.pem`, `.env`, `backup*`:
  matching files and folders never reach the model. The command bar does not list, find, describe
  or act on them, AI preview refuses them, smart search will not describe an excluded folder, and
  Explain hides their paths. `~` patterns use the home folder of the side the file is on.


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
