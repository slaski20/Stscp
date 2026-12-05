// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Logs in a time window (port of `log_window.rs`): "what happened on the server yesterday at
/// 3:00?". The model only fills the fields of one tool (folder, start, end, name patterns); stscp
/// shows the `find` command for the log files changed since then and, after the user accepts it,
/// reads only the lines containing a timestamp from the window (`grep -F` with fixed timestamp
/// prefixes, read-only, every value quoted). Those lines, with secret values hidden, go to the
/// model for the answer.
enum LogWindow {
    /// The longest window.
    static let maxHours: Int64 = 48
    /// Log files found at most.
    static let fileLimit = 200
    /// Log files read at most.
    static let readFiles = 30
    /// Lines read from all files together, at most.
    static let totalBytes = 64 * 1024
    static let minPerFile = 4 * 1024
    static let defaultPatterns = ["*log", "*.log", "*.log.[0-9]", "*_log", "syslog*", "messages*", "secure*", "*.err",
                                  "*.out", "error_log*", "access_log*"]
    static let compressed = [".gz", ".bz2", ".xz", ".zst", ".zip", ".lz4"]
    static let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]

    /// `$1` the newline-separated prefixes, `$2` bytes per file, the rest the files. Prints, per
    /// file, a record separator (0x1e) with its path, then its matching lines.
    static let script = #"""
    p=$1; n=$2; shift 2
    for f do printf '\036%s\n' "$f"; LC_ALL=C grep -F -I -h -e "$p" -- "$f" 2>/dev/null | head -c "$n"; done
    exit 0
    """#

    /// A checked window, ready to show and run.
    struct Query: Equatable, Sendable {
        /// The model's one-sentence description, in the user's language.
        let summary: String
        let folder: String
        /// Wall-clock times as written in the logs, as seconds since 1970 read as UTC.
        let start: Int64
        let end: Int64
        let namePatterns: [String]
        /// Which files to search on the server.
        let find: FindQuery

        var window: String {
            SmartSearch.formatLocalTime(start, utcOffsetMinutes: 0) + " – "
                + SmartSearch.formatLocalTime(end, utcOffsetMinutes: 0)
        }

        /// Timestamp prefixes of the window in the usual log formats (syslog, ISO 8601, nginx
        /// error logs, Apache/nginx access logs): per minute for up to two hours, per hour otherwise.
        var prefixes: [String] {
            let byMinute = end - start <= 2 * 3600
            let step: Int64 = byMinute ? 60 : 3600
            var time = start - ((start % step) + step) % step
            var result: [String] = []
            while time < end {
                let days = time >= 0 ? time / 86_400 : (time - 86_399) / 86_400
                let (year, month, day) = SmartSearch.civilFromDays(days)
                let seconds = time - days * 86_400
                let (hour, minute) = (seconds / 3600, seconds % 3600 / 60)
                let mon = LogWindow.months[Int(month) - 1]
                let tail = byMinute ? String(format: "%02lld:%02lld", hour, minute) : String(format: "%02lld:", hour)
                let y = String(format: "%04lld", year), m = String(format: "%02lld", month)
                let d = String(format: "%02lld", day), padded = String(format: "%2lld", day)
                result.append("\(mon) \(padded) \(tail)")
                result.append("\(y)-\(m)-\(d)T\(tail)")
                result.append("\(y)-\(m)-\(d) \(tail)")
                result.append("\(y)/\(m)/\(d) \(tail)")
                result.append("\(d)/\(mon)/\(y):\(tail)")
                time += step
            }
            return result
        }
    }

    /// Lines found in one file.
    struct Fragment: Equatable, Sendable {
        let path: String
        let text: String
        /// More lines matched than were read.
        let truncated: Bool
    }

    /// Bytes read per file when `count` files are read.
    static func perFile(_ count: Int) -> Int { max(minPerFile, totalBytes / max(count, 1)) }

    /// Compressed archives cannot be searched with `grep`.
    static func isReadable(_ path: String) -> Bool { !compressed.contains { path.hasSuffix($0) } }

    /// Reads the script's output; `limit` is the byte count per file it was given.
    static func parseFragments(_ output: String, limit: Int) -> [Fragment] {
        output.components(separatedBy: "\u{1e}").compactMap { record in
            guard let newline = record.firstIndex(of: "\n") else { return nil }
            let path = String(record[..<newline])
            var bytes = Array(record[record.index(after: newline)...].utf8)
            let truncated = bytes.count >= limit
            if truncated {
                bytes = bytes.lastIndex(of: UInt8(ascii: "\n")).map { Array(bytes[...$0]) } ?? []
            }
            return path.isEmpty ? nil : Fragment(path: path, text: String(decoding: bytes, as: UTF8.self), truncated: truncated)
        }
    }

    static let systemPrompt = """
    You turn a question about what happened on an SSH server at some time into one call of the log_window tool. stscp \
    then finds the log files changed since then and reads only the lines whose timestamps fall in the window; it shows \
    the user the command first, so never write shell commands.

    Rules:
    - start and end are wall-clock times "YYYY-MM-DD HH:MM" as written in the server's logs, computed from the current \
    date in the context. "Yesterday at 3:00" means about 02:30 to 03:30 yesterday; a whole day is 00:00 to 24:00. The \
    window is at most 48 hours and must have started already.
    - folder is where the logs are: /var/log unless the request names another place; ~ is the server's home folder.
    - name_patterns are shell globs for log file names, e.g. *.log or syslog*; leave them out to use the usual log names.
    - If the request is not about a time on the server, or is too unclear, do not call the tool; reply in one short \
    sentence.
    - Write the summary in the user's language.
    """

    static var tools: JSONValue {
        [[
            "name": "log_window",
            "description": "Read the server's log lines from a time window.",
            "input_schema": [
                "type": "object",
                "properties": [
                    "summary": ["type": "string", "description": "One sentence in the user's language: which time and which logs"],
                    "folder": ["type": "string", "description": "Absolute folder with the logs, or ~. Default /var/log"],
                    "start": ["type": "string", "description": "\"YYYY-MM-DD HH:MM\""],
                    "end": ["type": "string", "description": "\"YYYY-MM-DD HH:MM\""],
                    "name_patterns": ["type": "array", "items": ["type": "string"], "description": "Glob patterns for log file names"],
                ],
                "required": ["summary", "start", "end"],
                "additionalProperties": false,
            ],
        ]]
    }

    /// Checks the tool input; the error goes back to the model.
    static func build(_ input: JSONValue, context: SmartSearch.Context) throws -> Query {
        func time(_ key: String) throws -> Int64 {
            let text = (input[key].stringValue ?? "").trimmingCharacters(in: .whitespaces)
            guard let value = SmartSearch.parseLocalTime(text, utcOffsetMinutes: 0) else {
                throw ToolFailure("\(key) must look like \"YYYY-MM-DD HH:MM\", not \"\(text)\".")
            }
            return value
        }
        let start = try time("start"), end = try time("end")
        guard end > start else { throw ToolFailure("end must be after start.") }
        guard end - start <= maxHours * 3600 else { throw ToolFailure("The window may be at most \(maxHours) hours.") }
        // The logs' clock may differ from this computer's; a day of margin keeps every file that
        // could hold lines from the window.
        let startHere = start - Int64(context.utcOffsetMinutes) * 60
        guard startHere <= context.nowEpoch + 86_400 else { throw ToolFailure("The window has not started yet.") }
        let rawFolder = (input["folder"].stringValue ?? "").trimmingCharacters(in: .whitespaces)
        guard let folder = context.resolve(rawFolder.isEmpty ? "/var/log" : rawFolder) else {
            throw ToolFailure("The folder is not valid.")
        }
        var patterns: [String] = []
        for pattern in input["name_patterns"].arrayValue ?? [] {
            let text = (pattern.stringValue ?? "").trimmingCharacters(in: .whitespaces)
            if text.contains("/") || text.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) {
                throw ToolFailure("Name patterns match names only, without /: \"\(text)\".")
            }
            if !text.isEmpty { patterns.append(text) }
        }
        if patterns.isEmpty { patterns = defaultPatterns }
        var find = FindQuery(path: folder)
        find.kind = .file
        find.namePatterns = patterns
        find.maxDepth = 4
        let minutes = (max(context.nowEpoch - startHere, 0) + 59) / 60
        find.modifiedWithinMinutes = Int(minutes) + 1440
        let summary = (input["summary"].stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return Query(summary: summary, folder: folder, start: start, end: end, namePatterns: patterns, find: find)
    }

    /// Asks the model for the window; nothing runs on the server here.
    static func prepare(_ model: any LanguageModel, context: SmartSearch.Context,
                        request: String) async throws -> ToolAnswer<Query> {
        let prompt = "\(context.describe)\n\nRequest: \(request.trimmingCharacters(in: .whitespacesAndNewlines))"
        return try await callTool(model, system: systemPrompt, tools: tools, prompt: prompt, effort: "low") {
            try build($0, context: context)
        }
    }

    static let answerPrompt = """
    You tell a user of stscp, a file transfer app, what happened on an SSH server in a time window. You get the window, \
    the log files changed since then, and the log lines stscp read whose timestamps fall in the window (lines without a \
    timestamp, such as continuations, are not included; long files were cut). Describe what happened in time order, the \
    important things first: errors, failures, crashes, restarts, logins and attacks, unusual load. Say which file each \
    comes from and quote short fragments in backticks. If the lines show nothing unusual, say so; if no lines were found, \
    say what that may mean (a different clock or log location). Values shown as [hidden by stscp] were removed on \
    purpose. Answer the user's question first. At most 300 words, plain text, no headings, no preamble.
    """

    /// The text sent with the answer prompt; secrets are hidden.
    static func answerText(_ query: Query, request: String, files: [String], fragments: [Fragment],
                           language: String) -> String {
        var parts = [
            "The user's question: \(request.trimmingCharacters(in: .whitespacesAndNewlines))",
            "Window (server clock): \(query.window)",
            "Log files in \(query.folder) changed since then (\(files.count)):\n\(files.joined(separator: "\n"))",
        ]
        for fragment in fragments {
            let text = AIPreview.redact(fragment.text).text
            if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                parts.append("\(fragment.path): no lines in the window.")
            } else {
                let cut = fragment.truncated ? " (cut; more lines matched)" : ""
                var body = text
                while body.hasSuffix("\n") { body.removeLast() }
                parts.append("\(fragment.path)\(cut):\n<<<\n\(body)\n>>>")
            }
        }
        parts.append("Reply in the user's language (locale \(language)).")
        return parts.joined(separator: "\n\n")
    }

    static func answer(_ model: any LanguageModel, query: Query, request: String, files: [String],
                       fragments: [Fragment], language: String) async throws -> String {
        let text = try await model.complete(system: answerPrompt, prompt: answerText(
            query, request: request, files: files, fragments: fragments, language: language))
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw ToolFailure("\(model.name) returned no answer.")
        }
        return text
    }
}
