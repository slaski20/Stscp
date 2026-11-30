// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Batch rename (port of `batch_rename.rs`): new names from a template and an optional
/// find/replace (plain text or a regular expression), previewed before anything is renamed.
/// The same rules work for local and remote items; only `execute`'s rename function differs.
enum BatchRename {
    enum CaseChange: Hashable {
        case keep, lower, upper
    }

    /// How new names are made, applied in this order: template, find/replace, case.
    struct Rule: Equatable {
        /// `[N]` name without extension, `[E]` extension with its dot, `[P]` parent folder name,
        /// `[C]` counter, `[C:3]` counter padded to 3 digits. Anything else is kept as typed.
        var template = "[N][E]"
        var find = ""
        var replace = ""
        var regex = false
        var ignoreCase = false
        var caseChange = CaseChange.keep
        var counterStart = 1
        var counterStep = 1
        /// Names proposed by the assistant (path → new name); they replace the template result.
        var suggested: [String: String] = [:]
    }

    /// The preview of one item.
    struct Row: Equatable, Identifiable {
        let path: String
        let oldName: String
        var newName: String
        /// Why this item will not be renamed; `nil` when it will (or is unchanged).
        var problem: String?

        var id: String { path }
        var willRename: Bool { problem == nil && newName != oldName }
        var target: String { RemotePath.join(RemotePath.parent(of: path), newName) }
    }

    /// `name.ext` → (`name`, `.ext`); a leading dot alone (`.bashrc`) is not an extension.
    static func splitExtension(_ name: String) -> (String, String) {
        guard let dot = name.lastIndex(of: "."), dot > name.startIndex else { return (name, "") }
        return (String(name[..<dot]), String(name[dot...]))
    }

    static func applyTemplate(_ template: String, name: String, parent: String, counter: Int) -> String {
        let (stem, ext) = splitExtension(name)
        var out = ""
        var rest = Substring(template)
        while let open = rest.firstIndex(of: "[") {
            out += rest[..<open]
            let after = rest[rest.index(after: open)...]
            guard let close = after.firstIndex(of: "]") else {
                out += rest[open...]
                return out
            }
            let field = String(after[..<close])
            let upper = field.uppercased()
            var value: String?
            switch upper {
            case "N": value = stem
            case "E": value = ext
            case "P": value = (parent as NSString).lastPathComponent
            case "C": value = String(counter)
            default:
                if upper.hasPrefix("C:"), let width = Int(upper.dropFirst(2)), width <= 12 {
                    let digits = String(counter)
                    value = String(repeating: "0", count: max(0, width - digits.count)) + digits
                }
            }
            out += value ?? "[\(field)]"
            rest = after[after.index(after: close)...]
        }
        return out + rest
    }

    private static func finder(_ rule: Rule) throws -> NSRegularExpression? {
        guard !rule.find.isEmpty else { return nil }
        let pattern = rule.regex ? rule.find : NSRegularExpression.escapedPattern(for: rule.find)
        do {
            return try NSRegularExpression(pattern: pattern, options: rule.ignoreCase ? [.caseInsensitive] : [])
        } catch {
            throw SSHError.commandFailed("The regular expression is not valid: \(error.localizedDescription)")
        }
    }

    /// The new name for each item, checked: empty names, `/`, duplicates within a folder, and
    /// names already taken by other items (`taken`: folder → names there that are not renamed).
    static func preview(_ paths: [String], rule: Rule, taken: [String: Set<String>]) throws -> [Row] {
        let find = try finder(rule)
        // Plain text: `$` and `\` in the replacement are literal.
        let template = rule.regex ? rule.replace : NSRegularExpression.escapedTemplate(for: rule.replace)
        var rows: [Row] = paths.enumerated().map { index, path in
            let parent = RemotePath.parent(of: path)
            let oldName = (path as NSString).lastPathComponent
            // Clamped like the Linux spin buttons, so huge values cannot overflow.
            let counter = min(max(rule.counterStart, 0), 1_000_000_000) + min(max(rule.counterStep, 1), 1_000_000) * index
            var name = rule.suggested[path] ?? applyTemplate(rule.template, name: oldName, parent: parent, counter: counter)
            if let find {
                name = find.stringByReplacingMatches(in: name, range: NSRange(name.startIndex..., in: name),
                                                     withTemplate: template)
            }
            switch rule.caseChange {
            case .keep: break
            case .lower: name = name.lowercased()
            case .upper: name = name.uppercased()
            }
            name = name.trimmingCharacters(in: .whitespaces)
            var problem: String?
            if name.isEmpty {
                problem = "The new name is empty."
            } else if name == "." || name == ".." || name.contains("/") || name.contains("\0") {
                problem = "Names cannot contain / or be . or .."
            }
            return Row(path: path, oldName: oldName, newName: name, problem: problem)
        }
        // Two items may not end up with the same name in one folder.
        var counts: [String: Int] = [:]
        for row in rows where row.problem == nil {
            counts[RemotePath.parent(of: row.path) + "\0" + row.newName, default: 0] += 1
        }
        for index in rows.indices where rows[index].problem == nil {
            let row = rows[index]
            let folder = RemotePath.parent(of: row.path)
            if counts[folder + "\0" + row.newName, default: 0] > 1 {
                rows[index].problem = "Another item gets the same name."
            } else if row.newName != row.oldName, taken[folder]?.contains(row.newName) == true {
                rows[index].problem = "An item with this name already exists."
            }
        }
        return rows
    }

    static let suggestPrompt = """
    You propose new file names for a user of Stscp, a file transfer app, from their description, e.g. "dates first", \
    "remove the camera prefixes" or "name the photos after the trip, numbered". You get the numbered current names; call \
    propose_names once with a new name for each item that should change (leave out the others). Keep extensions unless \
    asked otherwise. Names must not contain /. Stscp shows every old and new name before anything is renamed and never \
    overwrites, so do not ask for confirmation. If the request is not about renaming these items, do not call the tool; \
    reply in one short sentence in the user's language.
    """

    /// Names sent to the assistant at most.
    static let suggestLimit = 500

    static var suggestTools: JSONValue {
        [[
            "name": "propose_names",
            "description": "New names for some of the numbered items.",
            "input_schema": [
                "type": "object",
                "properties": [
                    "names": [
                        "type": "array",
                        "items": [
                            "type": "object",
                            "properties": ["item": ["type": "integer"], "new_name": ["type": "string"]],
                            "required": ["item", "new_name"],
                            "additionalProperties": false,
                        ],
                    ],
                ],
                "required": ["names"],
                "additionalProperties": false,
            ],
        ]]
    }

    /// Checks proposed names for `paths` (numbered from 1): path → new name.
    static func checkSuggestions(_ input: JSONValue, paths: [String]) throws -> [String: String] {
        var result: [String: String] = [:]
        for item in input["names"].arrayValue ?? [] {
            let index = Int(item["item"].doubleValue ?? 0)
            let name = (item["new_name"].stringValue ?? "").trimmingCharacters(in: .whitespaces)
            guard index >= 1, index <= paths.count else { throw ToolFailure("There is no item \(index).") }
            if name.isEmpty || name.contains("/") || name.contains("\0") || name == "." || name == ".." {
                throw ToolFailure("\"\(name)\" is not a valid name for item \(index).")
            }
            result[paths[index - 1]] = name
        }
        return result
    }

    /// Asks the assistant for names for `paths` (those on the AI exclusion list are left out by
    /// the caller). Only names are sent.
    static func suggest(_ model: any LanguageModel, request: String, paths: [String],
                        language: String) async throws -> ToolAnswer<[String: String]> {
        let list = paths.enumerated().map { "\($0.offset + 1). \(RemotePath.name($0.element))" }
        let prompt = "Items:\n\(list.joined(separator: "\n"))\n\nRequest: "
            + "\(request.trimmingCharacters(in: .whitespacesAndNewlines))\n\nUser's locale: \(language)"
        return try await callTool(model, system: suggestPrompt, tools: suggestTools, prompt: prompt, effort: "low") {
            try checkSuggestions($0, paths: paths)
        }
    }

    /// What `execute` did: every rename made, in order (for the operation log), and the failures.
    struct Outcome: Equatable {
        var renamed: [(from: String, to: String)] = []
        var errors: [String] = []
        /// How many items now have their new name.
        var count = 0

        static func == (lhs: Outcome, rhs: Outcome) -> Bool {
            lhs.renamed.map { [$0.from, $0.to] } == rhs.renamed.map { [$0.from, $0.to] }
                && lhs.errors == rhs.errors && lhs.count == rhs.count
        }
    }

    /// Renames the rows that will change. When one item takes a name another item gives up
    /// (`a→b`, `b→a`), every item first gets a temporary name (`.stscp-rename-<tag>-<n>`), so
    /// nothing is ever overwritten. `rename` performs a batch and answers per pair, in order
    /// (`nil` for success); it must refuse to replace an existing item.
    @MainActor
    static func execute(_ rows: [Row], tag: String,
                        rename: ([(from: String, to: String)]) async -> [String?]) async -> Outcome {
        let pairs = rows.filter(\.willRename).map { (from: $0.path, to: $0.target) }
        var outcome = Outcome()
        guard !pairs.isEmpty else { return outcome }
        let sources = Set(pairs.map(\.from))
        let twoPhase = pairs.contains { $0.from != $0.to && sources.contains($0.to) }

        func run(_ batch: [(from: String, to: String)]) async -> [Bool] {
            let results = await rename(batch)
            return batch.enumerated().map { index, pair in
                let error = index < results.count ? results[index] : "No answer from the rename."
                if let error {
                    outcome.errors.append("\((pair.from as NSString).lastPathComponent): \(error)")
                    return false
                }
                outcome.renamed.append(pair)
                return true
            }
        }

        guard twoPhase else {
            outcome.count = await run(pairs).filter { $0 }.count
            return outcome
        }
        let temporary = pairs.enumerated().map { index, pair in
            (from: pair.from, to: RemotePath.join(RemotePath.parent(of: pair.from), ".stscp-rename-\(tag)-\(index)"))
        }
        let first = await run(temporary)
        let second = pairs.indices.filter { first[$0] }.map { (from: temporary[$0].to, to: pairs[$0].to) }
        let finished = await run(second)
        outcome.count = finished.filter { $0 }.count
        // Whatever kept its temporary name goes back to the name it had.
        let back = second.indices.filter { !finished[$0] }.compactMap { index -> (from: String, to: String)? in
            guard let original = temporary.first(where: { $0.to == second[index].from }) else { return nil }
            return (from: second[index].from, to: original.from)
        }
        if !back.isEmpty { _ = await run(back) }
        return outcome
    }

    /// Renames on this Mac, refusing to replace anything (case-only renames are allowed).
    static func renameLocal(_ batch: [(from: String, to: String)]) -> [String?] {
        let fileManager = FileManager.default
        return batch.map { pair in
            if let existing = try? fileManager.attributesOfItem(atPath: pair.to) {
                // A case-only rename on a case-insensitive disk finds the item itself.
                let source = try? fileManager.attributesOfItem(atPath: pair.from)
                let same = (source?[.systemFileNumber] as? Int) == (existing[.systemFileNumber] as? Int)
                    && (source?[.systemNumber] as? Int) == (existing[.systemNumber] as? Int)
                    && source != nil
                if !same { return "An item with the new name already exists." }
            }
            do {
                try fileManager.moveItem(atPath: pair.from, toPath: pair.to)
                return nil
            } catch {
                return error.localizedDescription
            }
        }
    }
}
