// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Smart search on the server (Ctrl+Shift+F; port of `SmartSearch.swift`). The model turns a
//! request such as "files larger than 500 MB changed yesterday" into the fields of a
//! `FindQuery` through a single tool; it never writes command text. The app checks the fields,
//! shows the resulting `find` command, and runs the search only after the user accepts it,
//! through `SshSession::find` with every argument quoted. Results go to the remote panel.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::background::blocking;
use crate::llm::{Model, Stop, ToolCall};
use crate::remote_path;
use crate::ssh::{FindKind, FindQuery};

/// Matches shown in the panel at most.
pub const RESULT_LIMIT: usize = 1000;
const DEFAULT_DEPTH: u32 = 12;
const MAX_DEPTH: u32 = 30;
const MAX_TURNS: usize = 3;

#[derive(Clone, Debug)]
pub struct SearchContext {
    /// Local date and time for the model, e.g. `2026-11-22 13:40 (Sunday, UTC+01:00)`.
    pub now: String,
    /// The same moment as seconds since 1970 and the local UTC offset, for date ranges.
    pub now_epoch: i64,
    pub utc_offset_minutes: i32,
    pub language: String,
    /// `user@host:port`
    pub site: String,
    pub home: String,
    /// The remote panel's folder: the default place to search and the base of relative paths.
    pub folder: String,
}

impl SearchContext {
    fn describe(&self) -> String {
        format!(
            "Current date and time: {}\nUser's locale: {}\nServer: {}\n- home folder: {}\n- remote panel folder: {}",
            self.now, self.language, self.site, self.home, self.folder
        )
    }

    fn resolve(&self, raw: &str) -> Option<String> {
        let raw = raw.trim();
        if raw.contains('\0') {
            return None;
        }
        let expanded = if raw.is_empty() {
            self.folder.clone()
        } else if raw == "~" {
            self.home.clone()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            remote_path::join(&self.home, rest)
        } else {
            raw.to_string()
        };
        let resolved = remote_path::resolve(&expanded, &self.folder);
        resolved.starts_with('/').then_some(resolved)
    }
}

/// A checked search, ready to show and run.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchPlan {
    pub query: FindQuery,
    /// The model's one-sentence description, in the user's language.
    pub summary: String,
}

impl SearchPlan {
    /// The command shown before the search runs.
    pub fn command(&self) -> String {
        self.query.display_command()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SearchOutcome {
    Plan(SearchPlan),
    /// The model answered in words, e.g. the request is not a search.
    Message(String),
}

const SYSTEM_PROMPT: &str = "You turn a request for files on an SSH server into one call of the search_files tool. \
stscp builds and runs the find command from your fields itself and shows it to the user first, so never write shell \
commands and never ask for confirmation.

Rules:
- Search the remote panel folder unless the request names another place; ~ is the server's home folder.
- Sizes are strings with a unit, e.g. \"500 MB\", \"1.5 GB\", \"200 KB\". Units are binary: 1 MB = 1024 KB.
- Dates: use modified_after and modified_before with local times \"YYYY-MM-DD HH:MM\" computed from the current date \
in the context. \"Yesterday\" is modified_after yesterday 00:00 and modified_before today 00:00; \"today\" is \
modified_after today 00:00. For spans such as \"the last 3 days\" or \"older than a week\" use modified_within_days or \
modified_older_than_days.
- Name patterns are shell globs matched against names only, e.g. *.log; logs usually also need *.log.* and *.gz.
- Skip noise folders (.git, node_modules) only when the request implies it.
- If the request is not a search for files, or is too unclear, do not call the tool; reply in one short sentence.
- Write the summary in the user's language.";

fn tool() -> Value {
    json!([{
        "name": "search_files",
        "description": "Search one folder on the server and its subfolders. All given filters must match.",
        "input_schema": {
            "type": "object",
            "properties": {
                "summary": {"type": "string", "description": "One sentence, in the user's language, saying what is searched for and where"},
                "path": {"type": "string", "description": "Absolute folder on the server, or ~ for the home folder. Default: the remote panel folder"},
                "name_patterns": {"type": "array", "items": {"type": "string"}, "description": "Glob patterns for names; any may match"},
                "exclude_names": {"type": "array", "items": {"type": "string"}, "description": "Names (globs) of files or folders to skip entirely"},
                "kind": {"type": "string", "enum": ["file", "directory", "any"], "description": "Default: any. Size filters always mean files"},
                "larger_than": {"type": "string", "description": "Only files larger than this, e.g. \"500 MB\""},
                "smaller_than": {"type": "string", "description": "Only files smaller than this, e.g. \"10 KB\""},
                "modified_after": {"type": "string", "description": "Local time \"YYYY-MM-DD HH:MM\": only items modified after it"},
                "modified_before": {"type": "string", "description": "Local time \"YYYY-MM-DD HH:MM\": only items modified before it"},
                "modified_within_days": {"type": "number", "description": "Only items modified less than this many days ago"},
                "modified_older_than_days": {"type": "number", "description": "Only items modified more than this many days ago"},
                "max_depth": {"type": "integer", "description": "1 = only the folder itself; default 12, at most 30"}
            },
            "required": ["summary"],
            "additionalProperties": false
        }
    }])
}

/// A size such as `500 MB`, `1.5G`, `200k` or a plain byte count; units are binary.
pub fn parse_size(value: &Value) -> Result<Option<u64>, String> {
    if value.is_null() {
        return Ok(None);
    }
    if let Some(bytes) = value.as_f64() {
        return (bytes.is_finite() && bytes >= 0.0).then(|| Some(bytes as u64)).ok_or("A size must not be negative.".into());
    }
    let text = value.as_str().ok_or("A size must be a string such as \"500 MB\".")?;
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let split = compact.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(compact.len());
    let (number, unit) = compact.split_at(split);
    let number: f64 = number.replace(',', ".").parse().map_err(|_| format!("Cannot read the size \"{text}\"."))?;
    let factor: f64 = match unit {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024f64.powi(2),
        "g" | "gb" | "gib" => 1024f64.powi(3),
        "t" | "tb" | "tib" => 1024f64.powi(4),
        _ => return Err(format!("Unknown size unit in \"{text}\"; use KB, MB, GB or TB.")),
    };
    let bytes = number * factor;
    if !bytes.is_finite() || bytes < 0.0 {
        return Err(format!("Cannot read the size \"{text}\"."));
    }
    Ok(Some(bytes.round() as u64))
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, month, day)
}

/// Seconds since 1970 as local `YYYY-MM-DD HH:MM`.
pub fn format_local_time(epoch: i64, utc_offset_minutes: i32) -> String {
    let local = epoch + i64::from(utc_offset_minutes) * 60;
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let seconds = local.rem_euclid(86_400);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", seconds / 3600, seconds % 3600 / 60)
}

/// `YYYY-MM-DD HH:MM` (or `YYYY-MM-DD`, meaning midnight) in local time as seconds since 1970.
pub fn parse_local_time(text: &str, utc_offset_minutes: i32) -> Option<i64> {
    let text = text.trim().replace('T', " ");
    let (date, time) = text.split_once(' ').unwrap_or((&text, "00:00"));
    let mut date_parts = date.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (date_parts.next()??, date_parts.next()??, date_parts.next()??);
    let mut time_parts = time.trim().split(':').map(|p| p.parse::<i64>().ok());
    let (hour, minute) = (time_parts.next()??, time_parts.next().flatten().unwrap_or(0));
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..=24).contains(&hour)
        || !(0..60).contains(&minute)
    {
        return None;
    }
    let local = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60;
    Some(local - i64::from(utc_offset_minutes) * 60)
}

fn strings(value: &Value, what: &str) -> Result<Vec<String>, String> {
    let Some(items) = value.as_array() else { return Ok(Vec::new()) };
    let mut result = Vec::new();
    for item in items {
        let text = item.as_str().map(str::trim).unwrap_or_default();
        if text.is_empty() {
            continue;
        }
        if text.contains('/') || text.chars().any(char::is_control) {
            return Err(format!("{what} match names only, without /: \"{text}\"."));
        }
        result.push(text.to_string());
    }
    Ok(result)
}

fn days(value: &Value) -> Result<Option<f64>, String> {
    match value {
        Value::Null => Ok(None),
        _ => value.as_f64().filter(|d| d.is_finite() && *d >= 0.0).map(Some).ok_or("Day counts must be positive numbers.".into()),
    }
}

/// Checks the tool input and turns it into a query. `Err` goes back to the model.
pub fn build(input: &Value, context: &SearchContext) -> Result<SearchPlan, String> {
    let path = context.resolve(input["path"].as_str().unwrap_or_default()).ok_or("The path is not valid.")?;
    let mut query = FindQuery::new(&path);
    query.name_patterns = strings(&input["name_patterns"], "Name patterns")?;
    query.exclude_names = strings(&input["exclude_names"], "Excluded names")?;
    query.kind = match input["kind"].as_str() {
        Some("file") => FindKind::File,
        Some("directory") => FindKind::Directory,
        _ => FindKind::Any,
    };
    query.larger_than_bytes = parse_size(&input["larger_than"])?;
    query.smaller_than_bytes = parse_size(&input["smaller_than"])?;
    if let (Some(low), Some(high)) = (query.larger_than_bytes, query.smaller_than_bytes) {
        if low >= high {
            return Err("larger_than must be less than smaller_than.".into());
        }
    }

    let now = context.now_epoch;
    let time = |key: &str| -> Result<Option<i64>, String> {
        match input[key].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            None => Ok(None),
            Some(text) => parse_local_time(text, context.utc_offset_minutes)
                .map(Some)
                .ok_or(format!("{key} must look like \"YYYY-MM-DD HH:MM\", not \"{text}\".")),
        }
    };
    let mut within: Option<u64> = None;
    let mut older: Option<u64> = None;
    if let Some(after) = time("modified_after")? {
        if after >= now {
            return Err("modified_after is in the future.".into());
        }
        within = Some(((now - after) as u64).div_ceil(60));
    }
    if let Some(before) = time("modified_before")? {
        // A limit at or after now excludes nothing.
        if before < now {
            older = Some((now - before) as u64 / 60);
        }
    }
    if let Some(d) = days(&input["modified_within_days"])? {
        let minutes = (d * 1440.0).ceil() as u64;
        within = Some(within.map_or(minutes, |m| m.min(minutes)));
    }
    if let Some(d) = days(&input["modified_older_than_days"])? {
        let minutes = (d * 1440.0).floor() as u64;
        older = Some(older.map_or(minutes, |m| m.max(minutes)));
    }
    if let (Some(within), Some(older)) = (within, older) {
        if within <= older {
            return Err("The date range is empty: the start must be before the end.".into());
        }
    }
    query.modified_within_minutes = within;
    query.modified_older_than_minutes = older;
    query.max_depth = input["max_depth"].as_u64().map(|d| d.clamp(1, u64::from(MAX_DEPTH)) as u32).unwrap_or(DEFAULT_DEPTH);
    let summary = input["summary"].as_str().unwrap_or_default().trim().to_string();
    Ok(SearchPlan { query, summary })
}

/// Asks the model for the search; nothing runs on the server here.
pub async fn prepare(model: Arc<dyn Model>, context: SearchContext, request: &str) -> Result<SearchOutcome, String> {
    let name = model.name();
    let mut messages = vec![model.user_message(&format!("{}\n\nRequest: {}", context.describe(), request.trim()))];
    let tools = tool();
    for _ in 0..MAX_TURNS {
        let (api, history, tool_list) = (model.clone(), messages.clone(), tools.clone());
        let turn = blocking(move || api.chat(SYSTEM_PROMPT, &tool_list, &history, "low")).await?;
        if turn.stop == Stop::Refusal {
            return Err(format!("{name} declined this request."));
        }
        messages.push(turn.message.clone());
        if turn.calls.is_empty() {
            if turn.stop == Stop::MaxTokens {
                return Err(format!("{name}'s answer was cut off. Try a shorter request."));
            }
            return Ok(SearchOutcome::Message(if turn.text.is_empty() {
                format!("{name} did not suggest a search.")
            } else {
                turn.text
            }));
        }
        let mut results: Vec<(ToolCall, Result<String, String>)> = Vec::new();
        for call in turn.calls {
            if call.name == "search_files" {
                match build(&call.input, &context) {
                    Ok(plan) => return Ok(SearchOutcome::Plan(plan)),
                    Err(error) => results.push((call, Err(format!("{error} Fix the fields and call search_files again.")))),
                }
            } else {
                let error = format!("Unknown tool {}.", call.name);
                results.push((call, Err(error)));
            }
        }
        messages.extend(model.tool_results(&results));
    }
    Err(format!("{name} could not put together a valid search. Try saying it differently."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::run_local;
    use std::sync::Mutex;

    /// 2026-11-22 13:40 in UTC+01:00.
    fn context() -> SearchContext {
        SearchContext {
            now: "2026-11-22 13:40 (Sunday, UTC+01:00)".into(),
            now_epoch: parse_local_time("2026-11-22 13:40", 60).unwrap(),
            utc_offset_minutes: 60,
            language: "pl_PL".into(),
            site: "tester@srv:22".into(),
            home: "/home/tester".into(),
            folder: "/srv/data".into(),
        }
    }

    #[test]
    fn reads_sizes_and_local_times() {
        assert_eq!(parse_size(&json!("500 MB")).unwrap(), Some(500 * 1024 * 1024));
        assert_eq!(parse_size(&json!("1,5G")).unwrap(), Some(1_610_612_736));
        assert_eq!(parse_size(&json!("200k")).unwrap(), Some(204_800));
        assert_eq!(parse_size(&json!(1234)).unwrap(), Some(1234));
        assert_eq!(parse_size(&Value::Null).unwrap(), None);
        assert!(parse_size(&json!("5 parsecs")).is_err());
        assert!(parse_size(&json!(-1)).is_err());

        assert_eq!(parse_local_time("1970-01-01 00:00", 0), Some(0));
        assert_eq!(parse_local_time("2026-11-22", 0), Some(1_795_305_600));
        assert_eq!(parse_local_time("2026-11-22 01:00", 60), Some(1_795_305_600));
        assert_eq!(parse_local_time("2024-02-29 12:30", 0), Some(1_709_209_800));
        assert_eq!(parse_local_time("yesterday", 0), None);
        assert_eq!(parse_local_time("2026-13-01 00:00", 0), None);
    }

    #[test]
    fn builds_yesterday_and_size_into_find_arguments() {
        let input = json!({
            "summary": "Pliki większe niż 500 MB zmienione wczoraj w /srv/data.",
            "larger_than": "500 MB",
            "modified_after": "2026-11-21 00:00",
            "modified_before": "2026-11-22 00:00"
        });
        let plan = build(&input, &context()).unwrap();
        assert_eq!(plan.query.path, "/srv/data");
        assert_eq!(plan.query.larger_than_bytes, Some(524_288_000));
        // 13:40 today: yesterday 00:00 was 37 h 40 min ago, today 00:00 13 h 40 min ago.
        assert_eq!(plan.query.modified_within_minutes, Some(2260));
        assert_eq!(plan.query.modified_older_than_minutes, Some(820));
        assert_eq!(plan.query.max_depth, 12);
        assert_eq!(
            plan.command(),
            "find /srv/data -mindepth 1 -maxdepth 12 -type f -size +524288000c -mmin -2260 -mmin +820"
        );
    }

    #[test]
    fn rejects_bad_fields() {
        let bad = [
            json!({"summary": "", "modified_after": "2026-11-23 00:00"}),
            json!({"summary": "", "modified_after": "2026-11-22 10:00", "modified_before": "2026-11-21 00:00"}),
            json!({"summary": "", "larger_than": "2 GB", "smaller_than": "1 GB"}),
            json!({"summary": "", "name_patterns": ["../*.log"]}),
            json!({"summary": "", "modified_after": "last week"}),
        ];
        for input in bad {
            assert!(build(&input, &context()).is_err(), "{input}");
        }
        let plan = build(&json!({"summary": "", "path": "~/logs", "max_depth": 99, "modified_before": "2030-01-01"}), &context())
            .unwrap();
        assert_eq!(plan.query.path, "/home/tester/logs");
        assert_eq!(plan.query.max_depth, 30);
        assert_eq!(plan.query.modified_older_than_minutes, None);
        assert_eq!(build(&json!({"path": "logs"}), &context()).unwrap().query.path, "/srv/data/logs");
    }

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
    fn asks_again_after_invalid_fields_and_passes_text_answers_through() {
        let call = |id: &str, input: Value| json!([{"type": "tool_use", "id": id, "name": "search_files", "input": input}]);
        let (model, requests) = scripted(vec![
            call("t1", json!({"summary": "x", "larger_than": "500 parsecs"})),
            call("t2", json!({"summary": "Duże pliki", "larger_than": "500 MB"})),
        ]);
        let outcome = run_local(prepare(model, context(), "pliki większe niż 500 MB")).unwrap();
        let SearchOutcome::Plan(plan) = outcome else { panic!("expected a search") };
        assert_eq!(plan.summary, "Duże pliki");
        let requests = requests.lock().unwrap();
        assert!(requests[0]["messages"][0]["content"].as_str().unwrap().contains("remote panel folder: /srv/data"));
        let bounce = &requests[1]["messages"][2]["content"][0];
        assert_eq!(bounce["is_error"], true);
        assert!(bounce["content"].as_str().unwrap().contains("Unknown size unit"));

        let (model, _) = scripted(vec![json!([{"type": "text", "text": "To nie jest wyszukiwanie."}])]);
        let outcome = run_local(prepare(model, context(), "usuń wszystko")).unwrap();
        assert_eq!(outcome, SearchOutcome::Message("To nie jest wyszukiwanie.".into()));
    }
}
