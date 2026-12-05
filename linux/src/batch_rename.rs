// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Batch rename (port of `BatchRename.swift`): new names from a template and an optional
//! find/replace (plain text or a regular expression), previewed before anything is renamed.
//! The same rules work for local and remote items; only `execute`'s rename function differs.

use std::collections::{HashMap, HashSet};

use regex::{Regex, RegexBuilder};

use crate::remote_path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaseChange {
    #[default]
    Keep,
    Lower,
    Upper,
}

/// How new names are made, applied in this order: template, find/replace, case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameRule {
    /// `[N]` name without extension, `[E]` extension with its dot, `[P]` parent folder name,
    /// `[C]` counter, `[C:3]` counter padded to 3 digits. Anything else is kept as typed.
    pub template: String,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub ignore_case: bool,
    pub case: CaseChange,
    pub counter_start: u64,
    pub counter_step: u64,
    /// Names proposed by the assistant (path → new name); they replace the template result.
    pub suggested: HashMap<String, String>,
}

impl Default for RenameRule {
    fn default() -> Self {
        Self {
            template: "[N][E]".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            ignore_case: false,
            case: CaseChange::Keep,
            counter_start: 1,
            counter_step: 1,
            suggested: HashMap::new(),
        }
    }
}

/// The preview of one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewRow {
    pub path: String,
    pub old_name: String,
    pub new_name: String,
    /// Why this item will not be renamed; `None` when it will (or is unchanged).
    pub problem: Option<String>,
}

impl PreviewRow {
    pub fn will_rename(&self) -> bool {
        self.problem.is_none() && self.new_name != self.old_name
    }

    pub fn target(&self) -> String {
        remote_path::join(&remote_path::parent(&self.path), &self.new_name)
    }
}

/// `name.ext` → (`name`, `.ext`); a leading dot alone (`.bashrc`) is not an extension.
pub fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    }
}

fn apply_template(template: &str, name: &str, parent: &str, counter: u64) -> String {
    let (stem, extension) = split_extension(name);
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let field = &after[..close];
        let value = match field.to_ascii_uppercase().as_str() {
            "N" => Some(stem.to_string()),
            "E" => Some(extension.to_string()),
            "P" => Some(remote_path::name(parent)),
            "C" => Some(counter.to_string()),
            upper => upper
                .strip_prefix("C:")
                .and_then(|w| w.parse::<usize>().ok())
                .filter(|w| *w <= 12)
                .map(|width| format!("{counter:0width$}")),
        };
        match value {
            Some(value) => out.push_str(&value),
            None => {
                out.push('[');
                out.push_str(field);
                out.push(']');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

fn finder(rule: &RenameRule) -> Result<Option<Regex>, String> {
    if rule.find.is_empty() {
        return Ok(None);
    }
    let pattern = if rule.regex { rule.find.clone() } else { regex::escape(&rule.find) };
    RegexBuilder::new(&pattern)
        .case_insensitive(rule.ignore_case)
        .build()
        .map(Some)
        .map_err(|e| format!("The regular expression is not valid: {e}"))
}

/// The new name for each item, checked: empty names, `/`, duplicates within a folder, and
/// names already taken by other items (`taken`: folder → names there that are not renamed).
pub fn preview(paths: &[String], rule: &RenameRule, taken: &HashMap<String, HashSet<String>>) -> Result<Vec<PreviewRow>, String> {
    let find = finder(rule)?;
    let mut rows: Vec<PreviewRow> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let parent = remote_path::parent(path);
            let old_name = remote_path::name(path);
            let counter = rule.counter_start.saturating_add(rule.counter_step.saturating_mul(index as u64));
            let mut name = match rule.suggested.get(path) {
                Some(suggested) => suggested.clone(),
                None => apply_template(&rule.template, &old_name, &parent, counter),
            };
            if let Some(find) = &find {
                // Plain text: `$` in the replacement is literal.
                name = if rule.regex {
                    find.replace_all(&name, rule.replace.as_str()).into_owned()
                } else {
                    find.replace_all(&name, regex::NoExpand(&rule.replace)).into_owned()
                };
            }
            name = match rule.case {
                CaseChange::Keep => name,
                CaseChange::Lower => name.to_lowercase(),
                CaseChange::Upper => name.to_uppercase(),
            };
            let name = name.trim().to_string();
            let problem = if name.is_empty() {
                Some("The new name is empty.".to_string())
            } else if name == "." || name == ".." || name.contains('/') || name.contains('\0') {
                Some("Names cannot contain / or be . or ..".to_string())
            } else {
                None
            };
            PreviewRow { path: path.clone(), old_name, new_name: name, problem }
        })
        .collect();
    // Two items may not end up with the same name in one folder.
    let mut counts: HashMap<(String, String), usize> = HashMap::new();
    for row in rows.iter().filter(|r| r.problem.is_none()) {
        *counts.entry((remote_path::parent(&row.path), row.new_name.clone())).or_default() += 1;
    }
    for row in rows.iter_mut().filter(|r| r.problem.is_none()) {
        let folder = remote_path::parent(&row.path);
        if counts.get(&(folder.clone(), row.new_name.clone())).copied().unwrap_or(0) > 1 {
            row.problem = Some("Another item gets the same name.".into());
        } else if row.new_name != row.old_name
            && taken.get(&folder).is_some_and(|names| names.contains(&row.new_name))
        {
            row.problem = Some("An item with this name already exists.".into());
        }
    }
    Ok(rows)
}

const SUGGEST_PROMPT: &str = "You propose new file names for a user of stscp, a file transfer app, from their \
description, e.g. \"dates first\", \"remove the camera prefixes\" or \"name the photos after the trip, numbered\". You get \
the numbered current names; call propose_names once with a new name for each item that should change (leave out the \
others). Keep extensions unless asked otherwise. Names must not contain /. stscp shows every old and new name before \
anything is renamed and never overwrites, so do not ask for confirmation. If the request is not about renaming these \
items, do not call the tool; reply in one short sentence in the user's language.";

/// Names sent to the assistant at most.
pub const SUGGEST_LIMIT: usize = 500;

fn suggest_tool() -> serde_json::Value {
    serde_json::json!([{
        "name": "propose_names",
        "description": "New names for some of the numbered items.",
        "input_schema": {
            "type": "object",
            "properties": {
                "names": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {"item": {"type": "integer"}, "new_name": {"type": "string"}},
                        "required": ["item", "new_name"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["names"],
            "additionalProperties": false
        }
    }])
}

/// Checks proposed names for `paths` (numbered from 1): path → new name.
pub fn check_suggestions(input: &serde_json::Value, paths: &[String]) -> Result<HashMap<String, String>, String> {
    let mut result = HashMap::new();
    for item in input["names"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let index = item["item"].as_u64().unwrap_or(0) as usize;
        let name = item["new_name"].as_str().unwrap_or_default().trim();
        let Some(path) = index.checked_sub(1).and_then(|i| paths.get(i)) else {
            return Err(format!("There is no item {index}."));
        };
        if name.is_empty() || name.contains('/') || name.contains('\0') || name == "." || name == ".." {
            return Err(format!("\"{name}\" is not a valid name for item {index}."));
        }
        result.insert(path.clone(), name.to_string());
    }
    Ok(result)
}

/// Asks the assistant for names for `paths` (those on the AI exclusion list are left out by
/// the caller). Only names are sent. Blocks; run it through `background::blocking`.
pub fn suggest(
    model: &dyn crate::llm::Model,
    request: &str,
    paths: &[String],
    language: &str,
) -> Result<crate::llm::ToolAnswer<HashMap<String, String>>, String> {
    let list: Vec<String> = paths.iter().enumerate().map(|(i, p)| format!("{}. {}", i + 1, remote_path::name(p))).collect();
    let prompt = format!(
        "Items:\n{}\n\nRequest: {}\n\nUser's locale: {language}",
        list.join("\n"),
        request.trim()
    );
    crate::llm::call_tool(model, SUGGEST_PROMPT, &suggest_tool(), &prompt, "low", |input| check_suggestions(input, paths))
}

/// What `execute` did: every rename made, in order (for the operation log), and the failures.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RenameOutcome {
    pub renamed: Vec<(String, String)>,
    pub errors: Vec<String>,
    /// How many items now have their new name.
    pub count: usize,
}

/// Renames the rows that will change. When one item takes a name another item gives up
/// (`a→b`, `b→a`), every item first gets a temporary name (`.stscp-rename-<tag>-<n>`), so
/// nothing is ever overwritten. `rename` performs a batch and answers per pair, in order;
/// it must refuse to replace an existing item.
pub fn execute(
    rows: &[PreviewRow],
    tag: &str,
    mut rename: impl FnMut(&[(String, String)]) -> Vec<Result<(), String>>,
) -> RenameOutcome {
    let pairs: Vec<(String, String)> = rows.iter().filter(|r| r.will_rename()).map(|r| (r.path.clone(), r.target())).collect();
    let mut outcome = RenameOutcome::default();
    if pairs.is_empty() {
        return outcome;
    }
    let sources: HashSet<&str> = pairs.iter().map(|(from, _)| from.as_str()).collect();
    let two_phase = pairs.iter().any(|(from, to)| from != to && sources.contains(to.as_str()));
    let mut run = |batch: &[(String, String)], outcome: &mut RenameOutcome| -> Vec<bool> {
        let results = rename(batch);
        batch
            .iter()
            .zip(results.into_iter().chain(std::iter::repeat(Err("No answer from the rename.".to_string()))))
            .map(|((from, to), result)| match result {
                Ok(()) => {
                    outcome.renamed.push((from.clone(), to.clone()));
                    true
                }
                Err(error) => {
                    outcome.errors.push(format!("{}: {error}", remote_path::name(from)));
                    false
                }
            })
            .collect()
    };
    if !two_phase {
        outcome.count = run(&pairs, &mut outcome).into_iter().filter(|ok| *ok).count();
        return outcome;
    }
    let temporary: Vec<(String, String)> = pairs
        .iter()
        .enumerate()
        .map(|(index, (from, _))| {
            (from.clone(), remote_path::join(&remote_path::parent(from), &format!(".stscp-rename-{tag}-{index}")))
        })
        .collect();
    let first = run(&temporary, &mut outcome);
    let second: Vec<(String, String)> = pairs
        .iter()
        .zip(&temporary)
        .zip(&first)
        .filter(|(_, ok)| **ok)
        .map(|(((_, to), (_, temp)), _)| (temp.clone(), to.clone()))
        .collect();
    let finished = run(&second, &mut outcome);
    outcome.count = finished.iter().filter(|ok| **ok).count();
    // Whatever kept its temporary name goes back to the name it had.
    let back: Vec<(String, String)> = second
        .iter()
        .zip(&finished)
        .filter(|(_, ok)| !**ok)
        .filter_map(|((temp, _), _)| temporary.iter().find(|(_, t)| t == temp).map(|(from, _)| (temp.clone(), from.clone())))
        .collect();
    if !back.is_empty() {
        run(&back, &mut outcome);
    }
    outcome
}

/// Renames on this computer, refusing to replace anything (case-only renames are allowed).
pub fn rename_local(batch: &[(String, String)]) -> Vec<Result<(), String>> {
    batch
        .iter()
        .map(|(from, to)| {
            if let Ok(existing) = std::fs::symlink_metadata(to) {
                // A case-only rename on a case-insensitive disk finds the item itself.
                use std::os::unix::fs::MetadataExt;
                let same_item = std::fs::symlink_metadata(from)
                    .is_ok_and(|m| m.dev() == existing.dev() && m.ino() == existing.ino());
                if !same_item {
                    return Err("An item with the new name already exists.".into());
                }
            }
            std::fs::rename(from, to).map_err(|e| e.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggested_names_go_through_the_same_checks() {
        let items = paths(&["IMG_1.jpg", "IMG_2.jpg", "notes.txt"]);
        let (model, requests) = crate::llm::tests::scripted_ollama(vec![
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "propose_names",
                "arguments": {"names": [{"item": 4, "new_name": "x"}]}}}]}),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "propose_names",
                "arguments": {"names": [{"item": 1, "new_name": "Tatry 1.jpg"}, {"item": 2, "new_name": "notes.txt"}]}}}]}),
        ]);
        let crate::llm::ToolAnswer::Value(suggested) = suggest(model.as_ref(), "nazwij po wycieczce", &items, "pl_PL").unwrap() else {
            panic!("no names");
        };
        let sent = requests.lock().unwrap()[0].to_string();
        assert!(sent.contains("1. IMG_1.jpg") && sent.contains("nazwij po wycieczce") && !sent.contains("/data"));
        assert!(requests.lock().unwrap()[1].to_string().contains("There is no item 4"));
        let rule = RenameRule { suggested, ..RenameRule::default() };
        let rows = preview(&items, &rule, &HashMap::new()).unwrap();
        assert_eq!(rows[0].new_name, "Tatry 1.jpg");
        assert!(rows[0].will_rename());
        assert_eq!(rows[1].problem.as_deref(), Some("Another item gets the same name."));
        assert!(check_suggestions(&serde_json::json!({"names": [{"item": 1, "new_name": "a/b"}]}), &items).is_err());
    }

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| format!("/data/photos/{n}")).collect()
    }

    fn names(rows: &[PreviewRow]) -> Vec<&str> {
        rows.iter().map(|r| r.new_name.as_str()).collect()
    }

    #[test]
    fn templates_counters_and_case() {
        let rule = RenameRule { template: "[P]-[C:3][E]".into(), counter_start: 9, case: CaseChange::Lower, ..Default::default() };
        let rows = preview(&paths(&["IMG_1.JPG", "IMG_2.jpg", ".hidden"]), &rule, &HashMap::new()).unwrap();
        assert_eq!(names(&rows), ["photos-009.jpg", "photos-010.jpg", "photos-011"]);
        let rule = RenameRule { template: "[N] [X] [c]".into(), ..Default::default() };
        let rows = preview(&paths(&["a.tar.gz"]), &rule, &HashMap::new()).unwrap();
        assert_eq!(names(&rows), ["a.tar [X] 1"]);
    }

    #[test]
    fn find_and_replace_plain_and_regex() {
        let plain = RenameRule { find: "img".into(), replace: "$1 ".into(), ignore_case: true, ..Default::default() };
        let rows = preview(&paths(&["IMG_1.jpg"]), &plain, &HashMap::new()).unwrap();
        assert_eq!(names(&rows), ["$1 _1.jpg"]);
        let regex = RenameRule { find: r"^IMG_(\d+)".into(), replace: "photo-$1".into(), regex: true, ..Default::default() };
        let rows = preview(&paths(&["IMG_12.jpg", "other.jpg"]), &regex, &HashMap::new()).unwrap();
        assert_eq!(names(&rows), ["photo-12.jpg", "other.jpg"]);
        assert!(rows[0].will_rename());
        assert!(!rows[1].will_rename());
        let broken = RenameRule { find: "(".into(), regex: true, ..Default::default() };
        assert!(preview(&paths(&["a"]), &broken, &HashMap::new()).is_err());
    }

    #[test]
    fn problems_block_only_their_items() {
        let rule = RenameRule { template: "same".into(), ..Default::default() };
        let rows = preview(&paths(&["a", "b"]), &rule, &HashMap::new()).unwrap();
        assert!(rows.iter().all(|r| r.problem.is_some()));
        let rule = RenameRule { find: "a".into(), replace: "/".into(), ..Default::default() };
        let rows = preview(&paths(&["a", "b"]), &rule, &HashMap::new()).unwrap();
        assert!(rows[0].problem.is_some());
        assert!(rows[1].problem.is_none());
        let taken = HashMap::from([("/data/photos".to_string(), HashSet::from(["b2".to_string()]))]);
        let rule = RenameRule { template: "[N]2".into(), ..Default::default() };
        let rows = preview(&paths(&["a", "b"]), &rule, &taken).unwrap();
        assert!(rows[0].problem.is_none());
        assert_eq!(rows[1].problem.as_deref(), Some("An item with this name already exists."));
    }

    #[test]
    fn swaps_go_through_temporary_names_and_failures_are_put_back() {
        let rule = RenameRule { find: r"^(a|b)$".into(), replace: "x".into(), regex: true, ..Default::default() };
        let mut rows = preview(&paths(&["a", "b"]), &rule, &HashMap::new()).unwrap();
        rows[0].new_name = "b".into();
        rows[0].problem = None;
        rows[1].new_name = "a".into();
        rows[1].problem = None;
        let mut files: HashSet<String> = paths(&["a", "b"]).into_iter().collect();
        let outcome = execute(&rows, "t", |batch| {
            batch
                .iter()
                .map(|(from, to)| {
                    if files.contains(to) {
                        return Err("exists".to_string());
                    }
                    files.remove(from);
                    files.insert(to.clone());
                    Ok(())
                })
                .collect()
        });
        assert_eq!(outcome.count, 2);
        assert!(outcome.errors.is_empty());
        assert_eq!(outcome.renamed.len(), 4);
        assert_eq!(files, paths(&["a", "b"]).into_iter().collect());
        assert_eq!(outcome.renamed[0], ("/data/photos/a".to_string(), "/data/photos/.stscp-rename-t-0".to_string()));

        // The second step fails for one item: it gets its old name back.
        let outcome = execute(&rows, "u", |batch| {
            batch.iter().map(|(from, to)| if to.ends_with("/a") && from.contains("stscp") { Err("busy".into()) } else { Ok(()) }).collect()
        });
        assert_eq!(outcome.count, 1);
        assert_eq!(outcome.errors.len(), 1);
        assert_eq!(outcome.renamed.last().unwrap().1, "/data/photos/b");
    }

    #[test]
    fn local_renames_never_replace_items() {
        let dir = std::env::temp_dir().join(format!("stscp-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let results = rename_local(&[(s(&a), s(&b)), (s(&a), s(&dir.join("c")))]);
        assert!(results[0].is_err());
        assert!(results[1].is_ok());
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "b");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
