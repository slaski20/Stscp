// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The natural-language command bar (Ctrl+K; port of `CommandAgent.swift`).
//!
//! Claude first inspects the panels through read-only tools (`list_directory`, `find_files`),
//! which the app runs itself with fixed commands; Claude never runs shell text. It then calls
//! `propose_plan`. The app checks every proposed action against what it actually saw and
//! returns a `Plan` that the user approves item by item; execution happens elsewhere, through
//! the transfer queue and its overwrite questions. Nothing here changes any file.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

use crate::ai_exclusions::AiExclusions;
use crate::background::blocking;
use crate::llm::{Model, Stop, ToolCall};
use crate::remote_path;
use crate::ssh::{FindKind, FindQuery, ItemKind, SshSession};

const MAX_TURNS: usize = 12;
const LIST_LIMIT: usize = 400;
const FIND_LIMIT: usize = 300;
const MAX_ACTIONS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Local,
    Remote,
}

impl Side {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "local" => Some(Self::Local),
            "remote" => Some(Self::Remote),
            _ => None,
        }
    }

    fn place(self) -> &'static str {
        match self {
            Self::Local => "on this computer",
            Self::Remote => "on the server",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    pub is_directory: bool,
    pub size: Option<u64>,
    pub modified: String,
}

/// What the tools can look at. `kinds` answers `None` for missing paths, else `Some(is_directory)`.
pub trait Workspace: Send + Sync {
    fn list(&self, side: Side, path: &str) -> Result<Vec<Entry>, String>;
    fn find(&self, side: Side, query: &FindQuery, limit: usize) -> Result<(Vec<Entry>, bool), String>;
    fn kinds(&self, side: Side, paths: &[String]) -> Result<Vec<Option<bool>>, String>;
}

// MARK: - Context

#[derive(Clone, Debug, Default)]
pub struct RemoteContext {
    /// `user@host:port`
    pub site: String,
    pub home: String,
    pub folder: String,
    pub selection: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct AgentContext {
    /// Local date, time and UTC offset, e.g. `2026-11-22 13:40 (UTC+01:00)`.
    pub now: String,
    pub language: String,
    pub local_home: String,
    /// Well-known folders such as ("Downloads", "/home/me/Downloads").
    pub local_places: Vec<(String, String)>,
    pub local_folder: String,
    pub local_selection: Vec<String>,
    pub remote: Option<RemoteContext>,
    pub active: Side,
    /// Settings > Never send to the AI: matches are left out of everything the model sees.
    pub exclusions: AiExclusions,
}

impl AgentContext {
    fn describe(&self) -> String {
        let mut lines = vec![
            format!("Current date and time: {}", self.now),
            format!("User's locale: {}", self.language),
            format!(
                "Active panel: {}",
                if self.active == Side::Local { "local (this computer)" } else { "remote (the server)" }
            ),
            String::new(),
            "This computer:".into(),
            format!("- home folder: {}", self.local_home),
        ];
        for (name, path) in &self.local_places {
            if !self.excluded(Side::Local, path) {
                lines.push(format!("- {name} folder: {path}"));
            }
        }
        lines.push(format!("- local panel folder: {}", self.shown(Side::Local, &self.local_folder)));
        lines.push(format!("- selected in the local panel: {}", self.selection_text(Side::Local, &self.local_selection)));
        lines.push(String::new());
        match &self.remote {
            Some(remote) => {
                lines.push(format!("Server: connected to {}", remote.site));
                lines.push(format!("- home folder: {}", remote.home));
                lines.push(format!("- remote panel folder: {}", self.shown(Side::Remote, &remote.folder)));
                lines.push(format!("- selected in the remote panel: {}", self.selection_text(Side::Remote, &remote.selection)));
            }
            None => lines.push("Server: not connected (only local actions are possible).".into()),
        }
        lines.join("\n")
    }

    /// Whether `path` on `side` is on the exclusion list (`~` patterns use that side's home).
    pub fn excluded(&self, side: Side, path: &str) -> bool {
        self.exclusions.excludes(path, self.home(side))
    }

    fn shown(&self, side: Side, path: &str) -> String {
        if self.excluded(side, path) { "(hidden: on the user's AI exclusion list)".into() } else { path.to_string() }
    }

    fn selection_text(&self, side: Side, paths: &[String]) -> String {
        let visible: Vec<String> = paths.iter().filter(|p| !self.excluded(side, p)).cloned().collect();
        let hidden = paths.len() - visible.len();
        let text = selection_text(&visible);
        if hidden == 0 { text } else { format!("{text} (and {hidden} hidden by the user's AI exclusion list)") }
    }

    fn folder(&self, side: Side) -> Option<&str> {
        match side {
            Side::Local => Some(&self.local_folder),
            Side::Remote => self.remote.as_ref().map(|r| r.folder.as_str()),
        }
    }

    fn home(&self, side: Side) -> Option<&str> {
        match side {
            Side::Local => Some(&self.local_home),
            Side::Remote => self.remote.as_ref().map(|r| r.home.as_str()),
        }
    }

    /// Absolute, normalized path; `~` means that side's home, relative paths start at its panel folder.
    fn resolve(&self, side: Side, raw: &str) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() || raw.contains('\0') {
            return None;
        }
        let expanded = if raw == "~" {
            self.home(side)?.to_string()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            remote_path::join(self.home(side)?, rest)
        } else {
            raw.to_string()
        };
        Some(remote_path::resolve(&expanded, self.folder(side)?))
    }
}

fn selection_text(paths: &[String]) -> String {
    if paths.is_empty() {
        return "nothing".into();
    }
    let shown: Vec<&str> = paths.iter().take(20).map(String::as_str).collect();
    let more = if paths.len() > 20 { format!(" and {} more", paths.len() - 20) } else { String::new() };
    format!("{}{more}", shown.join(", "))
}

// MARK: - Prompt and tools

const SYSTEM_PROMPT: &str = "You are the command bar of stscp, a two-pane file manager. The local panel shows this computer; \
the remote panel shows a server connected over SSH. Turn the user's request into a plan of file operations.

How to work:
1. Check the real state first with list_directory and find_files. Never guess paths, names, sizes or dates: every source \
path in the plan must come from a tool result in this conversation.
2. Then call propose_plan once with the complete list of actions. Nothing runs until the user approves the plan in the \
app, so do not ask for confirmation yourself. The app also asks before overwriting existing files.
3. If the request is unclear, cannot be done with the available actions, or nothing matches, do not call propose_plan. \
Reply in one or two short sentences instead, for example that no matching files were found and where you looked.

Actions: download (server to this computer), upload (this computer to server), delete_remote (moves to the \
server trash; the user can undo it) and \
delete_local (moves to the Trash). Folders transfer with everything inside; use exclude to skip names such as \
node_modules or .git anywhere inside a transferred folder. Set move only when the user asks to move. There is no \
rename, no copy within one side and no way to run commands.

Interpreting requests:
- \"this folder\" or \"here\" means the selected folder of the active panel when exactly one folder is selected, \
otherwise the active panel's current folder. \"these files\" means the selection.
- Folder names may be localized. For example Polish \"Pobrane\" is Downloads, \"Pulpit\" or \"Biurko\" is Desktop, \
\"Dokumenty\" is Documents, \"Obrazy\" is Pictures. The context lists the real paths.
- Relative dates such as \"the last 3 days\" or \"older than a week\" count from the current date in the context; \
use modified_within_days and modified_older_than_days.
- When the user asks for files matching a condition, use one action per matching file. When they ask for a whole \
folder, use one action for the folder.
- Write the plan summary, and any reply, in the user's language.";

fn tools() -> Value {
    let side = json!({"type": "string", "enum": ["local", "remote"],
        "description": "local = this computer, remote = the connected server"});
    json!([
        {
            "name": "list_directory",
            "description": "List the entries of one folder (not recursive). Returns kind, size in bytes, modification time and full path of each entry.",
            "input_schema": {
                "type": "object",
                "properties": {"side": side, "path": {"type": "string", "description": "Absolute folder path, or ~ for the home folder"}},
                "required": ["side", "path"],
                "additionalProperties": false
            }
        },
        {
            "name": "find_files",
            "description": "Search a folder and its subfolders. Filters combine: name patterns (any may match), kind, size, modification age. Returns at most 300 matches with full paths.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "side": side,
                    "path": {"type": "string", "description": "Absolute folder to search in"},
                    "name_patterns": {"type": "array", "items": {"type": "string"}, "description": "Glob patterns for names, e.g. *.log, access.log*"},
                    "exclude_names": {"type": "array", "items": {"type": "string"}, "description": "Names (globs) of files or folders to skip entirely, e.g. .git, node_modules"},
                    "kind": {"type": "string", "enum": ["file", "directory", "any"], "description": "Default: any"},
                    "modified_within_days": {"type": "number", "description": "Only items modified less than this many days ago"},
                    "modified_older_than_days": {"type": "number", "description": "Only items modified more than this many days ago"},
                    "max_depth": {"type": "integer", "description": "1 = only the folder itself; default 5, at most 10"},
                    "larger_than_bytes": {"type": "number", "description": "Only files larger than this many bytes (1 MB = 1048576)"},
                    "smaller_than_bytes": {"type": "number", "description": "Only files smaller than this many bytes"}
                },
                "required": ["side", "path"],
                "additionalProperties": false
            }
        },
        {
            "name": "propose_plan",
            "description": "Show the final plan to the user for approval. Call once, after checking the state with the other tools. Nothing runs until the user approves it.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "summary": {"type": "string", "description": "One or two sentences, in the user's language, saying what the plan does"},
                    "actions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": {"type": "string", "enum": ["download", "upload", "delete_remote", "delete_local"]},
                                "path": {"type": "string", "description": "Absolute source path: on the server for download and delete_remote, on this computer for upload and delete_local"},
                                "destination": {"type": "string", "description": "download: absolute local folder to put the item in; upload: absolute server folder. Not used for deletes."},
                                "exclude": {"type": "array", "items": {"type": "string"}, "description": "Folder transfers only: names or globs to skip anywhere inside the folder"},
                                "move": {"type": "boolean", "description": "Remove the source after its copy is verified. Only when the user asked to move."}
                            },
                            "required": ["type", "path"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["summary", "actions"],
                "additionalProperties": false
            }
        }
    ])
}

// MARK: - Plans

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionKind {
    Download,
    Upload,
    DeleteRemote,
    DeleteLocal,
}

impl ActionKind {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "download" => Some(Self::Download),
            "upload" => Some(Self::Upload),
            "delete_remote" => Some(Self::DeleteRemote),
            "delete_local" => Some(Self::DeleteLocal),
            _ => None,
        }
    }

    pub fn source_side(self) -> Side {
        match self {
            Self::Download | Self::DeleteRemote => Side::Remote,
            Self::Upload | Self::DeleteLocal => Side::Local,
        }
    }

    pub fn is_transfer(self) -> bool {
        matches!(self, Self::Download | Self::Upload)
    }
}

/// One checked action of a plan. `problem` items cannot run and start unchecked.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanItem {
    pub kind: ActionKind,
    pub source: String,
    /// Transfers: the folder the item goes into, and the item's full path there.
    pub destination_folder: Option<String>,
    pub destination: Option<String>,
    pub is_directory: bool,
    pub size: Option<u64>,
    pub exclude: Vec<String>,
    pub is_move: bool,
    pub problem: Option<String>,
}

impl PlanItem {
    pub fn title(&self) -> String {
        let name = remote_path::name(&self.source);
        let what = if self.is_directory { format!("folder {name}") } else { name };
        match self.kind {
            ActionKind::Download | ActionKind::Upload => {
                let verb = match (self.kind, self.is_move) {
                    (ActionKind::Download, false) => "Download",
                    (ActionKind::Download, true) => "Move here",
                    (_, false) => "Upload",
                    (_, true) => "Move to server",
                };
                format!("{verb} {what}")
            }
            ActionKind::DeleteRemote => format!("Move {what} to the server trash"),
            ActionKind::DeleteLocal => format!("Move {what} to the Trash"),
        }
    }

    pub fn detail(&self) -> String {
        let mut parts = vec![self.source.clone()];
        if let Some(folder) = &self.destination_folder {
            parts.push(format!("→ {folder}"));
        }
        if let Some(size) = self.size {
            parts.push(format!("({})", gtk::glib::format_size(size)));
        }
        if !self.exclude.is_empty() {
            parts.push(format!("skipping {}", self.exclude.join(", ")));
        }
        parts.join("  ")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub summary: String,
    pub items: Vec<PlanItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Plan(Plan),
    /// Claude answered in words, e.g. nothing matched or the request was unclear.
    Message(String),
}

/// Everything the tools reported in this conversation, keyed by side and full path.
#[derive(Default)]
struct Observed(HashMap<(Side, String), Entry>);

impl Observed {
    fn record(&mut self, side: Side, entries: &[Entry]) {
        for entry in entries {
            self.0.insert((side, entry.path.clone()), entry.clone());
        }
    }

    fn get(&self, side: Side, path: &str) -> Option<&Entry> {
        self.0.get(&(side, path.to_string()))
    }
}

struct Proposed {
    kind: ActionKind,
    path: String,
    destination: Option<String>,
    exclude: Vec<String>,
    is_move: bool,
}

fn parse_plan(input: &Value) -> Result<(String, Vec<Proposed>), String> {
    let summary = input["summary"].as_str().unwrap_or_default().trim().to_string();
    let actions = input["actions"].as_array().ok_or("actions must be an array")?;
    if actions.len() > MAX_ACTIONS {
        return Err(format!("A plan may have at most {MAX_ACTIONS} actions; narrow the request."));
    }
    let mut proposed = Vec::new();
    for (index, action) in actions.iter().enumerate() {
        let kind = ActionKind::parse(&action["type"]).ok_or(format!("action {index}: unknown type"))?;
        let path = action["path"].as_str().ok_or(format!("action {index}: path is missing"))?.to_string();
        let destination = action["destination"].as_str().map(str::to_string);
        if kind.is_transfer() && destination.is_none() {
            return Err(format!("action {index}: a transfer needs a destination folder"));
        }
        let exclude = action["exclude"]
            .as_array()
            .map(|names| names.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).collect())
            .unwrap_or_default();
        let is_move = action["move"].as_bool().unwrap_or(false);
        proposed.push(Proposed { kind, path, destination, exclude, is_move });
    }
    Ok((summary, proposed))
}

fn valid_exclude(pattern: &str) -> bool {
    !pattern.is_empty() && !pattern.contains('/') && !pattern.chars().any(char::is_control)
}

/// A delete must never take a whole home folder, the root, or a folder that contains the home.
fn protected(path: &str, home: Option<&str>) -> bool {
    if path == "/" {
        return true;
    }
    home.is_some_and(|home| home == path || home.starts_with(&format!("{path}/")))
}

/// Checks a proposal against what the tools saw and the current state of both sides.
async fn validate(
    workspace: &Arc<dyn Workspace>,
    context: &AgentContext,
    observed: &Observed,
    summary: String,
    proposed: Vec<Proposed>,
) -> Plan {
    // Kinds of transfer sources and destination folders that the tools have not reported.
    let mut unknown: HashMap<Side, Vec<String>> = HashMap::new();
    let mut resolved = Vec::new();
    for action in proposed {
        let side = action.kind.source_side();
        let other = if side == Side::Local { Side::Remote } else { Side::Local };
        let source = context.resolve(side, &action.path);
        let folder = action.destination.as_deref().and_then(|d| context.resolve(other, d));
        if let Some(source) = &source {
            if action.kind.is_transfer() && observed.get(side, source).is_none() {
                unknown.entry(side).or_default().push(source.clone());
            }
        }
        if let Some(folder) = &folder {
            unknown.entry(other).or_default().push(folder.clone());
        }
        resolved.push((action, source, folder));
    }
    let mut kinds: HashMap<(Side, String), Option<bool>> = HashMap::new();
    let mut failures: HashMap<Side, String> = HashMap::new();
    for (side, mut paths) in unknown {
        paths.sort();
        paths.dedup();
        if side == Side::Remote && context.remote.is_none() {
            continue;
        }
        let (probe, query) = (workspace.clone(), paths.clone());
        match blocking(move || probe.kinds(side, &query)).await {
            Ok(answers) => {
                for (path, kind) in paths.into_iter().zip(answers) {
                    kinds.insert((side, path), kind);
                }
            }
            Err(error) => {
                failures.insert(side, error);
            }
        }
    }

    let transfer_sources: HashSet<(Side, String)> = resolved
        .iter()
        .filter(|(a, _, _)| a.kind.is_transfer())
        .filter_map(|(a, s, _)| s.clone().map(|s| (a.kind.source_side(), s)))
        .collect();
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for (action, source, folder) in resolved {
        let side = action.kind.source_side();
        let other = if side == Side::Local { Side::Remote } else { Side::Local };
        let mut item = PlanItem {
            kind: action.kind,
            source: source.clone().unwrap_or_else(|| action.path.clone()),
            destination_folder: folder.clone(),
            destination: None,
            is_directory: false,
            size: None,
            exclude: Vec::new(),
            is_move: action.is_move && action.kind.is_transfer(),
            problem: None,
        };
        if !seen.insert((action.kind, item.source.clone(), folder.clone())) {
            continue;
        }
        let needs_server = side == Side::Remote || action.kind.is_transfer();
        let Some(source) = source else {
            item.problem = Some("The path is not valid.".into());
            items.push(item);
            continue;
        };
        if needs_server && context.remote.is_none() {
            item.problem = Some("Not connected to a server.".into());
            items.push(item);
            continue;
        }
        if context.excluded(side, &source) {
            item.problem = Some("On the AI exclusion list in Settings; the command bar does not act on it.".into());
            item.source = source;
            items.push(item);
            continue;
        }
        let known = observed.get(side, &source).map(|e| (e.is_directory, e.size));
        let kind = known.map(|(dir, _)| Some(dir)).or_else(|| kinds.get(&(side, source.clone())).copied());
        match action.kind {
            ActionKind::DeleteRemote | ActionKind::DeleteLocal => {
                if protected(&source, context.home(side)) {
                    item.problem = Some("stscp does not delete the root or a home folder.".into());
                } else if let Some((is_directory, size)) = known {
                    item.is_directory = is_directory;
                    item.size = size;
                    if transfer_sources.contains(&(side, source.clone())) {
                        item.problem = Some("This item is also transferred; use a move instead of deleting it.".into());
                    }
                } else {
                    item.problem = Some("Not seen in a listing or search in this session.".into());
                }
            }
            ActionKind::Download | ActionKind::Upload => {
                item.size = known.and_then(|(_, size)| size);
                match kind {
                    Some(Some(is_directory)) => item.is_directory = is_directory,
                    Some(None) => item.problem = Some(format!("Does not exist {}.", side.place())),
                    None => {
                        item.problem = Some(
                            failures.get(&side).cloned().unwrap_or_else(|| "Cannot check this item.".into()),
                        )
                    }
                }
                if !item.is_directory {
                    item.size = item.size.or(known.and_then(|(_, s)| s));
                }
                if item.is_directory {
                    item.exclude = action.exclude.into_iter().filter(|p| valid_exclude(p)).collect();
                }
                if item.is_move && !item.exclude.is_empty() && item.problem.is_none() {
                    item.problem = Some("A folder cannot be moved while skipping items inside it.".into());
                }
                match &folder {
                    None => {
                        item.problem.get_or_insert_with(|| "The destination folder is not valid.".into());
                    }
                    Some(folder) => {
                        if kinds.get(&(other, folder.clone())) == Some(&Some(false)) {
                            item.problem.get_or_insert_with(|| format!("The destination {folder} is a file."));
                        }
                        item.destination = Some(remote_path::join(folder, &remote_path::name(&source)));
                    }
                }
            }
        }
        item.source = source;
        items.push(item);
    }
    Plan { summary, items }
}

// MARK: - Tool execution

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

fn find_query(input: &Value, path: String) -> FindQuery {
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    };
    let mut query = FindQuery::new(&path);
    query.name_patterns = strings(&input["name_patterns"]);
    query.exclude_names = strings(&input["exclude_names"]);
    query.kind = match input["kind"].as_str() {
        Some("file") => FindKind::File,
        Some("directory") => FindKind::Directory,
        _ => FindKind::Any,
    };
    query.modified_within_minutes = number(&input["modified_within_days"]).map(|d| (d * 1440.0).ceil() as u64);
    query.modified_older_than_minutes = number(&input["modified_older_than_days"]).map(|d| (d * 1440.0).floor() as u64);
    query.max_depth = input["max_depth"].as_u64().map(|d| d.clamp(1, 10) as u32).unwrap_or(5);
    query.larger_than_bytes = number(&input["larger_than_bytes"]).map(|n| n as u64);
    query.smaller_than_bytes = number(&input["smaller_than_bytes"]).map(|n| n as u64);
    query
}

fn format_entries(heading: String, entries: &[Entry], truncated: bool, limit: usize) -> String {
    let mut lines = vec![heading, "kind\tsize_bytes\tmodified\tpath".to_string()];
    for entry in entries {
        let kind = if entry.is_directory { "dir" } else { "file" };
        let size = entry.size.map(|s| s.to_string()).unwrap_or_else(|| "-".into());
        lines.push(format!("{kind}\t{size}\t{}\t{}", entry.modified, entry.path));
    }
    if truncated {
        lines.push(format!("(stopped after {limit} entries; narrow the search to see the rest)"));
    }
    lines.join("\n")
}

/// Drops excluded entries (they are never recorded as seen either) and returns how many.
fn hide_excluded(context: &AgentContext, side: Side, entries: &mut Vec<Entry>) -> usize {
    let before = entries.len();
    entries.retain(|e| !context.excluded(side, &e.path));
    before - entries.len()
}

fn with_hidden_note(text: String, hidden: usize) -> String {
    if hidden == 0 {
        text
    } else {
        format!("{text}\n({hidden} more hidden by the user's AI exclusion list; do not guess them)")
    }
}

/// Runs one read-only tool; `Err` becomes an error result Claude can react to.
async fn run_tool(
    name: &str,
    input: &Value,
    workspace: &Arc<dyn Workspace>,
    context: &AgentContext,
    observed: &mut Observed,
    progress: &dyn Fn(String),
) -> Result<String, String> {
    let side = Side::parse(&input["side"]).ok_or("side must be \"local\" or \"remote\"")?;
    if side == Side::Remote && context.remote.is_none() {
        return Err("Not connected to a server.".into());
    }
    let path = input["path"].as_str().and_then(|p| context.resolve(side, p)).ok_or("path is not valid")?;
    if context.excluded(side, &path) {
        return Err("This path is on the user's AI exclusion list; stscp does not show it to the assistant.".into());
    }
    let workspace = workspace.clone();
    match name {
        "list_directory" => {
            progress(format!("Listing {path} {}…", side.place()));
            let folder = path.clone();
            let mut entries = blocking(move || workspace.list(side, &folder)).await?;
            let hidden = hide_excluded(context, side, &mut entries);
            let truncated = entries.len() > LIST_LIMIT;
            entries.truncate(LIST_LIMIT);
            observed.record(side, &entries);
            let heading = format!("Folder {path} {}: {} entries", side.place(), entries.len());
            Ok(with_hidden_note(format_entries(heading, &entries, truncated, LIST_LIMIT), hidden))
        }
        "find_files" => {
            progress(format!("Searching {path} {}…", side.place()));
            let query = find_query(input, path.clone());
            let (mut entries, truncated) = blocking(move || workspace.find(side, &query, FIND_LIMIT)).await?;
            let hidden = hide_excluded(context, side, &mut entries);
            observed.record(side, &entries);
            let heading = format!("Search in {path} {}: {} matches", side.place(), entries.len());
            Ok(with_hidden_note(format_entries(heading, &entries, truncated, FIND_LIMIT), hidden))
        }
        _ => Err(format!("Unknown tool {name}.")),
    }
}

/// Asks the model to plan `request`. `progress` receives short status lines; setting
/// `cancelled` stops at the next step.
pub async fn plan(
    model: Arc<dyn Model>,
    workspace: Arc<dyn Workspace>,
    context: AgentContext,
    request: &str,
    progress: impl Fn(String),
    cancelled: &Cell<bool>,
) -> Result<Outcome, String> {
    let name = model.name();
    let mut messages = vec![model.user_message(&format!("{}\n\nRequest: {}", context.describe(), request.trim()))];
    let tools = tools();
    let mut observed = Observed::default();
    let mut corrected = false;
    for _ in 0..MAX_TURNS {
        progress(format!("Asking {name}…"));
        let (api, history, tool_list) = (model.clone(), messages.clone(), tools.clone());
        let turn = blocking(move || api.chat(SYSTEM_PROMPT, &tool_list, &history, "medium")).await?;
        if cancelled.get() {
            return Err("Cancelled.".into());
        }
        if turn.stop == Stop::Refusal {
            return Err(format!("{name} declined this request."));
        }
        // Passed back unchanged, thinking blocks included.
        messages.push(turn.message.clone());
        if turn.calls.is_empty() {
            if turn.stop == Stop::MaxTokens {
                return Err(format!("{name}'s answer was cut off. Try a shorter or more specific request."));
            }
            return Ok(Outcome::Message(if turn.text.is_empty() {
                format!("{name} did not propose any actions.")
            } else {
                turn.text
            }));
        }
        let mut results: Vec<(ToolCall, Result<String, String>)> = Vec::new();
        let mut accepted = None;
        for call in turn.calls {
            let outcome = if call.name == "propose_plan" {
                progress("Checking the plan…".into());
                match parse_plan(&call.input) {
                    Err(error) => Err(error),
                    Ok((summary, proposed)) => {
                        let plan = validate(&workspace, &context, &observed, summary, proposed).await;
                        let problems: Vec<String> = plan
                            .items
                            .iter()
                            .filter_map(|i| i.problem.as_ref().map(|p| format!("{}: {p}", i.source)))
                            .collect();
                        // One chance to fix invented or unchecked paths before the user sees them.
                        if problems.is_empty() || corrected {
                            accepted = Some(plan);
                            Ok("Shown to the user.".into())
                        } else {
                            corrected = true;
                            Err(format!(
                                "Some actions cannot run. Check these paths with the tools and propose the plan again, \
                                 leaving out what cannot be done:\n{}",
                                problems.join("\n")
                            ))
                        }
                    }
                }
            } else {
                run_tool(&call.name, &call.input, &workspace, &context, &mut observed, &progress).await
            };
            if cancelled.get() {
                return Err("Cancelled.".into());
            }
            results.push((call, outcome));
        }
        if let Some(plan) = accepted {
            return Ok(Outcome::Plan(plan));
        }
        messages.extend(model.tool_results(&results));
    }
    Err(format!("{name} needed too many steps. Try a more specific request."))
}

// MARK: - The real workspace

/// Local files through `std::fs`, the server through the panel's SSH session.
pub struct LiveWorkspace {
    pub session: Option<Arc<SshSession>>,
}

impl LiveWorkspace {
    fn session(&self) -> Result<&Arc<SshSession>, String> {
        self.session.as_ref().filter(|s| s.is_connected()).ok_or_else(|| "Not connected to a server.".to_string())
    }
}

impl Workspace for LiveWorkspace {
    fn list(&self, side: Side, path: &str) -> Result<Vec<Entry>, String> {
        match side {
            Side::Local => local_list(Path::new(path)),
            Side::Remote => Ok(self
                .session()?
                .list_directory(path)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|e| Entry {
                    path: remote_path::join(path, &e.name),
                    is_directory: e.is_directory,
                    size: (!e.is_directory).then_some(e.size),
                    modified: e.modified_raw,
                })
                .collect()),
        }
    }

    fn find(&self, side: Side, query: &FindQuery, limit: usize) -> Result<(Vec<Entry>, bool), String> {
        match side {
            Side::Local => local_find(query, limit, SystemTime::now()),
            Side::Remote => {
                let (entries, truncated) = self.session()?.find(query, limit).map_err(|e| e.to_string())?;
                let entries = entries
                    .into_iter()
                    .map(|e| Entry {
                        path: e.name,
                        is_directory: e.is_directory,
                        size: (!e.is_directory).then_some(e.size),
                        modified: e.modified_raw,
                    })
                    .collect();
                Ok((entries, truncated))
            }
        }
    }

    fn kinds(&self, side: Side, paths: &[String]) -> Result<Vec<Option<bool>>, String> {
        match side {
            Side::Local => Ok(paths.iter().map(|p| std::fs::metadata(p).ok().map(|m| m.is_dir())).collect()),
            Side::Remote => Ok(self
                .session()?
                .item_kinds(paths)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|k| match k {
                    ItemKind::Missing => None,
                    ItemKind::Directory => Some(true),
                    ItemKind::File => Some(false),
                })
                .collect()),
        }
    }
}

fn format_time(time: Option<SystemTime>) -> String {
    let Some(secs) = time.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64)
    else {
        return "-".into();
    };
    gtk::glib::DateTime::from_unix_local(secs)
        .ok()
        .and_then(|d| d.format("%Y-%m-%d %H:%M").ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "-".into())
}

fn local_entry(path: &Path) -> Option<Entry> {
    let meta = std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path)).ok()?;
    Some(Entry {
        path: path.to_string_lossy().into_owned(),
        is_directory: meta.is_dir(),
        size: (!meta.is_dir()).then_some(meta.len()),
        modified: format_time(meta.modified().ok()),
    })
}

fn sorted_children(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(folder)?.flatten().map(|e| e.path()).collect();
    children.sort();
    Ok(children)
}

fn local_list(folder: &Path) -> Result<Vec<Entry>, String> {
    let children = sorted_children(folder).map_err(|e| format!("Cannot list {}: {e}", folder.display()))?;
    Ok(children.iter().filter_map(|p| local_entry(p)).collect())
}

/// The local twin of `SshSession::find`. Links to folders are reported but not followed.
pub fn local_find(query: &FindQuery, limit: usize, now: SystemTime) -> Result<(Vec<Entry>, bool), String> {
    let root = Path::new(&query.path);
    if !root.is_dir() {
        return Err(format!("No such folder: {}", query.path));
    }
    let age_minutes = |path: &Path| -> Option<u64> {
        let modified = std::fs::symlink_metadata(path).ok()?.modified().ok()?;
        Some(now.duration_since(modified).unwrap_or(Duration::ZERO).as_secs() / 60)
    };
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 1u32)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(children) = sorted_children(&folder) else { continue };
        for child in children.into_iter().rev() {
            let name = child.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if query.exclude_names.iter().any(|p| glob_match(p, &name)) {
                continue;
            }
            let Some(entry) = local_entry(&child) else { continue };
            let is_link = std::fs::symlink_metadata(&child).map(|m| m.file_type().is_symlink()).unwrap_or(false);
            if entry.is_directory && !is_link && depth < query.max_depth.max(1) {
                stack.push((child.clone(), depth + 1));
            }
            let sized = query.larger_than_bytes.is_some() || query.smaller_than_bytes.is_some();
            let kind_ok = match (query.kind, sized) {
                (FindKind::File, _) | (_, true) => !entry.is_directory,
                (FindKind::Directory, false) => entry.is_directory,
                (FindKind::Any, false) => true,
            };
            let size = entry.size.unwrap_or(0);
            let size_ok = query.larger_than_bytes.map_or(true, |n| size > n)
                && query.smaller_than_bytes.map_or(true, |n| size < n);
            let name_ok = query.name_patterns.is_empty() || query.name_patterns.iter().any(|p| glob_match(p, &name));
            let age = age_minutes(&child);
            let within_ok = query.modified_within_minutes.map_or(true, |m| age.is_some_and(|a| a < m));
            let older_ok = query.modified_older_than_minutes.map_or(true, |m| age.is_some_and(|a| a > m));
            if kind_ok && size_ok && name_ok && within_ok && older_ok {
                if found.len() == limit {
                    return Ok((found, true));
                }
                found.push(entry);
            }
        }
    }
    Ok((found, false))
}

/// Shell-style globbing of one name: `*`, `?` and `[...]` (with `!` or `^` negation and ranges).
pub fn glob_match(pattern: &str, name: &str) -> bool {
    fn class(pattern: &[char], c: char) -> Option<(bool, usize)> {
        let mut i = 1;
        let negate = matches!(pattern.get(i), Some('!') | Some('^'));
        if negate {
            i += 1;
        }
        let mut matched = false;
        let mut first = true;
        while i < pattern.len() {
            if pattern[i] == ']' && !first {
                return Some((matched != negate, i + 1));
            }
            first = false;
            if i + 2 < pattern.len() && pattern[i + 1] == '-' && pattern[i + 2] != ']' {
                matched |= pattern[i] <= c && c <= pattern[i + 2];
                i += 3;
            } else {
                matched |= pattern[i] == c;
                i += 1;
            }
        }
        None
    }
    fn matches(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|skip| matches(&p[1..], &n[skip..])),
            Some('?') => !n.is_empty() && matches(&p[1..], &n[1..]),
            Some('[') => match (n.first(), class(p, *n.first().unwrap_or(&'\0'))) {
                (Some(_), Some((true, used))) => matches(&p[used..], &n[1..]),
                (Some(_), Some((false, _))) => false,
                (_, None) => n.first() == Some(&'[') && matches(&p[1..], &n[1..]),
                (None, _) => false,
            },
            Some(c) => n.first() == Some(c) && matches(&p[1..], &n[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    matches(&p, &n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::run_local;
    use std::sync::Mutex;

    #[test]
    fn globs_match_like_the_shell() {
        assert!(glob_match("*.log", "access.log"));
        assert!(glob_match("access.log*", "access.log.2.gz"));
        assert!(!glob_match("*.log", "access.log.1"));
        assert!(glob_match("file?.txt", "file1.txt"));
        assert!(glob_match("[ab]*", "beta"));
        assert!(!glob_match("[!ab]*", "beta"));
        assert!(glob_match("v[0-9]", "v7"));
        assert!(glob_match("node_modules", "node_modules"));
        assert!(!glob_match("node_modules", "node_modules2"));
    }

    #[test]
    fn local_find_filters_by_name_age_kind_and_exclusions() {
        let root = std::env::temp_dir().join(format!("stscp-find-{}", crate::site::new_id()));
        for dir in ["src", "node_modules/pkg", ".git"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["a.tmp", "src/b.tmp", "src/keep.rs", "node_modules/pkg/c.tmp", ".git/d.tmp"] {
            std::fs::write(root.join(file), b"x").unwrap();
        }
        let mut query = FindQuery::new(&root.to_string_lossy());
        query.name_patterns = vec!["*.tmp".into()];
        query.exclude_names = vec!["node_modules".into(), ".git".into()];
        query.kind = FindKind::File;
        let names = |entries: &[Entry]| -> Vec<String> {
            let mut names: Vec<String> =
                entries.iter().map(|e| e.path.strip_prefix(&query.path).unwrap().to_string()).collect();
            names.sort();
            names
        };
        let (found, truncated) = local_find(&query, 10, SystemTime::now()).unwrap();
        assert_eq!(names(&found), ["/a.tmp", "/src/b.tmp"]);
        assert!(!truncated);
        assert_eq!(found[0].size, Some(1));

        query.max_depth = 1;
        assert_eq!(names(&local_find(&query, 10, SystemTime::now()).unwrap().0), ["/a.tmp"]);
        query.max_depth = 5;
        query.modified_older_than_minutes = Some(7 * 1440);
        assert!(local_find(&query, 10, SystemTime::now()).unwrap().0.is_empty());
        let next_month = SystemTime::now() + Duration::from_secs(30 * 86_400);
        assert_eq!(local_find(&query, 10, next_month).unwrap().0.len(), 2);
        assert!(local_find(&query, 1, next_month).unwrap().1);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(local_find(&query, 10, SystemTime::now()).is_err());
    }

    /// A scripted workspace: listing `/srv/logs` shows three logs; kinds come from `known`.
    struct FakeWorkspace {
        calls: Mutex<Vec<String>>,
    }

    impl Workspace for FakeWorkspace {
        fn list(&self, side: Side, path: &str) -> Result<Vec<Entry>, String> {
            self.calls.lock().unwrap().push(format!("list {side:?} {path}"));
            let entry = |name: &str, dir: bool| Entry {
                path: format!("{path}/{name}"),
                is_directory: dir,
                size: (!dir).then_some(10),
                modified: "Nov 21 10:00".into(),
            };
            Ok(vec![entry("access.log", false), entry("error.log", false), entry("old", true)])
        }

        fn find(&self, side: Side, query: &FindQuery, _limit: usize) -> Result<(Vec<Entry>, bool), String> {
            self.calls.lock().unwrap().push(format!("find {side:?} {} {:?}", query.path, query.modified_within_minutes));
            Ok((Vec::new(), false))
        }

        fn kinds(&self, side: Side, paths: &[String]) -> Result<Vec<Option<bool>>, String> {
            self.calls.lock().unwrap().push(format!("kinds {side:?} {}", paths.join(",")));
            Ok(paths.iter().map(|p| if p.ends_with("Downloads") || p == "/srv" { Some(true) } else { None }).collect())
        }
    }

    fn context() -> AgentContext {
        AgentContext {
            now: "2026-11-22 13:40 (UTC+01:00)".into(),
            language: "pl_PL".into(),
            local_home: "/home/me".into(),
            local_places: vec![("Downloads".into(), "/home/me/Downloads".into())],
            local_folder: "/home/me/project".into(),
            local_selection: vec![],
            remote: Some(RemoteContext {
                site: "tester@srv:22".into(),
                home: "/home/tester".into(),
                folder: "/srv/logs".into(),
                selection: vec![],
            }),
            active: Side::Remote,
            exclusions: AiExclusions::new(&crate::ai_exclusions::default_patterns()),
        }
    }

    fn tool_use(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "tool_use", "id": id, "name": name, "input": input})
    }

    /// Answers each request with the next scripted assistant content and records the requests.
    fn scripted(turns: Vec<Value>) -> (Arc<dyn Model>, Arc<Mutex<Vec<Value>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let turns = Arc::new(Mutex::new(turns));
        let client = {
            let requests = requests.clone();
            crate::claude::Client::with_transport(Arc::new(move |_, body| {
                requests.lock().unwrap().push(serde_json::from_slice(body).unwrap());
                let content = turns.lock().unwrap().remove(0);
                let stop = if content.as_array().unwrap().iter().any(|b| b["type"] == "tool_use") { "tool_use" } else { "end_turn" };
                Ok((200, json!({"content": content, "stop_reason": stop}).to_string().into_bytes()))
            }))
        };
        (Arc::new(crate::llm::ClaudeModel { client }), requests)
    }

    #[test]
    fn plans_after_looking_and_rejects_invented_deletes_once() {
        let plan_input = json!({
            "summary": "Pobiorę 2 logi.",
            "actions": [
                {"type": "download", "path": "/srv/logs/access.log", "destination": "~/Downloads"},
                {"type": "download", "path": "error.log", "destination": "/home/me/Downloads"},
                {"type": "delete_remote", "path": "/srv/logs/invented.log"},
                {"type": "delete_remote", "path": "/srv/logs/old"},
                {"type": "delete_remote", "path": "/srv/logs/access.log"}
            ]
        });
        let (client, requests) = scripted(vec![
            json!([{"type": "thinking", "thinking": "", "signature": "sig"},
                   tool_use("t1", "list_directory", json!({"side": "remote", "path": "."}))]),
            json!([tool_use("t2", "propose_plan", plan_input.clone())]),
            json!([tool_use("t3", "propose_plan", plan_input)]),
        ]);
        let workspace: Arc<dyn Workspace> = Arc::new(FakeWorkspace { calls: Mutex::new(Vec::new()) });
        let steps = std::cell::RefCell::new(Vec::new());
        let outcome = run_local(plan(client, workspace, context(), "ściągnij logi do Pobrane", |s| steps.borrow_mut().push(s), &Cell::new(false)))
            .unwrap();
        let Outcome::Plan(plan) = outcome else { panic!("expected a plan") };
        assert_eq!(plan.summary, "Pobiorę 2 logi.");
        let items: Vec<(&str, Option<&str>, bool)> =
            plan.items.iter().map(|i| (i.source.as_str(), i.destination.as_deref(), i.problem.is_none())).collect();
        assert_eq!(
            items,
            [
                ("/srv/logs/access.log", Some("/home/me/Downloads/access.log"), true),
                ("/srv/logs/error.log", Some("/home/me/Downloads/error.log"), true),
                ("/srv/logs/invented.log", None, false),
                ("/srv/logs/old", None, true),
                ("/srv/logs/access.log", None, false),
            ]
        );
        assert!(plan.items[3].is_directory);
        assert!(steps.borrow().iter().any(|s| s.contains("Listing /srv/logs on the server")));

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0]["messages"][0]["content"].as_str().unwrap().contains("Request: ściągnij logi do Pobrane"));
        // The assistant turn goes back unchanged, and the first proposal is bounced with the reasons.
        assert_eq!(requests[1]["messages"][1]["content"][0]["signature"], "sig");
        assert!(requests[1]["messages"][2]["content"][0]["content"].as_str().unwrap().contains("\t/srv/logs/access.log"));
        let bounce = &requests[2]["messages"][4]["content"][0];
        assert_eq!(bounce["is_error"], true);
        assert!(bounce["content"].as_str().unwrap().contains("/srv/logs/invented.log: Not seen"));
    }

    #[test]
    fn excluded_items_never_reach_the_model_and_are_not_acted_on() {
        let mut context = context();
        context.exclusions = AiExclusions::new(&["error.log".to_string(), "~/.ssh".to_string()]);
        context.remote.as_mut().unwrap().selection = vec!["/srv/logs/error.log".into(), "/srv/logs/access.log".into()];
        let guessed = json!({"summary": "x", "actions": [
            {"type": "download", "path": "/srv/logs/error.log", "destination": "~/Downloads"}
        ]});
        let (client, requests) = scripted(vec![
            json!([tool_use("t1", "list_directory", json!({"side": "remote", "path": "."})),
                   tool_use("t2", "list_directory", json!({"side": "remote", "path": "~/.ssh"}))]),
            json!([tool_use("t3", "propose_plan", guessed.clone())]),
            json!([tool_use("t4", "propose_plan", guessed)]),
        ]);
        let fake = Arc::new(FakeWorkspace { calls: Mutex::new(Vec::new()) });
        let workspace: Arc<dyn Workspace> = fake.clone();
        let outcome = run_local(plan(client, workspace, context, "x", |_| {}, &Cell::new(false))).unwrap();
        let Outcome::Plan(plan) = outcome else { panic!("expected a plan") };
        assert!(plan.items[0].problem.as_deref().unwrap().contains("exclusion list"));
        // `~/.ssh` was never listed.
        assert!(!fake.calls.lock().unwrap().iter().any(|c| c.contains(".ssh")));

        let requests = requests.lock().unwrap();
        let first = requests[0]["messages"][0]["content"].as_str().unwrap();
        assert!(!first.contains("error.log"));
        assert!(first.contains("/srv/logs/access.log (and 1 hidden by the user's AI exclusion list)"));
        let results = &requests[1]["messages"][2]["content"];
        let listing = results[0]["content"].as_str().unwrap();
        assert!(listing.contains("access.log") && !listing.contains("error.log"));
        assert!(listing.contains("1 more hidden"));
        assert_eq!(results[1]["is_error"], true);
        assert!(results[1]["content"].as_str().unwrap().contains("exclusion list"));
    }

    #[test]
    fn text_answers_and_offline_sides() {
        let (client, _) = scripted(vec![json!([{"type": "text", "text": "Nie znalazłem plików .tmp."}])]);
        let fake = Arc::new(FakeWorkspace { calls: Mutex::new(Vec::new()) });
        let workspace: Arc<dyn Workspace> = fake.clone();
        let outcome = run_local(plan(client, workspace.clone(), context(), "usuń .tmp", |_| {}, &Cell::new(false))).unwrap();
        assert_eq!(outcome, Outcome::Message("Nie znalazłem plików .tmp.".into()));

        let mut offline = context();
        offline.remote = None;
        let (client, requests) = scripted(vec![
            json!([tool_use("t1", "find_files", json!({"side": "remote", "path": "/var/log", "modified_within_days": 3}))]),
            json!([tool_use("t2", "find_files", json!({"side": "local", "path": "~", "modified_within_days": 3}))]),
            json!([{"type": "text", "text": "Brak połączenia."}]),
        ]);
        run_local(plan(client, workspace.clone(), offline, "x", |_| {}, &Cell::new(false))).unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(requests[1]["messages"][2]["content"][0]["content"], "Not connected to a server.");
        assert!(requests[0]["messages"][0]["content"].as_str().unwrap().contains("Server: not connected"));
        let calls = fake.calls.lock().unwrap().clone();
        assert!(calls.contains(&"find Local /home/me Some(4320)".to_string()));
        assert!(!calls.iter().any(|c| c.contains("Remote")));
    }

    #[test]
    fn deletes_of_home_or_root_are_refused() {
        assert!(protected("/", None));
        assert!(protected("/home/me", Some("/home/me")));
        assert!(protected("/home", Some("/home/me")));
        assert!(!protected("/home/me/tmp", Some("/home/me")));
        assert!(!protected("/home/mex", Some("/home/me")));
    }
}
