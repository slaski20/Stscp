// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import stscp

/// A session whose remote commands run in a local `/bin/sh` with `HOME` set to `home`.
private func localServer(home: URL) async throws -> SSHSession {
    var profile = SiteProfile()
    profile.host = "versions.example"
    profile.username = "tester"
    let target = "tester@versions.example"
    let homePath = home.path
    let session = SSHSession(run: { _, arguments in
        guard let at = arguments.firstIndex(of: target), at + 1 < arguments.count else {
            return ProcessResult(exitCode: 0, stdout: "", stderr: "")
        }
        let command = arguments[(at + 1)...].joined(separator: " ")
        return try await ProcessRunner.run(executable: "/usr/bin/env",
                                           arguments: ["HOME=\(homePath)", "/bin/sh", "-c", command])
    })
    try await session.connect(profile)
    return session
}

@Suite(.timeLimit(.minutes(1)))
struct MultiServerAndVersionsTests {
    @Test func versionsAreSavedListedRestoredAndUndone() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("stscp-versions-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        let home = root.appendingPathComponent("home")
        try fm.createDirectory(at: home, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("it's app.conf").path
        let session = try await localServer(home: home)

        // Nothing to keep yet.
        #expect(try await session.saveVersion(of: file) == nil)
        try "one\n".write(toFile: file, atomically: true, encoding: .utf8)
        let first = try #require(try await session.saveVersion(of: file))
        try "two\n".write(toFile: file, atomically: true, encoding: .utf8)
        let versions = try await session.listVersions(of: file)
        #expect(versions.map(\.path) == [first])
        #expect(versions.first?.size == 4)
        let folder = (first as NSString).deletingLastPathComponent
        #expect(try fm.attributesOfItem(atPath: folder)[.posixPermissions] as? Int == 0o700)

        // Restoring keeps the current content as a version; Undo puts it back.
        let saved = try #require(try await session.restoreVersion(first, to: file))
        #expect(try String(contentsOfFile: file, encoding: .utf8) == "one\n")
        var journal = OperationJournal()
        journal.bind(to: "site")
        journal.record("Restore version", [.overwrite(path: file, version: saved)])
        let entry = try #require(journal.last)
        _ = await OperationJournal.undo(entry, on: session)
        #expect(try String(contentsOfFile: file, encoding: .utf8) == "two\n")
        #expect(try await session.sha256(of: file) == "27dd8ed44a83ff94d557f9fd0412ed5a8cbca69ea04922d88c01184a07300a5a")
    }

    @Test func versionListIsNewestFirstWithReadableTimes() {
        let list = FileVersions.parseList("4 /h/v/20261204-090000-aaaaaaaa\n12 /h/v/20261204-140509-ab12cd34\nnoise\n")
        #expect(list.map(\.saved) == ["2026-12-04 14:05:09", "2026-12-04 09:00:00"])
        #expect(list.map(\.size) == [12, 4])
        #expect(FileVersions.savedTime("other") == "other")
    }

    @Test func diffShowsRemovedBeforeAddedAndFoldsContext() throws {
        let old = (1...20).map { "line \($0)" }.joined(separator: "\n")
        let new = old.replacingOccurrences(of: "line 10", with: "line ten")
        let lines = try #require(FileVersions.diff(old, new, context: 2))
        #expect(lines.contains(.removed("line 10")))
        let removed = try #require(lines.firstIndex(of: .removed("line 10")))
        #expect(lines[removed + 1] == .added("line ten"))
        #expect(lines.first == .skipped(7))
        let counts = FileVersions.stats(lines)
        #expect(counts.added == 1 && counts.removed == 1)
        #expect(FileVersions.isBinary("a\u{0}b"))
    }

    @Test func sendPlanAndPreview() {
        let planned = MultiServer.plan([("new.txt", false), ("app.conf", false), ("site", true), ("clash", true)],
                                       folder: "/srv", kinds: [.missing, .file, .directory, .file])
        #expect(planned.map(\.remotePath) == ["/srv/new.txt", "/srv/app.conf", "/srv/site", "/srv/clash"])
        #expect(planned.map(\.sends) == [true, true, true, false])
        var withCounts = planned
        withCounts[1].action = .replace(MultiServer.changeCounts(server: "a\nb\n", local: "a\nc\nd\n"))
        #expect(MultiServer.describe(withCounts) == [
            "new.txt: new", "app.conf: replace (+2 −1 lines)", "site: merge into the existing folder",
            "clash: skipped: a file and a folder have this name",
        ])
        #expect(MultiServer.resolveFolder("", home: "/home/u") == "/home/u")
        #expect(MultiServer.resolveFolder("~/www", home: "/home/u") == "/home/u/www")
        #expect(MultiServer.resolveFolder("/srv", home: "/home/u") == "/srv")
        #expect(MultiServer.taken(["a", "b"], kinds: [.file, .missing]) == ["a"])
    }

    @Test func localSHA256MatchesKnownDigest() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("stscp-sha-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: url) }
        try Data("abc".utf8).write(to: url)
        #expect(try await TransferQueue.localSHA256(url)
            == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    }

    @Test @MainActor func paletteFindsCommandsByKeyword() {
        #expect(CommandPalette.filter("").count == CommandPalette.commands.count)
        #expect(CommandPalette.filter("ver").first?.action == .versions)
        #expect(CommandPalette.filter("deploy").first?.action == .sendToServers)
        #expect(CommandPalette.filter("chmod").first?.action == .changePermissions)
        #expect(CommandPalette.filter("zzzz").isEmpty)
    }
}
