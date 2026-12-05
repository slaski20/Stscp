// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import stscp

private func testProfile() -> SiteProfile {
    var value = SiteProfile()
    value.host = "first.example"
    value.username = "tester"
    return value
}

/// A session whose remote commands run in a local `/bin/sh` with `HOME` set to `home`.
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

@Suite(.timeLimit(.minutes(1)))
struct PermissionsTests {
    @Test func parsesLsModes() {
        #expect(FilePermissions.parse(symbolic: "drwxr-xr-x") == 0o755)
        #expect(FilePermissions.parse(symbolic: "-rw-r--r--@") == 0o644)
        #expect(FilePermissions.parse(symbolic: "drwxrwsr-t") == 0o3775)
        #expect(FilePermissions.parse(symbolic: "-rwSr--r-T") == 0o5644)
        #expect(FilePermissions.parse(symbolic: "drwx") == nil)
        #expect(FilePermissions.parse(symbolic: "-rwzr--r--") == nil)
    }

    @Test func octalAndSymbolicRoundTrip() {
        for mode in [0, 0o644, 0o755, 0o700, 0o2775, 0o1777, 0o4755, 0o6000] {
            #expect(FilePermissions.parse(octal: FilePermissions.octal(mode)) == mode)
            #expect(FilePermissions.parse(symbolic: "-" + FilePermissions.symbolic(mode)) == mode)
        }
        #expect(FilePermissions.octal(0o7) == "007")
        #expect(FilePermissions.octal(0o2775) == "2775")
        #expect(FilePermissions.symbolic(0o2644) == "rw-r-Sr--")
        for text in ["", "8", "0755x", "12345", "-1", "7 5"] {
            #expect(FilePermissions.parse(octal: text) == nil)
        }
        #expect(FilePermissions.chmodArgument(0o755) == "00755")
    }

    @Test func changeModesRunsChmodAndUndoRestoresTheOldModes() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("stscp-chmod-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        let home = root.appendingPathComponent("home")
        try fm.createDirectory(at: home, withIntermediateDirectories: true)
        let path = { (name: String) in root.appendingPathComponent(name).path }
        let mode = { (name: String) in ((try? fm.attributesOfItem(atPath: path(name))[.posixPermissions] as? Int) ?? -1) & 0o7777 }
        try "x".write(toFile: path("-dash file.txt"), atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o644], ofItemAtPath: path("-dash file.txt"))
        try fm.createDirectory(atPath: path("it's dir"), withIntermediateDirectories: true)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: path("it's dir"))
        let session = try await localServer(home: home)

        let outcomes = try await session.changeModes([(path("-dash file.txt"), 0o600), (path("it's dir"), 0o750),
                                                      (path("gone"), 0o600)])
        #expect(outcomes[0] == nil)
        #expect(outcomes[1] == nil)
        #expect(outcomes[2] == "The item no longer exists.")
        #expect(mode("-dash file.txt") == 0o600)
        #expect(mode("it's dir") == 0o750)

        var journal = OperationJournal()
        journal.bind(to: "site")
        journal.record("Permissions", [.changeMode([
            .init(path: path("-dash file.txt"), from: 0o644, to: 0o600),
            .init(path: path("it's dir"), from: 0o755, to: 0o750),
        ])])
        #expect(journal.last?.details.first == "\(path("-dash file.txt")): 644 → 600")
        let entry = try #require(journal.last)
        let result = await OperationJournal.undo(entry, on: session)
        #expect(result.errors.isEmpty)
        #expect(result.remaining.isEmpty)
        #expect(mode("-dash file.txt") == 0o644)
        #expect(mode("it's dir") == 0o755)

        journal.record("Nothing", [.changeMode([])])
        #expect(journal.entries.count == 1)
    }
}
