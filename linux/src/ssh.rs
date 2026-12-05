// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Talks SFTP by shelling out to the system OpenSSH client (ssh/scp), reusing a single
//! authenticated connection via ControlMaster (port of `SSHSession.swift`).
//!
//! Every method blocks; the UI runs them on worker threads (see `background::blocking`).
//! Connection state sits behind a mutex and each command takes a snapshot of it.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::process::{self, Env, PipelineStage, ProcessResult};
use crate::remote_path;
use crate::site::{new_id, AuthMethod, SiteProfile};

fn tool(name: &str) -> String {
    let default = format!("/usr/bin/{name}");
    if Path::new(&default).exists() {
        return default;
    }
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths).map(|dir| dir.join(name)).find(|candidate| candidate.exists())
        })
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(default)
}

pub fn ssh_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| tool("ssh"))
}

pub fn scp_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| tool("scp"))
}

pub fn tar_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| tool("tar"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshError {
    ConnectionFailed(String),
    CommandFailed(String),
    NotConnected,
    /// A newer connect or disconnect superseded this connection attempt.
    Cancelled,
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SshError::ConnectionFailed(message) => write!(f, "Connection failed: {message}"),
            SshError::CommandFailed(message) => f.write_str(message),
            SshError::NotConnected => f.write_str("Not connected to a remote site."),
            SshError::Cancelled => f.write_str("The connection attempt was cancelled."),
        }
    }
}

impl std::error::Error for SshError {}

impl From<io::Error> for SshError {
    fn from(error: io::Error) -> Self {
        SshError::CommandFailed(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, SshError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub is_directory: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified_raw: String,
    pub permissions: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Missing,
    File,
    Directory,
}

/// The reason `change_modes` gives for an item that no longer exists.
pub const ITEM_GONE: &str = "The item no longer exists.";

/// The server trash, relative to the remote home folder.
pub const TRASH_FOLDER: &str = ".stscp-trash";

/// What happened to one item sent to the server trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashOutcome {
    /// Moved into the trash; the item now lives at this path.
    Trashed(String),
    /// The item was already inside the trash, so it was deleted for good.
    Removed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored,
    /// Something new already uses the original path; the trashed item stays where it is.
    TargetExists,
    /// The item is no longer in the trash (the trash was emptied).
    Missing,
    Failed(String),
}

/// `$1` is the batch folder name, the rest are the paths. Prints `t<folder>` (moved into that
/// folder), `r` (was inside the trash, deleted) or `f` (failed) per path.
const TRASH_SCRIPT: &str = r#"h=${HOME%/}; case $h in /?*) ;; *) echo 'The remote home folder is unknown.' >&2; exit 3;; esac
t="$h/.stscp-trash"; b="$t/$1"; shift; umask 077; i=0
for p do
  i=$((i+1))
  case $p in "$t"|"$t"/*) if rm -rf -- "$p"; then echo r; else echo f; fi; continue;; esac
  if [ ! -e "$p" ] && [ ! -L "$p" ]; then printf 'No such item: %s\n' "$p" >&2; echo f; continue; fi
  if mkdir -p -- "$b/$i" && mv -- "$p" "$b/$i/"; then printf 't%s\n' "$b/$i"; else echo f; fi
done"#;

/// Pairs of `trashed original`. Prints `o` (restored), `e` (original exists), `m` (gone from the
/// trash) or `f` (failed) per pair; emptied batch folders are removed.
const RESTORE_SCRIPT: &str = r#"while [ $# -gt 1 ]; do
  s=$1; d=$2; shift 2
  if [ -e "$d" ] || [ -L "$d" ]; then echo e
  elif [ ! -e "$s" ] && [ ! -L "$s" ]; then echo m
  elif mv -- "$s" "$d"; then echo o; rmdir -- "${s%/*}" "${s%/*/*}" 2>/dev/null
  else echo f; fi
done
exit 0"#;

/// A sortable, unique folder name per delete, e.g. `20261124-153012-1a2b3c4d`.
/// Pairs of `from to`. Prints `o` (renamed), `e` (the new name is taken by another item), `m`
/// (the item is gone) or `f` (failed) per pair. `-ef` lets a case-only rename through on
/// case-insensitive disks, where the "existing" target is the item itself.
const RENAME_SCRIPT: &str = r#"while [ $# -gt 1 ]; do
  s=$1; d=$2; shift 2
  if { [ -e "$d" ] || [ -L "$d" ]; } && ! { [ ! -L "$d" ] && [ "$s" -ef "$d" ]; }; then echo e
  elif [ ! -e "$s" ] && [ ! -L "$s" ]; then echo m
  elif mv -- "$s" "$d"; then echo o
  else echo f; fi
done
exit 0"#;

/// `$1` is the folder, the rest a `find` prune expression. Prints `<type> <size> <mtime> <path>`
/// records separated by NUL bytes, paths relative to the folder; `d` marks folders.
const TREE_SCRIPT: &str = r#"cd -- "$1" || exit 2; shift
if find . -maxdepth 0 -printf '' >/dev/null 2>&1; then
  find . -mindepth 1 "$@" \( -type f -o -type d \) -printf '%y %s %T@ %P\0' 2>/dev/null
else
  find . -mindepth 1 "$@" \( -type f -o -type d \) -exec stat -f '%Sp %z %m %N' {} + 2>/dev/null | tr '\n' '\0'
fi
exit 0"#;

/// A file or folder found by `list_tree`, its path relative to the listed folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: String,
    pub is_directory: bool,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: i64,
}

/// Reads `list_tree` output: GNU (`d 4096 1700000000.5 dir/file`) and BSD
/// (`drwxr-xr-x 4096 1700000000 ./dir/file`) records alike.
pub fn parse_tree(output: &str, limit: usize) -> (Vec<TreeEntry>, bool) {
    let mut entries = Vec::new();
    for record in output.split('\0') {
        let mut parts = record.splitn(4, ' ');
        let (Some(kind), Some(size), Some(time), Some(path)) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = path.strip_prefix("./").unwrap_or(path);
        let (Ok(size), Some(modified)) = (size.parse(), time.split('.').next().and_then(|t| t.parse().ok())) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        if entries.len() == limit {
            return (entries, true);
        }
        entries.push(TreeEntry { path: path.to_string(), is_directory: kind.starts_with('d'), size, modified });
    }
    (entries, false)
}

fn trash_batch_name() -> String {
    let stamp = gtk::glib::DateTime::now_local()
        .ok()
        .and_then(|d| d.format("%Y%m%d-%H%M%S").ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "batch".into());
    let random: String = new_id().chars().filter(char::is_ascii_hexdigit).take(8).collect();
    format!("{stamp}-{}", random.to_lowercase())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

pub fn shell_escape(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Per-user private directory: `$XDG_RUNTIME_DIR` (mode 0700) when usable, else the temp dir.
pub fn runtime_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        let usable = fs::metadata(&dir).map(|m| m.is_dir() && !m.permissions().readonly()).unwrap_or(false);
        if usable {
            return dir;
        }
    }
    std::env::temp_dir()
}

/// Writes a new owner-only executable file; fails rather than replacing an existing one.
pub fn write_private_script(path: &Path, contents: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(path)?;
    file.write_all(contents.as_bytes())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

pub const PASSWORD_ENV_KEY: &str = "STSCP_SSH_PASSWORD";

static HELPER: OnceLock<Option<PathBuf>> = OnceLock::new();

extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

extern "C" fn remove_askpass_helper() {
    if let Some(path) = HELPER.get().and_then(|p| p.as_deref()) {
        let _ = fs::remove_file(path);
    }
}

/// Written once per launch into the per-user runtime directory with owner-only permissions.
/// It contains no secret, and is removed when the process exits normally.
pub fn askpass_helper_path() -> Option<&'static Path> {
    HELPER
        .get_or_init(|| {
            let path = runtime_dir().join(format!("stscp-askpass-{}.sh", new_id()));
            let script = format!("#!/bin/sh\nprintf '%s\\n' \"${PASSWORD_ENV_KEY}\"\n");
            let created = write_private_script(&path, &script).ok().map(|_| path);
            if created.is_some() {
                // SAFETY: registers a plain function with libc; it only reads a OnceLock.
                unsafe { atexit(remove_askpass_helper) };
            }
            created
        })
        .as_deref()
}

/// ssh asks the `SSH_ASKPASS` program for the password; the helper only echoes an environment
/// variable, so the password never touches disk or the argument list (visible to every user
/// via `ps`). `/proc/<pid>/environ` is readable only by this user.
pub fn auth_environment(password: Option<&str>) -> Result<Env> {
    let Some(password) = password else { return Ok(Env::new()) };
    let helper = askpass_helper_path()
        .ok_or_else(|| SshError::ConnectionFailed("Cannot prepare password authentication helper.".into()))?;
    Ok(Env::from([
        ("SSH_ASKPASS".to_string(), helper.to_string_lossy().into_owned()),
        ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
        (PASSWORD_ENV_KEY.to_string(), password.to_string()),
    ]))
}

// MARK: - `ls -lan` parsing

fn take_while<'a>(s: &'a str, pred: impl Fn(char) -> bool) -> (&'a str, &'a str) {
    let end = s.find(|c: char| !pred(c)).unwrap_or(s.len());
    (&s[..end], &s[end..])
}

/// Requires at least one whitespace character, then skips the rest.
fn skip_space(s: &str) -> Option<&str> {
    let (space, rest) = take_while(s, char::is_whitespace);
    (!space.is_empty()).then_some(rest)
}

fn field(s: &str) -> Option<(&str, &str)> {
    let (value, rest) = take_while(s, |c| !c.is_whitespace());
    (!value.is_empty()).then_some((value, rest))
}

fn digits(s: &str, min: usize, max: usize) -> Option<(&str, &str)> {
    let (value, rest) = take_while(s, |c| c.is_ascii_digit());
    (value.len() >= min && value.len() <= max).then_some((value, rest))
}

/// Matches the macOS build's pattern:
/// `^([-dlbcps])([-rwxsStT]{9})[.+@]?\s+(\d+)\s+(\S+)\s+(\S+)\s+(\d+)\s+(\w{3}\s+\d{1,2}\s+(?:\d{1,2}:\d{2}|\d{4}))\s+(.*)$`
fn parse_line(line: &str) -> Option<RemoteEntry> {
    let mut chars = line.chars();
    let type_char = chars.next().filter(|c| "-dlbcps".contains(*c))?;
    let perms: String = line[1..].chars().take(9).collect();
    if perms.chars().count() != 9 || !perms.chars().all(|c| "-rwxsStT".contains(c)) {
        return None;
    }
    let mut rest = &line[1 + perms.len()..];
    if let Some(stripped) = rest.strip_prefix(['.', '+', '@']) {
        rest = stripped;
    }
    let rest = skip_space(rest)?;
    let (_links, rest) = digits(rest, 1, usize::MAX)?;
    let (_owner, rest) = field(skip_space(rest)?)?;
    let (_group, rest) = field(skip_space(rest)?)?;
    let (size, rest) = digits(skip_space(rest)?, 1, usize::MAX)?;
    let rest = skip_space(rest)?;
    let date_start = rest;
    let (month, rest) = take_while(rest, |c| c.is_alphanumeric() || c == '_');
    if month.chars().count() != 3 {
        return None;
    }
    let (_day, rest) = digits(skip_space(rest)?, 1, 2)?;
    let rest = skip_space(rest)?;
    let (first, after_first) = digits(rest, 1, 4)?;
    let rest = if let Some(minutes_part) = after_first.strip_prefix(':') {
        if first.len() > 2 {
            return None;
        }
        let (_minutes, rest) = digits(minutes_part, 2, 2)?;
        rest
    } else if first.len() == 4 {
        after_first
    } else {
        return None;
    };
    let modified_raw = date_start[..date_start.len() - rest.len()].to_string();
    let mut name = skip_space(rest)?.to_string();
    let is_symlink = type_char == 'l';
    if is_symlink {
        if let Some(index) = name.find(" -> ") {
            name.truncate(index);
        }
    }
    if name == "." || name == ".." || name.is_empty() {
        return None;
    }
    Some(RemoteEntry {
        name,
        is_directory: type_char == 'd',
        is_symlink,
        size: size.parse().unwrap_or(0),
        modified_raw,
        permissions: format!("{type_char}{perms}"),
    })
}

pub fn parse_listing(output: &str) -> Vec<RemoteEntry> {
    output.split('\n').filter(|line| !line.starts_with("total ")).filter_map(parse_line).collect()
}

/// `scp -X` (SFTP request tuning) needs OpenSSH 9.0; Ubuntu 22.04 ships 8.9.
pub fn scp_supports_sftp_options() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Ok(result) = process::run(ssh_path(), &["-V".to_string()], &Env::new()) else { return false };
        let text = format!("{}{}", result.stderr, result.stdout);
        let Some(version) = text.split("OpenSSH_").nth(1) else { return false };
        let mut parts = version.split(|c: char| !c.is_ascii_digit());
        let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        (major, minor) >= (9, 0)
    })
}

/// scp speaks SFTP and by default keeps only 64 × 32 KiB requests in flight, which caps
/// throughput at about 2 MiB per round trip; more and larger requests keep the link busy.
/// The buffer must stay below the 256 KiB SFTP message limit together with the write header:
/// `buffer=262144` makes every file above 256 KiB fail as "Outbound message too long" and leaves
/// an empty file on the server. 255 KiB is what OpenSSH servers themselves advertise.
pub const SCP_PIPELINE_ARGS: [&str; 4] = ["-X", "nrequests=256", "-X", "buffer=261120"];

pub type RunFn = Arc<dyn Fn(&str, &[String], &Env) -> io::Result<ProcessResult> + Send + Sync>;
pub type PipelineFn =
    Arc<dyn Fn(&PipelineStage, &Env, &PipelineStage, &Env) -> io::Result<(ProcessResult, ProcessResult)> + Send + Sync>;

#[derive(Default)]
struct State {
    profile: Option<SiteProfile>,
    control_path: Option<String>,
    attempt: Option<String>,
    /// Held only in memory for this connection; never written to disk or passed as an argument.
    password: Option<String>,
}

struct Snapshot {
    profile: SiteProfile,
    control_path: String,
    password: Option<String>,
}

pub struct SshSession {
    run: RunFn,
    run_pipeline: PipelineFn,
    scp_pipelining: bool,
    state: Mutex<State>,
}

impl SshSession {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            run: Arc::new(|exe, args, env| process::run(exe, args, env)),
            run_pipeline: Arc::new(|producer, penv, consumer, cenv| process::run_pipeline_envs(producer, penv, consumer, cenv)),
            scp_pipelining: scp_supports_sftp_options(),
            state: Mutex::new(State::default()),
        })
    }

    /// Test seam. Pipelines run their two stages through `run` one after the other,
    /// so tests see (and can answer) both commands.
    #[cfg(test)]
    pub fn with_runner(run: RunFn) -> Arc<Self> {
        let stages = run.clone();
        Arc::new(Self {
            run,
            run_pipeline: Arc::new(move |producer, penv, consumer, cenv| {
                Ok((stages(&producer.executable, &producer.arguments, penv)?,
                    stages(&consumer.executable, &consumer.arguments, cenv)?))
            }),
            scp_pipelining: true,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn is_connected(&self) -> bool {
        self.lock().profile.is_some()
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let state = self.lock();
        match (&state.profile, &state.control_path) {
            (Some(profile), Some(path)) => Ok(Snapshot {
                profile: profile.clone(),
                control_path: path.clone(),
                password: state.password.clone(),
            }),
            _ => Err(SshError::NotConnected),
        }
    }

    /// `password` is used only when the profile selects password authentication.
    pub fn connect(&self, profile: &SiteProfile, password: Option<&str>) -> Result<()> {
        if !profile.is_valid() {
            return Err(SshError::ConnectionFailed("Enter a valid host, username, and port (1–65535).".into()));
        }
        let password = if profile.auth_method == AuthMethod::Password { password } else { None };
        if profile.auth_method == AuthMethod::Password && password.map_or(true, str::is_empty) {
            return Err(SshError::ConnectionFailed(format!("Enter the password for {}.", profile.subtitle())));
        }
        let attempt = new_id();
        self.lock().attempt = Some(attempt.clone());
        // A fresh, short socket path keeps edited sites and separate windows from reusing
        // another connection's credentials or terminating each other's master.
        let path = runtime_dir().join(format!("stscp-{}.sock", new_id().replace('-', "")));
        let path = path.to_string_lossy().into_owned();
        let mut args = common_control_args(profile, &path, password);
        args.extend(strings(&["-p", &profile.port.to_string(), "-f", "-N", "-M", "-o", "ConnectTimeout=15"]));
        args.push(destination(profile));
        let result = (self.run)(ssh_path(), &args, &auth_environment(password)?)?;
        if result.exit_code != 0 {
            let message = result.stderr.trim();
            return Err(SshError::ConnectionFailed(if message.is_empty() {
                "Unable to establish SSH connection.".into()
            } else {
                message.into()
            }));
        }
        let current = {
            let mut state = self.lock();
            let current = state.attempt.as_deref() == Some(attempt.as_str());
            if current {
                state.profile = Some(profile.clone());
                state.control_path = Some(path.clone());
                state.password = password.map(str::to_string);
            }
            current
        };
        if !current {
            let mut exit_args = ssh_option_args(profile, &path, password);
            exit_args.extend(strings(&["-O", "exit"]));
            exit_args.push(destination(profile));
            let _ = (self.run)(ssh_path(), &exit_args, &Env::new());
            return Err(SshError::Cancelled);
        }
        Ok(())
    }

    pub fn disconnect(&self) {
        let (profile, path, password) = {
            let mut state = self.lock();
            state.attempt = None;
            (state.profile.take(), state.control_path.take(), state.password.take())
        };
        let (Some(profile), Some(path)) = (profile, path) else { return };
        let mut args = ssh_option_args(&profile, &path, password.as_deref());
        args.extend(strings(&["-O", "exit"]));
        args.push(destination(&profile));
        let _ = (self.run)(ssh_path(), &args, &Env::new());
    }

    pub fn remote_home_directory(&self) -> Result<String> {
        let result = self.run_remote_raw("printf '%s\\n' \"$HOME\"")?;
        let home = result.stdout.trim_matches('\n');
        if result.exit_code != 0 || !home.starts_with('/') {
            return Err(SshError::CommandFailed("Cannot determine the remote home directory.".into()));
        }
        Ok(home.to_string())
    }

    pub fn list_directory(&self, path: &str) -> Result<Vec<RemoteEntry>> {
        let result =
            self.run_remote(&["/usr/bin/env", "LC_ALL=C", "TIME_STYLE=locale", "/bin/ls", "-lan", "--", path])?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot list {path}.")));
        }
        Ok(parse_listing(&result.stdout))
    }

    pub fn make_directory(&self, path: &str) -> Result<()> {
        self.run_checked(&["/bin/mkdir", "-p", "--", path], "Cannot create folder.")
    }

    pub fn remove(&self, path: &str, is_directory: bool) -> Result<()> {
        let flag = if is_directory { "-rf" } else { "-f" };
        self.run_checked(&["/bin/rm", flag, "--", path], &format!("Cannot delete {path}."))
    }

    /// Moves items into the server trash (`~/.stscp-trash/<batch>/<n>/<name>`) with `mv`, so a
    /// delete can be undone. Items already inside the trash are removed for good. Paths travel as
    /// positional arguments to `/bin/sh`, never as shell text; one outcome per path, in order.
    pub fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashOutcome>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let batch = trash_batch_name();
        let mut args = vec!["/bin/sh", "-c", TRASH_SCRIPT, "sh", batch.as_str()];
        args.extend(paths.iter().map(String::as_str));
        let result = self.run_remote(&args)?;
        let lines: Vec<&str> = result.stdout.split('\n').filter(|l| !l.is_empty()).collect();
        if result.exit_code != 0 || lines.len() != paths.len() {
            return Err(failure(&result, "Cannot move the items to the server trash."));
        }
        let reason = result.stderr.trim();
        Ok(lines
            .into_iter()
            .zip(paths)
            .map(|(line, path)| match line.strip_prefix('t') {
                Some(folder) if folder.starts_with('/') => {
                    TrashOutcome::Trashed(remote_path::join(folder, &remote_path::name(path)))
                }
                _ if line == "r" => TrashOutcome::Removed,
                _ => TrashOutcome::Failed(if reason.is_empty() {
                    format!("Cannot move {path} to the server trash.")
                } else {
                    format!("Cannot move {path} to the server trash: {reason}")
                }),
            })
            .collect())
    }

    /// Moves trashed items back (`trashed → original`), never over an item that exists again,
    /// and removes the emptied batch folders. One outcome per pair, in order.
    pub fn restore_from_trash(&self, items: &[(String, String)]) -> Result<Vec<RestoreOutcome>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["/bin/sh", "-c", RESTORE_SCRIPT, "sh"];
        for (trashed, original) in items {
            args.push(trashed);
            args.push(original);
        }
        let result = self.run_remote(&args)?;
        let lines: Vec<&str> = result.stdout.split('\n').filter(|l| !l.is_empty()).collect();
        if result.exit_code != 0 || lines.len() != items.len() {
            return Err(failure(&result, "Cannot restore the items from the server trash."));
        }
        let reason = result.stderr.trim().to_string();
        Ok(lines
            .into_iter()
            .map(|line| match line {
                "o" => RestoreOutcome::Restored,
                "e" => RestoreOutcome::TargetExists,
                "m" => RestoreOutcome::Missing,
                _ => RestoreOutcome::Failed(reason.clone()),
            })
            .collect())
    }

    /// Permanently deletes everything in the server trash.
    pub fn empty_trash(&self) -> Result<()> {
        let script = "case $HOME in /?*) ;; *) echo 'The remote home folder is unknown.' >&2; exit 3;; esac; \
                      rm -rf -- \"$HOME/.stscp-trash\"";
        self.run_checked(&["/bin/sh", "-c", script, "sh"], "Cannot empty the server trash.")
    }

    /// Removes a folder only when it is empty (undo of New Folder).
    pub fn remove_empty_directory(&self, path: &str) -> Result<()> {
        self.run_checked(&["/bin/rmdir", "--", path], &format!("Cannot remove {path}; it is no longer empty."))
    }

    /// `mv` would silently overwrite an existing file or move the item *into* an existing folder,
    /// so refuse when the target already exists (except case-only renames on case-insensitive hosts).
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        if from.to_lowercase() != to.to_lowercase() && self.item_kinds(&[to.to_string()])?[0] != ItemKind::Missing {
            return Err(SshError::CommandFailed(format!("An item named {} already exists.", remote_path::name(to))));
        }
        self.run_checked(&["/bin/mv", "--", from, to], &format!("Cannot rename {from}."))
    }

    /// Renames many items (`from → to` pairs) in as few round trips as possible, in order.
    /// Never replaces an existing item; a case-only rename on a case-insensitive server is
    /// allowed, since the target is the item itself. One result per pair.
    pub fn rename_many(&self, pairs: &[(String, String)]) -> Result<Vec<std::result::Result<(), String>>> {
        let mut results = Vec::new();
        for chunk in pairs.chunks(200) {
            let mut args = vec!["/bin/sh", "-c", RENAME_SCRIPT, "sh"];
            for (from, to) in chunk {
                args.push(from);
                args.push(to);
            }
            let result = self.run_remote(&args)?;
            let lines: Vec<&str> = result.stdout.split('\n').filter(|l| !l.is_empty()).collect();
            if result.exit_code != 0 || lines.len() != chunk.len() {
                return Err(failure(&result, "Cannot rename the items."));
            }
            let reason = result.stderr.trim().to_string();
            results.extend(lines.into_iter().map(|line| match line {
                "o" => Ok(()),
                "e" => Err("An item with the new name already exists.".to_string()),
                "m" => Err("The item no longer exists.".to_string()),
                _ if reason.is_empty() => Err("Cannot rename the item.".to_string()),
                _ => Err(reason.clone()),
            }));
        }
        Ok(results)
    }

    /// Sets permissions with `chmod` (`path → mode` pairs, see `permissions::CHMOD_SCRIPT`), in as
    /// few round trips as possible. One result per pair.
    pub fn change_modes(&self, changes: &[(String, u32)]) -> Result<Vec<std::result::Result<(), String>>> {
        use crate::permissions;
        let mut results = Vec::new();
        for chunk in changes.chunks(200) {
            let modes: Vec<String> = chunk.iter().map(|(_, mode)| permissions::chmod_argument(*mode)).collect();
            let mut args = vec!["/bin/sh", "-c", permissions::CHMOD_SCRIPT, "sh"];
            for ((path, _), mode) in chunk.iter().zip(&modes) {
                args.push(mode);
                args.push(path);
            }
            let result = self.run_remote(&args)?;
            let lines: Vec<&str> = result.stdout.split('\n').filter(|l| !l.is_empty()).collect();
            if result.exit_code != 0 || lines.len() != chunk.len() {
                return Err(failure(&result, "Cannot change the permissions."));
            }
            let reason = result.stderr.trim().to_string();
            results.extend(lines.into_iter().map(|line| match line {
                "o" => Ok(()),
                "m" => Err(ITEM_GONE.to_string()),
                _ if reason.is_empty() => Err("Cannot change the permissions.".to_string()),
                _ => Err(reason.clone()),
            }));
        }
        Ok(results)
    }

    /// Size and modification time (seconds since 1970) of a remote item, GNU or BSD `stat`.
    pub fn file_stamp(&self, path: &str) -> Option<(u64, i64)> {
        let script = "stat -c '%s %Y' -- \"$1\" 2>/dev/null || stat -f '%z %m' -- \"$1\"";
        let result = self.run_remote(&["/bin/sh", "-c", script, "sh", path]).ok()?;
        if result.exit_code != 0 {
            return None;
        }
        let mut words = result.stdout.split_whitespace();
        Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?))
    }

    /// Measures `path` for "What takes space?" (see `disk_usage::SCRIPT`). Read-only.
    pub fn disk_usage(&self, path: &str) -> Result<crate::disk_usage::DiskUsage> {
        let result = self.run_remote(&["/bin/sh", "-c", crate::disk_usage::SCRIPT, "sh", path])?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot measure {path}.")));
        }
        Ok(crate::disk_usage::parse(&result.stdout, path))
    }

    /// Lists files, empty folders and temporary files below `path`, then hashes the files that
    /// share a size (see `duplicates`). Read-only.
    pub fn scan_duplicates(&self, path: &str) -> Result<crate::duplicates::Scan> {
        use crate::duplicates;
        let result = self.run_remote(&["/bin/sh", "-c", duplicates::SCAN_SCRIPT, "sh", path])?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot list {path}.")));
        }
        let listing = duplicates::parse_listing(&result.stdout);
        let hashed = duplicates::to_hash(&listing);
        let mut hashes = Vec::new();
        for chunk in hashed.chunks(200) {
            let mut args = vec!["/bin/sh", "-c", duplicates::HASH_SCRIPT, "sh", path];
            args.extend(chunk.iter().map(|f| f.path.as_str()));
            let result = self.run_remote(&args)?;
            let mut answers = duplicates::parse_hashes(&result.stdout);
            if result.exit_code != 0 || answers.len() != chunk.len() {
                return Err(failure(&result, "Cannot compute SHA-256 sums on the server."));
            }
            hashes.append(&mut answers);
        }
        Ok(duplicates::build(path, listing, &hashed, &hashes))
    }

    /// Lines of `files` that start with one of `prefixes` (fixed strings, `grep -F`), at most
    /// `per_file` bytes each. Read-only; every value travels as a positional argument.
    pub fn log_lines(&self, files: &[String], prefixes: &[String], per_file: usize) -> Result<Vec<crate::log_window::Fragment>> {
        let (patterns, count) = (prefixes.join("\n"), per_file.to_string());
        let mut args = vec!["/bin/sh", "-c", crate::log_window::SCRIPT, "sh", patterns.as_str(), count.as_str()];
        args.extend(files.iter().map(String::as_str));
        let result = self.run_remote(&args)?;
        if result.exit_code != 0 {
            return Err(failure(&result, "Cannot read the log files."));
        }
        Ok(crate::log_window::parse_fragments(&result.stdout, per_file))
    }

    /// Every file and folder below `path` (links and special files are left out), with sizes and
    /// modification times, for comparing folders. `exclude` names (globs) are skipped with
    /// everything inside them. Read-only: `find` with GNU `-printf`, or BSD `stat` where that
    /// is missing; arguments travel as positional parameters. Returns at most `limit` entries and
    /// whether there were more.
    pub fn list_tree(&self, path: &str, exclude: &[String], limit: usize) -> Result<(Vec<TreeEntry>, bool)> {
        let mut args = vec!["/bin/sh", "-c", TREE_SCRIPT, "sh", path];
        let mut prune = Vec::new();
        if !exclude.is_empty() {
            prune.push("(".to_string());
            for (index, name) in exclude.iter().enumerate() {
                if index > 0 {
                    prune.push("-o".into());
                }
                prune.extend(["-name".to_string(), name.clone()]);
            }
            prune.extend(strings(&[")", "-prune", "-o"]));
        }
        args.extend(prune.iter().map(String::as_str));
        let result = self.run_remote(&args)?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot list {path}.")));
        }
        Ok(parse_tree(&result.stdout, limit))
    }

    /// Checks many paths in one round trip. Paths travel as positional arguments to `/bin/sh`,
    /// so the check also works when the login shell is not POSIX (csh, fish). Links to folders
    /// report `Directory`; dangling links report `File`.
    pub fn item_kinds(&self, paths: &[String]) -> Result<Vec<ItemKind>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let script = r#"for p do if [ -d "$p" ]; then echo d; elif [ -e "$p" ] || [ -L "$p" ]; then echo f; else echo n; fi; done"#;
        let mut args = vec!["/bin/sh", "-c", script, "sh"];
        args.extend(paths.iter().map(String::as_str));
        let result = self.run_remote(&args)?;
        let lines: Vec<&str> = result.stdout.split('\n').filter(|l| !l.is_empty()).collect();
        if result.exit_code != 0 || lines.len() != paths.len() {
            return Err(SshError::CommandFailed("Cannot check whether the target items already exist.".into()));
        }
        Ok(lines
            .into_iter()
            .map(|line| match line {
                "d" => ItemKind::Directory,
                "f" => ItemKind::File,
                _ => ItemKind::Missing,
            })
            .collect())
    }

    /// Searches below `query.path` with `find` (GNU and BSD alike) and lists each hit with
    /// `ls -ldn`, so `parse_listing` reads them; names come back as full paths. Read-only:
    /// every pattern travels as a separate quoted argument, never as shell text. Returns at
    /// most `limit` entries and whether more were found.
    pub fn find(&self, query: &FindQuery, limit: usize) -> Result<(Vec<RemoteEntry>, bool)> {
        let script = format!(
            "[ -d \"$1\" ] || {{ printf 'No such folder: %s\\n' \"$1\" >&2; exit 2; }}; \
             LC_ALL=C TIME_STYLE=locale; export LC_ALL TIME_STYLE; find \"$@\" 2>/dev/null | head -n {}",
            limit + 1
        );
        let expression = query.expression();
        let mut args = vec!["/bin/sh", "-c", script.as_str(), "sh"];
        args.extend(expression.iter().map(String::as_str));
        let result = self.run_remote(&args)?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot search {}.", query.path)));
        }
        let mut entries = parse_listing(&result.stdout);
        let truncated = entries.len() > limit;
        entries.truncate(limit);
        Ok((entries, truncated))
    }

    /// Reads at most `max_bytes` of a regular file, from its start or (`from_end`) its end, and
    /// returns them with the file's full size. Read-only (`wc`, `head`, `tail`); the path and
    /// the count travel as positional arguments, never as shell text.
    pub fn read_sample(&self, path: &str, max_bytes: usize, from_end: bool) -> Result<(String, u64)> {
        let script = "[ -f \"$1\" ] || { printf 'Not a regular file: %s\\n' \"$1\" >&2; exit 2; }; \
                      wc -c < \"$1\" || exit 2; \
                      if [ \"$2\" = end ]; then tail -c \"$3\" -- \"$1\"; else head -c \"$3\" -- \"$1\"; fi";
        let count = max_bytes.to_string();
        let args = ["/bin/sh", "-c", script, "sh", path, if from_end { "end" } else { "start" }, count.as_str()];
        let result = self.run_remote(&args)?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot read {path}.")));
        }
        let (size, text) = result.stdout.split_once('\n').unwrap_or((result.stdout.as_str(), ""));
        let size = size
            .trim()
            .parse()
            .map_err(|_| SshError::CommandFailed(format!("Cannot read the size of {path}.")))?;
        Ok((text.to_string(), size))
    }

    /// Tries GNU coreutils `stat` syntax first, then falls back to BSD `stat` (macOS remote hosts).
    pub fn file_size(&self, path: &str) -> Option<u64> {
        for args in [["/usr/bin/stat", "-c", "%s", "--", path], ["/usr/bin/stat", "-f", "%z", "--", path]] {
            if let Ok(result) = self.run_remote(&args) {
                if result.exit_code == 0 {
                    if let Ok(size) = result.stdout.trim().parse() {
                        return Some(size);
                    }
                }
            }
        }
        None
    }

    // MARK: - Versions and checksums

    /// Copies the file at `path` into its versions folder in the server trash before it is
    /// replaced (see `versions`), keeping the newest `versions::KEPT`. Returns the saved version,
    /// or `None` when there was no regular file to keep (a new upload).
    pub fn save_version(&self, path: &str) -> Result<Option<String>> {
        let (script, name, kept) = (crate::versions::save_script(), trash_batch_name(), crate::versions::KEPT.to_string());
        let result = self.run_remote(&["/bin/sh", "-c", &script, "sh", path, &name, &kept])?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot keep the previous version of {path}.")));
        }
        Ok(crate::versions::parse_saved(&result.stdout))
    }

    /// The saved versions of `path`, newest first. Read-only.
    pub fn list_versions(&self, path: &str) -> Result<Vec<crate::versions::Version>> {
        let script = crate::versions::list_script();
        let result = self.run_remote(&["/bin/sh", "-c", &script, "sh", path])?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot list the versions of {path}.")));
        }
        Ok(crate::versions::parse_list(&result.stdout))
    }

    /// Puts a saved version back at `path`. The current content is saved as a version first;
    /// that one is returned, so the restore can be undone.
    pub fn restore_version(&self, version: &str, path: &str) -> Result<Option<String>> {
        let (script, name, kept) = (crate::versions::restore_script(), trash_batch_name(), crate::versions::KEPT.to_string());
        let result = self.run_remote(&["/bin/sh", "-c", &script, "sh", version, path, &name, &kept])?;
        if result.exit_code != 0 {
            return Err(failure(&result, &format!("Cannot restore {}.", remote_path::name(path))));
        }
        Ok(crate::versions::parse_saved(&result.stdout))
    }

    /// SHA-256 of a remote file (`sha256sum`, `shasum` or `sha256`), lowercase hex; `None`
    /// when the server has none of them. Read-only.
    pub fn sha256(&self, path: &str) -> Result<Option<String>> {
        let script = r#"if command -v sha256sum >/dev/null 2>&1; then r=$(sha256sum -- "$1")
elif command -v shasum >/dev/null 2>&1; then r=$(shasum -a 256 -- "$1")
elif command -v sha256 >/dev/null 2>&1; then r=$(sha256 -q -- "$1")
else exit 9; fi || exit 1
r=${r#\\}; printf '%.64s\n' "$r""#;
        let result = self.run_remote(&["/bin/sh", "-c", script, "sh", path])?;
        match result.exit_code {
            0 => {
                let hash = result.stdout.trim().to_lowercase();
                if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    Ok(Some(hash))
                } else {
                    Err(SshError::CommandFailed(format!("Cannot read the SHA-256 sum of {path}.")))
                }
            }
            9 => Ok(None),
            _ => Err(failure(&result, &format!("Cannot compute the SHA-256 sum of {path}."))),
        }
    }

    /// The connected site, if any.
    pub fn profile(&self) -> Option<SiteProfile> {
        self.lock().profile.clone()
    }

    /// Copies a file or folder from this server into `target_folder` on another connected
    /// server, as one `tar` stream from one ssh client into the other: nothing is stored on this
    /// computer, and each ssh gets only its own server's credentials. Ownership is not restored.
    /// Both servers need `tar`. The caller makes sure the target name is free.
    pub fn relay_to(&self, target: &SshSession, source_path: &str, target_folder: &str, compress: bool) -> Result<()> {
        let (s, t) = (self.snapshot()?, target.snapshot()?);
        let gzip: &[&str] = if compress { &["-z"] } else { &[] };
        let stage = |snapshot: &Snapshot, remote_args: Vec<String>| {
            let mut args = ssh_option_args(&snapshot.profile, &snapshot.control_path, snapshot.password.as_deref());
            args.push(destination(&snapshot.profile));
            args.extend(remote_args.iter().map(|a| shell_escape(a)));
            PipelineStage { executable: ssh_path().into(), arguments: args }
        };
        let mut create = strings(&["tar", "-c"]);
        create.extend(strings(gzip));
        create.extend(strings(&[
            "-f",
            "-",
            "-C",
            &remote_path::parent(source_path),
            &format!("./{}", remote_path::name(source_path)),
        ]));
        let mut extract = strings(&["tar", "-x", "-o"]);
        extract.extend(strings(gzip));
        extract.extend(strings(&["-f", "-", "-C", target_folder]));
        let (producer, consumer) = (stage(&s, create), stage(&t, extract));
        let (source_env, target_env) = (auth_environment(s.password.as_deref())?, auth_environment(t.password.as_deref())?);
        let (produced, consumed) = (self.run_pipeline)(&producer, &source_env, &consumer, &target_env)?;
        if produced.exit_code == 127 || consumed.exit_code == 127 {
            return Err(SshError::CommandFailed(
                "Copying between servers needs tar on both servers, and one of them has none.".into(),
            ));
        }
        if produced.exit_code != 0 {
            return Err(failure(&produced, &format!("Cannot read {source_path} on {}.", s.profile.host)));
        }
        if consumed.exit_code != 0 {
            return Err(failure(&consumed, &format!("Cannot write into {target_folder} on {}.", t.profile.host)));
        }
        Ok(())
    }

    /// For folders the parent is the scp target: `scp -r dir host:/x/dir` nests into `/x/dir/dir`
    /// when `/x/dir` already exists, whereas `scp -r dir host:/x` creates or merges `/x/dir`.
    /// Folders go as one `tar` stream instead, unless the server has no `tar`.
    /// The app itself calls `upload_excluding`; this shorthand serves the tests.
    #[cfg(test)]
    pub fn upload(&self, local_path: &str, remote_path: &str, is_directory: bool, compress: bool) -> Result<()> {
        self.upload_excluding(local_path, remote_path, is_directory, compress, &[])
    }

    /// `exclude` (folders only) lists names or glob patterns skipped anywhere inside the folder;
    /// it needs the `tar` stream, so a server without `tar` fails instead of copying everything.
    pub fn upload_excluding(
        &self,
        local_path: &str,
        remote_path: &str,
        is_directory: bool,
        compress: bool,
        exclude: &[String],
    ) -> Result<()> {
        let s = self.snapshot()?;
        if is_directory
            && self.transfer_folder_with_tar(Direction::Upload, local_path, remote_path, compress, exclude)?
        {
            return Ok(());
        }
        if is_directory && !exclude.is_empty() {
            return Err(no_tar_for_exclusions());
        }
        let target = if is_directory { remote_path::parent(remote_path) } else { remote_path.to_string() };
        let mut args = self.scp_option_args(&s);
        args.push(local_path.to_string());
        args.push(format!("{}:{target}", scp_host(&s.profile)));
        let result = (self.run)(scp_path(), &args, &auth_environment(s.password.as_deref())?)?;
        if result.exit_code != 0 {
            return Err(failure(&result, "Upload failed."));
        }
        Ok(())
    }

    pub fn download(&self, remote_path: &str, local_path: &str, is_directory: bool, compress: bool) -> Result<()> {
        self.download_excluding(remote_path, local_path, is_directory, compress, &[])
    }

    /// See `upload_excluding`.
    pub fn download_excluding(
        &self,
        remote_path: &str,
        local_path: &str,
        is_directory: bool,
        compress: bool,
        exclude: &[String],
    ) -> Result<()> {
        let s = self.snapshot()?;
        if is_directory
            && self.transfer_folder_with_tar(Direction::Download, local_path, remote_path, compress, exclude)?
        {
            return Ok(());
        }
        if is_directory && !exclude.is_empty() {
            return Err(no_tar_for_exclusions());
        }
        let target = if is_directory { parent_dir(local_path) } else { local_path.to_string() };
        let mut args = self.scp_option_args(&s);
        args.push(format!("{}:{remote_path}", scp_host(&s.profile)));
        args.push(target);
        let result = (self.run)(scp_path(), &args, &auth_environment(s.password.as_deref())?)?;
        if result.exit_code != 0 {
            return Err(failure(&result, "Download failed."));
        }
        Ok(())
    }

    /// Downloads a remote file into its own private temporary folder for viewing and makes the
    /// copy read-only, since edits to it are never uploaded back. Links to folders are refused.
    pub fn download_preview_copy(&self, remote_path: &str) -> Result<PathBuf> {
        self.download_private_copy(remote_path, "stscp-view", Some(0o400))
    }

    /// Like `download_preview_copy`, but the copy stays writable for editing (F4). It keeps the
    /// server file's permissions (plus owner read/write), because uploading it back with
    /// `scp -p` sets them on the server again; its private folder keeps others out.
    pub fn download_edit_copy(&self, remote_path: &str) -> Result<PathBuf> {
        self.download_private_copy(remote_path, "stscp-edit", None)
    }

    fn download_private_copy(&self, remote_path: &str, prefix: &str, mode: Option<u32>) -> Result<PathBuf> {
        if self.item_kinds(&[remote_path.to_string()])?[0] != ItemKind::File {
            return Err(SshError::CommandFailed("Only files can be opened.".into()));
        }
        let folder = std::env::temp_dir().join(format!("{prefix}-{}", new_id()));
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let name = remote_path::name(remote_path);
        let local = folder.join(if name.is_empty() { "file".to_string() } else { name });
        let result = self
            .download(remote_path, &local.to_string_lossy(), false, false)
            .and_then(|_| {
                let mode = match mode {
                    Some(mode) => mode,
                    None => fs::metadata(&local)?.permissions().mode() & 0o7777 | 0o600,
                };
                fs::set_permissions(&local, fs::Permissions::from_mode(mode)).map_err(SshError::from)
            });
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&folder);
            return Err(error);
        }
        Ok(local)
    }

    /// `ssh` arguments for an interactive shell in a terminal that starts in `path`. It rides
    /// this connection's master socket, so no credentials are needed or passed;
    /// `ControlMaster=no` keeps the terminal from becoming a master. If the master is gone, ssh
    /// connects on its own and may prompt in the terminal, hence no `BatchMode`.
    pub fn interactive_shell_arguments(&self, path: &str) -> Result<Vec<String>> {
        let s = self.snapshot()?;
        let mut args = strings(&[
            "-t",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ControlMaster=no",
            "-o",
            &format!("ControlPath={}", s.control_path),
            "-p",
            &s.profile.port.to_string(),
        ]);
        let identity = s.profile.identity_file.trim();
        if s.profile.auth_method == AuthMethod::Key && !identity.is_empty() {
            args.extend(strings(&["-i", identity]));
        }
        if let Some(jump) = s.profile.jump() {
            args.extend(strings(&["-o", &format!("ProxyJump={jump}")]));
        }
        args.push(destination(&s.profile));
        // `;` rather than `&&`: a missing folder should still leave the user in a shell.
        args.push(format!("cd {}; exec \"$SHELL\" -l", shell_escape(path)));
        Ok(args)
    }

    /// `scp -r` opens and acknowledges every file separately, which dominates when a folder holds
    /// many small files; a single `tar` stream avoids that. Both sides extract into the parent
    /// folder, merging like `scp -r`, with ownership not restored (`-o`). `compress` adds gzip.
    /// `exclude` patterns go to the creating side as `--exclude=…` (GNU tar and bsdtar both match
    /// them against every path component). Returns `false` when the server has no `tar`
    /// (exit 127), so the caller can fall back to scp.
    fn transfer_folder_with_tar(
        &self,
        direction: Direction,
        local_path: &str,
        remote_path: &str,
        compress: bool,
        exclude: &[String],
    ) -> Result<bool> {
        let s = self.snapshot()?;
        let gzip: &[&str] = if compress { &["-z"] } else { &[] };
        let excludes: Vec<String> = exclude.iter().map(|pattern| format!("--exclude={pattern}")).collect();
        let local_parent = parent_dir(local_path);
        let remote_parent = remote_path::parent(remote_path);
        let ssh = |remote_args: Vec<String>| {
            let mut args = ssh_option_args(&s.profile, &s.control_path, s.password.as_deref());
            args.push(destination(&s.profile));
            args.extend(remote_args.iter().map(|a| shell_escape(a)));
            PipelineStage { executable: ssh_path().into(), arguments: args }
        };
        // `./name` keeps names that start with "-" from being read as options.
        let (producer, consumer) = match direction {
            Direction::Upload => {
                let local_name = Path::new(local_path).file_name().map(|n| n.to_string_lossy().into_owned());
                let mut tar = strings(&["-c", "--no-xattrs"]);
                tar.extend(excludes.iter().cloned());
                tar.extend(strings(gzip));
                tar.extend(strings(&["-f", "-", "-C", &local_parent, &format!("./{}", local_name.unwrap_or_default())]));
                let mut remote = strings(&["tar", "-x", "-o"]);
                remote.extend(strings(gzip));
                remote.extend(strings(&["-f", "-", "-C", &remote_parent]));
                (PipelineStage { executable: tar_path().into(), arguments: tar }, ssh(remote))
            }
            Direction::Download => {
                let mut remote = strings(&["tar", "-c"]);
                remote.extend(excludes.iter().cloned());
                remote.extend(strings(gzip));
                remote.extend(strings(&["-f", "-", "-C", &remote_parent, &format!("./{}", remote_path::name(remote_path))]));
                let mut tar = strings(&["-x", "-o"]);
                tar.extend(strings(gzip));
                tar.extend(strings(&["-f", "-", "-C", &local_parent]));
                (ssh(remote), PipelineStage { executable: tar_path().into(), arguments: tar })
            }
        };
        let env = auth_environment(s.password.as_deref())?;
        let (produced, consumed) = (self.run_pipeline)(&producer, &env, &consumer, &env)?;
        let remote_result = if direction == Direction::Upload { &consumed } else { &produced };
        if remote_result.exit_code == 127 {
            return Ok(false);
        }
        let fallback = if direction == Direction::Upload { "Upload failed." } else { "Download failed." };
        for result in [&produced, &consumed] {
            if result.exit_code != 0 {
                return Err(failure(result, fallback));
            }
        }
        Ok(true)
    }

    // MARK: - Command plumbing

    fn run_checked(&self, command: &[&str], failure_message: &str) -> Result<()> {
        let result = self.run_remote(command)?;
        if result.exit_code != 0 {
            return Err(failure(&result, failure_message));
        }
        Ok(())
    }

    fn run_remote(&self, command: &[&str]) -> Result<ProcessResult> {
        let s = self.snapshot()?;
        let mut args = ssh_option_args(&s.profile, &s.control_path, s.password.as_deref());
        args.push(destination(&s.profile));
        args.extend(command.iter().map(|a| shell_escape(a)));
        Ok((self.run)(ssh_path(), &args, &auth_environment(s.password.as_deref())?)?)
    }

    /// For commands that rely on remote shell expansion and must not be quoted.
    fn run_remote_raw(&self, command: &str) -> Result<ProcessResult> {
        let s = self.snapshot()?;
        let mut args = ssh_option_args(&s.profile, &s.control_path, s.password.as_deref());
        args.push(destination(&s.profile));
        args.push(command.to_string());
        Ok((self.run)(ssh_path(), &args, &auth_environment(s.password.as_deref())?)?)
    }

    fn scp_option_args(&self, s: &Snapshot) -> Vec<String> {
        let mut args = common_control_args(&s.profile, &s.control_path, s.password.as_deref());
        args.extend(strings(&["-P", &s.profile.port.to_string(), "-p", "-r"]));
        if self.scp_pipelining {
            args.extend(strings(&SCP_PIPELINE_ARGS));
        }
        args
    }
}

fn no_tar_for_exclusions() -> SshError {
    SshError::CommandFailed("Cannot skip excluded items: the server has no tar. Nothing was transferred.".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindKind {
    Any,
    File,
    Directory,
}

/// A read-only search (see `SshSession::find`); local searches use the same fields.
#[derive(Clone, Debug, PartialEq)]
pub struct FindQuery {
    /// Absolute folder to search in; it is not reported itself.
    pub path: String,
    /// Glob patterns matched against names; any one may match. Empty matches everything.
    pub name_patterns: Vec<String>,
    /// Names (globs) of files or folders skipped entirely, e.g. `.git`, `node_modules`.
    pub exclude_names: Vec<String>,
    pub kind: FindKind,
    pub modified_within_minutes: Option<u64>,
    pub modified_older_than_minutes: Option<u64>,
    /// 1 searches only the folder itself.
    pub max_depth: u32,
    /// Only files larger than this many bytes. A size filter limits the search to files.
    pub larger_than_bytes: Option<u64>,
    /// Only files smaller than this many bytes.
    pub smaller_than_bytes: Option<u64>,
}

impl FindQuery {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
            name_patterns: Vec::new(),
            exclude_names: Vec::new(),
            kind: FindKind::Any,
            modified_within_minutes: None,
            modified_older_than_minutes: None,
            max_depth: 5,
            larger_than_bytes: None,
            smaller_than_bytes: None,
        }
    }

    fn has_size_filter(&self) -> bool {
        self.larger_than_bytes.is_some() || self.smaller_than_bytes.is_some()
    }

    /// The search criteria as a `find` command line to show the user; arguments are quoted
    /// only where a shell would need it. The app runs `expression()` itself, never this text.
    pub fn display_command(&self) -> String {
        let criteria = self.criteria();
        let mut words = vec!["find".to_string()];
        words.extend(criteria.iter().map(|a| display_quote(a)));
        words.join(" ")
    }

    /// `find` arguments; the path must be absolute so it cannot be read as an option.
    pub fn expression(&self) -> Vec<String> {
        let mut args = self.criteria();
        args.extend(strings(&["-exec", "/bin/ls", "-ldn", "--", "{}", "+"]));
        args
    }

    /// Everything of `expression()` but the final listing of each match.
    fn criteria(&self) -> Vec<String> {
        let mut args = strings(&[&self.path, "-mindepth", "1", "-maxdepth", &self.max_depth.max(1).to_string()]);
        let either = |args: &mut Vec<String>, names: &[String]| {
            args.push("(".into());
            for (index, name) in names.iter().enumerate() {
                if index > 0 {
                    args.push("-o".into());
                }
                args.extend(["-name".to_string(), name.clone()]);
            }
            args.push(")".into());
        };
        if !self.exclude_names.is_empty() {
            either(&mut args, &self.exclude_names);
            args.extend(strings(&["-prune", "-o"]));
        }
        // Folder sizes say nothing about their contents, so a size filter means files.
        match (self.kind, self.has_size_filter()) {
            (FindKind::File, _) | (_, true) => args.extend(strings(&["-type", "f"])),
            (FindKind::Directory, false) => args.extend(strings(&["-type", "d"])),
            (FindKind::Any, false) => {}
        }
        if !self.name_patterns.is_empty() {
            either(&mut args, &self.name_patterns);
        }
        // `c` counts bytes in GNU and BSD find alike: +N is more than N, -N less than N.
        if let Some(bytes) = self.larger_than_bytes {
            args.extend(["-size".to_string(), format!("+{bytes}c")]);
        }
        if let Some(bytes) = self.smaller_than_bytes {
            args.extend(["-size".to_string(), format!("-{bytes}c")]);
        }
        if let Some(minutes) = self.modified_within_minutes {
            args.extend(["-mmin".to_string(), format!("-{minutes}")]);
        }
        if let Some(minutes) = self.modified_older_than_minutes {
            args.extend(["-mmin".to_string(), format!("+{minutes}")]);
        }
        args
    }
}

/// Quotes a word for display only when a shell would otherwise change it.
fn display_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./+=:,@%".contains(c));
    if plain { word.to_string() } else { shell_escape(word) }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

fn failure(result: &ProcessResult, fallback: &str) -> SshError {
    let message = result.stderr.trim();
    SshError::CommandFailed(if message.is_empty() { fallback.into() } else { result.stderr.clone() })
}

fn parent_dir(path: &str) -> String {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into())
}

fn destination(profile: &SiteProfile) -> String {
    format!("{}@{}", profile.username, profile.host)
}

/// scp splits `host:path` at the first colon, so IPv6 literals must be bracketed.
fn scp_host(profile: &SiteProfile) -> String {
    if profile.host.contains(':') && !profile.host.starts_with('[') {
        format!("{}@[{}]", profile.username, profile.host)
    } else {
        destination(profile)
    }
}

/// Key/agent sites keep `BatchMode=yes` so ssh never prompts. Password sites must allow
/// prompts, which `SSH_ASKPASS` answers; one attempt avoids repeating a wrong password
/// and tripping server-side lockouts.
fn common_control_args(profile: &SiteProfile, control_path: &str, password: Option<&str>) -> Vec<String> {
    let mut args = if password.is_none() {
        strings(&["-o", "BatchMode=yes"])
    } else {
        strings(&[
            "-o",
            "BatchMode=no",
            "-o",
            "NumberOfPasswordPrompts=1",
            "-o",
            "PreferredAuthentications=keyboard-interactive,password",
        ])
    };
    args.extend(strings(&[
        "-o",
        "StrictHostKeyChecking=accept-new",
        // AES-GCM is hardware-accelerated on most CPUs and usually much faster than the default
        // ChaCha20; `^` only moves it to the front, keeping the default list as a fallback.
        "-o",
        "Ciphers=^aes128-gcm@openssh.com,aes256-gcm@openssh.com",
        "-o",
        "ControlMaster=auto",
        "-o",
        "ControlPersist=600",
        "-o",
        &format!("ControlPath={control_path}"),
    ]));
    let identity = profile.identity_file.trim();
    if profile.auth_method == AuthMethod::Key && !identity.is_empty() {
        args.extend(strings(&["-i", identity]));
    }
    // As an option rather than `-J`, so scp gets it too. Only the master connects through the
    // jump host; later commands ride its socket.
    if let Some(jump) = profile.jump() {
        args.extend(strings(&["-o", &format!("ProxyJump={jump}")]));
    }
    args
}

fn ssh_option_args(profile: &SiteProfile, control_path: &str, password: Option<&str>) -> Vec<String> {
    let mut args = common_control_args(profile, control_path, password);
    args.extend(strings(&["-p", &profile.port.to_string()]));
    args
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::HashSet;

    #[derive(Clone, Debug)]
    pub struct Call {
        pub executable: String,
        pub arguments: Vec<String>,
        pub env: Env,
    }

    pub type Handler = dyn Fn(&str, &[String]) -> ProcessResult + Send + Sync;

    /// Records every command and answers through `handler`.
    #[derive(Clone)]
    pub struct Stub {
        pub calls: Arc<Mutex<Vec<Call>>>,
        handler: Arc<Handler>,
    }

    impl Stub {
        pub fn new(handler: impl Fn(&str, &[String]) -> ProcessResult + Send + Sync + 'static) -> Self {
            Self { calls: Arc::new(Mutex::new(Vec::new())), handler: Arc::new(handler) }
        }

        pub fn ok() -> Self {
            Self::new(|_, _| ProcessResult::new(0, "/home/test\n", ""))
        }

        pub fn session(&self) -> Arc<SshSession> {
            let stub = self.clone();
            SshSession::with_runner(Arc::new(move |exe, args, env| {
                stub.calls.lock().unwrap().push(Call {
                    executable: exe.to_string(),
                    arguments: args.to_vec(),
                    env: env.clone(),
                });
                Ok((stub.handler)(exe, args))
            }))
        }

        pub fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    pub fn listing(name: &str) -> String {
        format!("-rw-r--r-- 1 501 20 42 Nov 13 10:15 {name}\n")
    }

    pub fn profile() -> SiteProfile {
        SiteProfile { host: "first.example".into(), username: "tester".into(), ..Default::default() }
    }

    pub fn password_profile() -> SiteProfile {
        SiteProfile {
            auth_method: AuthMethod::Password,
            identity_file: "/home/tester/.ssh/id_ed25519".into(),
            ..profile()
        }
    }

    /// A scripted server: listings of `/missing` fail; the existence check reports `files` and `folders`.
    pub fn scripted_server(files: &[&str], folders: &[&str]) -> Stub {
        let files: HashSet<String> = files.iter().map(|s| s.to_string()).collect();
        let folders: HashSet<String> = folders.iter().map(|s| s.to_string()).collect();
        Stub::new(move |_, args| {
            if let Some(shell) = args.iter().position(|a| a == "'/bin/sh'") {
                if args.len() > shell + 3 {
                    let kinds: String = args[shell + 4..]
                        .iter()
                        .map(|a| {
                            let path = &a[1..a.len() - 1];
                            if folders.contains(path) {
                                "d\n"
                            } else if files.contains(path) {
                                "f\n"
                            } else {
                                "n\n"
                            }
                        })
                        .collect();
                    return ProcessResult::new(0, &kinds, "");
                }
            }
            if args.iter().any(|a| a == "'/bin/ls'") {
                if args.iter().any(|a| a == "'/missing'") {
                    return ProcessResult::new(2, "", "No such file or directory");
                }
                return ProcessResult::new(0, &listing("file.txt"), "");
            }
            ProcessResult::new(0, "/home/test\n", "")
        })
    }

    #[test]
    fn captures_both_pipes_and_exit_status() {
        let script = "i=0; while [ $i -lt 5000 ]; do printf 'stdout-data\\n'; printf 'stderr-data\\n' >&2; i=$((i+1)); done; exit 7";
        let result = process::run("/bin/sh", &strings(&["-c", script]), &Env::new()).unwrap();
        assert_eq!(result.exit_code, 7);
        assert_eq!(result.stdout, "stdout-data\n".repeat(5000));
        assert_eq!(result.stderr, "stderr-data\n".repeat(5000));
    }

    #[test]
    fn does_not_wait_for_background_children_holding_output() {
        // Like `ssh -f -M`: the launcher exits while a forked child keeps stdout open.
        let start = std::time::Instant::now();
        let result = process::run("/bin/sh", &strings(&["-c", "echo ready; sleep 5 & exit 0"]), &Env::new()).unwrap();
        assert_eq!(result.stdout, "ready\n");
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn invalid_executable_fails() {
        assert!(process::run("/nonexistent/stscp-test", &[], &Env::new()).is_err());
    }

    #[test]
    fn pipes_producer_into_consumer_and_reports_both_statuses() {
        let echo = PipelineStage { executable: "/bin/echo".into(), arguments: strings(&["hello"]) };
        let tr = PipelineStage { executable: "/usr/bin/tr".into(), arguments: strings(&["a-z", "A-Z"]) };
        let (producer, consumer) = process::run_pipeline(&echo, &tr, &Env::new()).unwrap();
        assert_eq!((producer.exit_code, consumer.exit_code), (0, 0));
        assert_eq!(consumer.stdout, "HELLO\n");

        let failing = PipelineStage { executable: "/bin/sh".into(), arguments: strings(&["-c", "echo oops >&2; exit 3"]) };
        let cat = PipelineStage { executable: "/bin/cat".into(), arguments: vec![] };
        let (producer, consumer) = process::run_pipeline(&failing, &cat, &Env::new()).unwrap();
        assert_eq!(producer.exit_code, 3);
        assert_eq!(producer.stderr, "oops\n");
        assert_eq!(consumer.exit_code, 0);

        let missing = PipelineStage { executable: "/nonexistent/stscp".into(), arguments: vec![] };
        let (producer, _) = process::run_pipeline(&missing, &cat, &Env::new()).unwrap();
        assert_eq!(producer.exit_code, 127);
    }

    #[test]
    fn tar_stream_round_trips_folder_with_dash_name() {
        let root = std::env::temp_dir().join(format!("stscp-tar-{}", new_id()));
        let source = root.join("src/-dir");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/file.txt"), "content").unwrap();
        fs::create_dir_all(root.join("dst")).unwrap();
        let producer = PipelineStage {
            executable: tar_path().into(),
            arguments: strings(&["-c", "--no-xattrs", "-f", "-", "-C", &root.join("src").to_string_lossy(), "./-dir"]),
        };
        let consumer = PipelineStage {
            executable: tar_path().into(),
            arguments: strings(&["-x", "-o", "-f", "-", "-C", &root.join("dst").to_string_lossy()]),
        };
        let (p, c) = process::run_pipeline(&producer, &consumer, &Env::new()).unwrap();
        assert_eq!((p.exit_code, c.exit_code), (0, 0), "{} {}", p.stderr, c.stderr);
        assert_eq!(fs::read_to_string(root.join("dst/-dir/nested/file.txt")).unwrap(), "content");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_numeric_listings_and_symlinks() {
        let entries = parse_listing(
            "total 8\n\
             drwxr-xr-x 2 501 20 64 Nov 13 10:15 .\n\
             -rw-r--r--@ 1 501 20 42 Nov 13 10:15 file with spaces.txt\n\
             lrwxr-xr-x 1 501 20 4 Nov 13 2025 link -> dest\n\
             drwxr-xr-x. 3 0 0 4096 Jan  2 09:05 dotted\n\
             crw-rw-rw- 1 0 0 1, 3 Nov 13 10:15 null\n",
        );
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["file with spaces.txt", "link", "dotted"]);
        assert!(entries[1].is_symlink);
        assert_eq!(entries[0].size, 42);
        assert_eq!(entries[0].modified_raw, "Nov 13 10:15");
        assert_eq!(entries[1].modified_raw, "Nov 13 2025");
        assert!(entries[2].is_directory);
        assert_eq!(entries[2].permissions, "drwxr-xr-x");
    }

    fn connected(stub: &Stub, site: &SiteProfile, password: Option<&str>) -> Arc<SshSession> {
        let session = stub.session();
        session.connect(site, password).unwrap();
        session
    }

    /// A session whose remote commands run in a local `/bin/sh` with `HOME` set to `home`,
    /// exactly as ssh would hand the quoted words to the server's shell.
    /// A session whose remote commands run in a local `/bin/sh` with `HOME` set (not connected).
    pub fn local_shell(home: &Path) -> Arc<SshSession> {
        let home = home.to_string_lossy().into_owned();
        let target = destination(&profile());
        let session = SshSession::with_runner(Arc::new(move |_, args: &[String], _| {
            let Some(at) = args.iter().position(|a| *a == target) else {
                return Ok(ProcessResult::new(0, "", ""));
            };
            if at + 1 >= args.len() {
                return Ok(ProcessResult::new(0, "", ""));
            }
            let mut env = Env::new();
            env.insert("HOME".into(), home.clone());
            process::run("/bin/sh", &[String::from("-c"), args[at + 1..].join(" ")], &env)
        }));
        session
    }

    fn local_server(home: &Path) -> Arc<SshSession> {
        let session = local_shell(home);
        session.connect(&profile(), None).unwrap();
        session
    }

    #[test]
    fn batch_renames_tree_listing_and_stamps_run_in_a_real_shell() {
        let root = std::env::temp_dir().join(format!("stscp-batch-{}", new_id()));
        let work = root.join("work dir");
        fs::create_dir_all(work.join("sub/.git")).unwrap();
        fs::write(work.join("a b.txt"), "one").unwrap();
        fs::write(work.join("taken"), "two").unwrap();
        fs::write(work.join("sub/c"), "three!").unwrap();
        fs::write(work.join("sub/.git/x"), "").unwrap();
        let session = local_server(&root);
        let path = |name: &str| work.join(name).to_string_lossy().into_owned();

        let results = session
            .rename_many(&[
                (path("a b.txt"), path("-new name")),
                (path("sub/c"), path("taken")),
                (path("missing"), path("other")),
            ])
            .unwrap();
        assert_eq!(results.len(), 3);
        assert!(results[0].is_ok(), "{results:?}");
        assert_eq!(results[1].as_ref().unwrap_err(), "An item with the new name already exists.");
        assert_eq!(results[2].as_ref().unwrap_err(), "The item no longer exists.");
        assert_eq!(fs::read_to_string(work.join("-new name")).unwrap(), "one");
        assert_eq!(fs::read_to_string(work.join("taken")).unwrap(), "two");

        let (entries, truncated) = session.list_tree(&path(""), &[".git".to_string()], 100).unwrap();
        assert!(!truncated);
        let mut found: Vec<(String, bool, u64)> = entries.iter().map(|e| (e.path.clone(), e.is_directory, e.size)).collect();
        found.sort();
        assert_eq!(found, [
            ("-new name".to_string(), false, 3),
            ("sub".to_string(), true, found[1].2),
            ("sub/c".to_string(), false, 6),
            ("taken".to_string(), false, 3),
        ]);
        assert!(entries.iter().all(|e| e.modified > 1_600_000_000));
        let (size, modified) = session.file_stamp(&path("sub/c")).unwrap();
        assert_eq!(size, 6);
        assert_eq!(modified, entries.iter().find(|e| e.path == "sub/c").unwrap().modified);
        assert_eq!(session.file_stamp(&path("missing")), None);
        assert!(session.list_tree(&path("missing"), &[], 10).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cleanup_scans_hashes_and_log_lines_run_in_a_real_shell() {
        let root = std::env::temp_dir().join(format!("stscp-cleanup-{}", new_id()));
        let work = root.join("work dir");
        fs::create_dir_all(work.join("copy")).unwrap();
        fs::create_dir_all(work.join("empty one")).unwrap();
        fs::create_dir_all(work.join("only git/.git")).unwrap();
        fs::create_dir_all(work.join(".cache")).unwrap();
        let big = "x".repeat(3000);
        fs::write(work.join("-a.bin"), &big).unwrap();
        fs::write(work.join("copy/-a.bin"), &big).unwrap();
        fs::write(work.join("other.bin"), "y".repeat(3000)).unwrap();
        fs::write(work.join("notes.txt~"), "old").unwrap();
        fs::write(work.join("app.log.1"), vec![b'l'; 1_100_000]).unwrap();
        fs::write(
            work.join("syslog"),
            "Nov 23 02:59:59 a: before\nNov 23 03:00:01 cron[1]: password=x run\nNov 23 03:01:00 b: after\n2026-11-23T03:00:05 c: iso\n",
        )
        .unwrap();
        let session = local_server(&root);
        let path = |name: &str| work.join(name).to_string_lossy().into_owned();

        let scan = session.scan_duplicates(&path("")).unwrap();
        assert_eq!(scan.groups.len(), 1, "{scan:?}");
        let mut copies: Vec<&str> = scan.groups[0].iter().map(|f| f.path.as_str()).collect();
        copies.sort();
        assert_eq!(copies, [path("-a.bin"), path("copy/-a.bin")]);
        let empty: Vec<&str> = scan.empty_folders.iter().map(|f| f.path.as_str()).collect();
        assert!(empty.contains(&path(".cache").as_str()) && empty.contains(&path("empty one").as_str()), "{empty:?}");
        assert!(!empty.iter().any(|p| p.contains("only git")));
        assert_eq!(scan.temporary.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [path("notes.txt~")]);

        let usage = session.disk_usage(&path("")).unwrap();
        assert!(usage.filesystem.is_some() && usage.total.unwrap_or(0) > 1_000_000, "{usage:?}");
        assert!(usage.candidates.iter().any(|c| c.path == path("app.log.1") && c.category == crate::cleanup::Category::Log));
        assert!(session.disk_usage(&path("missing")).is_err());

        let prefixes = vec!["Nov 23 03:00".to_string(), "2026-11-23T03:00".to_string()];
        let fragments = session.log_lines(&[path("syslog"), path("missing")], &prefixes, 4096).unwrap();
        assert_eq!(fragments.len(), 2);
        assert_eq!(fragments[0].text, "Nov 23 03:00:01 cron[1]: password=x run\n2026-11-23T03:00:05 c: iso\n");
        assert_eq!((fragments[1].path.as_str(), fragments[1].text.as_str()), (path("missing").as_str(), ""));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn trash_moves_items_and_restore_puts_them_back_without_overwriting() {
        let root = std::env::temp_dir().join(format!("stscp-trash-{}", new_id()));
        let home = root.join("home");
        let work = root.join("work dir");
        fs::create_dir_all(work.join("-folder/inner")).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(work.join("it's a file.txt"), "one").unwrap();
        fs::write(work.join("-folder/inner/x"), "two").unwrap();
        fs::write(work.join("same.txt"), "three").unwrap();
        let session = local_server(&home);
        let path = |name: &str| work.join(name).to_string_lossy().into_owned();

        let paths = vec![path("it's a file.txt"), path("-folder"), path("missing"), path("same.txt")];
        let outcomes = session.move_to_trash(&paths).unwrap();
        assert_eq!(outcomes.len(), 4);
        let trashed: Vec<String> = outcomes
            .iter()
            .filter_map(|o| if let TrashOutcome::Trashed(p) = o { Some(p.clone()) } else { None })
            .collect();
        assert_eq!(trashed.len(), 3, "{outcomes:?}");
        assert!(matches!(&outcomes[2], TrashOutcome::Failed(m) if m.contains("missing")));
        let trash = home.join(TRASH_FOLDER).to_string_lossy().into_owned();
        assert!(trashed.iter().all(|p| p.starts_with(&format!("{trash}/"))));
        assert_eq!(fs::read_to_string(&trashed[0]).unwrap(), "one");
        assert_eq!(fs::read_to_string(format!("{}/inner/x", trashed[1])).unwrap(), "two");
        assert!(!work.join("-folder").exists());
        assert_eq!(fs::metadata(&trash).unwrap().permissions().mode() & 0o777, 0o700);

        // A new item took one of the names: that one stays in the trash.
        fs::write(work.join("same.txt"), "new").unwrap();
        let pairs = vec![
            (trashed[0].clone(), paths[0].clone()),
            (trashed[1].clone(), paths[1].clone()),
            (trashed[2].clone(), paths[3].clone()),
            (format!("{trash}/gone/1/nothing"), path("nothing")),
        ];
        let restored = session.restore_from_trash(&pairs).unwrap();
        assert_eq!(
            restored,
            [RestoreOutcome::Restored, RestoreOutcome::Restored, RestoreOutcome::TargetExists, RestoreOutcome::Missing]
        );
        assert_eq!(fs::read_to_string(work.join("it's a file.txt")).unwrap(), "one");
        assert_eq!(fs::read_to_string(work.join("-folder/inner/x")).unwrap(), "two");
        assert_eq!(fs::read_to_string(work.join("same.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(&trashed[2]).unwrap(), "three");
        // Emptied numbered folders are removed; the batch stays while it holds something.
        assert!(!Path::new(&trashed[0]).parent().unwrap().exists());

        // Deleting inside the trash is permanent.
        let inside = session.move_to_trash(&[trashed[2].clone()]).unwrap();
        assert_eq!(inside, [TrashOutcome::Removed]);
        assert!(!Path::new(&trashed[2]).exists());

        fs::write(work.join("later.txt"), "x").unwrap();
        session.move_to_trash(&[path("later.txt")]).unwrap();
        session.empty_trash().unwrap();
        assert!(!Path::new(&trash).exists());

        fs::create_dir_all(work.join("empty")).unwrap();
        session.remove_empty_directory(&path("empty")).unwrap();
        fs::create_dir_all(work.join("full/x")).unwrap();
        assert!(session.remove_empty_directory(&path("full")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn versions_are_saved_listed_pruned_and_restored_in_a_real_shell() {
        use crate::journal::{self, Journal, Operation};
        let root = std::env::temp_dir().join(format!("stscp-versions-{}", new_id()));
        let home = root.join("home");
        let work = root.join("site dir");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&work).unwrap();
        let file = work.join("it's.conf");
        let path = file.to_string_lossy().into_owned();
        let session = local_server(&home);

        // A new upload has nothing to keep.
        assert_eq!(session.save_version(&path).unwrap(), None);
        fs::write(&file, "one\n").unwrap();
        let first = session.save_version(&path).unwrap().expect("saved");
        assert!(first.starts_with(&home.join(".stscp-trash/versions").to_string_lossy().into_owned()), "{first}");
        assert!(first.contains("/site dir/it's.conf/"));
        assert_eq!(fs::read_to_string(&first).unwrap(), "one\n");
        let folder = home.join(".stscp-trash/versions");
        assert_eq!(fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);

        // The upload replaces the file; Undo puts the old content back and keeps the new one.
        fs::write(&file, "two\n").unwrap();
        let mut log = Journal::default();
        log.bind("site");
        log.record("Upload it's.conf", vec![Operation::Overwrite { path: path.clone(), version: first.clone() }]);
        let result = journal::undo(&session, log.last().unwrap());
        assert!(result.errors.is_empty() && result.remaining.is_empty(), "{:?}", result.errors);
        assert_eq!(fs::read_to_string(&file).unwrap(), "one\n");
        let versions = session.list_versions(&path).unwrap();
        assert_eq!(versions.len(), 2);
        let contents: Vec<String> = versions.iter().map(|v| fs::read_to_string(&v.path).unwrap()).collect();
        assert!(contents.contains(&"two\n".to_string()), "{contents:?}");

        // Only the newest versions stay.
        for _ in 0..crate::versions::KEPT + 3 {
            session.save_version(&path).unwrap();
        }
        assert_eq!(session.list_versions(&path).unwrap().len(), crate::versions::KEPT);

        // Restoring a version that is gone fails and changes nothing.
        assert!(session.restore_version("/nonexistent/version", &path).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "one\n");

        let sum = session.sha256(&path).unwrap();
        if let Some(sum) = sum {
            assert_eq!(sum, crate::sha256::hex(b"one\n"));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn relay_gives_each_server_only_its_own_password() {
        let stub = Stub::ok();
        let source = stub.session();
        source.connect(&password_profile(), Some("source-secret")).unwrap();
        let mut other = profile();
        other.host = "target.example".into();
        let target = stub.session();
        target.connect(&other, None).unwrap();
        source.relay_to(&target, "/srv/app data", "/backup", false).unwrap();
        let calls = stub.calls();
        let (producer, consumer) = (&calls[calls.len() - 2], &calls[calls.len() - 1]);
        assert!(producer.arguments.iter().any(|a| a.contains(&password_profile().host)));
        assert!(producer.arguments.ends_with(&strings(&["'tar'", "'-c'", "'-f'", "'-'", "'-C'", "'/srv'", "'./app data'"])));
        assert!(consumer.arguments.iter().any(|a| a.contains("target.example")));
        assert!(consumer.arguments.ends_with(&strings(&["'tar'", "'-x'", "'-o'", "'-f'", "'-'", "'-C'", "'/backup'"])));
        assert_eq!(producer.env.get(PASSWORD_ENV_KEY).map(String::as_str), Some("source-secret"));
        assert!(!consumer.env.contains_key(PASSWORD_ENV_KEY));
        assert!(!consumer.arguments.iter().any(|a| a.contains("source-secret")));
    }

    #[test]
    fn undo_reverses_a_journal_entry_newest_first() {
        use crate::journal::{undo, Journal, Operation};
        let root = std::env::temp_dir().join(format!("stscp-undo-{}", new_id()));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let session = local_server(&home);
        let p = |name: &str| root.join(name).to_string_lossy().into_owned();
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("dir/a.txt"), "a").unwrap();

        let mut journal = Journal::default();
        journal.bind("site");
        session.make_directory(&p("new")).unwrap();
        journal.record("New folder", vec![Operation::CreateFolder(p("new"))]);
        session.rename(&p("dir/a.txt"), &p("dir/b.txt")).unwrap();
        journal.record("Rename", vec![Operation::Rename { from: p("dir/a.txt"), to: p("dir/b.txt") }]);
        let outcomes = session.move_to_trash(&[p("dir")]).unwrap();
        let (items, errors) = crate::journal::trashed_items(&[p("dir")], outcomes);
        assert!(errors.is_empty());
        journal.record("Delete dir", vec![Operation::Trash(items)]);

        while let Some(entry) = journal.last().cloned() {
            let result = undo(&session, &entry);
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            journal.finish_undo(entry.id, result.remaining);
        }
        assert_eq!(fs::read_to_string(root.join("dir/a.txt")).unwrap(), "a");
        assert!(!root.join("new").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn change_modes_runs_chmod_and_undo_restores_the_old_modes() {
        use crate::journal::{undo, Journal, ModeChange, Operation};
        let root = std::env::temp_dir().join(format!("stscp-chmod-{}", new_id()));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let session = local_server(&home);
        let p = |name: &str| root.join(name).to_string_lossy().into_owned();
        let mode = |name: &str| fs::metadata(root.join(name)).unwrap().permissions().mode() & 0o7777;
        fs::write(root.join("-dash file.txt"), "x").unwrap();
        fs::set_permissions(root.join("-dash file.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::create_dir_all(root.join("it's dir")).unwrap();
        fs::set_permissions(root.join("it's dir"), fs::Permissions::from_mode(0o2755)).unwrap();

        let outcomes = session
            .change_modes(&[(p("-dash file.txt"), 0o600), (p("it's dir"), 0o750), (p("gone"), 0o600)])
            .unwrap();
        assert_eq!(outcomes[0], Ok(()));
        assert_eq!(outcomes[1], Ok(()));
        assert_eq!(outcomes[2], Err(ITEM_GONE.to_string()));
        assert_eq!(mode("-dash file.txt"), 0o600);
        // Five digits clear setgid on folders with GNU chmod too.
        assert_eq!(mode("it's dir"), 0o750);

        let mut journal = Journal::default();
        journal.bind("site");
        journal.record(
            "Permissions",
            vec![Operation::ChangeMode(vec![
                ModeChange { path: p("-dash file.txt"), from: 0o644, to: 0o600 },
                ModeChange { path: p("it's dir"), from: 0o2755, to: 0o750 },
            ])],
        );
        assert_eq!(journal.last().unwrap().details()[0], format!("{}: 644 → 600", p("-dash file.txt")));
        let entry = journal.last().cloned().unwrap();
        let result = undo(&session, &entry);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(result.remaining.is_empty());
        assert_eq!(mode("-dash file.txt"), 0o644);
        assert_eq!(mode("it's dir"), 0o2755);

        journal.record("Nothing", vec![Operation::ChangeMode(Vec::new())]);
        assert_eq!(journal.entries().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reports_remote_item_kinds_in_one_call() {
        let stub = scripted_server(&["/home/test/a file.txt"], &["/home/test/dir"]);
        let session = connected(&stub, &profile(), None);
        let before = stub.calls().len();
        let kinds = session
            .item_kinds(&strings(&["/home/test/a file.txt", "/home/test/dir", "/home/test/new"]))
            .unwrap();
        assert_eq!(kinds, [ItemKind::File, ItemKind::Directory, ItemKind::Missing]);
        assert_eq!(stub.calls().len(), before + 1);
    }

    #[test]
    fn remote_rename_refuses_existing_target() {
        let stub = scripted_server(&["/home/test/taken"], &[]);
        let session = connected(&stub, &profile(), None);
        let error = session.rename("/home/test/file.txt", "/home/test/taken").unwrap_err();
        assert!(error.to_string().contains("already exists"));
        assert!(!stub.calls().iter().any(|c| c.arguments.contains(&"'/bin/mv'".to_string())));
    }

    #[test]
    fn folder_transfers_stream_tar_into_parent_directory() {
        let stub = scripted_server(&[], &[]);
        let session = connected(&stub, &profile(), None);
        session.upload("/local/-dir", "/home/test/-dir", true, false).unwrap();
        session.download("/home/test/dir", "/local/dl/dir", true, true).unwrap();
        let calls = stub.calls();
        assert!(!calls.iter().any(|c| c.executable == scp_path()));
        let local_tar: Vec<&Vec<String>> = calls.iter().filter(|c| c.executable == tar_path()).map(|c| &c.arguments).collect();
        let remote_tar: Vec<&Vec<String>> = calls
            .iter()
            .filter(|c| c.executable == ssh_path() && c.arguments.contains(&"'tar'".to_string()))
            .map(|c| &c.arguments)
            .collect();
        assert_eq!(*local_tar[0], strings(&["-c", "--no-xattrs", "-f", "-", "-C", "/local", "./-dir"]));
        assert!(remote_tar[0].ends_with(&strings(&["'tar'", "'-x'", "'-o'", "'-f'", "'-'", "'-C'", "'/home/test'"])));
        assert!(remote_tar[1]
            .ends_with(&strings(&["'tar'", "'-c'", "'-z'", "'-f'", "'-'", "'-C'", "'/home/test'", "'./dir'"])));
        assert_eq!(*local_tar[1], strings(&["-x", "-o", "-z", "-f", "-", "-C", "/local/dl"]));
    }

    #[test]
    fn folder_transfer_falls_back_to_scp_without_remote_tar() {
        let stub = Stub::new(|exe, args| {
            if exe == ssh_path() && args.contains(&"'tar'".to_string()) {
                return ProcessResult::new(127, "", "tar: command not found");
            }
            ProcessResult::new(0, "", "")
        });
        let session = connected(&stub, &profile(), None);
        session.upload("/local/dir", "/home/test/dir", true, false).unwrap();
        session.download("/home/test/dir", "/local/dl/dir", true, false).unwrap();
        let scp: Vec<Vec<String>> = stub.calls().into_iter().filter(|c| c.executable == scp_path()).map(|c| c.arguments).collect();
        assert_eq!(scp.len(), 2);
        assert!(scp[0].ends_with(&strings(&["/local/dir", "tester@first.example:/home/test"])));
        assert!(scp[1].ends_with(&strings(&["tester@first.example:/home/test/dir", "/local/dl"])));
    }

    #[test]
    fn exclusions_go_to_the_creating_tar_and_need_remote_tar() {
        let stub = scripted_server(&[], &[]);
        let session = connected(&stub, &profile(), None);
        let skip = strings(&["node_modules", ".git"]);
        session.upload_excluding("/local/app", "/srv/app", true, false, &skip).unwrap();
        session.download_excluding("/srv/app", "/local/app", true, false, &skip).unwrap();
        let calls = stub.calls();
        let local_tar: Vec<&Vec<String>> = calls.iter().filter(|c| c.executable == tar_path()).map(|c| &c.arguments).collect();
        assert_eq!(
            *local_tar[0],
            strings(&["-c", "--no-xattrs", "--exclude=node_modules", "--exclude=.git", "-f", "-", "-C", "/local", "./app"])
        );
        assert!(!local_tar[1].iter().any(|a| a.starts_with("--exclude")));
        let remote_create = calls
            .iter()
            .find(|c| c.executable == ssh_path() && c.arguments.contains(&"'-c'".to_string()))
            .unwrap();
        assert!(remote_create.arguments.ends_with(&strings(&[
            "'tar'", "'-c'", "'--exclude=node_modules'", "'--exclude=.git'", "'-f'", "'-'", "'-C'", "'/srv'", "'./app'"
        ])));

        let no_tar = Stub::new(|exe, args| {
            if exe == ssh_path() && args.contains(&"'tar'".to_string()) {
                return ProcessResult::new(127, "", "tar: command not found");
            }
            ProcessResult::new(0, "", "")
        });
        let session = connected(&no_tar, &profile(), None);
        let error = session.upload_excluding("/local/app", "/srv/app", true, false, &skip).unwrap_err();
        assert!(error.to_string().contains("Cannot skip excluded items"));
        assert!(!no_tar.calls().iter().any(|c| c.executable == scp_path()));
    }

    #[test]
    fn find_quotes_every_argument_and_parses_full_paths() {
        let stub = Stub::new(|_, args| {
            if args.contains(&"'/bin/sh'".to_string()) {
                let lines = "-rw-r--r-- 1 0 0 1200 Nov 20 10:15 /var/log/nginx/access.log\n\
                             -rw-r--r-- 1 0 0 88 Nov 21 08:00 /var/log/nginx/it's error.log\n\
                             -rw-r--r-- 1 0 0 5 Nov 21 08:01 /var/log/nginx/third.log\n";
                return ProcessResult::new(0, lines, "");
            }
            ProcessResult::new(0, "/home/test\n", "")
        });
        let session = connected(&stub, &profile(), None);
        let mut query = FindQuery::new("/var/log/nginx");
        query.name_patterns = strings(&["*.log", "*.gz"]);
        query.exclude_names = strings(&["old; rm -rf ~"]);
        query.kind = FindKind::File;
        query.modified_within_minutes = Some(3 * 1440);
        query.max_depth = 2;
        let (entries, truncated) = session.find(&query, 2).unwrap();
        assert!(truncated);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].name, "/var/log/nginx/it's error.log");
        assert_eq!(entries[0].size, 1200);
        let call = stub.calls().into_iter().find(|c| c.arguments.contains(&"'/bin/sh'".to_string())).unwrap();
        let tail: Vec<&str> = call.arguments.iter().map(String::as_str).skip_while(|a| *a != "'sh'").collect();
        assert_eq!(
            tail,
            [
                "'sh'", "'/var/log/nginx'", "'-mindepth'", "'1'", "'-maxdepth'", "'2'", "'('", "'-name'",
                "'old; rm -rf ~'", "')'", "'-prune'", "'-o'", "'-type'", "'f'", "'('", "'-name'", "'*.log'", "'-o'",
                "'-name'", "'*.gz'", "')'", "'-mmin'", "'-4320'", "'-exec'", "'/bin/ls'", "'-ldn'", "'--'", "'{}'", "'+'"
            ]
        );
        assert!(call.arguments.iter().any(|a| a.contains("head -n 3")));
    }

    #[test]
    fn size_filters_mean_files_and_the_shown_command_is_readable() {
        let mut query = FindQuery::new("/srv/my data");
        query.larger_than_bytes = Some(500 * 1024 * 1024);
        query.smaller_than_bytes = Some(2 << 30);
        query.name_patterns = strings(&["*.iso"]);
        query.modified_within_minutes = Some(2880);
        query.modified_older_than_minutes = Some(1440);
        query.max_depth = 12;
        assert_eq!(
            query.display_command(),
            "find '/srv/my data' -mindepth 1 -maxdepth 12 -type f '(' -name '*.iso' ')' -size +524288000c \
             -size -2147483648c -mmin -2880 -mmin +1440"
        );
        let expression = query.expression();
        assert_eq!(&expression[expression.len() - 6..], strings(&["-exec", "/bin/ls", "-ldn", "--", "{}", "+"]));
        query.kind = FindKind::Directory;
        assert!(query.display_command().contains("-type f"));
        query.larger_than_bytes = None;
        query.smaller_than_bytes = None;
        assert!(query.display_command().contains("-type d"));
    }

    #[test]
    fn reads_file_samples_with_positional_arguments() {
        let stub = Stub::new(|_, args| {
            if args.contains(&"'/bin/sh'".to_string()) {
                if args.contains(&"'/etc/missing'".to_string()) {
                    return ProcessResult::new(2, "", "Not a regular file: /etc/missing\n");
                }
                return ProcessResult::new(0, "   1234\nline one\nline two\n", "");
            }
            ProcessResult::new(0, "/home/test\n", "")
        });
        let session = connected(&stub, &profile(), None);
        let (text, size) = session.read_sample("/var/log/it's.log", 4096, true).unwrap();
        assert_eq!((text.as_str(), size), ("line one\nline two\n", 1234));
        let call = stub.calls().into_iter().find(|c| c.arguments.contains(&"'/bin/sh'".to_string())).unwrap();
        let tail: Vec<&str> = call.arguments.iter().map(String::as_str).skip_while(|a| *a != "'sh'").collect();
        assert_eq!(tail, ["'sh'", "'/var/log/it'\\''s.log'", "'end'", "'4096'"]);
        let error = session.read_sample("/etc/missing", 10, false).unwrap_err();
        assert!(error.to_string().contains("Not a regular file"));
    }

    #[test]
    fn folder_transfer_reports_tar_failure() {
        let stub = Stub::new(|exe, args| {
            if exe == ssh_path() && args.contains(&"'tar'".to_string()) {
                return ProcessResult::new(2, "", "tar: Cannot open: Permission denied");
            }
            ProcessResult::new(0, "", "")
        });
        let session = connected(&stub, &profile(), None);
        let error = session.upload("/local/dir", "/home/test/dir", true, false).unwrap_err();
        assert!(error.to_string().contains("Permission denied"));
    }

    #[test]
    fn password_travels_only_through_askpass_environment() {
        let stub = Stub::new(|_, args| {
            if args.contains(&"'/bin/ls'".to_string()) {
                return ProcessResult::new(0, &listing("a"), "");
            }
            ProcessResult::new(0, "", "")
        });
        let secret = "s3cr'et pass";
        let session = connected(&stub, &password_profile(), Some(secret));
        session.list_directory("/home/test").unwrap();
        session.upload("/tmp/a.txt", "/home/test/a.txt", false, false).unwrap();
        session.disconnect();
        let calls = stub.calls();
        let authenticated: Vec<&Call> = calls.iter().filter(|c| !c.arguments.contains(&"-O".to_string())).collect();
        assert_eq!(authenticated.len(), 3);
        for call in &calls {
            assert!(!call.arguments.iter().any(|a| a.contains(secret)));
            assert!(call.arguments.contains(&"BatchMode=no".to_string()));
            assert!(!call.arguments.contains(&"-i".to_string()));
        }
        for call in authenticated {
            assert_eq!(call.env.get(PASSWORD_ENV_KEY).map(String::as_str), Some(secret));
            assert_eq!(call.env.get("SSH_ASKPASS_REQUIRE").map(String::as_str), Some("force"));
        }
    }

    #[test]
    fn askpass_helper_prints_password_and_contains_no_secret() {
        let secret = "p@ss word $HOME `x`";
        let env = auth_environment(Some(secret)).unwrap();
        let helper = &env["SSH_ASKPASS"];
        let contents = fs::read_to_string(helper).unwrap();
        assert!(!contents.contains(secret));
        assert_eq!(fs::metadata(helper).unwrap().permissions().mode() & 0o777, 0o700);
        let output = std::process::Command::new(helper).env_clear().env(PASSWORD_ENV_KEY, secret).output().unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("{secret}\n"));
    }

    #[test]
    fn key_sites_keep_batch_mode_and_ignore_password() {
        let stub = Stub::ok();
        let site = SiteProfile { identity_file: "/home/tester/.ssh/id_ed25519".into(), ..profile() };
        connected(&stub, &site, Some("unused"));
        let calls = stub.calls();
        assert!(calls.iter().all(|c| c.arguments.contains(&"BatchMode=yes".to_string()) && c.env.is_empty()));
        assert!(calls[0].arguments.contains(&"-i".to_string()));
    }

    #[test]
    fn connection_prefers_aes_gcm_and_scp_pipelines_requests() {
        let stub = Stub::ok();
        let session = connected(&stub, &profile(), None);
        session.upload("/tmp/big.bin", "/srv/big.bin", false, false).unwrap();
        let calls = stub.calls();
        assert!(calls[0].arguments.contains(&"Ciphers=^aes128-gcm@openssh.com,aes256-gcm@openssh.com".to_string()));
        assert!(calls[0].arguments.iter().any(|a| a.starts_with("ControlPath=")));
        let scp = calls.iter().find(|c| c.executable == scp_path()).unwrap();
        assert!(scp.arguments.contains(&"nrequests=256".to_string()));
        assert!(scp.arguments.contains(&"buffer=261120".to_string()));
        assert!(scp.arguments.ends_with(&strings(&["/tmp/big.bin", "tester@first.example:/srv/big.bin"])));
    }

    #[test]
    fn ipv6_hosts_are_bracketed_for_scp() {
        let stub = Stub::ok();
        let site = SiteProfile { host: "fe80::1".into(), ..profile() };
        let session = connected(&stub, &site, None);
        session.download("/srv/a", "/tmp/a", false, false).unwrap();
        let scp = stub.calls().into_iter().find(|c| c.executable == scp_path()).unwrap();
        assert!(scp.arguments.contains(&"tester@[fe80::1]:/srv/a".to_string()));
    }

    #[test]
    fn empty_password_is_rejected_without_running_ssh() {
        let stub = Stub::ok();
        let session = stub.session();
        assert!(matches!(session.connect(&password_profile(), Some("")), Err(SshError::ConnectionFailed(_))));
        assert!(stub.calls().is_empty());
    }

    #[test]
    fn remote_terminal_reuses_master_without_credentials() {
        let stub = Stub::ok();
        let session = stub.session();
        assert_eq!(session.interactive_shell_arguments("/tmp"), Err(SshError::NotConnected));
        session.connect(&password_profile(), Some("secret")).unwrap();
        let args = session.interactive_shell_arguments("/home/it's here").unwrap();
        assert!(args.contains(&"-t".to_string()));
        assert!(args.contains(&"ControlMaster=no".to_string()));
        assert!(args.iter().any(|a| a.starts_with("ControlPath=") && a.contains("stscp-")));
        assert!(!args.contains(&"BatchMode=yes".to_string()));
        assert!(!args.join(" ").contains("secret"));
        assert!(args.ends_with(&strings(&["tester@first.example", r#"cd '/home/it'\''s here'; exec "$SHELL" -l"#])));
    }

    #[test]
    fn remote_preview_is_read_only_copy_and_refuses_folders() {
        let stub = Stub::new(|exe, args| {
            if args.contains(&"'/bin/sh'".to_string()) {
                let folder = args.last().map(String::as_str) == Some("'/srv/folder'");
                return ProcessResult::new(0, if folder { "d\n" } else { "f\n" }, "");
            }
            if exe == scp_path() {
                fs::write(args.last().unwrap(), "hello").unwrap();
            }
            ProcessResult::new(0, "", "")
        });
        let session = connected(&stub, &profile(), None);
        let copy = session.download_preview_copy("/srv/notes.txt").unwrap();
        assert_eq!(copy.file_name().unwrap(), "notes.txt");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "hello");
        assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o400);
        fs::remove_dir_all(copy.parent().unwrap()).unwrap();
        assert!(session.download_preview_copy("/srv/folder").is_err());
    }

    /// Against a real server account meant for testing:
    /// `STSCP_LIVE_SSH=user@host:port:/path/to/key cargo test -- --ignored live_server`.
    /// Works in a fresh folder under the remote home and removes it afterwards.
    #[test]
    #[ignore]
    fn live_server_round_trip() {
        let spec = std::env::var("STSCP_LIVE_SSH").expect("STSCP_LIVE_SSH=user@host:port:identity");
        let mut parts = spec.splitn(3, ':');
        let (login, port, identity) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap_or(""));
        let (user, host) = login.split_once('@').unwrap();
        let site = SiteProfile {
            host: host.into(),
            username: user.into(),
            port: port.parse().unwrap(),
            identity_file: identity.into(),
            ..Default::default()
        };
        let session = SshSession::new();
        session.connect(&site, None).unwrap();
        let control = session.snapshot().unwrap().control_path;
        assert!(Path::new(&control).exists());

        let home = session.remote_home_directory().unwrap();
        let base = remote_path::join(&home, &format!("stscp-live-{}", new_id()));
        session.make_directory(&base).unwrap();
        let local = std::env::temp_dir().join(format!("stscp-live-{}", new_id()));
        fs::create_dir_all(local.join("-folder/nested")).unwrap();
        fs::write(local.join("it's a file.txt"), "hello world").unwrap();
        fs::write(local.join("-folder/nested/inner.txt"), "inner").unwrap();

        let remote_file = remote_path::join(&base, "it's a file.txt");
        session.upload(&local.join("it's a file.txt").to_string_lossy(), &remote_file, false, false).unwrap();
        assert_eq!(session.file_size(&remote_file), Some(11));
        session.upload(&local.join("-folder").to_string_lossy(), &remote_path::join(&base, "-folder"), true, true).unwrap();
        let names: Vec<String> = session.list_directory(&base).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&"it's a file.txt".to_string()) && names.contains(&"-folder".to_string()));
        assert_eq!(
            session.item_kinds(&[remote_path::join(&base, "-folder/nested/inner.txt"), remote_path::join(&base, "nope")])
                .unwrap(),
            [ItemKind::File, ItemKind::Missing]
        );

        let renamed = remote_path::join(&base, "renamed.txt");
        session.rename(&remote_file, &renamed).unwrap();
        assert!(session.rename(&renamed, &remote_path::join(&base, "-folder")).is_err());

        let back = local.join("back");
        fs::create_dir_all(&back).unwrap();
        session.download(&renamed, &back.join("renamed.txt").to_string_lossy(), false, false).unwrap();
        assert_eq!(fs::read_to_string(back.join("renamed.txt")).unwrap(), "hello world");
        session.download(&remote_path::join(&base, "-folder"), &back.join("-folder").to_string_lossy(), true, false).unwrap();
        assert_eq!(fs::read_to_string(back.join("-folder/nested/inner.txt")).unwrap(), "inner");

        let preview = session.download_preview_copy(&renamed).unwrap();
        assert_eq!(fs::read_to_string(&preview).unwrap(), "hello world");
        fs::remove_dir_all(preview.parent().unwrap()).unwrap();

        session.remove(&base, true).unwrap();
        assert_eq!(session.item_kinds(&[base]).unwrap(), [ItemKind::Missing]);
        session.disconnect();
        assert!(!session.is_connected());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!Path::new(&control).exists(), "control master should exit");
        fs::remove_dir_all(local).unwrap();
    }
}
