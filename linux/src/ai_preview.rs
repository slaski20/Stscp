// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! AI preview (Shift+F3; port of `AIPreview.swift`): a summary of a log, an explanation of a
//! configuration file, or a plain-words comparison of the local and remote version of a file.
//! Only a bounded sample of each file is read (the end of a log, the start otherwise). Binary
//! files and private keys are refused, and values of settings that look like secrets are
//! replaced before anything is sent. The model only gets text; it has no tools here.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::llm::Model;

/// How much of one file is read for a summary or an explanation.
pub const SAMPLE_BYTES: usize = 48 * 1024;
/// How much of each file is read for a comparison.
pub const COMPARE_BYTES: usize = 32 * 1024;
/// How much of all files together is read when several files are selected.
pub const MULTI_TOTAL_BYTES: usize = 96 * 1024;
/// Files sent together at most.
pub const MAX_FILES: usize = 8;

/// Names of configuration files, for the check before an upload replaces one.
pub fn is_config_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    const EXTENSIONS: &[&str] = &[".conf", ".cfg", ".cnf", ".ini", ".yaml", ".yml", ".toml", ".json", ".xml", ".properties", ".service", ".timer", ".socket", ".rules", ".vhost", ".htaccess", ".htpasswd"];
    const NAMES: &[&str] = &["sshd_config", "ssh_config", "crontab", "fstab", "hosts", "sudoers", "nginx.conf", "httpd.conf", "my.cnf", "php.ini", "dockerfile", "docker-compose.yml", "compose.yaml", "makefile", "caddyfile", "haproxy.cfg", "interfaces", "resolv.conf", "exports", ".env.example"];
    EXTENSIONS.iter().any(|e| lower.ends_with(e)) || NAMES.contains(&lower.as_str()) || lower.ends_with("rc") && lower.starts_with('.')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// What happened recently, errors first (logs).
    Summarize,
    /// What the file is and what its settings do (configuration).
    Explain,
    /// How the local and the remote version differ (with several files: how they all differ).
    Compare,
    /// How several selected files differ (any side).
    CompareAll,
    /// Before an upload replaces a configuration file: the changes and their risks. Samples come
    /// in pairs, the local (new) version first.
    Review,
}

impl Task {
    /// Logs grow at the end, so summaries read the newest part.
    pub fn reads_from_end(self) -> bool {
        self == Self::Summarize
    }

    pub fn sample_bytes(self) -> usize {
        if matches!(self, Self::Compare | Self::Review | Self::CompareAll) { COMPARE_BYTES } else { SAMPLE_BYTES }
    }

    /// Bytes read per file when `count` files are sent together.
    pub fn bytes_for(self, count: usize) -> usize {
        if count <= 2 { self.sample_bytes() } else { self.sample_bytes().min(MULTI_TOTAL_BYTES / count).max(4096) }
    }
}

/// The part of one file that may be sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// E.g. `/var/log/nginx/error.log on the server`.
    pub label: String,
    pub text: String,
    pub size: u64,
    /// Only part of the file was read.
    pub truncated: bool,
    pub from_end: bool,
}

const SECRET_KEYS: &[&str] =
    &["password", "passwd", "passphrase", "secret", "token", "api_key", "apikey", "api-key", "private_key", "credential", "auth_key"];

/// `password=x`, `api_key: "x"` inside a longer line, e.g. a log line or a URL query.
fn inline_secret() -> &'static regex::Regex {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| {
        let keys = SECRET_KEYS.iter().map(|k| regex::escape(k)).collect::<Vec<_>>().join("|");
        regex::Regex::new(&format!(r#"(?i)([\w.-]*(?:{keys})[\w.-]*["']?\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s,;&"']+)"#)).unwrap()
    })
}

/// Replaces the value of `key = value` / `key: value` lines whose key names a secret, and of
/// such pairs inside longer lines (logs, URLs).
pub fn redact(text: &str) -> (String, usize) {
    let mut hidden = 0;
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let Some(at) = line.find(['=', ':']) else { return line.to_string() };
            let key = line[..at].trim().trim_matches(|c| c == '"' || c == '\'').to_lowercase();
            let value = line[at + 1..].trim();
            let looks_like_key = !key.is_empty() && key.len() <= 60 && !key.contains(char::is_whitespace)
                || key.starts_with("export ") || key.starts_with("set ");
            if looks_like_key && !value.is_empty() && SECRET_KEYS.iter().any(|s| key.contains(s)) {
                hidden += 1;
                format!("{} [hidden by Stscp]", &line[..=at])
            } else {
                let mut found = 0;
                let replaced = inline_secret().replace_all(line, |caps: &regex::Captures| {
                    found += 1;
                    format!("{}[hidden by Stscp]", &caps[1])
                });
                hidden += found;
                replaced.into_owned()
            }
        })
        .collect();
    (lines.join("\n"), hidden)
}

/// Checks raw text read from a file of `size` bytes and trims a cut-off line at the cut.
pub fn sample(label: &str, raw: &str, size: u64, from_end: bool) -> Result<Sample, String> {
    let replaced = raw.chars().filter(|c| *c == char::REPLACEMENT_CHARACTER).count();
    if raw.contains('\0') || replaced > 8 && replaced * 100 > raw.chars().count() {
        return Err(format!("{label} is not a text file."));
    }
    if raw.contains("PRIVATE KEY-----") {
        return Err(format!("{label} looks like a private key. Stscp never sends keys."));
    }
    let truncated = size > raw.len() as u64;
    let mut text = raw;
    if truncated {
        if from_end {
            text = text.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(end) = text.rfind('\n') {
            text = &text[..=end];
        }
    }
    Ok(Sample { label: label.to_string(), text: text.to_string(), size, truncated, from_end })
}

/// Reads at most `max_bytes` of a local regular file, from the start or the end, with its size.
pub fn read_local(path: &Path, max_bytes: usize, from_end: bool) -> Result<(String, u64), String> {
    let describe = |e: std::io::Error| format!("Cannot read {}: {e}", path.display());
    let mut file = File::open(path).map_err(describe)?;
    let meta = file.metadata().map_err(describe)?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file.", path.display()));
    }
    let size = meta.len();
    if from_end && size > max_bytes as u64 {
        file.seek(SeekFrom::Start(size - max_bytes as u64)).map_err(describe)?;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut bytes).map_err(describe)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), size))
}

fn system_prompt(task: Task, count: usize) -> &'static str {
    match (task, count > 1) {
        (Task::Summarize, true) => "You summarize several files shown in Stscp, a file transfer app; usually they are \
logs. Start with the problems that repeat across the files or within them: errors, failures, crashes and warnings, each \
with how often and in which files it appears, when (as in the logs) and what it most likely means. Then say briefly what \
differs between the files and what else they show. If there are no errors, say so. If the user asks a question, answer \
that first. Quote short fragments in backticks. At most 350 words, plain text, no headings, no preamble.",
        (Task::Explain, true) | (Task::CompareAll, _) => "You compare several files shown in Stscp, a file transfer \
app; usually they are configuration files. Say in one sentence what they are, then how they differ, most important \
first: settings that differ and their effect, parts only some files have, and which file stands out or looks wrong. \
Ignore differences in whitespace or comments unless they matter. Values shown as [hidden by Stscp] were removed on purpose. \
If the user asks a question, answer that first. Name files by their names, settings in backticks. At most 350 words, \
plain text, no preamble.",
        (Task::Review, _) => "A user of Stscp, a file transfer app, is about to upload a configuration file from this \
computer and replace the version on the server. Each file comes as two versions: the local one that will be uploaded and \
the one now on the server. For each file, describe what the upload changes, in plain words, most important first, and \
then the risks: syntax errors or broken structure, removed or changed ports, addresses, paths, users or permissions, \
settings that could lock the user out (e.g. of SSH), stop a service or expose data, and whether the server version looks \
newer than the local one (someone else changed it). End with one line: whether it looks safe to overwrite. Ignore \
whitespace-only differences. Values shown as [hidden by Stscp] were removed on purpose. If the user gives a focus, answer \
that first. At most 300 words, plain text, no preamble.",
        (task, _) => single_prompt(task),
    }
}

fn single_prompt(task: Task) -> &'static str {
    match task {
        Task::Summarize => "You summarize a file shown in Stscp, a file transfer app; usually it is a log. Start with \
the most important problems: errors, failures, crashes and warnings, newest first, each with when it happened (as in the \
log), how often it repeats and what it most likely means. Then one or two sentences on what else the file shows. If there \
are no errors, say so. If the user gives a focus, answer that first. Quote short log fragments in backticks. At most 250 \
words, plain text, no headings, no preamble.",
        Task::Explain => "You explain a file shown in Stscp, a file transfer app; usually it is a configuration file. Say \
in one sentence what the file is for and which program reads it. Then go through the settings that matter, grouped, in \
plain words: what each does and what its value here means. Point out anything unusual, risky or likely wrong. Values shown \
as [hidden by Stscp] were removed on purpose; do not ask for them. If the user gives a focus, answer that first. Setting \
names in backticks. At most 300 words, plain text, no preamble.",
        Task::Compare => "You compare two versions of a file for a user of Stscp, a file transfer app: one on this computer \
and one on the server. Describe the differences in plain words, most important first: changed settings and their effect, \
added or removed parts, and whether one version is clearly newer. Ignore differences in whitespace or line endings unless \
they matter, and say so if that is the only difference. Values shown as [hidden by Stscp] were removed on purpose. If the \
user gives a focus, answer that first. At most 250 words, plain text, no preamble.",
        Task::Review | Task::CompareAll => single_prompt(Task::Compare),
    }
}

fn describe(sample: &Sample) -> String {
    let part = match (sample.truncated, sample.from_end) {
        (false, _) => "the whole file".to_string(),
        (true, true) => format!("only the last {} KB", sample.text.len().div_ceil(1024)),
        (true, false) => format!("only the first {} KB", sample.text.len().div_ceil(1024)),
    };
    format!("{} ({} bytes; {part}):\n<<<\n{}\n>>>", sample.label, sample.size, sample.text)
}

/// The question sent with the task's system prompt; secrets are already hidden.
pub fn prompt(samples: &[Sample], focus: &str, language: &str) -> String {
    let mut text: Vec<String> = samples
        .iter()
        .map(|s| {
            let (redacted, _) = redact(&s.text);
            describe(&Sample { text: redacted, ..s.clone() })
        })
        .collect();
    let focus = focus.trim();
    if !focus.is_empty() {
        text.push(format!("The user's focus: {focus}"));
    }
    text.push(format!("Reply in the user's language (locale {language})."));
    text.join("\n\n")
}

/// Settings values replaced before sending, over all samples.
pub fn hidden_count(samples: &[Sample]) -> usize {
    samples.iter().map(|s| redact(&s.text).1).sum()
}

/// A comparison answered without the model, when the texts are equal.
pub fn identical(samples: &[Sample]) -> Option<String> {
    let [a, b] = samples else { return None };
    if a.text != b.text {
        return None;
    }
    Some(if !a.truncated && !b.truncated {
        "The two files are identical.".to_string()
    } else {
        format!(
            "The first {} KB of both files are identical; the rest was not compared.",
            a.text.len().div_ceil(1024)
        )
    })
}

/// Blocks; run it through `background::blocking`.
pub fn ask(model: &dyn Model, task: Task, samples: &[Sample], focus: &str, language: &str) -> Result<String, String> {
    if matches!(task, Task::Compare | Task::Review | Task::CompareAll) {
        if let Some(answer) = identical(samples) {
            return Ok(answer);
        }
    }
    if task == Task::Review && samples.chunks(2).all(|pair| pair.len() == 2 && pair[0].text == pair[1].text) {
        return Ok("The local and server versions are identical; uploading changes nothing.".into());
    }
    if samples.iter().all(|s| s.text.trim().is_empty()) {
        return Ok("The file is empty.".into());
    }
    let text = model.complete(system_prompt(task, samples.len()), &prompt(samples, focus, language))?;
    if text.trim().is_empty() {
        return Err(format!("{} returned no answer.", model.name()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    #[test]
    fn hides_secret_values_only() {
        let config = "listen 80;\nDB_PASSWORD=hunter2\napi_key: \"abc\"\nexport AWS_SECRET_ACCESS_KEY=xyz\n\
                      Nov 22 10:00:01 sshd[1]: Failed password for root\ntoken =\nuser = admin";
        let (redacted, hidden) = redact(config);
        assert_eq!(hidden, 3);
        assert!(!redacted.contains("hunter2") && !redacted.contains("abc") && !redacted.contains("xyz"));
        assert!(redacted.contains("DB_PASSWORD= [hidden by Stscp]"));
        assert!(redacted.contains("Failed password for root"));
        assert!(redacted.contains("user = admin") && redacted.contains("token ="));
    }

    #[test]
    fn samples_refuse_binaries_and_keys_and_trim_cut_lines() {
        assert!(sample("a", "x\0y", 3, false).is_err());
        assert!(sample("k", "-----BEGIN OPENSSH PRIVATE KEY-----\nabc", 40, false).unwrap_err().contains("private key"));
        let tail = sample("log", "half line\nline 2\nline 3\n", 1000, true).unwrap();
        assert_eq!(tail.text, "line 2\nline 3\n");
        assert!(tail.truncated);
        let head = sample("cfg", "line 1\nline 2\nhalf", 1000, false).unwrap();
        assert_eq!(head.text, "line 1\nline 2\n");
        let whole = sample("cfg", "a\nb", 3, false).unwrap();
        assert_eq!((whole.text.as_str(), whole.truncated), ("a\nb", false));
    }

    #[test]
    fn reads_the_end_of_local_files() {
        let path = std::env::temp_dir().join(format!("stscp-preview-{}", crate::site::new_id()));
        std::fs::write(&path, "first\nsecond\nthird\n").unwrap();
        assert_eq!(read_local(&path, 7, true).unwrap(), ("\nthird\n".to_string(), 19));
        assert_eq!(read_local(&path, 5, false).unwrap().0, "first");
        std::fs::remove_file(&path).unwrap();
        assert!(read_local(&path, 5, false).is_err());
        assert!(read_local(&std::env::temp_dir(), 5, false).is_err());
    }

    #[test]
    fn asks_with_hidden_secrets_and_compares_equal_files_locally() {
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let client = {
            let sent = sent.clone();
            crate::claude::Client::with_transport(Arc::new(move |_, body| {
                sent.lock().unwrap().push(serde_json::from_slice(body).unwrap());
                Ok((200, br#"{"stop_reason":"end_turn","content":[{"type":"text","text":"Ustawia port."}]}"#.to_vec()))
            }))
        };
        let model = crate::llm::ClaudeModel { client };
        let config = sample("/etc/app.conf on the server", "port = 8080\npassword = s3cret\n", 30, false).unwrap();
        assert_eq!(ask(&model, Task::Explain, &[config.clone()], "co robi port?", "pl_PL").unwrap(), "Ustawia port.");
        let body = sent.lock().unwrap()[0].to_string();
        assert!(body.contains("port = 8080") && body.contains("co robi port?") && body.contains("pl_PL"));
        assert!(!body.contains("s3cret"));
        assert!(body.contains("the whole file"));

        let other = Sample { label: "/home/me/app.conf on this computer".into(), ..config.clone() };
        assert_eq!(ask(&model, Task::Compare, &[other, config], "", "pl").unwrap(), "The two files are identical.");
        assert_eq!(sent.lock().unwrap().len(), 1);
    }
}
