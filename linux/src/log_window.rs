// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Logs in a time window (port of `LogWindow.swift`): "what happened on the server yesterday at
//! 3:00?". The model only fills the fields of one tool (folder, start, end, name patterns); stscp
//! shows the `find` command for the log files changed since then and, after the user accepts it,
//! reads only the lines whose timestamp falls in the window (`grep -F` with fixed timestamp
//! prefixes, read-only, every value quoted). Those lines, with secret values hidden, go to the
//! model for the answer.

use serde_json::{json, Value};

use crate::ai_preview;
use crate::llm::{self, Model, ToolAnswer};
use crate::smart_search::{civil_from_days, format_local_time, parse_local_time, SearchContext};
use crate::ssh::{FindKind, FindQuery};

/// The longest window.
pub const MAX_HOURS: i64 = 48;
/// Log files found at most.
pub const FILE_LIMIT: usize = 200;
/// Log files read at most.
pub const READ_FILES: usize = 30;
/// Lines read from all files together, at most.
pub const TOTAL_BYTES: usize = 64 * 1024;
const MIN_PER_FILE: usize = 4 * 1024;
const DEFAULT_PATTERNS: &[&str] = &["*log", "*.log", "*.log.[0-9]", "*_log", "syslog*", "messages*", "secure*", "*.err", "*.out", "error_log*", "access_log*"];
const COMPRESSED: &[&str] = &[".gz", ".bz2", ".xz", ".zst", ".zip", ".lz4"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `$1` the newline-separated prefixes, `$2` bytes per file, the rest the files. Prints, per
/// file, a record separator (0x1e) with its path, then its matching lines.
pub const SCRIPT: &str = r#"p=$1; n=$2; shift 2
for f do printf '\036%s\n' "$f"; LC_ALL=C grep -F -I -h -e "$p" -- "$f" 2>/dev/null | head -c "$n"; done
exit 0"#;

/// A checked window, ready to show and run.
#[derive(Clone, Debug, PartialEq)]
pub struct LogQuery {
    /// The model's one-sentence description, in the user's language.
    pub summary: String,
    pub folder: String,
    /// Wall-clock times as written in the logs, as seconds since 1970 read as UTC.
    pub start: i64,
    pub end: i64,
    pub name_patterns: Vec<String>,
    /// Which files to search on the server.
    pub find: FindQuery,
}

impl LogQuery {
    pub fn window(&self) -> String {
        format!("{} – {}", format_local_time(self.start, 0), format_local_time(self.end, 0))
    }

    /// Timestamp prefixes of the window in the usual log formats (syslog, ISO 8601, nginx error
    /// logs, Apache/nginx access logs): per minute for up to two hours, per hour otherwise.
    pub fn prefixes(&self) -> Vec<String> {
        let by_minute = self.end - self.start <= 2 * 3600;
        let step = if by_minute { 60 } else { 3600 };
        let mut time = self.start - self.start.rem_euclid(step);
        let mut result = Vec::new();
        while time < self.end {
            let (year, month, day) = civil_from_days(time.div_euclid(86_400));
            let seconds = time.rem_euclid(86_400);
            let (hour, minute) = (seconds / 3600, seconds % 3600 / 60);
            let mon = MONTHS[(month - 1) as usize];
            let tail = if by_minute { format!("{hour:02}:{minute:02}") } else { format!("{hour:02}:") };
            result.push(format!("{mon} {day:>2} {tail}"));
            result.push(format!("{year:04}-{month:02}-{day:02}T{tail}"));
            result.push(format!("{year:04}-{month:02}-{day:02} {tail}"));
            result.push(format!("{year:04}/{month:02}/{day:02} {tail}"));
            result.push(format!("{day:02}/{mon}/{year:04}:{tail}"));
            time += step;
        }
        result
    }
}

/// Lines found in one file.
#[derive(Clone, Debug, PartialEq)]
pub struct Fragment {
    pub path: String,
    pub text: String,
    /// More lines matched than were read.
    pub truncated: bool,
}

/// Bytes read per file when `count` files are read.
pub fn per_file(count: usize) -> usize {
    (TOTAL_BYTES / count.max(1)).max(MIN_PER_FILE)
}

/// Compressed archives cannot be searched with `grep`.
pub fn is_readable(path: &str) -> bool {
    !COMPRESSED.iter().any(|e| path.ends_with(e))
}

/// Reads the script's output; `limit` is the byte count per file it was given.
pub fn parse_fragments(output: &str, limit: usize) -> Vec<Fragment> {
    output
        .split('\u{1e}')
        .filter_map(|record| {
            let (path, text) = record.split_once('\n')?;
            let truncated = text.len() >= limit;
            let text = if truncated { text.rfind('\n').map_or("", |end| &text[..=end]) } else { text };
            (!path.is_empty()).then(|| Fragment { path: path.to_string(), text: text.to_string(), truncated })
        })
        .collect()
}

const SYSTEM_PROMPT: &str = "You turn a question about what happened on an SSH server at some time into one call of \
the log_window tool. stscp then finds the log files changed since then and reads only the lines whose timestamps fall in \
the window; it shows the user the command first, so never write shell commands.

Rules:
- start and end are wall-clock times \"YYYY-MM-DD HH:MM\" as written in the server's logs, computed from the current date \
in the context. \"Yesterday at 3:00\" means about 02:30 to 03:30 yesterday; a whole day is 00:00 to 24:00. The window is \
at most 48 hours and must have started already.
- folder is where the logs are: /var/log unless the request names another place; ~ is the server's home folder.
- name_patterns are shell globs for log file names, e.g. *.log or syslog*; leave them out to use the usual log names.
- If the request is not about a time on the server, or is too unclear, do not call the tool; reply in one short sentence.
- Write the summary in the user's language.";

fn tool() -> Value {
    json!([{
        "name": "log_window",
        "description": "Read the server's log lines from a time window.",
        "input_schema": {
            "type": "object",
            "properties": {
                "summary": {"type": "string", "description": "One sentence in the user's language: which time and which logs"},
                "folder": {"type": "string", "description": "Absolute folder with the logs, or ~. Default /var/log"},
                "start": {"type": "string", "description": "\"YYYY-MM-DD HH:MM\""},
                "end": {"type": "string", "description": "\"YYYY-MM-DD HH:MM\""},
                "name_patterns": {"type": "array", "items": {"type": "string"}, "description": "Glob patterns for log file names"}
            },
            "required": ["summary", "start", "end"],
            "additionalProperties": false
        }
    }])
}

/// Checks the tool input. `Err` goes back to the model.
pub fn build(input: &Value, context: &SearchContext) -> Result<LogQuery, String> {
    let time = |key: &str| -> Result<i64, String> {
        let text = input[key].as_str().unwrap_or_default().trim();
        parse_local_time(text, 0).ok_or(format!("{key} must look like \"YYYY-MM-DD HH:MM\", not \"{text}\"."))
    };
    let (start, end) = (time("start")?, time("end")?);
    if end <= start {
        return Err("end must be after start.".into());
    }
    if end - start > MAX_HOURS * 3600 {
        return Err(format!("The window may be at most {MAX_HOURS} hours."));
    }
    // The logs' clock may differ from this computer's; a day of margin keeps every file that
    // could hold lines from the window.
    let start_here = start - i64::from(context.utc_offset_minutes) * 60;
    if start_here > context.now_epoch + 86_400 {
        return Err("The window has not started yet.".into());
    }
    let folder = input["folder"].as_str().map(str::trim).filter(|f| !f.is_empty()).unwrap_or("/var/log");
    let mut search = crate::smart_search::build(&json!({"path": folder}), context)?.query;
    let mut patterns = Vec::new();
    for pattern in input["name_patterns"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let text = pattern.as_str().unwrap_or_default().trim();
        if text.contains('/') || text.chars().any(char::is_control) {
            return Err(format!("Name patterns match names only, without /: \"{text}\"."));
        }
        if !text.is_empty() {
            patterns.push(text.to_string());
        }
    }
    if patterns.is_empty() {
        patterns = DEFAULT_PATTERNS.iter().map(|p| p.to_string()).collect();
    }
    search.kind = FindKind::File;
    search.name_patterns = patterns.clone();
    search.max_depth = 4;
    search.modified_within_minutes = Some(((context.now_epoch - start_here).max(0) as u64).div_ceil(60) + 1440);
    let summary = input["summary"].as_str().unwrap_or_default().trim().to_string();
    Ok(LogQuery { summary, folder: search.path.clone(), start, end, name_patterns: patterns, find: search })
}

/// Asks the model for the window; nothing runs on the server here. Blocks.
pub fn prepare(model: &dyn Model, context: &SearchContext, request: &str) -> Result<ToolAnswer<LogQuery>, String> {
    let prompt = format!(
        "Current date and time: {}\nUser's locale: {}\nServer: {}\n- home folder: {}\n- remote panel folder: {}\n\nRequest: {}",
        context.now, context.language, context.site, context.home, context.folder, request.trim()
    );
    llm::call_tool(model, SYSTEM_PROMPT, &tool(), &prompt, "low", |input| build(input, context))
}

const ANSWER_PROMPT: &str = "You tell a user of stscp, a file transfer app, what happened on an SSH server in a time \
window. You get the window, the log files changed since then, and the log lines stscp read whose timestamps fall in the \
window (lines without a timestamp, such as continuations, are not included; long files were cut). Describe what happened \
in time order, the important things first: errors, failures, crashes, restarts, logins and attacks, unusual load. Say which \
file each comes from and quote short fragments in backticks. If the lines show nothing unusual, say so; if no lines were \
found, say what that may mean (a different clock or log location). Values shown as [hidden by stscp] were removed on \
purpose. Answer the user's question first. At most 300 words, plain text, no headings, no preamble.";

/// The text sent with the answer prompt; secrets are hidden.
pub fn answer_prompt(query: &LogQuery, request: &str, files: &[String], fragments: &[Fragment], language: &str) -> String {
    let mut parts = vec![
        format!("The user's question: {}", request.trim()),
        format!("Window (server clock): {}", query.window()),
        format!("Log files in {} changed since then ({}):\n{}", query.folder, files.len(), files.join("\n")),
    ];
    for fragment in fragments {
        let (text, _) = ai_preview::redact(&fragment.text);
        let cut = if fragment.truncated { " (cut; more lines matched)" } else { "" };
        if text.trim().is_empty() {
            parts.push(format!("{}: no lines in the window.", fragment.path));
        } else {
            parts.push(format!("{}{cut}:\n<<<\n{}\n>>>", fragment.path, text.trim_end()));
        }
    }
    parts.push(format!("Reply in the user's language (locale {language})."));
    parts.join("\n\n")
}

/// Blocks; run it through `background::blocking`.
pub fn answer(model: &dyn Model, query: &LogQuery, request: &str, files: &[String], fragments: &[Fragment], language: &str) -> Result<String, String> {
    let text = model.complete(ANSWER_PROMPT, &answer_prompt(query, request, files, fragments, language))?;
    if text.trim().is_empty() {
        return Err(format!("{} returned no answer.", model.name()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> SearchContext {
        SearchContext {
            now: "2026-11-24 10:00 (Tuesday, UTC+01:00)".into(),
            now_epoch: parse_local_time("2026-11-24 10:00", 60).unwrap(),
            utc_offset_minutes: 60,
            language: "pl_PL".into(),
            site: "u@srv:22".into(),
            home: "/home/u".into(),
            folder: "/srv".into(),
        }
    }

    #[test]
    fn builds_the_window_and_its_prefixes() {
        let query = build(&json!({"summary": "Wczoraj o 3", "start": "2026-11-23 02:59", "end": "2026-11-23 03:01"}), &context()).unwrap();
        assert_eq!(query.folder, "/var/log");
        assert_eq!(query.window(), "2026-11-23 02:59 – 2026-11-23 03:01");
        let prefixes = query.prefixes();
        assert_eq!(prefixes.len(), 10);
        assert!(prefixes.contains(&"Nov 23 02:59".to_string()));
        assert!(prefixes.contains(&"2026-11-23T03:00".to_string()));
        assert!(prefixes.contains(&"23/Nov/2026:03:00".to_string()));
        assert!(prefixes.contains(&"2026/11/23 02:59".to_string()));
        assert!(!prefixes.iter().any(|p| p.contains("03:01")));
        // 2026-11-23 02:59 (UTC+1) was 31h01m before now; plus a day of margin.
        assert_eq!(query.find.modified_within_minutes, Some(31 * 60 + 1 + 1440));
        assert!(query.find.display_command().contains("-name syslog*") || query.find.display_command().contains("syslog"));

        let day = build(&json!({"summary": "", "start": "2026-11-03 00:00", "end": "2026-11-04 00:00", "folder": "~/logs"}), &context()).unwrap();
        assert_eq!(day.folder, "/home/u/logs");
        assert_eq!(day.prefixes().len(), 24 * 5);
        assert!(day.prefixes().contains(&"Nov  3 07:".to_string()));

        for bad in [
            json!({"start": "2026-11-23 04:00", "end": "2026-11-23 03:00"}),
            json!({"start": "2026-11-20 00:00", "end": "2026-11-23 03:00"}),
            json!({"start": "2026-12-23 00:00", "end": "2026-12-23 03:00"}),
            json!({"start": "wczoraj", "end": "2026-11-23 03:00"}),
            json!({"start": "2026-11-23 02:00", "end": "2026-11-23 03:00", "name_patterns": ["/etc/x"]}),
        ] {
            assert!(build(&bad, &context()).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_fragments_and_asks_with_secrets_hidden() {
        let output = "\u{1e}/var/log/syslog\nNov 23 03:00:01 cron[1]: run\nNov 23 03:00:02 app: password=hunter2\n\u{1e}/var/log/empty.log\n";
        let fragments = parse_fragments(output, 1000);
        assert_eq!(fragments.len(), 2);
        assert!(!fragments[0].truncated && fragments[1].text.is_empty());
        let cut = parse_fragments("\u{1e}/a\nline 1\nline 2 is long", 20);
        assert_eq!((cut[0].text.as_str(), cut[0].truncated), ("line 1\n", true));
        assert!(!is_readable("/var/log/syslog.2.gz") && is_readable("/var/log/syslog.1"));
        assert_eq!(per_file(2), 32 * 1024);
        assert_eq!(per_file(100), 4 * 1024);

        let query = build(&json!({"summary": "", "start": "2026-11-23 02:30", "end": "2026-11-23 03:30"}), &context()).unwrap();
        let (model, requests) = crate::llm::tests::scripted_ollama(vec![json!({"role": "assistant", "content": "O 3:00 cron."})]);
        let files = vec!["/var/log/syslog".to_string()];
        let text = answer(model.as_ref(), &query, "co się działo o 3?", &files, &fragments, "pl_PL").unwrap();
        assert_eq!(text, "O 3:00 cron.");
        let sent = requests.lock().unwrap()[0].to_string();
        assert!(sent.contains("cron[1]: run") && sent.contains("co się działo o 3?") && sent.contains("no lines in the window"));
        assert!(!sent.contains("hunter2"));
    }
}
