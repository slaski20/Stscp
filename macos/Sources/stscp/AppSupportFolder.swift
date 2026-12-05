// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// The app's folder in `~/Library/Application Support`: `stscp`.
enum AppSupportFolder {
    static let name = "stscp"
    /// Earlier builds used this name.
    static let legacyName = "Stscp"

    /// `~/Library/Application Support/stscp`, after moving an old `Stscp` folder there once.
    static var url: URL { prepared }

    private static let prepared: URL = {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        migrateLegacyName(in: appSupport)
        return appSupport.appendingPathComponent(name, isDirectory: true)
    }()

    /// Renames `Stscp` to `stscp` through a temporary name, so it works on case-insensitive disks
    /// too. Leaves everything alone when `stscp` already exists as a separate folder.
    static func migrateLegacyName(in parent: URL, fileManager: FileManager = .default) {
        guard let entries = try? fileManager.contentsOfDirectory(atPath: parent.path),
              entries.contains(legacyName), !entries.contains(name) else { return }
        let legacy = parent.appendingPathComponent(legacyName, isDirectory: true)
        let temporary = parent.appendingPathComponent("\(name)-rename-\(UUID().uuidString)", isDirectory: true)
        do {
            try fileManager.moveItem(at: legacy, to: temporary)
        } catch {
            return
        }
        do {
            try fileManager.moveItem(at: temporary, to: parent.appendingPathComponent(name, isDirectory: true))
        } catch {
            try? fileManager.moveItem(at: temporary, to: legacy)
        }
    }
}
