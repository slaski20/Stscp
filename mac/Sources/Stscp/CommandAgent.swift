// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
#if canImport(Darwin)
import Darwin
#else
import Glibc
#endif

/// The natural-language command bar (⌘K; port of `command_agent.rs`).
///
/// Claude first inspects the panels through read-only tools (`list_directory`, `find_files`),
/// which the app runs itself with fixed commands; Claude never runs shell text. It then calls
/// `propose_plan`. The app checks every proposed action against what it actually saw and
/// returns a `Plan` that the user approves item by item; execution happens elsewhere, through
/// the transfer queue and its overwrite questions. Nothing here changes any file.
enum CommandAgent {
    static let maxTurns = 12
    static let listLimit = 400
    static let findLimit = 300
    static let maxActions = 500

    enum Side: String, Hashable, Sendable {
        case local
        case remote

        var place: String { self == .local ? "on this computer" : "on the server" }
        var other: Side { self == .local ? .remote : .local }
    }

    struct Entry: Equatable, Sendable {
        let path: String
        let isDirectory: Bool
        let size: Int64?
        let modified: String
    }

    // MARK: - Context

    struct RemoteContext: Sendable {
        /// `user@host:port`
        var site: String
        var home: String
        var folder: String
        var selection: [String]
    }

    struct Context: Sendable {
        /// Local date, time and UTC offset, e.g. `2026-11-22 13:40 (Sunday, UTC+01:00)`.
        var now: String
        var language: String
        var localHome: String
        /// Well-known folders such as ("Downloads", "/Users/me/Downloads").
        var localPlaces: [(String, String)]
        var localFolder: String
        var localSelection: [String]
        var remote: RemoteContext?
        var active: Side
        /// Settings > Never send to the AI: matches are left out of everything the model sees.
        var exclusions = AIExclusions([])

        var describe: String {
            var lines = [
                "Current date and time: \(now)",
                "User's locale: \(language)",
                "Active panel: \(active == .local ? "local (this computer)" : "remote (the server)")",
                "",
                "This computer:",
                "- home folder: \(localHome)",
            ]
            for (name, path) in localPlaces where !excluded(.local, path) {
                lines.append("- \(name) folder: \(path)")
            }
            lines.append("- local panel folder: \(shown(.local, localFolder))")
            lines.append("- selected in the local panel: \(selectionText(.local, localSelection))")
            lines.append("")
            if let remote {
                lines.append("Server: connected to \(remote.site)")
                lines.append("- home folder: \(remote.home)")
                lines.append("- remote panel folder: \(shown(.remote, remote.folder))")
                lines.append("- selected in the remote panel: \(selectionText(.remote, remote.selection))")
            } else {
                lines.append("Server: not connected (only local actions are possible).")
            }
            return lines.joined(separator: "\n")
        }

        /// Whether `path` on `side` is on the exclusion list (`~` patterns use that side's home).
        func excluded(_ side: Side, _ path: String) -> Bool {
            exclusions.excludes(path, home: home(side))
        }

        private func shown(_ side: Side, _ path: String) -> String {
            excluded(side, path) ? "(hidden: on the user's AI exclusion list)" : path
        }

        private func selectionText(_ side: Side, _ paths: [String]) -> String {
            let visible = paths.filter { !excluded(side, $0) }
            let text = CommandAgent.selectionText(visible)
            let hidden = paths.count - visible.count
            return hidden == 0 ? text : "\(text) (and \(hidden) hidden by the user's AI exclusion list)"
        }

        func folder(_ side: Side) -> String? {
            side == .local ? localFolder : remote?.folder
        }

        func home(_ side: Side) -> String? {
            side == .local ? localHome : remote?.home
        }

        /// Absolute, normalized path; `~` means that side's home, relative paths start at its panel folder.
        func resolve(_ side: Side, _ raw: String) -> String? {
            let raw = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty, !raw.contains("\0") else { return nil }
            let expanded: String
            if raw == "~" {
                guard let home = home(side) else { return nil }
                expanded = home
            } else if raw.hasPrefix("~/") {
                guard let home = home(side) else { return nil }
                expanded = RemotePath.join(home, String(raw.dropFirst(2)))
            } else {
                expanded = raw
            }
            guard let folder = folder(side) else { return nil }
            return RemotePath.resolve(expanded, relativeTo: folder)
        }
    }

    static func selectionText(_ paths: [String]) -> String {
        guard !paths.isEmpty else { return "nothing" }
        let shown = paths.prefix(20).joined(separator: ", ")
        return paths.count > 20 ? "\(shown) and \(paths.count - 20) more" : shown
    }

    // MARK: - Prompt and tools

    static let systemPrompt = """
    You are the command bar of Stscp, a two-pane file manager. The local panel shows this computer; the remote panel \
    shows a server connected over SSH. Turn the user's request into a plan of file operations.

    How to work:
    1. Check the real state first with list_directory and find_files. Never guess paths, names, sizes or dates: every \
    source path in the plan must come from a tool result in this conversation.
    2. Then call propose_plan once with the complete list of actions. Nothing runs until the user approves the plan in \
    the app, so do not ask for confirmation yourself. The app also asks before overwriting existing files.
    3. If the request is unclear, cannot be done with the available actions, or nothing matches, do not call \
    propose_plan. Reply in one or two short sentences instead, for example that no matching files were found and where \
    you looked.

    Actions: download (server to this computer), upload (this computer to server), delete_remote (moves to the \
    server trash; the user can undo it) and \
    delete_local (moves to the Trash). Folders transfer with everything inside; use exclude to skip names such as \
    node_modules or .git anywhere inside a transferred folder. Set move only when the user asks to move. There is no \
    rename, no copy within one side and no way to run commands.

    Interpreting requests:
    - "this folder" or "here" means the selected folder of the active panel when exactly one folder is selected, \
    otherwise the active panel's current folder. "these files" means the selection.
    - Folder names may be localized. For example Polish "Pobrane" is Downloads, "Pulpit" or "Biurko" is Desktop, \
    "Dokumenty" is Documents, "Obrazy" is Pictures. The context lists the real paths.
    - Relative dates such as "the last 3 days" or "older than a week" count from the current date in the context; \
    use modified_within_days and modified_older_than_days.
    - When the user asks for files matching a condition, use one action per matching file. When they ask for a whole \
    folder, use one action for the folder.
    - Write the plan summary, and any reply, in the user's language.
    """

    static var tools: JSONValue {
        let side: JSONValue = ["type": "string", "enum": ["local", "remote"],
                               "description": "local = this computer, remote = the connected server"]
        return [
            [
                "name": "list_directory",
                "description": "List the entries of one folder (not recursive). Returns kind, size in bytes, modification time and full path of each entry.",
                "input_schema": [
                    "type": "object",
                    "properties": ["side": side, "path": ["type": "string", "description": "Absolute folder path, or ~ for the home folder"]],
                    "required": ["side", "path"],
                    "additionalProperties": false,
                ],
            ],
            [
                "name": "find_files",
                "description": "Search a folder and its subfolders. Filters combine: name patterns (any may match), kind, size, modification age. Returns at most 300 matches with full paths.",
                "input_schema": [
                    "type": "object",
                    "properties": [
                        "side": side,
                        "path": ["type": "string", "description": "Absolute folder to search in"],
                        "name_patterns": ["type": "array", "items": ["type": "string"], "description": "Glob patterns for names, e.g. *.log, access.log*"],
                        "exclude_names": ["type": "array", "items": ["type": "string"], "description": "Names (globs) of files or folders to skip entirely, e.g. .git, node_modules"],
                        "kind": ["type": "string", "enum": ["file", "directory", "any"], "description": "Default: any"],
                        "modified_within_days": ["type": "number", "description": "Only items modified less than this many days ago"],
                        "modified_older_than_days": ["type": "number", "description": "Only items modified more than this many days ago"],
                        "max_depth": ["type": "integer", "description": "1 = only the folder itself; default 5, at most 10"],
                        "larger_than_bytes": ["type": "number", "description": "Only files larger than this many bytes (1 MB = 1048576)"],
                        "smaller_than_bytes": ["type": "number", "description": "Only files smaller than this many bytes"],
                    ],
                    "required": ["side", "path"],
                    "additionalProperties": false,
                ],
            ],
            [
                "name": "propose_plan",
                "description": "Show the final plan to the user for approval. Call once, after checking the state with the other tools. Nothing runs until the user approves it.",
                "input_schema": [
                    "type": "object",
                    "properties": [
                        "summary": ["type": "string", "description": "One or two sentences, in the user's language, saying what the plan does"],
                        "actions": [
                            "type": "array",
                            "items": [
                                "type": "object",
                                "properties": [
                                    "type": ["type": "string", "enum": ["download", "upload", "delete_remote", "delete_local"]],
                                    "path": ["type": "string", "description": "Absolute source path: on the server for download and delete_remote, on this computer for upload and delete_local"],
                                    "destination": ["type": "string", "description": "download: absolute local folder to put the item in; upload: absolute server folder. Not used for deletes."],
                                    "exclude": ["type": "array", "items": ["type": "string"], "description": "Folder transfers only: names or globs to skip anywhere inside the folder"],
                                    "move": ["type": "boolean", "description": "Remove the source after its copy is verified. Only when the user asked to move."],
                                ],
                                "required": ["type", "path"],
                                "additionalProperties": false,
                            ],
                        ],
                    ],
                    "required": ["summary", "actions"],
                    "additionalProperties": false,
                ],
            ],
        ]
    }

    // MARK: - Plans

    enum ActionKind: String, Hashable, Sendable {
        case download
        case upload
        case deleteRemote = "delete_remote"
        case deleteLocal = "delete_local"

        var sourceSide: Side { self == .download || self == .deleteRemote ? .remote : .local }
        var isTransfer: Bool { self == .download || self == .upload }
        var isDelete: Bool { !isTransfer }
    }

    /// One checked action of a plan. Items with a `problem` cannot run and start unchecked.
    struct PlanItem: Identifiable, Equatable, Sendable {
        let id = UUID()
        let kind: ActionKind
        var source: String
        /// Transfers: the folder the item goes into, and the item's full path there.
        var destinationFolder: String?
        var destination: String?
        var isDirectory = false
        var size: Int64?
        var exclude: [String] = []
        var isMove = false
        var problem: String?

        var title: String {
            let name = (source as NSString).lastPathComponent
            let what = isDirectory ? "folder \(name)" : name
            switch kind {
            case .download: return "\(isMove ? "Move here" : "Download") \(what)"
            case .upload: return "\(isMove ? "Move to server" : "Upload") \(what)"
            case .deleteRemote: return "Move \(what) to the server trash"
            case .deleteLocal: return "Move \(what) to the Trash"
            }
        }

        var detail: String {
            var parts = [source]
            if let destinationFolder { parts.append("→ \(destinationFolder)") }
            if let size { parts.append("(\(ByteCountFormatter.string(fromByteCount: size, countStyle: .file)))") }
            if !exclude.isEmpty { parts.append("skipping \(exclude.joined(separator: ", "))") }
            return parts.joined(separator: "  ")
        }

        static func == (lhs: PlanItem, rhs: PlanItem) -> Bool {
            lhs.kind == rhs.kind && lhs.source == rhs.source && lhs.destinationFolder == rhs.destinationFolder
                && lhs.destination == rhs.destination && lhs.isDirectory == rhs.isDirectory && lhs.size == rhs.size
                && lhs.exclude == rhs.exclude && lhs.isMove == rhs.isMove && lhs.problem == rhs.problem
        }
    }

    struct Plan: Equatable, Sendable {
        let summary: String
        let items: [PlanItem]
    }

    enum Outcome: Equatable, Sendable {
        case plan(Plan)
        /// Claude answered in words, e.g. nothing matched or the request was unclear.
        case message(String)
    }

    struct Failure: LocalizedError, Equatable {
        let message: String
        init(_ message: String) { self.message = message }
        var errorDescription: String? { message }
    }

    /// Everything the tools reported in this conversation, keyed by side and full path.
    struct Observed {
        private var entries: [String: Entry] = [:]

        private static func key(_ side: Side, _ path: String) -> String { "\(side.rawValue):\(path)" }

        mutating func record(_ side: Side, _ list: [Entry]) {
            for entry in list { entries[Self.key(side, entry.path)] = entry }
        }

        func get(_ side: Side, _ path: String) -> Entry? { entries[Self.key(side, path)] }
    }

    struct Proposed {
        let kind: ActionKind
        let path: String
        let destination: String?
        let exclude: [String]
        let isMove: Bool
    }

    static func parsePlan(_ input: JSONValue) throws -> (String, [Proposed]) {
        let summary = (input["summary"].stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard let actions = input["actions"].arrayValue else { throw Failure("actions must be an array") }
        guard actions.count <= maxActions else {
            throw Failure("A plan may have at most \(maxActions) actions; narrow the request.")
        }
        var proposed: [Proposed] = []
        for (index, action) in actions.enumerated() {
            guard let kind = action["type"].stringValue.flatMap(ActionKind.init(rawValue:)) else {
                throw Failure("action \(index): unknown type")
            }
            guard let path = action["path"].stringValue else { throw Failure("action \(index): path is missing") }
            let destination = action["destination"].stringValue
            if kind.isTransfer, destination == nil {
                throw Failure("action \(index): a transfer needs a destination folder")
            }
            let exclude = action["exclude"].stringArray.map { $0.trimmingCharacters(in: .whitespaces) }
            proposed.append(Proposed(kind: kind, path: path, destination: destination, exclude: exclude,
                                     isMove: action["move"].boolValue ?? false))
        }
        return (summary, proposed)
    }

    static func validExclude(_ pattern: String) -> Bool {
        !pattern.isEmpty && !pattern.contains("/")
            && !pattern.unicodeScalars.contains { CharacterSet.controlCharacters.contains($0) }
    }

    /// A delete must never take a whole home folder, the root, or a folder that contains the home.
    static func isProtected(_ path: String, home: String?) -> Bool {
        if path == "/" { return true }
        guard let home else { return false }
        return home == path || home.hasPrefix(path + "/")
    }

    /// Checks a proposal against what the tools saw and the current state of both sides.
    static func validate(workspace: CommandWorkspace, context: Context, observed: Observed,
                         summary: String, proposed: [Proposed]) async -> Plan {
        // Kinds of transfer sources and destination folders that the tools have not reported.
        var unknown: [Side: [String]] = [:]
        var resolved: [(Proposed, String?, String?)] = []
        for action in proposed {
            let side = action.kind.sourceSide
            let source = context.resolve(side, action.path)
            let folder = action.destination.flatMap { context.resolve(side.other, $0) }
            if let source, action.kind.isTransfer, observed.get(side, source) == nil {
                unknown[side, default: []].append(source)
            }
            if let folder {
                unknown[side.other, default: []].append(folder)
            }
            resolved.append((action, source, folder))
        }
        var kinds: [String: Bool?] = [:]
        var failures: [Side: String] = [:]
        func kindKey(_ side: Side, _ path: String) -> String { "\(side.rawValue):\(path)" }
        for (side, list) in unknown {
            let paths = Array(Set(list)).sorted()
            if side == .remote, context.remote == nil { continue }
            do {
                let answers = try await workspace.kinds(side, paths)
                for (path, kind) in zip(paths, answers) {
                    kinds[kindKey(side, path)] = .some(kind)
                }
            } catch {
                failures[side] = error.localizedDescription
            }
        }

        var transferSources = Set<String>()
        for (action, source, _) in resolved where action.kind.isTransfer {
            if let source { transferSources.insert(kindKey(action.kind.sourceSide, source)) }
        }
        var seen = Set<String>()
        var items: [PlanItem] = []
        for (action, source, folder) in resolved {
            let side = action.kind.sourceSide
            var item = PlanItem(kind: action.kind, source: source ?? action.path, destinationFolder: folder,
                                isMove: action.isMove && action.kind.isTransfer)
            guard seen.insert("\(action.kind.rawValue)\u{0}\(item.source)\u{0}\(folder ?? "")").inserted else { continue }
            let needsServer = side == .remote || action.kind.isTransfer
            guard let source else {
                item.problem = "The path is not valid."
                items.append(item)
                continue
            }
            if needsServer, context.remote == nil {
                item.problem = "Not connected to a server."
                items.append(item)
                continue
            }
            if context.excluded(side, source) {
                item.source = source
                item.problem = "On the AI exclusion list in Settings; the command bar does not act on it."
                items.append(item)
                continue
            }
            let known = observed.get(side, source)
            // nil: not checked; .some(nil): missing; .some(.some(isDirectory)): exists.
            let kind: Bool?? = known.map { .some($0.isDirectory) } ?? kinds[kindKey(side, source)]
            switch action.kind {
            case .deleteRemote, .deleteLocal:
                if isProtected(source, home: context.home(side)) {
                    item.problem = "Stscp does not delete the root or a home folder."
                } else if let known {
                    item.isDirectory = known.isDirectory
                    item.size = known.size
                    if transferSources.contains(kindKey(side, source)) {
                        item.problem = "This item is also transferred; use a move instead of deleting it."
                    }
                } else {
                    item.problem = "Not seen in a listing or search in this session."
                }
            case .download, .upload:
                item.size = known?.size
                switch kind {
                case .some(.some(let isDirectory)): item.isDirectory = isDirectory
                case .some(.none): item.problem = "Does not exist \(side.place)."
                case .none: item.problem = failures[side] ?? "Cannot check this item."
                }
                if item.isDirectory {
                    item.size = nil
                    item.exclude = action.exclude.filter(validExclude)
                }
                if item.isMove, !item.exclude.isEmpty, item.problem == nil {
                    item.problem = "A folder cannot be moved while skipping items inside it."
                }
                if let folder {
                    if kinds[kindKey(side.other, folder)] == .some(.some(false)), item.problem == nil {
                        item.problem = "The destination \(folder) is a file."
                    }
                    item.destination = RemotePath.join(folder, (source as NSString).lastPathComponent)
                } else if item.problem == nil {
                    item.problem = "The destination folder is not valid."
                }
            }
            item.source = source
            items.append(item)
        }
        return Plan(summary: summary, items: items)
    }

    // MARK: - Tool execution

    private static func number(_ value: JSONValue) -> Double? {
        guard let number = value.doubleValue, number.isFinite, number >= 0 else { return nil }
        return number
    }

    static func findQuery(_ input: JSONValue, path: String) -> FindQuery {
        var query = FindQuery(path: path)
        query.namePatterns = input["name_patterns"].stringArray.filter { !$0.isEmpty }
        query.excludeNames = input["exclude_names"].stringArray.filter { !$0.isEmpty }
        switch input["kind"].stringValue {
        case "file": query.kind = .file
        case "directory": query.kind = .directory
        default: query.kind = .any
        }
        query.modifiedWithinMinutes = number(input["modified_within_days"]).map { Int(($0 * 1440).rounded(.up)) }
        query.modifiedOlderThanMinutes = number(input["modified_older_than_days"]).map { Int(($0 * 1440).rounded(.down)) }
        query.maxDepth = input["max_depth"].doubleValue.map { min(10, max(1, Int($0))) } ?? 5
        query.largerThanBytes = number(input["larger_than_bytes"]).map { Int64($0) }
        query.smallerThanBytes = number(input["smaller_than_bytes"]).map { Int64($0) }
        return query
    }

    static func formatEntries(_ heading: String, _ entries: [Entry], truncated: Bool, limit: Int) -> String {
        var lines = [heading, "kind\tsize_bytes\tmodified\tpath"]
        for entry in entries {
            lines.append("\(entry.isDirectory ? "dir" : "file")\t\(entry.size.map(String.init) ?? "-")\t\(entry.modified)\t\(entry.path)")
        }
        if truncated {
            lines.append("(stopped after \(limit) entries; narrow the search to see the rest)")
        }
        return lines.joined(separator: "\n")
    }

    /// Drops excluded entries (they are never recorded as seen either) and returns how many.
    static func hideExcluded(_ context: Context, _ side: Side, _ entries: inout [Entry]) -> Int {
        let before = entries.count
        entries.removeAll { context.excluded(side, $0.path) }
        return before - entries.count
    }

    static func withHiddenNote(_ text: String, _ hidden: Int) -> String {
        hidden == 0 ? text : text + "\n(\(hidden) more hidden by the user's AI exclusion list; do not guess them)"
    }

    /// Runs one read-only tool; a thrown error becomes an error result Claude can react to.
    @MainActor
    static func runTool(_ name: String, input: JSONValue, workspace: CommandWorkspace, context: Context,
                        observed: inout Observed, progress: (String) -> Void) async throws -> String {
        guard let side = input["side"].stringValue.flatMap(Side.init(rawValue:)) else {
            throw Failure("side must be \"local\" or \"remote\"")
        }
        if side == .remote, context.remote == nil { throw Failure("Not connected to a server.") }
        guard let path = input["path"].stringValue.flatMap({ context.resolve(side, $0) }) else {
            throw Failure("path is not valid")
        }
        if context.excluded(side, path) {
            throw Failure("This path is on the user's AI exclusion list; Stscp does not show it to the assistant.")
        }
        switch name {
        case "list_directory":
            progress("Listing \(path) \(side.place)…")
            var entries = try await workspace.list(side, path)
            let hidden = hideExcluded(context, side, &entries)
            let truncated = entries.count > listLimit
            entries = Array(entries.prefix(listLimit))
            observed.record(side, entries)
            return withHiddenNote(formatEntries("Folder \(path) \(side.place): \(entries.count) entries", entries,
                                                truncated: truncated, limit: listLimit), hidden)
        case "find_files":
            progress("Searching \(path) \(side.place)…")
            let found = try await workspace.find(side, findQuery(input, path: path), limit: findLimit)
            var entries = found.0
            let truncated = found.1
            let hidden = hideExcluded(context, side, &entries)
            observed.record(side, entries)
            return withHiddenNote(formatEntries("Search in \(path) \(side.place): \(entries.count) matches", entries,
                                                truncated: truncated, limit: findLimit), hidden)
        default:
            throw Failure("Unknown tool \(name).")
        }
    }

    /// Asks the model to plan `request`. `progress` receives short status lines; cancelling the
    /// calling task stops at the next step.
    @MainActor
    static func plan(model: any LanguageModel, workspace: CommandWorkspace, context: Context, request: String,
                     progress: (String) -> Void) async throws -> Outcome {
        let name = model.name
        var messages = [model.userMessage(
            "\(context.describe)\n\nRequest: \(request.trimmingCharacters(in: .whitespacesAndNewlines))")]
        let toolList = tools
        var observed = Observed()
        var corrected = false
        for _ in 0..<maxTurns {
            progress("Asking \(name)…")
            let turn = try await model.chat(system: systemPrompt, tools: toolList, messages: messages, effort: "medium")
            try Task.checkCancellation()
            if turn.stop == .refusal { throw Failure("\(name) declined this request.") }
            // Passed back unchanged, thinking blocks included.
            messages.append(turn.message)
            if turn.calls.isEmpty {
                if turn.stop == .maxTokens {
                    throw Failure("\(name)'s answer was cut off. Try a shorter or more specific request.")
                }
                return .message(turn.text.isEmpty ? "\(name) did not propose any actions." : turn.text)
            }
            var results: [(ToolCall, Result<String, Error>)] = []
            var accepted: Plan?
            for call in turn.calls {
                let outcome: Result<String, Error>
                if call.name == "propose_plan" {
                    progress("Checking the plan…")
                    do {
                        let (summary, proposed) = try parsePlan(call.input)
                        let plan = await validate(workspace: workspace, context: context, observed: observed,
                                                  summary: summary, proposed: proposed)
                        let problems = plan.items.compactMap { item in item.problem.map { "\(item.source): \($0)" } }
                        // One chance to fix invented or unchecked paths before the user sees them.
                        if problems.isEmpty || corrected {
                            accepted = plan
                            outcome = .success("Shown to the user.")
                        } else {
                            corrected = true
                            outcome = .failure(Failure("Some actions cannot run. Check these paths with the tools and "
                                + "propose the plan again, leaving out what cannot be done:\n" + problems.joined(separator: "\n")))
                        }
                    } catch {
                        outcome = .failure(error)
                    }
                } else {
                    do {
                        outcome = .success(try await runTool(call.name, input: call.input, workspace: workspace,
                                                             context: context, observed: &observed, progress: progress))
                    } catch {
                        outcome = .failure(error)
                    }
                }
                try Task.checkCancellation()
                results.append((call, outcome))
            }
            if let accepted { return .plan(accepted) }
            messages += model.toolResults(results)
        }
        throw Failure("\(name) needed too many steps. Try a more specific request.")
    }

    // MARK: - Local files

    private static let timeFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "yyyy-MM-dd HH:mm"
        return formatter
    }()

    static func formatTime(_ date: Date?) -> String {
        guard let date else { return "-" }
        return timeFormatter.string(from: date)
    }

    /// Follows links for the kind and size, like `ls -L`; a dangling link is reported as a file.
    static func localEntry(_ path: String) -> Entry? {
        let fileManager = FileManager.default
        var isDirectory: ObjCBool = false
        let exists = fileManager.fileExists(atPath: path, isDirectory: &isDirectory)
        let attributes = (exists ? (try? fileManager.attributesOfItem(atPath: (path as NSString).resolvingSymlinksInPath)) : nil)
            ?? (try? fileManager.attributesOfItem(atPath: path))
        guard let attributes else { return nil }
        let folder = exists && isDirectory.boolValue
        return Entry(path: path, isDirectory: folder,
                     size: folder ? nil : (attributes[.size] as? NSNumber)?.int64Value,
                     modified: formatTime(attributes[.modificationDate] as? Date))
    }

    static func sortedChildren(_ folder: String) throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: folder).sorted().map { RemotePath.join(folder, $0) }
    }

    static func localList(_ folder: String) throws -> [Entry] {
        let children: [String]
        do {
            children = try sortedChildren(folder)
        } catch {
            throw Failure("Cannot list \(folder): \(error.localizedDescription)")
        }
        return children.compactMap(localEntry)
    }

    /// The local twin of `SSHSession.find`. Links to folders are reported but not followed.
    static func localFind(_ query: FindQuery, limit: Int, now: Date = Date()) throws -> ([Entry], Bool) {
        var isDirectory: ObjCBool = false
        guard FileManager.default.fileExists(atPath: query.path, isDirectory: &isDirectory), isDirectory.boolValue else {
            throw Failure("No such folder: \(query.path)")
        }
        func ageMinutes(_ path: String) -> Int? {
            guard let modified = (try? FileManager.default.attributesOfItem(atPath: path))?[.modificationDate] as? Date
            else { return nil }
            return max(0, Int(now.timeIntervalSince(modified))) / 60
        }
        func isLink(_ path: String) -> Bool {
            (try? FileManager.default.attributesOfItem(atPath: path))?[.type] as? FileAttributeType == .typeSymbolicLink
        }
        var found: [Entry] = []
        var stack: [(String, Int)] = [(query.path, 1)]
        while let next = stack.popLast() {
            let (folder, depth) = next
            guard let children = try? sortedChildren(folder) else { continue }
            for child in children.reversed() {
                let name = (child as NSString).lastPathComponent
                if query.excludeNames.contains(where: { globMatch($0, name) }) { continue }
                guard let entry = localEntry(child) else { continue }
                if entry.isDirectory, !isLink(child), depth < max(1, query.maxDepth) {
                    stack.append((child, depth + 1))
                }
                let kindOK: Bool
                switch query.kind {
                case _ where query.hasSizeFilter, .file: kindOK = !entry.isDirectory
                case .directory: kindOK = entry.isDirectory
                case .any: kindOK = true
                }
                let size = entry.size ?? 0
                let sizeOK = (query.largerThanBytes.map { size > $0 } ?? true)
                    && (query.smallerThanBytes.map { size < $0 } ?? true)
                let nameOK = query.namePatterns.isEmpty || query.namePatterns.contains { globMatch($0, name) }
                let age = ageMinutes(child)
                let withinOK = query.modifiedWithinMinutes.map { limit in age.map { $0 < limit } ?? false } ?? true
                let olderOK = query.modifiedOlderThanMinutes.map { limit in age.map { $0 > limit } ?? false } ?? true
                if kindOK, sizeOK, nameOK, withinOK, olderOK {
                    if found.count == limit { return (found, true) }
                    found.append(entry)
                }
            }
        }
        return (found, false)
    }

    /// Shell-style globbing of one name (`*`, `?`, `[...]`), as `find -name` does it.
    static func globMatch(_ pattern: String, _ name: String) -> Bool {
        fnmatch(pattern, name, 0) == 0
    }
}

/// What the command bar's tools can look at. `kinds` answers `nil` for missing paths, else whether it is a folder.
protocol CommandWorkspace: Sendable {
    func list(_ side: CommandAgent.Side, _ path: String) async throws -> [CommandAgent.Entry]
    func find(_ side: CommandAgent.Side, _ query: FindQuery, limit: Int) async throws -> ([CommandAgent.Entry], Bool)
    func kinds(_ side: CommandAgent.Side, _ paths: [String]) async throws -> [Bool?]
}

/// Local files through `FileManager`, the server through the panel's SSH session.
struct LiveCommandWorkspace: CommandWorkspace {
    let session: SSHSession?

    private func connected() async throws -> SSHSession {
        guard let session, await session.isConnected else { throw CommandAgent.Failure("Not connected to a server.") }
        return session
    }

    func list(_ side: CommandAgent.Side, _ path: String) async throws -> [CommandAgent.Entry] {
        switch side {
        case .local:
            return try CommandAgent.localList(path)
        case .remote:
            return try await connected().listDirectory(path).map {
                CommandAgent.Entry(path: RemotePath.join(path, $0.name), isDirectory: $0.isDirectory,
                                   size: $0.isDirectory ? nil : $0.size, modified: $0.modifiedRaw)
            }
        }
    }

    func find(_ side: CommandAgent.Side, _ query: FindQuery, limit: Int) async throws -> ([CommandAgent.Entry], Bool) {
        switch side {
        case .local:
            return try CommandAgent.localFind(query, limit: limit)
        case .remote:
            let (entries, truncated) = try await connected().find(query, limit: limit)
            return (entries.map {
                CommandAgent.Entry(path: $0.name, isDirectory: $0.isDirectory,
                                   size: $0.isDirectory ? nil : $0.size, modified: $0.modifiedRaw)
            }, truncated)
        }
    }

    func kinds(_ side: CommandAgent.Side, _ paths: [String]) async throws -> [Bool?] {
        switch side {
        case .local:
            return paths.map { path in
                var isDirectory: ObjCBool = false
                return FileManager.default.fileExists(atPath: path, isDirectory: &isDirectory) ? isDirectory.boolValue : nil
            }
        case .remote:
            return try await connected().itemKinds(paths).map { kind in
                switch kind {
                case .missing: return nil
                case .directory: return true
                case .file: return false
                }
            }
        }
    }
}
