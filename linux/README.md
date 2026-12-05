# stscp for Ubuntu

The Ubuntu/Linux port of stscp: the same two-pane SFTP client as the macOS app, written in Rust
with GTK 4. It lives in its own Cargo project and shares no code with the SwiftUI build, but it
works the same way and reads the same `sites.json` format.

## Requirements

- Ubuntu 22.04 or newer (GTK 4.6+), or another distribution with GTK 4.6+.
- The system OpenSSH client (`openssh-client`, 8.4+), `tar`.
- `glib-networking` (TLS for the optional Claude assistant; preinstalled on Ubuntu desktops).
- A remote account with normal shell access.

To build from source you need Rust 1.80+ and a C toolchain:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
sudo apt install build-essential libgtk-4-dev pkg-config   # recommended
```

Without `libgtk-4-dev` (for example without root), the build scripts download the GTK
development packages with `apt-get download`, without installing them, into `linux/.build-env/`
and build against the GTK runtime already on the system. Set `STSCP_NO_LOCAL_GTK_DEV=1` to
turn that off.

## Building and running

All scripts work from any directory:

| Command | Result |
|---|---|
| `linux/run.sh` | build (release) and launch |
| `linux/scripts/build-app.sh [--debug]` | application binary in `linux/build/stscp` |
| `linux/scripts/build-deb.sh [--arch amd64\|arm64]` | portable installation packages `linux/build/stscp_<version>_<arch>.deb` (default: both) |
| `linux/scripts/test.sh` | regression tests (SSH stubbed, no server needed) and build-script checks |

Install the package matching the target computer (`dpkg --print-architecture` shows it:
`amd64` for Intel/AMD, `arm64` for ARM such as Ubuntu in a VM on an Apple silicon Mac):

```bash
sudo apt install ./stscp_0.2.0_amd64.deb     # or ..._arm64.deb
```

It installs `/usr/bin/stscp`, a desktop entry (stscp in the applications menu) and the icon.

The packages do not depend on the machine that builds them: `build-deb.sh` cross-compiles with
[zig](https://ziglang.org) (via `cargo-zigbuild`) against glibc 2.35 and the GTK 4.6 libraries
of Ubuntu 22.04, so each package installs on Ubuntu 22.04+, Debian 12+ and other Debian-based
systems with GTK 4.6+. zig, cargo-zigbuild, the Rust targets and the link libraries are
downloaded once into `linux/.build-env/`; nothing is installed system-wide.

To test against a real server account meant for testing:
`STSCP_LIVE_SSH=user@host:port:/path/to/key linux/scripts/test.sh -- --ignored live_server`.

## Features

The same as the macOS app; the full description, with the Ubuntu shortcuts and paths, is in
[docs/](../docs/README.md) ([keyboard shortcuts](../docs/keyboard.md)).

Differences from the macOS build:

| | macOS | Ubuntu |
|---|---|---|
| Saved sites | `~/Library/Application Support/stscp/sites.json` | `~/.config/stscp/sites.json` |
| Preferences | user defaults | `~/.config/stscp/settings.json` |
| Control sockets, askpass helper | `/tmp`, temp dir | `$XDG_RUNTIME_DIR` (private to the user) |
| Command key | ⌘ | Ctrl |
| Open Terminal | ⌥⌘T, Terminal/iTerm2 | Ctrl+Shift+T, GNOME Terminal, Ptyxis, Konsole, kitty, … or any program that accepts `-e` |
| View (F3) | TextEdit or chosen app | default text editor or any app that opens plain text |
| Delete (local) | Trash | Trash (freedesktop) |
| Delete (server) | `~/.stscp-trash`, Undo ⌥⌘Z | `~/.stscp-trash`, Undo Ctrl+Alt+Z |
| scp request pipelining | always | OpenSSH 9.0+ (Ubuntu 22.04 ships 8.9) |

To move sites from a Mac, copy its `sites.json` to `~/.config/stscp/sites.json`; identity-file
paths may need editing.

## Code layout

- `src/ssh.rs` — `SshSession`: all remote operations and ssh/scp argument building.
- `src/process.rs` — running processes and `producer | consumer` pipelines without a shell.
- `src/remote_model.rs`, `src/local_model.rs` — panel state; no GTK widgets, unit-tested.
- `src/transfer_queue.rs` — parallel transfers, progress polling, verified moves.
- `src/site.rs`, `src/settings.rs` — saved sites, in-memory passwords, preferences.
- `src/launchers.rs` — terminal, editor, default app, file manager.
- `src/http.rs` — minimal HTTP/1.1 client over GIO sockets (TLS for https).
- `src/claude.rs` — Claude API client and API key storage.
- `src/llm.rs` — the assistant's model: Claude or Ollama behind one interface.
- `src/command_agent.rs` — command bar: read-only tools, the Claude loop and plan checks.
- `src/smart_search.rs` — smart search: the model's search fields, their checks and date ranges.
- `src/ai_preview.rs` — AI preview: bounded file samples, secret hiding and the questions.
- `src/error_help.rs` — built-in error explanations and the question to the model.
- `src/journal.rs`, `src/ai_exclusions.rs` — the operation log behind Undo; the AI exclusion list.
- `src/folder_sync.rs` — Compare & Sync: local listing, pairing, statuses and the sync plan.
- `src/batch_rename.rs` — batch rename: templates, find/replace, checks, swap-safe execution.
- `src/quick_view.rs`, `src/remote_edit.rs` — what the quick view shows; edited copies (F4).
- `src/ssh_config.rs` — reading hosts from `~/.ssh/config` (Include, `Host *`, ProxyJump).
- `src/cleanup.rs`, `src/disk_usage.rs`, `src/duplicates.rs` — cleanup plans checked against the
  candidates found by fixed scans (`du`/`df`/`find`, SHA-256 sums).
- `src/log_window.rs` — logs in a time window: the model's fields, timestamp prefixes, the answer.
- `src/ui/` — GTK widgets; `ui/window.rs` holds command dispatch (`CommanderWindow::perform`).

Blocking work (SSH, transfers) runs on worker threads through `background::blocking`; models
and widgets stay on the GTK main thread.
