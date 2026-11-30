// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import Stscp

private func testProfile() -> SiteProfile {
    var value = SiteProfile()
    value.host = "first.example"
    value.username = "tester"
    return value
}

/// A session whose remote commands run in a local `/bin/sh` with `HOME` set to `home`,
/// exactly as ssh would hand the quoted words to the server's shell.
private func localServer(home: URL) async throws -> SSHSession {
    let target = "tester@first.example"
    let homePath = home.path
    let session = SSHSession(run: { _, arguments in
        guard let at = arguments.firstIndex(of: target), at + 1 < arguments.count else {
            return ProcessResult(exitCode: 0, stdout: "", stderr: "")
        }
        let command = arguments[(at + 1)...].joined(separator: " ")
        return try await ProcessRunner.run(executable: "/usr/bin/env",
                                           arguments: ["HOME=\(homePath)", "/bin/sh", "-c", command])
    })
    try await session.connect(testProfile())
    return session
}

private func temporaryFolder(_ prefix: String) throws -> URL {
    let url = FileManager.default.temporaryDirectory.appendingPathComponent("\(prefix)-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

@Suite(.timeLimit(.minutes(1)))
struct OperationJournalTests {
    @Test func trashMovesItemsAndRestorePutsThemBackWithoutOverwriting() async throws {
        let fm = FileManager.default
        let root = try temporaryFolder("stscp-trash")
        defer { try? fm.removeItem(at: root) }
        let home = root.appendingPathComponent("home")
        let work = root.appendingPathComponent("work dir")
        try fm.createDirectory(at: work.appendingPathComponent("-folder/inner"), withIntermediateDirectories: true)
        try fm.createDirectory(at: home, withIntermediateDirectories: true)
        try "one".write(to: work.appendingPathComponent("it's a file.txt"), atomically: true, encoding: .utf8)
        try "two".write(to: work.appendingPathComponent("-folder/inner/x"), atomically: true, encoding: .utf8)
        try "three".write(to: work.appendingPathComponent("same.txt"), atomically: true, encoding: .utf8)
        let session = try await localServer(home: home)
        let path = { (name: String) in work.appendingPathComponent(name).path }

        let paths = [path("it's a file.txt"), path("-folder"), path("missing"), path("same.txt")]
        let outcomes = try await session.moveToTrash(paths)
        let trashed = outcomes.compactMap { outcome -> String? in
            if case .trashed(let path) = outcome { return path }
            return nil
        }
        #expect(trashed.count == 3)
        if case .failed(let message) = outcomes[2] { #expect(message.contains("missing")) } else { Issue.record("expected failure") }
        let trash = home.appendingPathComponent(SSHSession.trashFolder).path
        #expect(trashed.allSatisfy { $0.hasPrefix(trash + "/") })
        #expect(try String(contentsOfFile: trashed[0], encoding: .utf8) == "one")
        #expect(!fm.fileExists(atPath: path("-folder")))
        let permissions = try fm.attributesOfItem(atPath: trash)[.posixPermissions] as? Int
        #expect(permissions == 0o700)

        // A new item took one of the names: that one stays in the trash.
        try "new".write(toFile: path("same.txt"), atomically: true, encoding: .utf8)
        let restored = try await session.restoreFromTrash([
            (trashed[0], paths[0]), (trashed[1], paths[1]), (trashed[2], paths[3]),
            (trash + "/gone/1/nothing", path("nothing")),
        ])
        #expect(restored == [.restored, .restored, .targetExists, .missing])
        #expect(try String(contentsOfFile: path("-folder/inner/x"), encoding: .utf8) == "two")
        #expect(try String(contentsOfFile: path("same.txt"), encoding: .utf8) == "new")
        #expect(try String(contentsOfFile: trashed[2], encoding: .utf8) == "three")

        // Deleting inside the trash is permanent; emptying removes the trash folder.
        #expect(try await session.moveToTrash([trashed[2]]) == [.removed])
        try await session.emptyTrash()
        #expect(!fm.fileExists(atPath: trash))
    }

    @Test func undoReversesEntriesNewestFirst() async throws {
        let fm = FileManager.default
        let root = try temporaryFolder("stscp-undo")
        defer { try? fm.removeItem(at: root) }
        let home = root.appendingPathComponent("home")
        try fm.createDirectory(at: root.appendingPathComponent("dir"), withIntermediateDirectories: true)
        try fm.createDirectory(at: home, withIntermediateDirectories: true)
        try "a".write(to: root.appendingPathComponent("dir/a.txt"), atomically: true, encoding: .utf8)
        let session = try await localServer(home: home)
        let path = { (name: String) in root.appendingPathComponent(name).path }

        var journal = OperationJournal()
        journal.bind(to: "site")
        try await session.makeDirectory(path("new"))
        journal.record("New folder", [.createFolder(path("new"))])
        try await session.rename(from: path("dir/a.txt"), to: path("dir/b.txt"))
        journal.record("Rename", [.rename(from: path("dir/a.txt"), to: path("dir/b.txt"))])
        let outcomes = try await session.moveToTrash([path("dir")])
        let (items, errors) = OperationJournal.trashedItems([path("dir")], outcomes)
        #expect(errors.isEmpty)
        journal.record("Delete dir", [.trash(items)])

        while let entry = journal.last {
            let result = await OperationJournal.undo(entry, on: session)
            #expect(result.errors.isEmpty)
            journal.finishUndo(entry.id, remaining: result.remaining)
        }
        #expect(try String(contentsOfFile: path("dir/a.txt"), encoding: .utf8) == "a")
        #expect(!fm.fileExists(atPath: path("new")))
    }

    @Test func journalCapsEntriesAndForgetsTrashAfterEmptying() {
        var journal = OperationJournal()
        journal.bind(to: "site")
        journal.record("Nothing", [.trash([])])
        #expect(journal.entries.isEmpty)
        let item = OperationJournal.TrashedItem(original: "/a", trashed: "/t/a")
        for n in 0..<(OperationJournal.maxEntries + 5) { journal.record("Delete \(n)", [.trash([item])]) }
        #expect(journal.entries.count == OperationJournal.maxEntries)
        #expect(journal.entries.first?.title == "Delete 5")
        journal.record("Rename", [.rename(from: "/a", to: "/b")])
        journal.forgetTrash()
        #expect(journal.entries.map(\.title) == ["Rename"])
        journal.bind(to: "other")
        #expect(journal.entries.isEmpty)
    }

    @Test func deleteMessageSaysTrashOrPermanent() {
        let home = "/home/u"
        #expect(OperationJournal.deleteMessage(names: ["a.txt"], home: home, paths: ["/home/u/a.txt"])
            .hasPrefix("Move a.txt to the server trash"))
        #expect(OperationJournal.deleteMessage(names: ["a.txt"], home: home, paths: ["/home/u/.stscp-trash/1/a.txt"])
            .hasPrefix("Permanently"))
    }

    @MainActor
    @Test func remoteDeleteIsLoggedForUndo() async {
        let run: @Sendable (String, [String]) async throws -> ProcessResult = { _, arguments in
            if arguments.contains(where: { $0.contains("stscp-trash\"; b=") }) {
                return ProcessResult(exitCode: 0, stdout: "t/home/test/.stscp-trash/b/1\n", stderr: "")
            }
            if arguments.contains("'/bin/ls'") {
                return ProcessResult(exitCode: 0, stdout: "-rw-r--r-- 1 501 20 42 Nov 13 10:15 file.txt\n", stderr: "")
            }
            return ProcessResult(exitCode: 0, stdout: "/home/test\n", stderr: "")
        }
        let model = RemotePanelModel(makeSession: { SSHSession(run: run) })
        await model.connect(to: testProfile())
        model.selection = ["/home/test/file.txt"]
        await model.deleteSelected()
        #expect(model.journal.last?.title == "Delete file.txt")
        #expect(model.journal.last?.operations == [.trash([
            OperationJournal.TrashedItem(original: "/home/test/file.txt", trashed: "/home/test/.stscp-trash/b/1/file.txt"),
        ])])
        #expect(model.canUndo)
    }
}
