// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import stscp

private func temporaryParent() throws -> URL {
    let url = FileManager.default.temporaryDirectory.appendingPathComponent("stscp-appsupport-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

@Test func legacyFolderIsRenamedWithItsFiles() throws {
    let parent = try temporaryParent()
    defer { try? FileManager.default.removeItem(at: parent) }
    let legacy = parent.appendingPathComponent("Stscp")
    try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)
    try Data("[]".utf8).write(to: legacy.appendingPathComponent("sites.json"))

    AppSupportFolder.migrateLegacyName(in: parent)

    let entries = try FileManager.default.contentsOfDirectory(atPath: parent.path)
    #expect(entries == ["stscp"])
    let sites = try String(contentsOf: parent.appendingPathComponent("stscp/sites.json"), encoding: .utf8)
    #expect(sites == "[]")
}

@Test func existingNewFolderIsLeftAlone() throws {
    let parent = try temporaryParent()
    defer { try? FileManager.default.removeItem(at: parent) }
    try FileManager.default.createDirectory(at: parent.appendingPathComponent("stscp"), withIntermediateDirectories: true)

    AppSupportFolder.migrateLegacyName(in: parent)

    #expect(try FileManager.default.contentsOfDirectory(atPath: parent.path) == ["stscp"])
}
