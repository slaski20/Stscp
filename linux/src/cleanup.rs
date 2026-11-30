// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Cleanup plans for a server folder (port of `Cleanup.swift`), shared by "What takes space?"
//! (`disk_usage`) and "Duplicates and junk" (`duplicates`). Stscp finds the candidates itself
//! with fixed, read-only commands; the model only explains them and picks from that list
//! through one tool. Every proposed path is checked against the candidates, a group of
//! identical files always keeps one copy, and nothing happens before the user approves the
//! plan; approved items go to the server trash, so Undo brings them back.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::llm::{self, Model, ToolAnswer};
use crate::smart_search::format_local_time;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Large,
    Log,
    Dump,
    Cache,
    Temporary,
    Duplicate,
    EmptyFolder,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Large => "large file",
            Self::Log => "log",
            Self::Dump => "crash or memory dump",
            Self::Cache => "cache",
            Self::Temporary => "temporary or backup file",
            Self::Duplicate => "duplicate",
            Self::EmptyFolder => "empty folder",
        }
    }
}

/// An item Stscp found that the model may propose.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// Absolute path on the server.
    pub path: String,
    pub is_directory: bool,
    pub size: u64,
    /// Seconds since 1970; 0 when unknown.
    pub modified: i64,
    pub category: Category,
    /// Identical files share a group; one of them must stay.
    pub group: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanItem {
    pub candidate: Candidate,
    pub reason: String,
}

/// A checked plan, shown with a checkbox per item.
#[derive(Clone, Debug, PartialEq)]
pub struct CleanupPlan {
    /// The model's explanation, in the user's language.
    pub summary: String,
    pub items: Vec<PlanItem>,
}

impl CleanupPlan {
    #[cfg(test)]
    pub fn total(&self) -> u64 {
        self.items.iter().map(|i| i.candidate.size).sum()
    }
}

/// Which scan the plan is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Space,
    Duplicates,
}

/// Binary units, e.g. `1.5 GB`, for the model and the plan.
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} bytes") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// Splits script output into `#name` sections of lines.
pub fn sections(output: &str) -> HashMap<String, Vec<&str>> {
    let mut result: HashMap<String, Vec<&str>> = HashMap::new();
    let mut current = String::new();
    for line in output.split('\n') {
        if let Some(name) = line.strip_prefix('#').filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_lowercase())) {
            current = name.to_string();
            result.entry(current.clone()).or_default();
        } else if !line.is_empty() && !current.is_empty() {
            result.entry(current.clone()).or_default().push(line);
        }
    }
    result
}

/// `<size> <mtime> <relative path>` (GNU `-printf '%s %T@ %P'` or BSD `stat -f '%z %m %N'`).
pub fn record(line: &str) -> Option<(u64, i64, String)> {
    let mut parts = line.splitn(3, ' ');
    let size = parts.next()?.parse().ok()?;
    let modified = parts.next()?.split('.').next()?.parse().ok()?;
    let path = parts.next()?;
    let path = path.strip_prefix("./").unwrap_or(path);
    (!path.is_empty() && path != ".").then(|| (size, modified, path.to_string()))
}

/// One line per candidate for the model: path, size, date, kind (and copy group).
pub fn describe_candidates(candidates: &[Candidate], utc_offset_minutes: i32) -> String {
    candidates
        .iter()
        .map(|c| {
            let date = if c.modified > 0 { format_local_time(c.modified, utc_offset_minutes)[..10].to_string() } else { "?".into() };
            let size = if c.category == Category::EmptyFolder { "empty".to_string() } else { human(c.size) };
            match c.group {
                Some(group) => format!("{}\t{size}\t{date}\t{}\tgroup {}", c.path, c.category.label(), group + 1),
                None => format!("{}\t{size}\t{date}\t{}", c.path, c.category.label()),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool() -> Value {
    json!([{
        "name": "propose_cleanup",
        "description": "Explain the findings and propose items to delete. Stscp shows the plan to the user, who chooses what is actually moved to the server trash.",
        "input_schema": {
            "type": "object",
            "properties": {
                "summary": {"type": "string", "description": "Plain-words explanation in the user's language, at most 150 words"},
                "items": {
                    "type": "array",
                    "description": "Items to delete; exact paths from the candidate list only. May be empty",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "reason": {"type": "string", "description": "Short reason in the user's language"}
                        },
                        "required": ["path", "reason"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["summary", "items"],
            "additionalProperties": false
        }
    }])
}

fn system_prompt(mode: Mode) -> &'static str {
    match mode {
        Mode::Space => "You help a user of Stscp, a file transfer app, see what takes disk space on an SSH server and \
free some of it. You get the disk, the largest folders and a list of cleanup candidates that Stscp found itself with \
fixed commands. Call propose_cleanup once. In summary, explain in plain words what takes the space and what is worth \
doing (the largest folders, whether the disk is nearly full); if Stscp's server trash (.stscp-trash) is large, say that \
Empty Server Trash frees it. In items, propose only paths from the candidate list, exactly as written: rotated or \
compressed old logs, crash and memory dumps, caches, temporary files and old backups or large files that are clearly \
leftovers. Never propose databases, application code, the current log of a running service, or anything that may be \
the only copy of the user's data or that you are unsure about. Fewer good items are better than many. Items may be \
empty. Never write shell commands.",
        Mode::Duplicates => "You help a user of Stscp, a file transfer app, clean up a folder on an SSH server. Stscp \
found, with fixed commands, groups of identical files (same SHA-256 and size), empty folders and temporary files. Call \
propose_cleanup once. In summary, say in plain words what was found and how much space the duplicates waste. In items, \
propose only paths from the lists, exactly as written. In each group of identical files keep the copy in the most \
sensible place (the original location rather than a backup, download, copy or old folder; when unclear, the oldest) and \
propose the others; never propose every copy of a group. Leave groups alone when the copies are needed where they are \
(e.g. the same file inside different projects or installed packages). Propose empty folders only when they look left \
over, not ones programs use (log, run, tmp, cache, mail, spool, .ssh). Propose temporary files such as editor backups. \
Items may be empty. Never write shell commands.",
    }
}

/// Checks the tool input against the candidates. `Err` goes back to the model.
pub fn check_plan(input: &Value, candidates: &[Candidate]) -> Result<CleanupPlan, String> {
    let summary = input["summary"].as_str().unwrap_or_default().trim().to_string();
    let by_path: HashMap<&str, &Candidate> = candidates.iter().map(|c| (c.path.as_str(), c)).collect();
    let mut items: Vec<PlanItem> = Vec::new();
    let mut seen = HashSet::new();
    let mut unknown = Vec::new();
    for item in input["items"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let path = item["path"].as_str().unwrap_or_default().trim();
        let Some(candidate) = by_path.get(path) else {
            unknown.push(path.to_string());
            continue;
        };
        if seen.insert(path.to_string()) {
            let reason = item["reason"].as_str().unwrap_or_default().trim().to_string();
            items.push(PlanItem { candidate: (*candidate).clone(), reason });
        }
    }
    if !unknown.is_empty() {
        return Err(format!(
            "These paths are not in the candidate list: {}. Use only listed paths, exactly as written.",
            unknown.join(", ")
        ));
    }
    let mut chosen: HashMap<usize, usize> = HashMap::new();
    for group in items.iter().filter_map(|i| i.candidate.group) {
        *chosen.entry(group).or_default() += 1;
    }
    for (group, count) in chosen {
        let size = candidates.iter().filter(|c| c.group == Some(group)).count();
        if count >= size {
            return Err(format!("Group {} would lose every copy; keep at least one.", group + 1));
        }
    }
    // Items inside a proposed folder go with it.
    let folders: Vec<String> = items.iter().filter(|i| i.candidate.is_directory).map(|i| format!("{}/", i.candidate.path)).collect();
    items.retain(|i| !folders.iter().any(|f| i.candidate.path.starts_with(f.as_str())));
    Ok(CleanupPlan { summary, items })
}

/// Sends the report (built by the scan, exclusions already applied) and asks for a plan.
/// Blocks; run it through `background::blocking`.
pub fn propose(
    model: &dyn Model,
    mode: Mode,
    report: &str,
    candidates: &[Candidate],
    question: &str,
    language: &str,
) -> Result<ToolAnswer<CleanupPlan>, String> {
    let mut prompt = report.to_string();
    let question = question.trim();
    if !question.is_empty() {
        prompt.push_str(&format!("\n\nThe user's question: {question}"));
    }
    prompt.push_str(&format!("\n\nReply in the user's language (locale {language})."));
    llm::call_tool(model, system_prompt(mode), &tool(), &prompt, "medium", |input| check_plan(input, candidates))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(path: &str, category: Category, group: Option<usize>) -> Candidate {
        Candidate { path: path.into(), is_directory: false, size: 2048, modified: 0, category, group }
    }

    #[test]
    fn plans_use_only_candidates_and_keep_one_copy() {
        let candidates = vec![
            candidate("/srv/a.txt", Category::Duplicate, Some(0)),
            candidate("/srv/copy/a.txt", Category::Duplicate, Some(0)),
            Candidate { is_directory: true, ..candidate("/srv/.cache", Category::Cache, None) },
            candidate("/srv/.cache/x.bin", Category::Cache, None),
        ];
        let plan = check_plan(
            &json!({"summary": "S", "items": [
                {"path": "/srv/copy/a.txt", "reason": "kopia"},
                {"path": "/srv/.cache/x.bin", "reason": "cache"},
                {"path": "/srv/.cache", "reason": "cache"},
                {"path": "/srv/copy/a.txt", "reason": "again"}
            ]}),
            &candidates,
        )
        .unwrap();
        let paths: Vec<&str> = plan.items.iter().map(|i| i.candidate.path.as_str()).collect();
        assert_eq!(paths, ["/srv/copy/a.txt", "/srv/.cache"]);
        assert_eq!(plan.items[0].reason, "kopia");

        let all = json!({"summary": "", "items": [{"path": "/srv/a.txt", "reason": ""}, {"path": "/srv/copy/a.txt", "reason": ""}]});
        assert!(check_plan(&all, &candidates).unwrap_err().contains("keep at least one"));
        let unknown = json!({"summary": "", "items": [{"path": "/etc/passwd", "reason": ""}]});
        assert!(check_plan(&unknown, &candidates).unwrap_err().contains("/etc/passwd"));
    }

    #[test]
    fn reads_sections_records_and_sizes() {
        let parts = sections("#df\n/dev/sda1 100 50 50 50% /\n#junk\n2048 1700000000.5 var/x.log.1\n4096 1700000001 ./b c\n#empty\n");
        assert_eq!(parts["df"].len(), 1);
        assert!(parts["empty"].is_empty());
        assert_eq!(record(parts["junk"][0]), Some((2048, 1_700_000_000, "var/x.log.1".into())));
        assert_eq!(record(parts["junk"][1]), Some((4096, 1_700_000_001, "b c".into())));
        assert_eq!(record("0 1 ."), None);
        assert_eq!(human(512), "512 bytes");
        assert_eq!(human(1536 * 1024), "1.5 MB");
    }

    #[test]
    fn asks_the_model_for_a_checked_plan() {
        let (model, requests) = crate::llm::tests::scripted_ollama(vec![
            json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "propose_cleanup",
                "arguments": {"summary": "Logi", "items": [{"path": "/nope", "reason": "x"}]}}}]}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "propose_cleanup",
                "arguments": {"summary": "Logi zajmują 2 KB.", "items": [{"path": "/var/log/a.log.1", "reason": "stary"}]}}}]}),
        ]);
        let candidates = vec![candidate("/var/log/a.log.1", Category::Log, None)];
        let report = format!("Candidates:\n{}", describe_candidates(&candidates, 0));
        let answer = propose(model.as_ref(), Mode::Space, &report, &candidates, "co zajmuje miejsce?", "pl_PL").unwrap();
        let ToolAnswer::Value(plan) = answer else { panic!("no plan") };
        assert_eq!(plan.summary, "Logi zajmują 2 KB.");
        assert_eq!(plan.total(), 2048);
        let sent = requests.lock().unwrap();
        assert_eq!(sent.len(), 2);
        let first = sent[0].to_string();
        assert!(first.contains("/var/log/a.log.1\\t2.0 KB\\t?\\tlog") && first.contains("co zajmuje miejsce?"));
        assert!(sent[1].to_string().contains("not in the candidate list"));
    }
}
