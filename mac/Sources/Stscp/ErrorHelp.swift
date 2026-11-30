// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// "Explain" for failed operations (port of `error_help.rs`): built-in explanations of common
/// OpenSSH/scp messages, which cost nothing and send nothing anywhere, and an optional question
/// to the configured model (Claude or a local Ollama model) for anything else.
enum ErrorHelp {
    struct Explanation: Equatable {
        let cause: String
        let fix: String
    }

    private static func has(_ text: String, _ needles: [String]) -> Bool {
        needles.contains { text.contains($0) }
    }

    /// The first matching rule, most specific first. `host` fills in example commands.
    static func explain(_ message: String, host: String?) -> Explanation? {
        let text = message.lowercased()
        let host = host.flatMap { $0.isEmpty ? nil : $0 } ?? "HOST"
        let rules: [([String], String, String)] = [
            (["remote host identification has changed", "host key verification failed", "host key for"],
             "The server's host key differs from the one this computer remembers (~/.ssh/known_hosts). Either the server "
                + "was reinstalled or its address now points to another machine, or someone is intercepting the connection.",
             "Ask the server's administrator whether its key changed. Only if it did, remove the old key on this computer "
                + "with `ssh-keygen -R \(host)` and connect again; Stscp then stores the new key."),
            (["unprotected private key file", "bad permissions"],
             "The private key file can be read by other users, so ssh refuses to use it.",
             "Make it private on this computer: `chmod 600 /path/to/key` (the identity file set in the Site Manager)."),
            (["too many authentication failures"],
             "ssh offered so many keys (for example from ssh-agent) that the server stopped accepting attempts before the right one.",
             "In the Site Manager, set the identity file of the key this server accepts, or remove unneeded keys from the "
                + "agent (`ssh-add -D`, then `ssh-add` the right one)."),
            (["permission denied (publickey", "no supported authentication methods"],
             "The server accepts only SSH keys and did not accept any key this computer offered.",
             "Check the username in the Site Manager. Choose the identity file whose public key (.pub) is in "
                + "~/.ssh/authorized_keys on the server, or ask the administrator to add it. A key protected by a passphrase "
                + "must be loaded into ssh-agent first (`ssh-add --apple-use-keychain /path/to/key`), because Stscp cannot "
                + "ask for the passphrase."),
            (["permission denied, please try again", "permission denied (password", "permission denied (keyboard-interactive",
              "authentication failed"],
             "The server rejected the username or password.",
             "Check the username and connect again with the correct password (Caps Lock?). After several failures some "
                + "servers lock the account or block your address for a while."),
            (["could not resolve hostname", "name or service not known", "nodename nor servname", "temporary failure in name resolution"],
             "The host name cannot be found: it is misspelled, or this computer has no working DNS or internet connection.",
             "Check the host in the Site Manager (no `user@` and no `ssh://`), try the server's IP address, and check the network or VPN."),
            (["connection refused"],
             "The server is reachable, but nothing accepts SSH connections on that port.",
             "Check the port in the Site Manager (usually 22). The SSH service may be stopped on the server, or a firewall rejects the port."),
            (["timed out", "timeout"],
             "The server did not answer in time: it is offline, a firewall silently drops the connection, or it is "
                + "reachable only through a VPN.",
             "Check that the server is on, that the host and port are right, and connect the VPN if one is needed."),
            (["no route to host", "network is unreachable", "host is down"],
             "This computer has no network path to the server.",
             "Check the network connection, Wi-Fi or VPN, and that the address belongs to a reachable network."),
            (["subsystem request failed", "subsystem 'sftp'", "sftp-server"],
             "scp in OpenSSH 9 and later transfers files over SFTP, and the server has SFTP turned off.",
             "Ask the administrator to enable it in /etc/ssh/sshd_config (`Subsystem sftp internal-sftp` or the "
                + "sftp-server path) and restart sshd."),
            (["this account is currently not available", "shell request failed", "cannot determine the remote home directory", "nologin"],
             "The remote account has no normal login shell. Stscp needs shell access to list folders and run commands.",
             "Use an account with a shell (such as /bin/bash), or ask the administrator to give this account one. "
                + "SFTP-only accounts are not supported."),
            (["no space left on device", "disk quota exceeded"],
             "The destination disk (or your quota on it) is full.",
             "Free space on the destination or choose another folder, then transfer again."),
            (["read-only file system"],
             "The destination is mounted read-only, so nothing can be written there.",
             "Choose a writable folder, or ask the administrator why the file system is read-only."),
            (["connection closed", "connection reset", "broken pipe", "kex_exchange_identification", "closed by remote host",
              "lost connection", "connection to", "mux_client"],
             "The server closed the connection. Typical reasons: too many parallel sessions (sshd's MaxSessions or "
                + "MaxStartups), a firewall or fail2ban blocking repeated attempts, an idle connection dropped by the network, "
                + "or SFTP disabled on the server.",
             "Disconnect and connect again. If it keeps happening during transfers, lower Parallel transfers in Settings "
                + "to 1 or 2. If it happens right away, ask the administrator to check the sshd log and whether SFTP is enabled."),
            (["permission denied", "operation not permitted"],
             "Your account is not allowed to read or change this item (file owner or permissions).",
             "Choose a folder you own, or ask the owner or administrator to change the permissions. Stscp does not use sudo."),
            (["no such file or directory", "not a directory", "cannot list"],
             "The path does not exist (any more), or part of it is not a folder.",
             "Refresh the panel (⌘R) and check the path; the item may have been moved or deleted meanwhile."),
            (["cannot skip excluded items"],
             "Skipping items inside a folder needs tar on the server, and this server has none.",
             "Install tar on the server, or transfer the folder without exclusions."),
        ]
        guard let rule = rules.first(where: { has(text, $0.0) }) else { return nil }
        return Explanation(cause: rule.1, fix: rule.2)
    }

    /// What an explanation request may send to Anthropic. Never a password or key contents.
    struct Report: Identifiable {
        let id = UUID()
        /// What failed, e.g. "Remote operation failed" or "Connection failed".
        let title: String
        let message: String
        /// "user@host:port, sign-in: SSH key", when a site is involved.
        let site: String?
        /// Fills in example commands of the built-in explanations.
        let host: String?
    }

    static func siteSummary(_ profile: SiteProfile) -> String {
        let signIn: String
        switch profile.authMethod {
        case .password: signIn = "password"
        case .key:
            signIn = profile.identityFile.trimmingCharacters(in: .whitespaces).isEmpty
                ? "SSH key or ssh-agent (default keys)" : "SSH key (identity file set in the Site Manager)"
        }
        let via = profile.jump.map { ", through jump host \($0)" } ?? ""
        return "\(profile.subtitle), sign-in: \(signIn)\(via)"
    }

    static let systemPrompt = """
    You explain errors shown by Stscp, a two-pane file transfer app. Stscp drives the system OpenSSH client: one `ssh -M` \
    ControlMaster connection per site, `scp` for files, `tar` streamed over ssh for folders, and `ls`, `stat`, `mkdir`, \
    `rm`, `mv`, `find` run on the server. The reader may not be technical.

    Facts about Stscp that matter for fixes:
    - Site Manager fields: host, port, username, sign-in (SSH key/ssh-agent, or password), identity file, start folder.
    - Key sites run ssh with BatchMode=yes: nothing can prompt, so a passphrase-protected key must be loaded into ssh-agent.
    - Password sites send the password through SSH_ASKPASS, one attempt per connection.
    - New host keys are accepted automatically (StrictHostKeyChecking=accept-new); changed host keys are refused.
    - Settings: parallel transfers (1-4) share one connection; optional gzip for folder transfers.
    - The remote account needs a normal login shell; Stscp never uses sudo.

    Answer with the most likely cause in one or two plain sentences, then numbered steps to fix it. Give exact commands \
    only when they help, and say where to run them (this computer or the server). If the message alone cannot tell, name \
    the two likeliest causes and how to tell them apart. At most 180 words, plain text, no headings, no preamble.
    """

    /// The question sent with `systemPrompt`.
    static func prompt(_ report: Report, language: String) -> String {
        var text = "\(report.title)\n\nError message:\n\(report.message.trimmingCharacters(in: .whitespacesAndNewlines))\n"
        if let site = report.site {
            text += "\nSite: \(site)\n"
        }
        return text + "This computer: macOS (SwiftUI build of Stscp)\nReply in the user's language (locale \(language))."
    }

    static func ask(_ model: any LanguageModel, report: Report, language: String) async throws -> String {
        let text = try await model.complete(system: systemPrompt, prompt: prompt(report, language: language))
        guard !text.isEmpty else { throw ClaudeError("\(model.name) returned no explanation.") }
        return text
    }
}
