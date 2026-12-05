// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// One finished transfer, kept by the transfer queue (in memory only).
struct TransferRecord: Equatable, Sendable {
    enum Direction: Equatable, Sendable { case upload, download }

    let direction: Direction
    let local: String
    let remote: String
    let isDirectory: Bool
    /// Size of a single file when known; folders have none.
    let bytes: Int64?
    var seconds: Double = 0
    let compressed: Bool
    let isMove: Bool
    /// The failure, or nil when the transfer completed.
    var error: String?
}

/// Activity Summary (port of `activity.rs`): what happened in this window (finished transfers and
/// server changes from the operation log), with built-in tips that cost nothing and send nothing
/// anywhere, and an optional question to the configured model for a summary and suggestions.
/// Opened only from a button or the menu, never by itself.
///
/// Paths shown here may go to a model, so excluded ones (Settings > Never send to the AI) are
/// replaced before anything is built; error texts and log titles are redacted.
enum ActivitySummary {
    struct Tip: Equatable, Sendable {
        let title: String
        let detail: String
    }

    struct Summary: Equatable, Sendable {
        var lines: [String] = []
        var tips: [Tip] = []
    }

    /// What the summary needs besides the history.
    struct Context: Sendable {
        var parallel: Int
        var compress: Bool
        /// Fills in example commands of built-in error fixes.
        var host: String?
        var exclusions: AIExclusions
        var localHome: String?
        var remoteHome: String?

        func local(_ path: String) -> String {
            exclusions.excludes(path, home: localHome) ? AIExclusions.placeholder : path
        }

        func remote(_ path: String) -> String {
            exclusions.excludes(path, home: remoteHome) ? AIExclusions.placeholder : path
        }

        func redact(_ text: String) -> String {
            exclusions.redact(text, homes: [localHome, remoteHome].compactMap { $0 })
        }

        /// The folder the transfer read from: local for uploads, the server for downloads.
        func sourceFolder(_ record: TransferRecord) -> String {
            switch record.direction {
            case .upload: return local(parent(record.local))
            case .download: return remote(parent(record.remote))
            }
        }
    }

    /// Files sent one by one from the same folder before folder transfer is suggested.
    static let oneByOneFiles = 10
    /// Uploads of the same file before Edit (F4) is suggested.
    static let repeatedUploads = 3
    /// Seconds spent on folder transfers without gzip before compression is suggested.
    static let slowFolderSeconds = 30.0
    /// Most recent transfers sent to the model.
    static let promptTransfers = 40
    /// Folders that can be rebuilt on the other side and rarely need copying.
    private static let junk = ["node_modules", ".git", "__pycache__", ".venv", ".DS_Store"]
    private static let dropped = ["connection closed", "connection reset", "broken pipe", "mux_client", "lost connection",
                                  "closed by remote host", "kex_exchange_identification"]

    static func parent(_ path: String) -> String { (path as NSString).deletingLastPathComponent }
    private static func name(_ path: String) -> String { (path as NSString).lastPathComponent }

    private static func plural(_ count: Int, _ one: String, _ many: String) -> String {
        "\(count) \(count == 1 ? one : many)"
    }

    /// Decimal units, like the Linux port.
    static func sizeText(_ bytes: Int64) -> String {
        let units = ["bytes", "KB", "MB", "GB", "TB"]
        var value = Double(bytes)
        var unit = 0
        while value >= 1000, unit < units.count - 1 {
            value /= 1000
            unit += 1
        }
        return unit == 0 ? "\(bytes) bytes" : String(format: "%.1f %@", value, units[unit])
    }

    private static func durationText(_ seconds: Double) -> String {
        let total = Int(seconds.rounded())
        return total < 60 ? "\(total) s" : "\(total / 60) min \(total % 60) s"
    }

    /// The first line of an error, shortened, so the same failure groups together.
    static func errorKey(_ error: String) -> String {
        let line = error.trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: "\n", omittingEmptySubsequences: false).first
            .map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
        return line.count > 160 ? String(line.prefix(160)) + "…" : line
    }

    /// Counts, most first; ties keep the order things happened in.
    private static func counted<Key: Hashable>(_ keys: [Key]) -> [(key: Key, count: Int)] {
        var order: [Key] = []
        var counts: [Key: Int] = [:]
        for key in keys {
            if counts[key] == nil { order.append(key) }
            counts[key, default: 0] += 1
        }
        return order.enumerated()
            .sorted { lhs, rhs in
                let (a, b) = (counts[lhs.element]!, counts[rhs.element]!)
                return a != b ? a > b : lhs.offset < rhs.offset
            }
            .map { ($0.element, counts[$0.element]!) }
    }

    static func summarize(_ records: [TransferRecord], journal: [OperationJournal.Entry], context: Context) -> Summary {
        guard !records.isEmpty || !journal.isEmpty else {
            return Summary(lines: ["Nothing yet. Transfers and server changes made in this window appear here."])
        }
        var summary = Summary()
        summary.lines = transferLines(records, context: context)
        if let line = journalLine(journal) { summary.lines.append(line) }
        summary.tips = tips(records, journal: journal, context: context)
        return summary
    }

    private static func transferLines(_ records: [TransferRecord], context: Context) -> [String] {
        guard !records.isEmpty else { return ["No transfers yet."] }
        let uploads = records.filter { $0.direction == .upload }.count
        let downloads = records.count - uploads
        let folders = records.filter(\.isDirectory).count
        let failed = records.filter { $0.error != nil }.count
        var first = "Transfers: \(plural(uploads, "upload", "uploads")), \(plural(downloads, "download", "downloads"))"
        if folders > 0 { first += " (\(plural(folders, "folder", "folders")))" }
        first += failed > 0 ? "; \(failed) failed." : ", all completed."
        var lines = [first]

        let done = records.filter { $0.error == nil }
        let sent = done.filter { $0.direction == .upload }.compactMap(\.bytes).reduce(0, +)
        let received = done.filter { $0.direction == .download }.compactMap(\.bytes).reduce(0, +)
        if sent + received > 0 {
            var line = "Files of known size: \(sizeText(sent)) sent, \(sizeText(received)) received"
            let seconds = done.filter { $0.bytes != nil }.map(\.seconds).reduce(0, +)
            if seconds >= 1 {
                line += ", about \(sizeText(Int64(Double(sent + received) / seconds)))/s per transfer"
            }
            lines.append(line + ".")
        }
        if let busiest = counted(records.map { context.remote(parent($0.remote)) }).first, busiest.count >= 3 {
            lines.append("Busiest server folder: \(busiest.key) (\(busiest.count) transfers).")
        }
        return lines
    }

    private static func journalLine(_ journal: [OperationJournal.Entry]) -> String? {
        var (trashed, renames, folders, modes, replaced) = (0, 0, 0, 0, 0)
        for operation in journal.flatMap(\.operations) {
            switch operation {
            case .trash(let items): trashed += items.count
            case .rename: renames += 1
            case .createFolder: folders += 1
            case .changeMode(let changes): modes += changes.count
            case .overwrite: replaced += 1
            }
        }
        var parts: [String] = []
        if trashed > 0 { parts.append("\(plural(trashed, "item", "items")) moved to the server trash") }
        if renames > 0 { parts.append(plural(renames, "rename", "renames")) }
        if folders > 0 { parts.append(plural(folders, "new folder", "new folders")) }
        if modes > 0 { parts.append(plural(modes, "permission change", "permission changes")) }
        if replaced > 0 { parts.append("\(plural(replaced, "file", "files")) replaced (old versions kept)") }
        return parts.isEmpty ? nil : "Server changes: \(parts.joined(separator: ", "))."
    }

    private static func tips(_ records: [TransferRecord], journal: [OperationJournal.Entry], context: Context) -> [Tip] {
        var tips: [Tip] = []

        // Failures, the same message once, with the built-in fix when there is one.
        for (message, count) in counted(records.compactMap(\.error).map(errorKey)).prefix(3) {
            let fix = ErrorHelp.explain(message, host: context.host)?.fix
                ?? "Use Explain next to the failed transfer in the transfer list for a closer look."
            tips.append(Tip(title: "\(plural(count, "transfer", "transfers")) failed: \(context.redact(message))", detail: fix))
        }

        let wasDropped = records.compactMap(\.error).contains { error in
            let lower = error.lowercased()
            return dropped.contains { lower.contains($0) }
        }
        if wasDropped, context.parallel > 2 {
            tips.append(Tip(
                title: "The server dropped connections during transfers",
                detail: "Lower Parallel transfers in Settings from \(context.parallel) to 2. All transfers share one SSH "
                    + "connection, and some servers (MaxSessions, fail2ban) cut it off under load."))
        }

        // Many single files from one folder: one scp run each.
        struct Source: Hashable { let upload: Bool; let folder: String }
        let singles = counted(records.filter { !$0.isDirectory && $0.error == nil }
            .map { Source(upload: $0.direction == .upload, folder: context.sourceFolder($0)) })
        for (source, count) in singles.filter({ $0.count >= oneByOneFiles }).prefix(2) {
            tips.append(Tip(
                title: "\(count) files from \(source.folder) were copied one by one",
                detail: "Each file needs its own scp run. Copying their folder sends everything as one tar stream, which "
                    + "is much faster for many small files, and Compare & Sync (⌘⇧C) copies only what changed."))
        }

        let repeated = counted(records.filter { $0.direction == .upload && !$0.isDirectory && $0.error == nil }
            .map { context.remote($0.remote) })
        for (path, count) in repeated.filter({ $0.count >= repeatedUploads }).prefix(2) {
            tips.append(Tip(
                title: "\(name(path)) was uploaded \(count) times",
                detail: "Open it with F4 (Edit) instead: stscp downloads it once and uploads it again every time you save."))
        }

        struct Folder: Hashable { let upload: Bool; let path: String }
        let folders = counted(records.filter { $0.isDirectory && $0.error == nil }
            .map { Folder(upload: $0.direction == .upload, path: context.remote($0.remote)) })
        for (folder, count) in folders.filter({ $0.count >= 2 }).prefix(2) {
            tips.append(Tip(
                title: "The folder \(name(folder.path)) was \(folder.upload ? "uploaded" : "downloaded") \(count) times",
                detail: "Compare & Sync (⌘⇧C) copies only new and changed files instead of the whole folder."))
        }

        if !context.compress {
            let seconds = records.filter { $0.isDirectory && $0.error == nil }.map(\.seconds).reduce(0, +)
            if seconds >= slowFolderSeconds {
                tips.append(Tip(
                    title: "Folder transfers took \(durationText(seconds))",
                    detail: "On a slow link, turn on Compress folder transfers (gzip) in Settings when the folders hold "
                        + "text, code or logs. It does not help with photos, videos or archives."))
            }
        }

        let found = junk.filter { item in
            records.contains { record in
                record.local.split(separator: "/").contains { $0 == item }
                    || record.remote.split(separator: "/").contains { $0 == item }
            }
        }
        if !found.isEmpty {
            tips.append(Tip(
                title: "Transfers included \(found.joined(separator: ", "))",
                detail: "These can usually be rebuilt on the other side. Leave them out with Compare & Sync's exclusions, "
                    + "or ask the command bar (⌘K), e.g. \"upload app without node_modules and .git\"."))
        }

        let inTrash = journal.flatMap(\.operations).reduce(0) { total, operation in
            if case .trash(let items) = operation { return total + items.count }
            return total
        }
        if inTrash > 0 {
            tips.append(Tip(
                title: "\(plural(inTrash, "deleted item is", "deleted items are")) still in the server trash",
                detail: "They still take space in ~/\(SSHSession.trashFolder). Once you are sure, Empty Server Trash in "
                    + "the Operation Log frees it (Undo is then no longer possible)."))
        }
        return tips
    }

    static let systemPrompt = """
    You review recent activity in stscp, a two-pane file transfer app (local computer on the left, an SSH server on the \
    right). Features you may recommend:
    - F5/F6 copy/move the selection; a folder goes as one tar stream over ssh, single files each with their own scp run.
    - Settings: Parallel transfers (1-4, all sharing one SSH connection); Compress folder transfers (gzip).
    - Compare & Sync (⌘⇧C): compares two folders and copies only new and changed files, with exclusions.
    - F4 Edit: downloads a server file once and uploads it on every save.
    - Command bar (⌘K): a task in the user's own words becomes a plan that runs after approval.
    - Smart search (⌘⇧F), Quick View (⌘Y), batch rename (⇧F2).
    - Deletes go to the server trash with Undo; the Operation Log can empty it.
    - Commander menu: What Takes Space on the Server?, Duplicates and Junk, What Happened Then? (logs).

    Write a short summary of what the user did (2-4 sentences), then at most 4 numbered suggestions that would save time, \
    bandwidth or disk space, each based on the data given and naming the stscp feature or setting to use. Do not repeat \
    the built-in tips word for word; add to them or say which matters most. Never invent numbers or files. If everything \
    looks efficient, say so. Plain text, no headings, no preamble, at most 220 words.
    """

    /// The question sent with `systemPrompt`; paths and messages are already filtered.
    static func prompt(_ summary: Summary, records: [TransferRecord], journal: [OperationJournal.Entry],
                       context: Context, language: String) -> String {
        var text = "Settings: parallel transfers \(context.parallel), gzip for folders \(context.compress ? "on" : "off").\n"
            + "This computer: macOS (SwiftUI build of stscp).\n\nSummary:\n"
        for line in summary.lines { text += "- \(line)\n" }
        if !summary.tips.isEmpty {
            text += "\nBuilt-in tips already shown to the user:\n"
            for tip in summary.tips { text += "- \(tip.title)\n" }
        }
        let recent = records.suffix(promptTransfers)
        if !recent.isEmpty { text += "\nTransfers (oldest first, last \(recent.count)):\n" }
        for record in recent {
            let kind = record.isDirectory ? "folder" : "file"
            let verb: String
            switch (record.direction, record.isMove) {
            case (.upload, false): verb = "upload"
            case (.upload, true): verb = "move up"
            case (.download, false): verb = "download"
            case (.download, true): verb = "move down"
            }
            let size = record.bytes.map { " \(sizeText($0))" } ?? ""
            let gzip = record.compressed && record.isDirectory ? ", gzip" : ""
            let outcome = record.error.map { "failed: \(context.redact(errorKey($0)))" } ?? "ok"
            let (from, to) = record.direction == .upload
                ? (context.local(record.local), context.remote(record.remote))
                : (context.remote(record.remote), context.local(record.local))
            text += "- \(verb) \(kind)\(size) in \(String(format: "%.1f", record.seconds)) s\(gzip), \(outcome): \(from) -> \(to)\n"
        }
        if !journal.isEmpty {
            let formatter = DateFormatter()
            formatter.dateFormat = "HH:mm"
            text += "\nServer changes (oldest first):\n"
            for entry in journal { text += "- \(formatter.string(from: entry.date)) \(context.redact(entry.title))\n" }
        }
        return text + "\nReply in the user's language (locale \(language))."
    }

    static func ask(_ model: any LanguageModel, prompt: String) async throws -> String {
        let text = try await model.complete(system: systemPrompt, prompt: prompt)
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw ClaudeError("\(model.name) returned no summary.")
        }
        return text
    }
}
