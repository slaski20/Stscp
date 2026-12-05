// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import CryptoKit
import Foundation

/// Editing a remote file in the editor from Settings (F4; port of `remote_edit.rs`). The file is
/// downloaded into a private folder, and every save in the editor uploads it back. Before an
/// upload the server copy is checked: if someone else changed it since it was downloaded (or last
/// uploaded), the user decides. The commander view polls the copies; this type holds their state.
struct EditedFile {
    let remotePath: String
    let local: URL
    /// The server copy as stscp last saw it (download or own upload).
    var remoteStamp: RemoteStamp?
    /// Local modification time and size when last looked at.
    private var seen: LocalStamp?
    /// Content last downloaded or uploaded.
    private var synced: Data

    private struct LocalStamp: Equatable {
        let modified: Date
        let size: Int64
    }

    private static func localStamp(_ url: URL) -> LocalStamp? {
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.path),
              let modified = attributes[.modificationDate] as? Date,
              let size = (attributes[.size] as? NSNumber)?.int64Value else { return nil }
        return LocalStamp(modified: modified, size: size)
    }

    private static func contentHash(_ url: URL) -> Data? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return Data(SHA256.hash(data: data))
    }

    init(remotePath: String, local: URL, remoteStamp: RemoteStamp?) {
        self.remotePath = remotePath
        self.local = local
        self.remoteStamp = remoteStamp
        seen = Self.localStamp(local)
        synced = Self.contentHash(local) ?? Data()
    }

    /// New content saved since the last sync: its hash, to pass to `markSynced` after the upload.
    /// Saving without changes (or touching the file) does not count.
    mutating func savedChanges() -> Data? {
        guard let now = Self.localStamp(local), now != seen else { return nil }
        seen = now
        guard let hash = Self.contentHash(local), hash != synced else { return nil }
        return hash
    }

    mutating func markSynced(_ hash: Data, remoteStamp: RemoteStamp?) {
        synced = hash
        self.remoteStamp = remoteStamp
    }

    /// Whether the server copy changed behind stscp's back (an unknown stamp counts as unchanged).
    func changedOnServer(_ now: RemoteStamp?) -> Bool {
        guard let remoteStamp, let now else { return false }
        return remoteStamp != now
    }

    /// Deletes the local copy and its private folder.
    func removeCopy() {
        try? FileManager.default.removeItem(at: local.deletingLastPathComponent())
    }
}
