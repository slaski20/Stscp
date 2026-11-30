// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// AI preview (⇧F3; port of `ai_preview.rs`): a summary of a log, an explanation of a
/// configuration file, or a plain-words comparison of the local and remote version of a file.
/// Only a bounded sample of each file is read (the end of a log, the start otherwise). Binary
/// files and private keys are refused, and values of settings that look like secrets are
/// replaced before anything is sent. The model only gets text; it has no tools here.
enum AIPreview {
    /// How much of one file is read for a summary or an explanation.
    static let sampleBytes = 48 * 1024
    /// How much of each file is read for a comparison.
    static let compareBytes = 32 * 1024
    /// How much of all files together is read when several files are selected.
    static let multiTotalBytes = 96 * 1024
    /// Files sent together at most.
    static let maxFiles = 8

    /// Names of configuration files, for the check before an upload replaces one.
    static func isConfigName(_ name: String) -> Bool {
        let lower = name.lowercased()
        let extensions = [".conf", ".cfg", ".cnf", ".ini", ".yaml", ".yml", ".toml", ".json", ".xml", ".properties",
                          ".service", ".timer", ".socket", ".rules", ".vhost", ".htaccess", ".htpasswd"]
        let names = ["sshd_config", "ssh_config", "crontab", "fstab", "hosts", "sudoers", "nginx.conf", "httpd.conf",
                     "my.cnf", "php.ini", "dockerfile", "docker-compose.yml", "compose.yaml", "makefile", "caddyfile",
                     "haproxy.cfg", "interfaces", "resolv.conf", "exports", ".env.example"]
        return extensions.contains { lower.hasSuffix($0) } || names.contains(lower)
            || (lower.hasSuffix("rc") && lower.hasPrefix("."))
    }

    enum Kind: Equatable, Sendable {
        /// What happened recently, errors first (logs; with several files: across all of them).
        case summarize
        /// What the file is and what its settings do (configuration).
        case explain
        /// How the local and the remote version differ.
        case compare
        /// How several selected files differ (any side).
        case compareAll
        /// Before an upload replaces a configuration file: the changes and their risks. Samples
        /// come in pairs, the local (new) version first.
        case review

        /// Logs grow at the end, so summaries read the newest part.
        var readsFromEnd: Bool { self == .summarize }
        var sampleBytes: Int { self == .summarize || self == .explain ? AIPreview.sampleBytes : AIPreview.compareBytes }

        /// Bytes read per file when `count` files are sent together.
        func bytes(forCount count: Int) -> Int {
            count <= 2 ? sampleBytes : max(4096, min(sampleBytes, AIPreview.multiTotalBytes / count))
        }
    }

    /// The part of one file that may be sent.
    struct Sample: Equatable, Sendable {
        /// E.g. `/var/log/nginx/error.log on the server`.
        let label: String
        var text: String
        let size: Int64
        /// Only part of the file was read.
        let truncated: Bool
        let fromEnd: Bool
    }

    struct Failure: LocalizedError, Equatable {
        let message: String
        init(_ message: String) { self.message = message }
        var errorDescription: String? { message }
    }

    static let secretKeys = ["password", "passwd", "passphrase", "secret", "token", "api_key", "apikey", "api-key",
                             "private_key", "credential", "auth_key"]

    /// `password=x`, `api_key: "x"` inside a longer line, e.g. a log line or a URL query.
    private static let inlineSecret: NSRegularExpression = {
        let keys = secretKeys.map(NSRegularExpression.escapedPattern(for:)).joined(separator: "|")
        let pattern = #"([\w.-]*(?:"# + keys + #")[\w.-]*["']?\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s,;&"']+)"#
        // The pattern is fixed, so it always compiles.
        return try! NSRegularExpression(pattern: pattern, options: [.caseInsensitive])
    }()

    /// Replaces the value of `key = value` / `key: value` lines whose key names a secret, and of
    /// such pairs inside longer lines (logs, URLs).
    static func redact(_ text: String) -> (text: String, hidden: Int) {
        var hidden = 0
        let lines = text.components(separatedBy: "\n").map { line -> String in
            guard let at = line.firstIndex(where: { $0 == "=" || $0 == ":" }) else { return line }
            let key = line[..<at].trimmingCharacters(in: .whitespaces)
                .trimmingCharacters(in: CharacterSet(charactersIn: "\"'")).lowercased()
            let value = line[line.index(after: at)...].trimmingCharacters(in: .whitespaces)
            let looksLikeKey = (!key.isEmpty && key.utf8.count <= 60 && !key.contains(where: \.isWhitespace))
                || key.hasPrefix("export ") || key.hasPrefix("set ")
            if looksLikeKey, !value.isEmpty, secretKeys.contains(where: { key.contains($0) }) {
                hidden += 1
                return String(line[...at]) + " [hidden by Stscp]"
            }
            let range = NSRange(line.startIndex..., in: line)
            let found = inlineSecret.numberOfMatches(in: line, range: range)
            guard found > 0 else { return line }
            hidden += found
            return inlineSecret.stringByReplacingMatches(in: line, range: range, withTemplate: "$1[hidden by Stscp]")
        }
        return (lines.joined(separator: "\n"), hidden)
    }

    /// Checks raw text read from a file of `size` bytes and trims a cut-off line at the cut.
    static func sample(label: String, raw: String, size: Int64, fromEnd: Bool) throws -> Sample {
        let replaced = raw.unicodeScalars.filter { $0 == "\u{FFFD}" }.count
        if raw.contains("\0") || (replaced > 8 && replaced * 100 > raw.unicodeScalars.count) {
            throw Failure("\(label) is not a text file.")
        }
        if raw.contains("PRIVATE KEY-----") {
            throw Failure("\(label) looks like a private key. Stscp never sends keys.")
        }
        // Bytes, not Characters: "\r\n" is a single Character and would hide the line break.
        var bytes = Array(raw.utf8)
        let truncated = size > Int64(bytes.count)
        if truncated {
            if fromEnd {
                bytes = bytes.firstIndex(of: UInt8(ascii: "\n")).map { Array(bytes[($0 + 1)...]) } ?? []
            } else if let end = bytes.lastIndex(of: UInt8(ascii: "\n")) {
                bytes = Array(bytes[...end])
            }
        }
        return Sample(label: label, text: String(decoding: bytes, as: UTF8.self), size: size, truncated: truncated,
                      fromEnd: fromEnd)
    }

    /// Reads at most `maxBytes` of a local regular file, from the start or the end, with its size.
    static func readLocal(_ url: URL, maxBytes: Int, fromEnd: Bool) throws -> (text: String, size: Int64) {
        let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        guard values?.isRegularFile == true else { throw Failure("\(url.path) is not a regular file.") }
        do {
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            let size = Int64(try handle.seekToEnd())
            let start = fromEnd && size > Int64(maxBytes) ? size - Int64(maxBytes) : 0
            try handle.seek(toOffset: UInt64(start))
            let data = try handle.read(upToCount: maxBytes) ?? Data()
            return (String(decoding: data, as: UTF8.self), size)
        } catch {
            throw Failure("Cannot read \(url.path): \(error.localizedDescription)")
        }
    }

    static func systemPrompt(_ kind: Kind, count: Int = 1) -> String {
        switch (kind, count > 1) {
        case (.summarize, true):
            return """
            You summarize several files shown in Stscp, a file transfer app; usually they are logs. Start with the \
            problems that repeat across the files or within them: errors, failures, crashes and warnings, each with how \
            often and in which files it appears, when (as in the logs) and what it most likely means. Then say briefly \
            what differs between the files and what else they show. If there are no errors, say so. If the user asks a \
            question, answer that first. Quote short fragments in backticks. At most 350 words, plain text, no \
            headings, no preamble.
            """
        case (.explain, true), (.compareAll, _):
            return """
            You compare several files shown in Stscp, a file transfer app; usually they are configuration files. Say in \
            one sentence what they are, then how they differ, most important first: settings that differ and their \
            effect, parts only some files have, and which file stands out or looks wrong. Ignore differences in \
            whitespace or comments unless they matter. Values shown as [hidden by Stscp] were removed on purpose. If \
            the user asks a question, answer that first. Name files by their names, settings in backticks. At most 350 \
            words, plain text, no preamble.
            """
        case (.review, _):
            return """
            A user of Stscp, a file transfer app, is about to upload a configuration file from this computer and \
            replace the version on the server. Each file comes as two versions: the local one that will be uploaded and \
            the one now on the server. For each file, describe what the upload changes, in plain words, most important \
            first, and then the risks: syntax errors or broken structure, removed or changed ports, addresses, paths, \
            users or permissions, settings that could lock the user out (e.g. of SSH), stop a service or expose data, \
            and whether the server version looks newer than the local one (someone else changed it). End with one \
            line: whether it looks safe to overwrite. Ignore whitespace-only differences. Values shown as [hidden by \
            Stscp] were removed on purpose. If the user gives a focus, answer that first. At most 300 words, plain \
            text, no preamble.
            """
        case (.summarize, false):
            return """
            You summarize a file shown in Stscp, a file transfer app; usually it is a log. Start with the most important \
            problems: errors, failures, crashes and warnings, newest first, each with when it happened (as in the log), \
            how often it repeats and what it most likely means. Then one or two sentences on what else the file shows. \
            If there are no errors, say so. If the user gives a focus, answer that first. Quote short log fragments in \
            backticks. At most 250 words, plain text, no headings, no preamble.
            """
        case (.explain, false):
            return """
            You explain a file shown in Stscp, a file transfer app; usually it is a configuration file. Say in one \
            sentence what the file is for and which program reads it. Then go through the settings that matter, \
            grouped, in plain words: what each does and what its value here means. Point out anything unusual, risky \
            or likely wrong. Values shown as [hidden by Stscp] were removed on purpose; do not ask for them. If the \
            user gives a focus, answer that first. Setting names in backticks. At most 300 words, plain text, no \
            preamble.
            """
        case (.compare, _):
            return """
            You compare two versions of a file for a user of Stscp, a file transfer app: one on this computer and one \
            on the server. Describe the differences in plain words, most important first: changed settings and their \
            effect, added or removed parts, and whether one version is clearly newer. Ignore differences in whitespace \
            or line endings unless they matter, and say so if that is the only difference. Values shown as [hidden by \
            Stscp] were removed on purpose. If the user gives a focus, answer that first. At most 250 words, plain \
            text, no preamble.
            """
        }
    }

    private static func kilobytes(_ text: String) -> Int { (text.utf8.count + 1023) / 1024 }

    private static func describe(_ sample: Sample) -> String {
        let part: String
        switch (sample.truncated, sample.fromEnd) {
        case (false, _): part = "the whole file"
        case (true, true): part = "only the last \(kilobytes(sample.text)) KB"
        case (true, false): part = "only the first \(kilobytes(sample.text)) KB"
        }
        return "\(sample.label) (\(sample.size) bytes; \(part)):\n<<<\n\(sample.text)\n>>>"
    }

    /// The question sent with the kind's system prompt; secrets are already hidden.
    static func prompt(_ samples: [Sample], focus: String, language: String) -> String {
        var parts = samples.map { sample -> String in
            var redacted = sample
            redacted.text = redact(sample.text).text
            return describe(redacted)
        }
        let focus = focus.trimmingCharacters(in: .whitespacesAndNewlines)
        if !focus.isEmpty { parts.append("The user's focus: \(focus)") }
        parts.append("Reply in the user's language (locale \(language)).")
        return parts.joined(separator: "\n\n")
    }

    /// Settings values replaced before sending, over all samples.
    static func hiddenCount(_ samples: [Sample]) -> Int {
        samples.reduce(0) { $0 + redact($1.text).hidden }
    }

    /// A comparison answered without the model, when the texts are equal.
    static func identical(_ samples: [Sample]) -> String? {
        guard samples.count == 2, samples[0].text == samples[1].text else { return nil }
        if !samples[0].truncated && !samples[1].truncated { return "The two files are identical." }
        return "The first \(kilobytes(samples[0].text)) KB of both files are identical; the rest was not compared."
    }

    /// Every (local, server) pair of a review is equal.
    static func reviewUnchanged(_ samples: [Sample]) -> Bool {
        samples.count % 2 == 0 && stride(from: 0, to: samples.count, by: 2).allSatisfy { samples[$0].text == samples[$0 + 1].text }
    }

    static func ask(_ model: any LanguageModel, kind: Kind, samples: [Sample], focus: String,
                    language: String) async throws -> String {
        if kind != .summarize && kind != .explain, let answer = identical(samples) { return answer }
        if kind == .review && reviewUnchanged(samples) {
            return "The local and server versions are identical; uploading changes nothing."
        }
        if samples.allSatisfy({ $0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) {
            return "The file is empty."
        }
        let text = try await model.complete(system: systemPrompt(kind, count: samples.count),
                                            prompt: prompt(samples, focus: focus, language: language))
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw Failure("\(model.name) returned no answer.")
        }
        return text
    }
}
