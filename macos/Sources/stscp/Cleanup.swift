// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Cleanup plans for a server folder (port of `cleanup.rs`), shared by "What takes space?"
/// (`DiskUsage`) and "Duplicates and junk" (`Duplicates`). stscp finds the candidates itself
/// with fixed, read-only commands; the model only explains them and picks from that list
/// through one tool. Every proposed path is checked against the candidates, a group of
/// identical files always keeps one copy, and nothing happens before the user approves the
/// plan; approved items go to the server trash, so Undo brings them back.
enum Cleanup {
    enum Category: Equatable, Hashable, Sendable {
        case large, log, dump, cache, temporary, duplicate, emptyFolder

        var label: String {
            switch self {
            case .large: return "large file"
            case .log: return "log"
            case .dump: return "crash or memory dump"
            case .cache: return "cache"
            case .temporary: return "temporary or backup file"
            case .duplicate: return "duplicate"
            case .emptyFolder: return "empty folder"
            }
        }
    }

    /// An item stscp found that the model may propose.
    struct Candidate: Equatable, Sendable {
        /// Absolute path on the server.
        let path: String
        let isDirectory: Bool
        let size: Int64
        /// Seconds since 1970; 0 when unknown.
        let modified: Int64
        let category: Category
        /// Identical files share a group; one of them must stay.
        let group: Int?
    }

    struct PlanItem: Equatable, Sendable, Identifiable {
        let candidate: Candidate
        let reason: String
        var id: String { candidate.path }
    }

    /// A checked plan, shown with a checkbox per item.
    struct Plan: Equatable, Sendable {
        /// The model's explanation, in the user's language.
        let summary: String
        let items: [PlanItem]
        var total: Int64 { items.reduce(0) { $0 + $1.candidate.size } }
    }

    /// Which scan the plan is for.
    enum Mode: Equatable, Sendable {
        case space, duplicates
    }

    /// The scan's text for the model and the candidates it may propose.
    struct Report: Equatable, Sendable {
        let text: String
        let candidates: [Candidate]
        let hidden: Int
    }

    /// Binary units, e.g. `1.5 GB`, for the model and the plan.
    static func human(_ bytes: Int64) -> String {
        let units = ["bytes", "KB", "MB", "GB", "TB"]
        var value = Double(bytes)
        var unit = 0
        while value >= 1024, unit < units.count - 1 {
            value /= 1024
            unit += 1
        }
        return unit == 0 ? "\(bytes) bytes" : String(format: "%.1f", value) + " " + units[unit]
    }

    /// Splits script output into `#name` sections of lines.
    static func sections(_ output: String) -> [String: [String]] {
        var result: [String: [String]] = [:]
        var current = ""
        for line in output.components(separatedBy: "\n") {
            if line.hasPrefix("#"), line.count > 1, line.dropFirst().allSatisfy({ $0.isASCII && $0.isLowercase }) {
                current = String(line.dropFirst())
                result[current, default: []] = result[current] ?? []
            } else if !line.isEmpty, !current.isEmpty {
                result[current, default: []].append(line)
            }
        }
        return result
    }

    /// `<size> <mtime> <relative path>` (GNU `-printf '%s %T@ %P'` or BSD `stat -f '%z %m %N'`).
    static func record(_ line: String) -> (size: Int64, modified: Int64, path: String)? {
        let parts = line.split(separator: " ", maxSplits: 2, omittingEmptySubsequences: false)
        guard parts.count == 3, let size = Int64(parts[0]),
              let modified = parts[1].split(separator: ".", omittingEmptySubsequences: false).first.flatMap({ Int64($0) })
        else { return nil }
        var path = String(parts[2])
        if path.hasPrefix("./") { path.removeFirst(2) }
        guard !path.isEmpty, path != "." else { return nil }
        return (size, modified, path)
    }

    /// One line per candidate for the model: path, size, date, kind (and copy group).
    static func describe(_ candidates: [Candidate], utcOffsetMinutes: Int) -> String {
        candidates.map { candidate in
            let date = candidate.modified > 0
                ? String(SmartSearch.formatLocalTime(candidate.modified, utcOffsetMinutes: utcOffsetMinutes).prefix(10))
                : "?"
            let size = candidate.category == .emptyFolder ? "empty" : human(candidate.size)
            var line = "\(candidate.path)\t\(size)\t\(date)\t\(candidate.category.label)"
            if let group = candidate.group { line += "\tgroup \(group + 1)" }
            return line
        }.joined(separator: "\n")
    }

    static var tools: JSONValue {
        [[
            "name": "propose_cleanup",
            "description": "Explain the findings and propose items to delete. stscp shows the plan to the user, who chooses what is actually moved to the server trash.",
            "input_schema": [
                "type": "object",
                "properties": [
                    "summary": ["type": "string", "description": "Plain-words explanation in the user's language, at most 150 words"],
                    "items": [
                        "type": "array",
                        "description": "Items to delete; exact paths from the candidate list only. May be empty",
                        "items": [
                            "type": "object",
                            "properties": [
                                "path": ["type": "string"],
                                "reason": ["type": "string", "description": "Short reason in the user's language"],
                            ],
                            "required": ["path", "reason"],
                            "additionalProperties": false,
                        ],
                    ],
                ],
                "required": ["summary", "items"],
                "additionalProperties": false,
            ],
        ]]
    }

    static func systemPrompt(_ mode: Mode) -> String {
        switch mode {
        case .space:
            return """
            You help a user of stscp, a file transfer app, see what takes disk space on an SSH server and free some of \
            it. You get the disk, the largest folders and a list of cleanup candidates that stscp found itself with \
            fixed commands. Call propose_cleanup once. In summary, explain in plain words what takes the space and what \
            is worth doing (the largest folders, whether the disk is nearly full); if stscp's server trash \
            (.stscp-trash) is large, say that Empty Server Trash frees it. In items, propose only paths from the \
            candidate list, exactly as written: rotated or compressed old logs, crash and memory dumps, caches, \
            temporary files and old backups or large files that are clearly leftovers. Never propose databases, \
            application code, the current log of a running service, or anything that may be the only copy of the \
            user's data or that you are unsure about. Fewer good items are better than many. Items may be empty. Never \
            write shell commands.
            """
        case .duplicates:
            return """
            You help a user of stscp, a file transfer app, clean up a folder on an SSH server. stscp found, with fixed \
            commands, groups of identical files (same SHA-256 and size), empty folders and temporary files. Call \
            propose_cleanup once. In summary, say in plain words what was found and how much space the duplicates \
            waste. In items, propose only paths from the lists, exactly as written. In each group of identical files \
            keep the copy in the most sensible place (the original location rather than a backup, download, copy or \
            old folder; when unclear, the oldest) and propose the others; never propose every copy of a group. Leave \
            groups alone when the copies are needed where they are (e.g. the same file inside different projects or \
            installed packages). Propose empty folders only when they look left over, not ones programs use (log, run, \
            tmp, cache, mail, spool, .ssh). Propose temporary files such as editor backups. Items may be empty. Never \
            write shell commands.
            """
        }
    }

    /// Checks the tool input against the candidates; the error goes back to the model.
    static func checkPlan(_ input: JSONValue, candidates: [Candidate]) throws -> Plan {
        let summary = (input["summary"].stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        var byPath: [String: Candidate] = [:]
        for candidate in candidates { byPath[candidate.path] = candidate }
        var items: [PlanItem] = []
        var seen = Set<String>()
        var unknown: [String] = []
        for item in input["items"].arrayValue ?? [] {
            let path = (item["path"].stringValue ?? "").trimmingCharacters(in: .whitespaces)
            guard let candidate = byPath[path] else {
                unknown.append(path)
                continue
            }
            if seen.insert(path).inserted {
                let reason = (item["reason"].stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                items.append(PlanItem(candidate: candidate, reason: reason))
            }
        }
        if !unknown.isEmpty {
            throw ToolFailure("These paths are not in the candidate list: \(unknown.joined(separator: ", ")). "
                + "Use only listed paths, exactly as written.")
        }
        var chosen: [Int: Int] = [:]
        for group in items.compactMap(\.candidate.group) { chosen[group, default: 0] += 1 }
        for (group, count) in chosen.sorted(by: { $0.key < $1.key }) {
            if count >= candidates.filter({ $0.group == group }).count {
                throw ToolFailure("Group \(group + 1) would lose every copy; keep at least one.")
            }
        }
        // Items inside a proposed folder go with it.
        let folders = items.filter(\.candidate.isDirectory).map { $0.candidate.path + "/" }
        items.removeAll { item in folders.contains { item.candidate.path.hasPrefix($0) } }
        return Plan(summary: summary, items: items)
    }

    /// Sends the report (built by the scan, exclusions already applied) and asks for a plan.
    static func propose(_ model: any LanguageModel, mode: Mode, report: Report, question: String,
                        language: String) async throws -> ToolAnswer<Plan> {
        var prompt = report.text
        let question = question.trimmingCharacters(in: .whitespacesAndNewlines)
        if !question.isEmpty { prompt += "\n\nThe user's question: \(question)" }
        prompt += "\n\nReply in the user's language (locale \(language))."
        let candidates = report.candidates
        return try await callTool(model, system: systemPrompt(mode), tools: tools, prompt: prompt, effort: "medium") {
            try checkPlan($0, candidates: candidates)
        }
    }
}
