// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! "Explain" for failed operations (port of `ErrorHelp.swift`): built-in explanations of
//! common OpenSSH/scp messages, which cost nothing and send nothing anywhere, and an optional
//! question to the configured model (Claude or a local Ollama model) for anything else.

use crate::llm::Model;
use crate::site::{AuthMethod, SiteProfile};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explanation {
    pub cause: String,
    pub fix: String,
}

fn has(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

/// The first matching rule, most specific first. `host` fills in example commands.
pub fn explain(message: &str, host: Option<&str>) -> Option<Explanation> {
    let text = message.to_lowercase();
    let host = host.filter(|h| !h.is_empty()).unwrap_or("HOST");
    let (cause, fix): (&str, String) = if has(&text, &["remote host identification has changed", "host key verification failed", "host key for"]) {
        ("The server's host key differs from the one this computer remembers (~/.ssh/known_hosts). \
          Either the server was reinstalled or its address now points to another machine, or someone is intercepting the connection.",
         format!("Ask the server's administrator whether its key changed. Only if it did, remove the old key on this computer with \
                  `ssh-keygen -R {host}` and connect again; stscp then stores the new key."))
    } else if has(&text, &["unprotected private key file", "bad permissions"]) {
        ("The private key file can be read by other users, so ssh refuses to use it.",
         "Make it private on this computer: `chmod 600 /path/to/key` (the identity file set in the Site Manager).".into())
    } else if has(&text, &["too many authentication failures"]) {
        ("ssh offered so many keys (for example from ssh-agent) that the server stopped accepting attempts before the right one.",
         "In the Site Manager, set the identity file of the key this server accepts, or remove unneeded keys from the agent (`ssh-add -D`, then `ssh-add` the right one).".into())
    } else if has(&text, &["permission denied (publickey", "no supported authentication methods"]) {
        ("The server accepts only SSH keys and did not accept any key this computer offered.",
         "Check the username in the Site Manager. Choose the identity file whose public key (.pub) is in ~/.ssh/authorized_keys on the server, \
          or ask the administrator to add it. A key protected by a passphrase must be loaded into ssh-agent first (`ssh-add /path/to/key`), \
          because stscp cannot ask for the passphrase.".into())
    } else if has(&text, &["permission denied, please try again", "permission denied (password", "permission denied (keyboard-interactive", "authentication failed"]) {
        ("The server rejected the username or password.",
         "Check the username and connect again with the correct password (Caps Lock?). After several failures some servers lock the account or block your address for a while.".into())
    } else if has(&text, &["could not resolve hostname", "name or service not known", "nodename nor servname", "temporary failure in name resolution"]) {
        ("The host name cannot be found: it is misspelled, or this computer has no working DNS or internet connection.",
         "Check the host in the Site Manager (no `user@` and no `ssh://`), try the server's IP address, and check the network or VPN.".into())
    } else if has(&text, &["connection refused"]) {
        ("The server is reachable, but nothing accepts SSH connections on that port.",
         "Check the port in the Site Manager (usually 22). The SSH service may be stopped on the server, or a firewall rejects the port.".into())
    } else if has(&text, &["timed out", "timeout"]) {
        ("The server did not answer in time: it is offline, a firewall silently drops the connection, or it is reachable only through a VPN.",
         "Check that the server is on, that the host and port are right, and connect the VPN if one is needed.".into())
    } else if has(&text, &["no route to host", "network is unreachable", "host is down"]) {
        ("This computer has no network path to the server.",
         "Check the network connection, Wi-Fi or VPN, and that the address belongs to a reachable network.".into())
    } else if has(&text, &["subsystem request failed", "subsystem 'sftp'", "sftp-server"]) {
        ("scp in OpenSSH 9 and later transfers files over SFTP, and the server has SFTP turned off.",
         "Ask the administrator to enable it in /etc/ssh/sshd_config (`Subsystem sftp internal-sftp` or the sftp-server path) and restart sshd.".into())
    } else if has(&text, &["this account is currently not available", "shell request failed", "cannot determine the remote home directory", "nologin"]) {
        ("The remote account has no normal login shell. stscp needs shell access to list folders and run commands.",
         "Use an account with a shell (such as /bin/bash), or ask the administrator to give this account one. SFTP-only accounts are not supported.".into())
    } else if has(&text, &["no space left on device", "disk quota exceeded"]) {
        ("The destination disk (or your quota on it) is full.",
         "Free space on the destination or choose another folder, then transfer again.".into())
    } else if has(&text, &["read-only file system"]) {
        ("The destination is mounted read-only, so nothing can be written there.",
         "Choose a writable folder, or ask the administrator why the file system is read-only.".into())
    } else if has(&text, &["connection closed", "connection reset", "broken pipe", "kex_exchange_identification", "closed by remote host", "lost connection", "connection to", "mux_client"]) {
        ("The server closed the connection. Typical reasons: too many parallel sessions (sshd's MaxSessions or MaxStartups), \
          a firewall or fail2ban blocking repeated attempts, an idle connection dropped by the network, or SFTP disabled on the server.",
         "Disconnect and connect again. If it keeps happening during transfers, lower Parallel transfers in Settings to 1 or 2. \
          If it happens right away, ask the administrator to check the sshd log and whether SFTP is enabled.".into())
    } else if has(&text, &["permission denied", "operation not permitted"]) {
        ("Your account is not allowed to read or change this item (file owner or permissions).",
         "Choose a folder you own, or ask the owner or administrator to change the permissions. stscp does not use sudo.".into())
    } else if has(&text, &["no such file or directory", "not a directory", "cannot list"]) {
        ("The path does not exist (any more), or part of it is not a folder.",
         "Refresh the panel (Ctrl+R) and check the path; the item may have been moved or deleted meanwhile.".into())
    } else if has(&text, &["cannot skip excluded items"]) {
        ("Skipping items inside a folder needs tar on the server, and this server has none.",
         "Install tar on the server, or transfer the folder without exclusions.".into())
    } else {
        return None;
    };
    Some(Explanation { cause: cause.to_string(), fix })
}

/// What an explanation request may send to Anthropic. Never a password or key contents.
#[derive(Clone, Debug, Default)]
pub struct ErrorReport {
    /// What failed, e.g. "Remote operation failed" or "Connection failed".
    pub title: String,
    pub message: String,
    /// "user@host:port, sign-in: SSH key", when a site is involved.
    pub site: Option<String>,
}

pub fn site_summary(profile: &SiteProfile) -> String {
    let sign_in = match profile.auth_method {
        AuthMethod::Password => "password",
        AuthMethod::Key if profile.identity_file.trim().is_empty() => "SSH key or ssh-agent (default keys)",
        AuthMethod::Key => "SSH key (identity file set in the Site Manager)",
    };
    let via = profile.jump().map(|jump| format!(", through jump host {jump}")).unwrap_or_default();
    format!("{}, sign-in: {sign_in}{via}", profile.subtitle())
}

const SYSTEM_PROMPT: &str = "You explain errors shown by stscp, a two-pane file transfer app. stscp drives the system OpenSSH \
client: one `ssh -M` ControlMaster connection per site, `scp` for files, `tar` streamed over ssh for folders, and `ls`, `stat`, \
`mkdir`, `rm`, `mv`, `find` run on the server. The reader may not be technical.

Facts about stscp that matter for fixes:
- Site Manager fields: host, port, username, sign-in (SSH key/ssh-agent, or password), identity file, start folder.
- Key sites run ssh with BatchMode=yes: nothing can prompt, so a passphrase-protected key must be loaded into ssh-agent.
- Password sites send the password through SSH_ASKPASS, one attempt per connection.
- New host keys are accepted automatically (StrictHostKeyChecking=accept-new); changed host keys are refused.
- Settings: parallel transfers (1-4) share one connection; optional gzip for folder transfers.
- The remote account needs a normal login shell; stscp never uses sudo.

Answer with the most likely cause in one or two plain sentences, then numbered steps to fix it. Give exact commands only when \
they help, and say where to run them (this computer or the server). If the message alone cannot tell, name the two likeliest \
causes and how to tell them apart. At most 180 words, plain text, no headings, no preamble.";

/// The question sent with `SYSTEM_PROMPT`.
pub fn prompt(report: &ErrorReport, language: &str) -> String {
    let mut text = format!("{}\n\nError message:\n{}\n", report.title, report.message.trim());
    if let Some(site) = &report.site {
        text.push_str(&format!("\nSite: {site}\n"));
    }
    text.push_str(&format!("This computer: {}\nReply in the user's language (locale {language}).", platform()));
    text
}

fn platform() -> &'static str {
    if cfg!(target_os = "macos") { "macOS" } else { "Linux (Ubuntu/GTK build of stscp)" }
}

/// Blocks; run it through `background::blocking`.
pub fn ask(model: &dyn Model, report: &ErrorReport, language: &str) -> Result<String, String> {
    let text = model.complete(SYSTEM_PROMPT, &prompt(report, language))?;
    if text.is_empty() {
        return Err(format!("{} returned no explanation.", model.name()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    #[test]
    fn explains_common_ssh_failures() {
        let cases = [
            ("Connection failed: Host key verification failed.", "host key"),
            ("tester@host: Permission denied (publickey).", "only SSH keys"),
            ("Permission denied, please try again.", "password"),
            ("ssh: Could not resolve hostname exmaple.com: Name or service not known", "cannot be found"),
            ("ssh: connect to host h port 2222: Connection refused", "nothing accepts"),
            ("ssh: connect to host h port 22: Connection timed out", "did not answer"),
            ("scp: Connection closed", "closed the connection"),
            ("subsystem request failed on channel 0\r\nscp: Connection closed", "SFTP turned off"),
            ("This account is currently not available.", "login shell"),
            ("rm: cannot remove '/etc/x': Permission denied", "not allowed"),
            ("ls: cannot access '/nope': No such file or directory", "does not exist"),
        ];
        for (message, expected) in cases {
            let explanation = explain(message, Some("example.org")).unwrap_or_else(|| panic!("no rule for {message}"));
            assert!(explanation.cause.contains(expected), "{message} → {}", explanation.cause);
        }
        assert!(explain("Host key verification failed.", Some("example.org")).unwrap().fix.contains("ssh-keygen -R example.org"));
        assert_eq!(explain("Something entirely new happened", None), None);
    }

    #[test]
    fn claude_request_carries_no_secrets_and_reads_the_answer() {
        let mut profile = crate::ssh::tests::password_profile();
        profile.identity_file = "/home/tester/.ssh/secret_key".into();
        let report = ErrorReport {
            title: "Connection failed".into(),
            message: "kex_exchange_identification: read: Connection reset by peer".into(),
            site: Some(site_summary(&profile)),
        };
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let client = {
            let sent = sent.clone();
            crate::claude::Client::with_transport(Arc::new(move |_, body| {
                sent.lock().unwrap().push(serde_json::from_slice(body).unwrap());
                Ok((200, br#"{"stop_reason":"end_turn","content":[{"type":"text","text":"Przyczyna: ..."}]}"#.to_vec()))
            }))
        };
        let model = crate::llm::ClaudeModel { client };
        assert_eq!(ask(&model, &report, "pl_PL").unwrap(), "Przyczyna: ...");
        let body = sent.lock().unwrap()[0].to_string();
        assert!(body.contains("tester@first.example:22, sign-in: password"));
        assert!(body.contains("pl_PL"));
        assert!(!body.contains("secret_key"));

        let refusing = crate::llm::ClaudeModel {
            client: crate::claude::Client::with_transport(Arc::new(|_, _| {
                Ok((200, br#"{"stop_reason":"refusal","content":[]}"#.to_vec()))
            })),
        };
        assert!(ask(&refusing, &report, "en").is_err());

        let (local, requests) = crate::llm::tests::scripted_ollama(vec![serde_json::json!({"role": "assistant", "content": "Lokalnie."})]);
        assert_eq!(ask(local.as_ref(), &report, "pl_PL").unwrap(), "Lokalnie.");
        let sent = requests.lock().unwrap()[0].to_string();
        assert!(sent.contains("kex_exchange_identification") && !sent.contains("secret_key"));
    }
}
