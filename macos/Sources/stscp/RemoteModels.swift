// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum RemotePath {
    static func join(_ base: String, _ name: String) -> String {
        if base == "/" { return "/" + name }
        return base.hasSuffix("/") ? base + name : base + "/" + name
    }

    static func resolve(_ path: String, relativeTo base: String) -> String {
        let absolute = path.hasPrefix("/") ? path : join(base, path)
        var components: [Substring] = []
        for component in absolute.split(separator: "/") {
            if component == "." { continue }
            if component == ".." {
                if !components.isEmpty { components.removeLast() }
            } else {
                components.append(component)
            }
        }
        return "/" + components.joined(separator: "/")
    }

    /// The last path component (`/a/b.txt` → `b.txt`).
    static func name(_ path: String) -> String {
        var trimmed = path
        if trimmed.count > 1, trimmed.hasSuffix("/") { trimmed.removeLast() }
        guard let index = trimmed.lastIndex(of: "/") else { return trimmed }
        return String(trimmed[trimmed.index(after: index)...])
    }

    static func parent(of path: String) -> String {
        if path == "/" || path.isEmpty { return "/" }
        var trimmed = path
        if trimmed.hasSuffix("/") { trimmed.removeLast() }
        guard let index = trimmed.lastIndex(of: "/") else { return "/" }
        let parent = String(trimmed[trimmed.startIndex..<index])
        return parent.isEmpty ? "/" : parent
    }
}

struct RemoteFileItem: Identifiable, Hashable {
    let path: String
    let name: String
    let isDirectory: Bool
    let isSymlink: Bool
    let size: Int64?
    let modifiedRaw: String
    let permissions: String
    let isParentNavigation: Bool

    var id: String { isParentNavigation ? "parent::\(path)" : path }
}

extension RemoteFileItem: FileSortable {
    var sortName: String { name }
    var sortIsDirectory: Bool { isDirectory }
    var sortSize: Int64? { size }
    func sortModified(today: FileSorting.Day) -> Int64? { FileSorting.lsDateKey(modifiedRaw, today: today) }
    var sortKind: String { permissions }
}

/// Matches of a smart search, shown in the panel instead of the folder until the user goes back.
struct RemoteSearchResults: Equatable {
    /// What was searched for, in the user's words.
    let title: String
    /// The folder that was searched; names are shown relative to it.
    let root: String
    var items: [RemoteFileItem]
    /// More matches exist than are shown.
    let truncated: Bool
    /// Run again by Refresh.
    let query: FindQuery
    let limit: Int

    /// `path` shown relative to the searched folder.
    func relativeName(_ path: String) -> String {
        let prefix = root == "/" ? "/" : root + "/"
        return path.hasPrefix(prefix) ? String(path.dropFirst(prefix.count)) : path
    }
}

struct RemoteOperationError: Identifiable {
    let id = UUID()
    let message: String
}

enum RemoteConnectionState: Equatable {
    case disconnected
    case connecting
    case connected
    case failed(String)
}

@MainActor
final class RemotePanelModel: ObservableObject {
    @Published var connectionState: RemoteConnectionState = .disconnected
    @Published var profile: SiteProfile?
    @Published var currentPath = "."
    @Published var items: [RemoteFileItem] = []
    @Published var selection = Set<RemoteFileItem.ID>()
    /// Fixed end of a ⇧-click or ⇧-arrow range.
    @Published var selectionAnchor: RemoteFileItem.ID?
    /// The row the arrow keys move from (the last clicked or reached row).
    @Published var cursor: RemoteFileItem.ID?
    @Published var query = ""
    @Published var showHidden = false
    /// Reorders the listing in place; changing it does not re-list the folder.
    @Published var sortOrder = FileSortOrder() {
        didSet {
            if sortOrder != oldValue {
                items = items.sorted(by: sortOrder)
                search?.items = search?.items.sorted(by: sortOrder) ?? []
            }
        }
    }
    @Published var error: RemoteOperationError?
    @Published var isBusy = false
    /// Smart search results, shown in place of the folder while set.
    @Published var search: RemoteSearchResults?
    /// The remote home folder of the current connection (holds the server trash).
    @Published private(set) var home: String?
    /// Changes made on this site, newest last; Undo reverses the newest.
    @Published private(set) var journal = OperationJournal()
    @Published private(set) var isUndoing = false

    private(set) var session: SSHSession
    private let makeSession: () -> SSHSession
    private var connectionID = UUID()
    private var reloadID = UUID()

    init(makeSession: @escaping () -> SSHSession = { SSHSession() }) {
        self.makeSession = makeSession
        self.session = makeSession()
    }

    var isConnected: Bool { connectionState == .connected }

    /// Changes on every connect/disconnect; drag payloads carry it so a drop from another
    /// window (or an older connection) cannot download paths from the wrong server.
    var connectionToken: UUID { connectionID }

    var visibleItems: [RemoteFileItem] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let source = search?.items ?? items
        let filtered = trimmed.isEmpty ? source : source.filter { $0.name.localizedCaseInsensitiveContains(trimmed) }
        guard let backItem else { return filtered }
        return [backItem] + filtered
    }

    /// While search results are shown, ".." leads back to the folder instead of its parent.
    private var backItem: RemoteFileItem? {
        guard search != nil else { return parentItem }
        return RemoteFileItem(path: currentPath, name: "...", isDirectory: true, isSymlink: false, size: nil,
                              modifiedRaw: "", permissions: "", isParentNavigation: true)
    }

    /// Back to the folder listing (".." or "Back to Folder" while search results are shown).
    func clearSearch() {
        guard search != nil else { return }
        search = nil
        selection = []
        query = ""
    }

    /// Refresh (⌘R): runs a shown search again, otherwise re-reads the folder.
    func refresh() async {
        if let search {
            await runSearch(search.query, title: search.title, limit: search.limit)
        } else {
            await reload()
        }
    }

    /// Runs a read-only search on the server and shows the matches in place of the folder.
    func runSearch(_ query: FindQuery, title: String, limit: Int) async {
        guard isConnected else { return }
        let connection = connectionID
        let session = self.session
        isBusy = true
        do {
            let (entries, truncated) = try await session.find(query, limit: limit)
            guard connectionID == connection else { return }
            isBusy = false
            var results = RemoteSearchResults(title: title, root: query.path, items: [], truncated: truncated,
                                              query: query, limit: limit)
            results.items = entries.map { entry in
                RemoteFileItem(path: entry.name, name: results.relativeName(entry.name), isDirectory: entry.isDirectory,
                               isSymlink: entry.isSymlink, size: entry.isDirectory ? nil : entry.size,
                               modifiedRaw: entry.modifiedRaw, permissions: entry.permissions,
                               isParentNavigation: false)
            }.sorted(by: sortOrder)
            selection = []
            self.query = ""
            search = results
        } catch {
            guard connectionID == connection else { return }
            isBusy = false
            self.error = RemoteOperationError(message: error.localizedDescription)
        }
    }

    var selectedItems: [RemoteFileItem] {
        visibleItems.filter { selection.contains($0.id) && !$0.isParentNavigation }
    }

    /// ↑/↓ (`delta` -1/+1) moves the selection; with `extend` (⇧) it grows or shrinks the range.
    func moveCursor(by delta: Int, extend: Bool) {
        let next = KeyboardSelection.step(
            ids: visibleItems.map(\.id),
            state: .init(selection: selection, anchor: selectionAnchor, cursor: cursor),
            delta: delta, extend: extend)
        selection = next.selection
        selectionAnchor = next.anchor
        cursor = next.cursor
    }

    private var parentItem: RemoteFileItem? {
        guard isConnected, currentPath != "/" else { return nil }
        return RemoteFileItem(
            path: RemotePath.parent(of: currentPath),
            name: "...",
            isDirectory: true,
            isSymlink: false,
            size: nil,
            modifiedRaw: "",
            permissions: "",
            isParentNavigation: true
        )
    }

    /// On success a password is remembered for this app session only; on failure it is
    /// forgotten so a wrong password is not offered again.
    func connect(to profile: SiteProfile, password: String? = nil) async {
        let requestID = UUID()
        connectionID = requestID
        reloadID = UUID()
        let previousSession = session
        let newSession = makeSession()
        session = newSession
        connectionState = .connecting
        self.profile = profile
        items = []
        search = nil
        home = nil
        selection = []
        currentPath = "."
        isBusy = false
        error = nil
        await previousSession.disconnect()
        guard connectionID == requestID else { return }

        do {
            try await newSession.connect(profile, password: password)
            if profile.authMethod == .password, let password {
                SessionPasswords.shared.set(password, for: profile.id)
            }
            guard connectionID == requestID else {
                await newSession.disconnect()
                return
            }
            let home = try await newSession.remoteHomeDirectory()
            guard connectionID == requestID else { return }
            let requested = profile.remotePath.trimmingCharacters(in: .whitespaces)
            let startPath = RemotePath.resolve(requested.isEmpty ? "." : requested, relativeTo: home)
            self.home = home
            // The log survives reconnecting to the same site, not switching to another one.
            journal.bind(to: profile.id.uuidString)
            connectionState = .connected
            await navigate(to: startPath)
        } catch {
            guard connectionID == requestID else { return }
            if profile.authMethod == .password, !(await newSession.isConnected) {
                SessionPasswords.shared.remove(for: profile.id)
            }
            await newSession.disconnect()
            guard connectionID == requestID else { return }
            connectionState = .failed(error.localizedDescription)
        }
    }

    func disconnect() async {
        connectionID = UUID()
        reloadID = UUID()
        let previousSession = session
        session = makeSession()
        connectionState = .disconnected
        profile = nil
        items = []
        search = nil
        home = nil
        selection = []
        currentPath = "."
        isBusy = false
        error = nil
        await previousSession.disconnect()
    }

    /// Returns `false` only when this listing failed; superseded listings count as success.
    @discardableResult
    func reload() async -> Bool {
        guard isConnected else { return false }
        let requestID = UUID()
        reloadID = requestID
        let path = currentPath
        isBusy = true
        defer { if reloadID == requestID { isBusy = false } }
        do {
            let entries = try await session.listDirectory(path)
            guard reloadID == requestID, isConnected else { return true }
            items = entries
                .filter { showHidden || !$0.name.hasPrefix(".") }
                .map { entry in
                    RemoteFileItem(
                        path: RemotePath.join(path, entry.name),
                        name: entry.name,
                        isDirectory: entry.isDirectory,
                        isSymlink: entry.isSymlink,
                        size: entry.isDirectory ? nil : entry.size,
                        modifiedRaw: entry.modifiedRaw,
                        permissions: entry.permissions,
                        isParentNavigation: false
                    )
                }
                .sorted(by: sortOrder)
            let visible = Set(visibleItems.map(\.id))
            selection = selection.filter { visible.contains($0) }
            return true
        } catch {
            guard reloadID == requestID, isConnected else { return true }
            self.error = RemoteOperationError(message: error.localizedDescription)
            items = []
            selection = []
            return false
        }
    }

    func navigate(to path: String) async {
        guard isConnected else { return }
        let previousPath = currentPath
        let target = RemotePath.resolve(path, relativeTo: currentPath)
        currentPath = target
        search = nil
        selection = []
        query = ""
        // A mistyped or unreadable path must not leave the panel stranded on an empty listing.
        let connection = connectionID
        if await !reload(), connectionID == connection, currentPath == target, previousPath.hasPrefix("/"),
           previousPath != target {
            currentPath = previousPath
            let error = self.error
            await reload()
            self.error = error ?? self.error
        }
    }

    func goParent() async {
        if search != nil {
            clearSearch()
            return
        }
        guard isConnected, currentPath != "/" else { return }
        await navigate(to: RemotePath.parent(of: currentPath))
    }

    func open(_ item: RemoteFileItem) async {
        if item.isParentNavigation || item.isDirectory {
            await navigate(to: item.path)
        } else if item.isSymlink, isConnected {
            // `ls -l` reports links as `l`, so ask the server whether the link points at a folder.
            let session = self.session
            guard (try? await session.itemKinds([item.path]))?.first == .directory, session === self.session else { return }
            await navigate(to: item.path)
        }
    }

    func createFolder(named name: String) async {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard isConnected, validEntryName(trimmed) else { return }
        let session = self.session
        let site = journal.site
        let path = RemotePath.join(currentPath, trimmed)
        do {
            // Only a folder this call created is logged, so Undo never removes one that existed.
            let existed = try await session.itemKinds([path]).first != .missing
            try await session.makeDirectory(path)
            if !existed { record(site: site, "New folder \(trimmed)", [.createFolder(path)]) }
            await reload()
        } catch {
            self.error = RemoteOperationError(message: error.localizedDescription)
        }
    }

    func renameSelected(to newName: String) async {
        guard let item = selectedItems.first else { return }
        let trimmed = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        // Search results show paths below the searched folder; the rename is of the last part.
        guard isConnected, validEntryName(trimmed), trimmed != (item.path as NSString).lastPathComponent else { return }
        let newPath = RemotePath.join(RemotePath.parent(of: item.path), trimmed)
        let site = journal.site
        do {
            try await session.rename(from: item.path, to: newPath)
            record(site: site, "Rename \((item.path as NSString).lastPathComponent) to \(trimmed)",
                   [.rename(from: item.path, to: newPath)])
            if var results = search {
                results.items = results.items.map { found in
                    guard found.path == item.path else { return found }
                    return RemoteFileItem(path: newPath, name: results.relativeName(newPath),
                                          isDirectory: found.isDirectory, isSymlink: found.isSymlink, size: found.size,
                                          modifiedRaw: found.modifiedRaw, permissions: found.permissions,
                                          isParentNavigation: false)
                }
                search = results
                selection = []
            }
            await reload()
        } catch {
            self.error = RemoteOperationError(message: error.localizedDescription)
        }
    }

    /// The selection with its modes from the listing for the Permissions dialog; symbolic links
    /// are left out (chmod would change their targets) and counted.
    func permissionTargets() -> (targets: [FilePermissions.Target], skippedLinks: Int) {
        var targets: [FilePermissions.Target] = []
        var skipped = 0
        for item in selectedItems {
            guard !item.isSymlink, !item.permissions.hasPrefix("l") else {
                skipped += 1
                continue
            }
            guard let mode = FilePermissions.parse(symbolic: item.permissions) else { continue }
            targets.append(FilePermissions.Target(path: item.path, mode: mode, isDirectory: item.isDirectory))
        }
        return (targets, skipped)
    }

    /// Changes the permissions of the targets (chmod) and logs the changes as one Undo step.
    func changePermissions(_ targets: [FilePermissions.Target], to mode: Int) async {
        guard isConnected, !targets.isEmpty else { return }
        let session = self.session
        let site = journal.site
        do {
            let outcomes = try await session.changeModes(targets.map { ($0.path, mode) })
            var changes: [OperationJournal.ModeChange] = []
            var errors: [String] = []
            for (target, outcome) in zip(targets, outcomes) {
                if let reason = outcome {
                    errors.append("\((target.path as NSString).lastPathComponent): \(reason)")
                } else if target.mode != mode {
                    changes.append(.init(path: target.path, from: target.mode, to: mode))
                }
            }
            let title = targets.count == 1
                ? "Permissions of \((targets[0].path as NSString).lastPathComponent) to \(FilePermissions.octal(mode))"
                : "Permissions of \(targets.count) items to \(FilePermissions.octal(mode))"
            record(site: site, title, [.changeMode(changes)])
            guard session === self.session else { return }
            await refresh()
            if !errors.isEmpty {
                self.error = RemoteOperationError(message: "Some permissions were not changed:\n" + errors.joined(separator: "\n"))
            }
        } catch {
            self.error = RemoteOperationError(message: error.localizedDescription)
        }
    }

    /// Renames the previewed items (batch rename) and logs every rename made as one Undo step.
    func renameBatch(_ rows: [BatchRename.Row]) async {
        guard isConnected, rows.contains(where: \.willRename) else { return }
        let session = self.session
        let site = journal.site
        let tag = String(UUID().uuidString.replacingOccurrences(of: "-", with: "").prefix(8)).lowercased()
        let outcome = await BatchRename.execute(rows, tag: tag) { batch in
            do {
                return try await session.renameMany(batch)
            } catch {
                return batch.map { _ in error.localizedDescription }
            }
        }
        guard session === self.session else { return }
        if !outcome.renamed.isEmpty {
            let title = outcome.count == 1 ? "Rename 1 item" : "Rename \(outcome.count) items"
            record(site: site, title, outcome.renamed.map { .rename(from: $0.from, to: $0.to) })
        }
        // Search results are listed by the old names; search again.
        await refresh()
        if !outcome.errors.isEmpty {
            self.error = RemoteOperationError(message: "Some items were not renamed:\n" + outcome.errors.joined(separator: "\n"))
        }
    }

    /// Moves the selection to the server trash (items already in the trash are deleted for good).
    func deleteSelected() async {
        let targets = selectedItems
        guard isConnected, !targets.isEmpty else { return }
        let session = self.session
        let title = targets.count == 1
            ? "Delete \((targets[0].path as NSString).lastPathComponent)"
            : "Delete \(targets.count) items"
        let errors = await trashPaths(targets.map(\.path), title: title, on: session)
        if !errors.isEmpty {
            self.error = RemoteOperationError(message: errors.joined(separator: "\n"))
        }
        // Refresh even after a partial failure so already-deleted items disappear.
        guard session === self.session else { return }
        let error = self.error
        await reload()
        self.error = error ?? self.error
    }

    /// Sends `paths` to the server trash in one call and logs the batch as one Undo step;
    /// shared by Delete and approved ⌘K plans. Returns the failures; deleted items also
    /// leave the shown search results. The caller refreshes the listing.
    func trashPaths(_ paths: [String], title: String, on session: SSHSession) async -> [String] {
        guard !paths.isEmpty else { return [] }
        let site = journal.site
        let outcomes: [TrashOutcome]
        do {
            outcomes = try await session.moveToTrash(paths)
        } catch {
            return [error.localizedDescription]
        }
        let gone = zip(paths, outcomes).compactMap { path, outcome -> String? in
            if case .failed = outcome { return nil }
            return path
        }
        // Items inside a deleted folder are gone too.
        search?.items.removeAll { item in gone.contains { item.path == $0 || item.path.hasPrefix($0 + "/") } }
        let (items, errors) = OperationJournal.trashedItems(paths, outcomes)
        if session === self.session { record(site: site, title, [.trash(items)]) }
        return errors
    }

    /// Logs a change made on `site` (the journal's site when the change started).
    private func record(site: String?, _ title: String, _ operations: [OperationJournal.Operation]) {
        guard let site, journal.site == site else { return }
        journal.record(title, operations)
    }

    /// Logs a file replaced on the server whose old content was kept as `version`, when the change
    /// happened on this panel's site (any connection to it: the panel's, or a temporary one of
    /// Send to Servers).
    func recordOverwrite(session: SSHSession, path: String, version: String) async {
        guard let site = await session.profile?.id.uuidString, journal.site == site else { return }
        record(site: site, "Replace \(RemotePath.name(path))", [.overwrite(path: path, version: version)])
    }

    /// Puts a saved version of `path` back (the current content becomes a version itself) and logs
    /// it, so Undo returns to the content before the restore.
    @discardableResult
    func restoreVersion(_ version: String, of path: String) async -> Bool {
        guard isConnected else { return false }
        let session = self.session
        let site = journal.site
        do {
            if let saved = try await session.restoreVersion(version, to: path) {
                record(site: site, "Restore version of \(RemotePath.name(path))", [.overwrite(path: path, version: saved)])
            }
            if session === self.session { await refresh() }
            return true
        } catch {
            self.error = RemoteOperationError(message: error.localizedDescription)
            return false
        }
    }

    /// Whether Undo has something to reverse right now.
    var canUndo: Bool { isConnected && !isUndoing && journal.last != nil }

    /// Reverses the newest logged change, then shows the folder (or search results) again.
    func undoLast() async {
        guard canUndo, let entry = journal.last else { return }
        let site = journal.site
        let session = self.session
        isUndoing = true
        let result = await OperationJournal.undo(entry, on: session)
        isUndoing = false
        if journal.site == site { journal.finishUndo(entry.id, remaining: result.remaining) }
        guard session === self.session else { return }
        await refresh()
        if !result.errors.isEmpty {
            error = RemoteOperationError(message: "Undo of “\(entry.title)” was incomplete:\n"
                + result.errors.joined(separator: "\n"))
        }
    }

    /// Permanently deletes the server trash; logged deletes can then no longer be undone.
    func emptyTrash() async {
        guard isConnected else { return }
        let session = self.session
        let site = journal.site
        do {
            try await session.emptyTrash()
            if journal.site == site { journal.forgetTrash() }
            guard session === self.session else { return }
            if let home, currentPath == RemotePath.join(home, SSHSession.trashFolder)
                || currentPath.hasPrefix(RemotePath.join(home, SSHSession.trashFolder) + "/") {
                await navigate(to: home)
            } else {
                await refresh()
            }
        } catch {
            self.error = RemoteOperationError(message: error.localizedDescription)
        }
    }

    private func validEntryName(_ name: String) -> Bool {
        guard !name.isEmpty, name != ".", name != "..", !name.contains("/"), !name.contains("\0") else {
            error = RemoteOperationError(message: "Enter a single file or folder name without /; . and .. are not valid names.")
            return false
        }
        return true
    }
}
