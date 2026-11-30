// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Smart search on the server (⌘⇧F; port of `smart_search.rs`). The model turns a request such
/// as "files larger than 500 MB changed yesterday" into the fields of a `FindQuery` through a
/// single tool; it never writes command text. The app checks the fields, shows the resulting
/// `find` command, and runs the search only after the user accepts it, through
/// `SSHSession.find` with every argument quoted. Results go to the remote panel.
enum SmartSearch {
    /// Matches shown in the panel at most.
    static let resultLimit = 1000
    static let defaultDepth = 12
    static let maxDepth = 30
    private static let maxTurns = 3

    struct Context: Sendable {
        /// Local date and time for the model, e.g. `2026-11-22 13:40 (Sunday, UTC+01:00)`.
        let now: String
        /// The same moment as seconds since 1970 and the local UTC offset, for date ranges.
        let nowEpoch: Int64
        let utcOffsetMinutes: Int
        let language: String
        /// `user@host:port`
        let site: String
        var home: String
        /// The remote panel's folder: the default place to search and the base of relative paths.
        let folder: String

        var describe: String {
            "Current date and time: \(now)\nUser's locale: \(language)\nServer: \(site)\n- home folder: \(home)\n"
                + "- remote panel folder: \(folder)"
        }

        func resolve(_ raw: String) -> String? {
            let raw = raw.trimmingCharacters(in: .whitespaces)
            if raw.contains("\0") { return nil }
            let expanded: String
            if raw.isEmpty {
                expanded = folder
            } else if raw == "~" {
                expanded = home
            } else if raw.hasPrefix("~/") {
                expanded = RemotePath.join(home, String(raw.dropFirst(2)))
            } else {
                expanded = raw
            }
            let resolved = RemotePath.resolve(expanded, relativeTo: folder)
            return resolved.hasPrefix("/") ? resolved : nil
        }
    }

    /// A checked search, ready to show and run.
    struct Plan: Equatable, Sendable {
        let query: FindQuery
        /// The model's one-sentence description, in the user's language.
        let summary: String
        /// The command shown before the search runs.
        var command: String { query.displayCommand }
    }

    enum Outcome: Equatable, Sendable {
        case plan(Plan)
        /// The model answered in words, e.g. the request is not a search.
        case message(String)
    }

    struct Failure: LocalizedError, Equatable {
        let message: String
        init(_ message: String) { self.message = message }
        var errorDescription: String? { message }
    }

    static let systemPrompt = """
    You turn a request for files on an SSH server into one call of the search_files tool. Stscp builds and runs the \
    find command from your fields itself and shows it to the user first, so never write shell commands and never ask \
    for confirmation.

    Rules:
    - Search the remote panel folder unless the request names another place; ~ is the server's home folder.
    - Sizes are strings with a unit, e.g. "500 MB", "1.5 GB", "200 KB". Units are binary: 1 MB = 1024 KB.
    - Dates: use modified_after and modified_before with local times "YYYY-MM-DD HH:MM" computed from the current date \
    in the context. "Yesterday" is modified_after yesterday 00:00 and modified_before today 00:00; "today" is \
    modified_after today 00:00. For spans such as "the last 3 days" or "older than a week" use modified_within_days or \
    modified_older_than_days.
    - Name patterns are shell globs matched against names only, e.g. *.log; logs usually also need *.log.* and *.gz.
    - Skip noise folders (.git, node_modules) only when the request implies it.
    - If the request is not a search for files, or is too unclear, do not call the tool; reply in one short sentence.
    - Write the summary in the user's language.
    """

    static var tools: JSONValue {
        [[
            "name": "search_files",
            "description": "Search one folder on the server and its subfolders. All given filters must match.",
            "input_schema": [
                "type": "object",
                "properties": [
                    "summary": ["type": "string", "description": "One sentence, in the user's language, saying what is searched for and where"],
                    "path": ["type": "string", "description": "Absolute folder on the server, or ~ for the home folder. Default: the remote panel folder"],
                    "name_patterns": ["type": "array", "items": ["type": "string"], "description": "Glob patterns for names; any may match"],
                    "exclude_names": ["type": "array", "items": ["type": "string"], "description": "Names (globs) of files or folders to skip entirely"],
                    "kind": ["type": "string", "enum": ["file", "directory", "any"], "description": "Default: any. Size filters always mean files"],
                    "larger_than": ["type": "string", "description": "Only files larger than this, e.g. \"500 MB\""],
                    "smaller_than": ["type": "string", "description": "Only files smaller than this, e.g. \"10 KB\""],
                    "modified_after": ["type": "string", "description": "Local time \"YYYY-MM-DD HH:MM\": only items modified after it"],
                    "modified_before": ["type": "string", "description": "Local time \"YYYY-MM-DD HH:MM\": only items modified before it"],
                    "modified_within_days": ["type": "number", "description": "Only items modified less than this many days ago"],
                    "modified_older_than_days": ["type": "number", "description": "Only items modified more than this many days ago"],
                    "max_depth": ["type": "integer", "description": "1 = only the folder itself; default 12, at most 30"],
                ],
                "required": ["summary"],
                "additionalProperties": false,
            ],
        ]]
    }

    /// A size such as `500 MB`, `1.5G`, `200k` or a plain byte count; units are binary.
    static func parseSize(_ value: JSONValue) throws -> Int64? {
        if value.isNull { return nil }
        if let bytes = value.doubleValue {
            guard bytes.isFinite, bytes >= 0 else { throw Failure("A size must not be negative.") }
            return Int64(bytes)
        }
        guard let text = value.stringValue else { throw Failure("A size must be a string such as \"500 MB\".") }
        let compact = text.filter { !$0.isWhitespace }.lowercased()
        let split = compact.firstIndex { !($0.isASCII && ($0.isNumber || $0 == "." || $0 == ",")) } ?? compact.endIndex
        guard let number = Double(compact[..<split].replacingOccurrences(of: ",", with: ".")) else {
            throw Failure("Cannot read the size \"\(text)\".")
        }
        let factor: Double
        switch compact[split...] {
        case "", "b", "byte", "bytes": factor = 1
        case "k", "kb", "kib": factor = 1024
        case "m", "mb", "mib": factor = pow(1024, 2)
        case "g", "gb", "gib": factor = pow(1024, 3)
        case "t", "tb", "tib": factor = pow(1024, 4)
        default: throw Failure("Unknown size unit in \"\(text)\"; use KB, MB, GB or TB.")
        }
        let bytes = number * factor
        guard bytes.isFinite, bytes >= 0 else { throw Failure("Cannot read the size \"\(text)\".") }
        return Int64(bytes.rounded())
    }

    /// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
    static func daysFromCivil(year: Int64, month: Int64, day: Int64) -> Int64 {
        let y = month <= 2 ? year - 1 : year
        let era = (y >= 0 ? y : y - 399) / 400
        let yoe = y - era * 400
        let mp = (month + 9) % 12
        let doy = (153 * mp + 2) / 5 + day - 1
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy
        return era * 146_097 + doe - 719_468
    }

    /// The date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
    static func civilFromDays(_ days: Int64) -> (year: Int64, month: Int64, day: Int64) {
        let z = days + 719_468
        let era = (z >= 0 ? z : z - 146_096) / 146_097
        let doe = z - era * 146_097
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100)
        let mp = (5 * doy + 2) / 153
        let day = doy - (153 * mp + 2) / 5 + 1
        let month = mp < 10 ? mp + 3 : mp - 9
        return (month <= 2 ? yoe + era * 400 + 1 : yoe + era * 400, month, day)
    }

    /// Seconds since 1970 as local `YYYY-MM-DD HH:MM`.
    static func formatLocalTime(_ epoch: Int64, utcOffsetMinutes: Int) -> String {
        let local = epoch + Int64(utcOffsetMinutes) * 60
        var days = local / 86_400
        var seconds = local % 86_400
        if seconds < 0 {
            seconds += 86_400
            days -= 1
        }
        let (year, month, day) = civilFromDays(days)
        return String(format: "%04lld-%02lld-%02lld %02lld:%02lld", year, month, day, seconds / 3600, seconds % 3600 / 60)
    }

    /// `YYYY-MM-DD HH:MM` (or `YYYY-MM-DD`, meaning midnight) in local time as seconds since 1970.
    static func parseLocalTime(_ text: String, utcOffsetMinutes: Int) -> Int64? {
        let text = text.trimmingCharacters(in: .whitespaces).replacingOccurrences(of: "T", with: " ")
        let halves = text.split(separator: " ", maxSplits: 1).map(String.init)
        guard let date = halves.first else { return nil }
        let time = halves.count > 1 ? halves[1].trimmingCharacters(in: .whitespaces) : "00:00"
        let dateParts = date.split(separator: "-", omittingEmptySubsequences: false).map { Int64($0) }
        let timeParts = time.split(separator: ":", omittingEmptySubsequences: false).map { Int64($0) }
        guard dateParts.count == 3, let year = dateParts[0], let month = dateParts[1], let day = dateParts[2],
              (1...2).contains(timeParts.count), let hour = timeParts[0] else { return nil }
        let minute = timeParts.count > 1 ? timeParts[1] : 0
        guard let minute, (1...12).contains(month), (1...31).contains(day), (0...24).contains(hour),
              (0..<60).contains(minute) else { return nil }
        let local = daysFromCivil(year: year, month: month, day: day) * 86_400 + hour * 3600 + minute * 60
        return local - Int64(utcOffsetMinutes) * 60
    }

    private static func names(_ value: JSONValue, _ what: String) throws -> [String] {
        var result: [String] = []
        for item in value.arrayValue ?? [] {
            let text = (item.stringValue ?? "").trimmingCharacters(in: .whitespaces)
            if text.isEmpty { continue }
            if text.contains("/") || text.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) {
                throw Failure("\(what) match names only, without /: \"\(text)\".")
            }
            result.append(text)
        }
        return result
    }

    private static func dayCount(_ value: JSONValue) throws -> Double? {
        if value.isNull { return nil }
        guard let days = value.doubleValue, days.isFinite, days >= 0 else {
            throw Failure("Day counts must be positive numbers.")
        }
        return days
    }

    /// Checks the tool input and turns it into a query. Errors go back to the model.
    static func build(_ input: JSONValue, context: Context) throws -> Plan {
        guard let path = context.resolve(input["path"].stringValue ?? "") else { throw Failure("The path is not valid.") }
        var query = FindQuery(path: path)
        query.namePatterns = try names(input["name_patterns"], "Name patterns")
        query.excludeNames = try names(input["exclude_names"], "Excluded names")
        switch input["kind"].stringValue {
        case "file": query.kind = .file
        case "directory": query.kind = .directory
        default: query.kind = .any
        }
        query.largerThanBytes = try parseSize(input["larger_than"])
        query.smallerThanBytes = try parseSize(input["smaller_than"])
        if let low = query.largerThanBytes, let high = query.smallerThanBytes, low >= high {
            throw Failure("larger_than must be less than smaller_than.")
        }

        let now = context.nowEpoch
        func time(_ key: String) throws -> Int64? {
            guard let text = input[key].stringValue?.trimmingCharacters(in: .whitespaces), !text.isEmpty else { return nil }
            guard let value = parseLocalTime(text, utcOffsetMinutes: context.utcOffsetMinutes) else {
                throw Failure("\(key) must look like \"YYYY-MM-DD HH:MM\", not \"\(text)\".")
            }
            return value
        }
        var within: Int?
        var older: Int?
        if let after = try time("modified_after") {
            guard after < now else { throw Failure("modified_after is in the future.") }
            within = Int((now - after + 59) / 60)
        }
        // A limit at or after now excludes nothing.
        if let before = try time("modified_before"), before < now {
            older = Int((now - before) / 60)
        }
        if let days = try dayCount(input["modified_within_days"]) {
            let minutes = Int((days * 1440).rounded(.up))
            within = min(within ?? minutes, minutes)
        }
        if let days = try dayCount(input["modified_older_than_days"]) {
            let minutes = Int((days * 1440).rounded(.down))
            older = max(older ?? minutes, minutes)
        }
        if let within, let older, within <= older {
            throw Failure("The date range is empty: the start must be before the end.")
        }
        query.modifiedWithinMinutes = within
        query.modifiedOlderThanMinutes = older
        query.maxDepth = input["max_depth"].doubleValue.map { min(maxDepth, max(1, Int($0))) } ?? defaultDepth
        let summary = (input["summary"].stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return Plan(query: query, summary: summary)
    }

    /// Asks the model for the search; nothing runs on the server here.
    static func prepare(model: any LanguageModel, context: Context, request: String) async throws -> Outcome {
        let name = model.name
        var messages = [model.userMessage(
            "\(context.describe)\n\nRequest: \(request.trimmingCharacters(in: .whitespacesAndNewlines))")]
        for _ in 0..<maxTurns {
            let turn = try await model.chat(system: systemPrompt, tools: tools, messages: messages, effort: "low")
            try Task.checkCancellation()
            if turn.stop == .refusal { throw Failure("\(name) declined this request.") }
            messages.append(turn.message)
            if turn.calls.isEmpty {
                if turn.stop == .maxTokens { throw Failure("\(name)'s answer was cut off. Try a shorter request.") }
                return .message(turn.text.isEmpty ? "\(name) did not suggest a search." : turn.text)
            }
            var results: [(ToolCall, Result<String, Error>)] = []
            for call in turn.calls {
                guard call.name == "search_files" else {
                    results.append((call, .failure(Failure("Unknown tool \(call.name)."))))
                    continue
                }
                do {
                    return .plan(try build(call.input, context: context))
                } catch {
                    let message = error.localizedDescription
                    results.append((call, .failure(Failure("\(message) Fix the fields and call search_files again."))))
                }
            }
            messages += model.toolResults(results)
        }
        throw Failure("\(name) could not put together a valid search. Try saying it differently.")
    }
}
