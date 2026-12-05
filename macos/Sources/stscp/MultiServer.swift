// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Working with servers other than the one in the panel: Copy to Another Server (a file or
/// folder from the connected server straight to a second one) and Send to Servers (local files to
/// several servers at once, with a preview per server). Pure logic plus connecting; the windows
/// are `RelayView` and `SendToServersView`. Port of `multi_server.rs`.
enum MultiServer {
    /// A target folder as typed: empty or `~` is the home folder, `~/x` and relative paths are
    /// below it, absolute paths stay.
    static func resolveFolder(_ input: String, home: String) -> String {
        let input = input.trimmingCharacters(in: .whitespaces)
        if input.isEmpty || input == "~" { return home }
        if input.hasPrefix("~/") { return RemotePath.resolve(String(input.dropFirst(2)), relativeTo: home) }
        return RemotePath.resolve(input, relativeTo: home)
    }

    /// The password to use for `profile`: typed now, or remembered from this app session.
    @MainActor
    static func password(for profile: SiteProfile, typed: String) -> String? {
        guard profile.authMethod == .password else { return nil }
        if !typed.isEmpty { return typed }
        return SessionPasswords.shared.password(for: profile.id)
    }

    /// Whether the site needs a password typed in the window (none remembered).
    @MainActor
    static func needsPassword(_ profile: SiteProfile) -> Bool {
        profile.authMethod == .password && SessionPasswords.shared.password(for: profile.id) == nil
    }

    /// Opens a separate connection to `profile` and returns it with the remote home folder.
    static func connect(_ profile: SiteProfile, password: String?) async throws -> (SSHSession, String) {
        let session = SSHSession()
        do {
            try await session.connect(profile, password: password)
            return (session, try await session.remoteHomeDirectory())
        } catch {
            await session.disconnect()
            throw SSHError.connectionFailed("\(profile.name): \(error.localizedDescription)")
        }
    }

    enum Action: Equatable, Sendable {
        case create
        /// Replaces a file (its old content is kept as a version); the line changes when both are text.
        case replace((added: Int, removed: Int)?)
        /// A folder is merged into the existing one.
        case merge
        /// A file where a folder would go, or the other way round: always skipped.
        case typeDiffers

        static func == (lhs: Action, rhs: Action) -> Bool {
            switch (lhs, rhs) {
            case (.create, .create), (.merge, .merge), (.typeDiffers, .typeDiffers): return true
            case (.replace(let a), .replace(let b)): return a?.added == b?.added && a?.removed == b?.removed
            default: return false
            }
        }
    }

    /// One local item and what sending it to one server would do.
    struct Planned: Equatable, Sendable {
        let name: String
        let remotePath: String
        let isDirectory: Bool
        var action: Action

        var sends: Bool { action != .typeDiffers }
    }

    /// What to do with each item, from the kinds found on the server.
    static func plan(_ names: [(name: String, isDirectory: Bool)], folder: String, kinds: [RemoteItemKind]) -> [Planned] {
        zip(names, kinds).map { item, kind in
            let action: Action
            switch (kind, item.isDirectory) {
            case (.missing, _): action = .create
            case (.directory, true): action = .merge
            case (.file, false): action = .replace(nil)
            default: action = .typeDiffers
            }
            return Planned(name: item.name, remotePath: RemotePath.join(folder, item.name),
                           isDirectory: item.isDirectory, action: action)
        }
    }

    /// Line changes between the server's text and the local text, if both are text.
    static func changeCounts(server: String, local: String) -> (added: Int, removed: Int)? {
        guard !FileVersions.isBinary(server), !FileVersions.isBinary(local),
              let lines = FileVersions.diff(server, local, context: 0) else { return nil }
        return FileVersions.stats(lines)
    }

    /// One line per item for the preview, e.g. `app.conf: replace (+3 −1 lines)`.
    static func describe(_ items: [Planned]) -> [String] {
        items.map { item in
            let what: String
            switch item.action {
            case .create: what = "new"
            case .replace(let counts?) where counts.added == 0 && counts.removed == 0: what = "replace (identical content)"
            case .replace(let counts?): what = "replace (+\(counts.added) −\(counts.removed) lines)"
            case .replace(nil): what = "replace (old version kept)"
            case .merge: what = "merge into the existing folder"
            case .typeDiffers: what = "skipped: a file and a folder have this name"
            }
            return "\(item.name): \(what)"
        }
    }

    /// Names taken on the target server, for Copy to Another Server (which never overwrites).
    static func taken(_ names: [String], kinds: [RemoteItemKind]) -> [String] {
        zip(names, kinds).filter { $0.1 != .missing }.map(\.0)
    }
}
