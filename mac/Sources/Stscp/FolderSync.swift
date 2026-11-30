// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Comparing a local folder with a remote one and planning a synchronization (port of
/// `folder_sync.rs`). Both sides are listed recursively (`listLocal` here, `SSHSession.listTree`
/// on the server); each path gets a status, and the chosen direction turns statuses into actions.
/// Nothing runs here: the sheet shows the plan, and only after the user confirms are the
/// transfers queued and the deletes sent to the trash (the server trash on the server).
enum FolderSync {
    /// How many items each side may have; larger folders cannot be synchronized safely, since an
    /// item missing from a cut-off listing would look deleted.
    static let listLimit = 20_000

    /// Times closer than this count as equal (FAT disks keep 2-second times).
    static let timeTolerance: Int64 = 2

    enum Status: Equatable {
        case same, localOnly, remoteOnly, localNewer, remoteNewer
        /// Same modification time but another size.
        case differs
        /// A file on one side, a folder on the other.
        case kindMismatch

        var label: String {
            switch self {
            case .same: return "Identical"
            case .localOnly: return "Only on this Mac"
            case .remoteOnly: return "Only on the server"
            case .localNewer: return "Newer on this Mac"
            case .remoteNewer: return "Newer on the server"
            case .differs: return "Different size, same time"
            case .kindMismatch: return "File on one side, folder on the other"
            }
        }
    }

    enum Direction: Hashable {
        /// This Mac → server.
        case upload
        /// Server → this Mac.
        case download
        /// Newer wins, nothing is deleted.
        case both
    }

    enum Action: Equatable {
        case upload, download, deleteRemote, deleteLocal
        /// Transferred or deleted together with the folder named.
        case withFolder(String)
        case skip(String)
        case none

        var symbol: String {
            switch self {
            case .upload: return "→"
            case .download: return "←"
            case .deleteRemote, .deleteLocal: return "✕"
            case .withFolder: return "·"
            case .skip: return "!"
            case .none: return "="
            }
        }

        var description: String {
            switch self {
            case .upload: return "Upload"
            case .download: return "Download"
            case .deleteRemote: return "Delete on the server (to the server trash)"
            case .deleteLocal: return "Delete on this Mac (to the Trash)"
            case .withFolder(let folder): return "With folder \(folder)"
            case .skip(let reason): return "Skipped: \(reason)"
            case .none: return "Nothing to do"
            }
        }

        var isQuiet: Bool {
            switch self {
            case .none, .withFolder: return true
            default: return false
            }
        }
    }

    /// One path found on either side.
    struct Row: Equatable, Identifiable {
        /// Relative to both compared folders, `/`-separated.
        let path: String
        let status: Status
        let local: TreeEntry?
        let remote: TreeEntry?
        /// The nearest folder above that exists on one side only or is a file on the other: the
        /// row goes (or stays) with it.
        var inside: String?

        var id: String { path }
        var isDirectory: Bool { (local ?? remote)?.isDirectory ?? false }

        /// What the plan does with this row.
        func action(_ direction: Direction, deleteExtra: Bool) -> Action {
            if let inside { return .withFolder(inside) }
            let oneWay = direction != .both
            switch (status, direction) {
            case (.same, _): return .none
            case (.kindMismatch, _): return .skip("a file on one side, a folder on the other")
            case (.localOnly, .upload), (.localOnly, .both): return .upload
            case (.remoteOnly, .download), (.remoteOnly, .both): return .download
            case (.localOnly, _) where deleteExtra && oneWay: return .deleteLocal
            case (.remoteOnly, _) where deleteExtra && oneWay: return .deleteRemote
            case (.localOnly, _): return .skip("only on this Mac")
            case (.remoteOnly, _): return .skip("only on the server")
            case (.localNewer, .upload), (.differs, .upload): return .upload
            case (.remoteNewer, .download), (.differs, .download): return .download
            case (.localNewer, .both): return .upload
            case (.remoteNewer, .both): return .download
            case (.remoteNewer, _): return .skip("newer on the server")
            case (.localNewer, _): return .skip("newer on this Mac")
            case (.differs, _): return .skip("same time, different size: choose a direction")
            }
        }
    }

    /// Lists `root` like `listTree` does on the server: files and folders only (links are left
    /// out), `exclude` names skipped with their contents.
    static func listLocal(_ root: URL, exclude: [String], limit: Int) throws -> ([TreeEntry], Bool) {
        let fileManager = FileManager.default
        var isDirectory: ObjCBool = false
        guard fileManager.fileExists(atPath: root.path, isDirectory: &isDirectory), isDirectory.boolValue else {
            throw SSHError.commandFailed("\(root.path) is not a folder.")
        }
        var entries: [TreeEntry] = []
        var folders: [(String, String)] = [(root.path, "")]
        while let next = folders.popLast() {
            let (folder, relative) = next
            guard let names = try? fileManager.contentsOfDirectory(atPath: folder) else { continue }
            for name in names.sorted() {
                if exclude.contains(where: { AIExclusions.glob($0, name) }) { continue }
                let full = (folder as NSString).appendingPathComponent(name)
                guard let attributes = try? fileManager.attributesOfItem(atPath: full),
                      let type = attributes[.type] as? FileAttributeType,
                      type == .typeRegular || type == .typeDirectory else { continue }
                if entries.count == limit { return (entries, true) }
                let path = relative.isEmpty ? name : "\(relative)/\(name)"
                let directory = type == .typeDirectory
                let modified = (attributes[.modificationDate] as? Date).map { Int64($0.timeIntervalSince1970.rounded(.down)) } ?? 0
                let size = directory ? 0 : ((attributes[.size] as? NSNumber)?.int64Value ?? 0)
                entries.append(TreeEntry(path: path, isDirectory: directory, size: size, modified: modified))
                if directory { folders.append((full, path)) }
            }
        }
        return (entries, false)
    }

    /// Excluded names typed by the user: comma- or space-separated.
    static func parseExclude(_ text: String) -> [String] {
        text.split(whereSeparator: { $0 == "," || $0.isWhitespace }).map(String.init).filter { !$0.isEmpty }
    }

    /// Pairs both listings by path, sorted so folders come right before their contents.
    static func compare(local: [TreeEntry], remote: [TreeEntry]) -> [Row] {
        var paired: [String: (TreeEntry?, TreeEntry?)] = [:]
        for entry in local { paired[entry.path, default: (nil, nil)].0 = entry }
        for entry in remote { paired[entry.path, default: (nil, nil)].1 = entry }
        var rows: [Row] = paired.map { path, sides in
            let status: Status
            switch sides {
            case (_?, nil): status = .localOnly
            case (nil, _?): status = .remoteOnly
            case let (l?, r?) where l.isDirectory != r.isDirectory: status = .kindMismatch
            case let (l?, _?) where l.isDirectory: status = .same
            case let (l?, r?):
                let difference = l.modified - r.modified
                if abs(difference) <= timeTolerance {
                    status = l.size == r.size ? .same : .differs
                } else {
                    status = difference > 0 ? .localNewer : .remoteNewer
                }
            case (nil, nil): status = .same
            }
            return Row(path: path, status: status, local: sides.0, remote: sides.1)
        }
        // Contents of a one-sided (or mismatched) folder travel with it.
        let carriers = Set(rows.filter {
            ($0.isDirectory && ($0.status == .localOnly || $0.status == .remoteOnly)) || $0.status == .kindMismatch
        }.map(\.path))
        for index in rows.indices {
            var parent = Substring(rows[index].path)
            while let slash = parent.lastIndex(of: "/") {
                parent = parent[..<slash]
                if carriers.contains(String(parent)) { rows[index].inside = String(parent) }
            }
        }
        // Sort: a folder right before its contents (`a`, `a/b`, `a-b`).
        rows.sort { $0.path.split(separator: "/", omittingEmptySubsequences: false)
            .lexicographicallyPrecedes($1.path.split(separator: "/", omittingEmptySubsequences: false)) }
        return rows
    }

    /// One transfer of a synchronization.
    struct Transfer: Equatable {
        /// Relative to both folders.
        let path: String
        let isDirectory: Bool
        /// Bytes of the source file (0 for folders), for the progress bar.
        let size: Int64
    }

    /// What a synchronization would do, counted for the confirmation.
    struct Plan: Equatable {
        var uploads: [Transfer] = []
        var downloads: [Transfer] = []
        var deleteRemote: [String] = []
        var deleteLocal: [String] = []
        /// Uploads and downloads that replace an existing file.
        var replaced = 0
        var skipped = 0

        var isEmpty: Bool { uploads.isEmpty && downloads.isEmpty && deleteRemote.isEmpty && deleteLocal.isEmpty }

        /// One line per kind of change, for the summary and the confirmation.
        var summary: [String] {
            func count(_ n: Int, _ one: String, _ many: String) -> String { n == 1 ? "1 \(one)" : "\(n) \(many)" }
            var lines: [String] = []
            if !uploads.isEmpty { lines.append("Upload \(count(uploads.count, "item", "items"))") }
            if !downloads.isEmpty { lines.append("Download \(count(downloads.count, "item", "items"))") }
            if replaced > 0 { lines.append("\(count(replaced, "file is", "files are")) replaced by the newer version") }
            if !deleteRemote.isEmpty {
                lines.append("Move \(count(deleteRemote.count, "item", "items")) on the server to the server trash (Undo brings them back)")
            }
            if !deleteLocal.isEmpty { lines.append("Move \(count(deleteLocal.count, "item", "items")) on this Mac to the Trash") }
            if skipped > 0 { lines.append("Skip \(count(skipped, "item", "items"))") }
            if lines.isEmpty { lines.append("Nothing to do: the folders are in sync.") }
            return lines
        }
    }

    static func plan(_ rows: [Row], direction: Direction, deleteExtra: Bool) -> Plan {
        var plan = Plan()
        for row in rows {
            let replaces = row.local != nil && row.remote != nil
            switch row.action(direction, deleteExtra: deleteExtra) {
            case .upload:
                plan.uploads.append(Transfer(path: row.path, isDirectory: row.isDirectory, size: row.local?.size ?? 0))
                if replaces { plan.replaced += 1 }
            case .download:
                plan.downloads.append(Transfer(path: row.path, isDirectory: row.isDirectory, size: row.remote?.size ?? 0))
                if replaces { plan.replaced += 1 }
            case .deleteRemote: plan.deleteRemote.append(row.path)
            case .deleteLocal: plan.deleteLocal.append(row.path)
            case .skip: plan.skipped += 1
            case .withFolder, .none: break
            }
        }
        return plan
    }
}
