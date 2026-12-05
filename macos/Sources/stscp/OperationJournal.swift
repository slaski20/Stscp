// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// The operation log behind Undo. Every change stscp makes on the server is recorded here:
/// deletes (moved into the server trash), renames, new folders and permission changes, whether they came from the
/// panel, search results or an approved ⌘K plan. Undo reverses the newest entry; what cannot
/// be reversed stays in the log with the reason. Port of `journal.rs`.
struct OperationJournal {
    /// How many entries the log keeps; older ones drop off (their items stay in the server trash).
    static let maxEntries = 50

    struct TrashedItem: Equatable, Sendable {
        let original: String
        let trashed: String
    }

    /// A permission change (chmod); Undo sets `from` again.
    struct ModeChange: Equatable, Sendable {
        let path: String
        let from: Int
        let to: Int
    }

    enum Operation: Equatable, Sendable {
        case trash([TrashedItem])
        case rename(from: String, to: String)
        case createFolder(String)
        case changeMode([ModeChange])
        /// A file on the server was replaced (upload, edit, restore); its previous content was saved
        /// as `version` (see `FileVersions`). Undo puts that version back, saving the current content first.
        case overwrite(path: String, version: String)
    }

    struct Entry: Identifiable, Equatable, Sendable {
        let id: Int
        /// What happened, e.g. “Delete 3 items” or “Plan: Move folder old to the server trash”.
        let title: String
        let date: Date
        var operations: [Operation]

        /// One line per changed path, for the log window.
        var details: [String] {
            operations.flatMap { operation -> [String] in
                switch operation {
                case .trash(let items): return items.map { "\($0.original) → server trash" }
                case .rename(let from, let to): return ["\(from) → \((to as NSString).lastPathComponent)"]
                case .createFolder(let path): return ["New folder \(path)"]
                case .changeMode(let changes):
                    return changes.map {
                        "\($0.path): \(FilePermissions.octal($0.from)) → \(FilePermissions.octal($0.to))"
                    }
                case .overwrite(let path, _): return ["\(path) replaced (previous version kept)"]
                }
            }
        }
    }

    /// Site id the entries belong to; paths are only meaningful on that server.
    private(set) var site: String?
    private(set) var entries: [Entry] = []
    private var nextID = 0

    var last: Entry? { entries.last }

    /// Forgets the entries when switching to another site.
    mutating func bind(to site: String) {
        guard self.site != site else { return }
        entries = []
        self.site = site
    }

    /// Adds an entry unless it changed nothing.
    mutating func record(_ title: String, _ operations: [Operation]) {
        let operations = operations.filter {
            switch $0 {
            case .trash(let items): return !items.isEmpty
            case .changeMode(let changes): return !changes.isEmpty
            default: return true
            }
        }
        guard !operations.isEmpty else { return }
        nextID += 1
        entries.append(Entry(id: nextID, title: title, date: Date(), operations: operations))
        if entries.count > Self.maxEntries { entries.removeFirst(entries.count - Self.maxEntries) }
    }

    /// Replaces the entry after an undo: removed when fully undone, otherwise what is left.
    mutating func finishUndo(_ id: Int, remaining: [Operation]) {
        guard let index = entries.firstIndex(where: { $0.id == id }) else { return }
        if remaining.isEmpty {
            entries.remove(at: index)
        } else {
            entries[index].operations = remaining
        }
    }

    /// After emptying the trash, deletes and overwrites (their versions lived there) can no longer be undone.
    mutating func forgetTrash() {
        for index in entries.indices {
            entries[index].operations.removeAll {
                switch $0 {
                case .trash, .overwrite: return true
                default: return false
                }
            }
        }
        entries.removeAll { $0.operations.isEmpty }
    }

    /// Turns trash outcomes into the log operation plus error messages for the failures.
    static func trashedItems(_ paths: [String], _ outcomes: [TrashOutcome]) -> (items: [TrashedItem], errors: [String]) {
        var items: [TrashedItem] = []
        var errors: [String] = []
        for (path, outcome) in zip(paths, outcomes) {
            switch outcome {
            case .trashed(let trashed): items.append(TrashedItem(original: path, trashed: trashed))
            case .removed: break
            case .failed(let error): errors.append(error)
            }
        }
        return (items, errors)
    }

    /// Reverses an entry's operations newest first. Nothing is ever overwritten: an item whose
    /// original path is taken again stays in the trash. Returns what could not be reversed.
    static func undo(_ entry: Entry, on session: SSHSession) async -> (remaining: [Operation], errors: [String]) {
        var remaining: [Operation] = []
        var errors: [String] = []
        for operation in entry.operations.reversed() {
            switch operation {
            case .trash(let items):
                do {
                    let outcomes = try await session.restoreFromTrash(items.map { ($0.trashed, $0.original) })
                    var left: [TrashedItem] = []
                    for (item, outcome) in zip(items, outcomes) {
                        switch outcome {
                        case .restored:
                            break
                        case .missing:
                            errors.append("\(item.original) is no longer in the server trash.")
                        case .targetExists:
                            errors.append("\(item.original) exists again, so the deleted item was left in the server trash (\(item.trashed)).")
                            left.append(item)
                        case .failed(let reason):
                            errors.append("Cannot restore \(item.original): \(reason)")
                            left.append(item)
                        }
                    }
                    if !left.isEmpty { remaining.append(.trash(left)) }
                } catch {
                    errors.append(error.localizedDescription)
                    remaining.append(operation)
                }
            case .rename(let from, let to):
                do {
                    try await session.rename(from: to, to: from)
                } catch {
                    errors.append("Cannot rename \((to as NSString).lastPathComponent) back: \(error.localizedDescription)")
                    remaining.append(operation)
                }
            case .createFolder(let path):
                do {
                    try await session.removeEmptyDirectory(path)
                } catch {
                    errors.append(error.localizedDescription)
                    remaining.append(operation)
                }
            case .changeMode(let changes):
                do {
                    let outcomes = try await session.changeModes(changes.map { ($0.path, $0.from) })
                    var left: [ModeChange] = []
                    for (change, outcome) in zip(changes, outcomes) {
                        guard let reason = outcome else { continue }
                        errors.append("Cannot restore the permissions of \(change.path): \(reason)")
                        if reason != "The item no longer exists." { left.append(change) }
                    }
                    if !left.isEmpty { remaining.append(.changeMode(left)) }
                } catch {
                    errors.append(error.localizedDescription)
                    remaining.append(operation)
                }
            case .overwrite(let path, let version):
                // The current content becomes a version too, so nothing is lost by undoing.
                do {
                    _ = try await session.restoreVersion(version, to: path)
                } catch {
                    errors.append(error.localizedDescription)
                    remaining.append(operation)
                }
            }
        }
        // `remaining` was built newest first; keep the log's order.
        return (remaining.reversed(), errors)
    }

    /// The confirmation text before deleting on the server.
    static func deleteMessage(names: [String], home: String?, paths: [String]) -> String {
        let trash = home.map { RemotePath.join($0, SSHSession.trashFolder) }
        let insideTrash: (String) -> Bool = { path in
            guard let trash else { return false }
            return path == trash || path.hasPrefix(trash + "/")
        }
        if !paths.isEmpty, paths.allSatisfy(insideTrash) {
            return names.count == 1
                ? "Permanently delete \(names[0]) from the server trash? This cannot be undone."
                : "Permanently delete \(names.count) items from the server trash? This cannot be undone."
        }
        let what = names.count == 1 ? names[0] : "\(names.count) selected items"
        return "Move \(what) to the server trash (~/\(SSHSession.trashFolder))? You can undo this with Undo (⌥⌘Z)."
    }
}
