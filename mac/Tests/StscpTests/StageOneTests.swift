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

/// Remote commands run in a local `/bin/sh` (on macOS this exercises the BSD `find`/`stat` paths).
private func localShell(home: URL) -> SSHSession {
    let target = "tester@first.example"
    let homePath = home.path
    return SSHSession(run: { _, arguments in
        guard let at = arguments.firstIndex(of: target), at + 1 < arguments.count else {
            return ProcessResult(exitCode: 0, stdout: "", stderr: "")
        }
        let command = arguments[(at + 1)...].joined(separator: " ")
        return try await ProcessRunner.run(executable: "/usr/bin/env",
                                           arguments: ["HOME=\(homePath)", "/bin/sh", "-c", command])
    })
}

private func localServer(home: URL) async throws -> SSHSession {
    let session = localShell(home: home)
    try await session.connect(testProfile())
    return session
}

private func temporaryFolder(_ prefix: String) throws -> URL {
    let url = FileManager.default.temporaryDirectory.appendingPathComponent("\(prefix)-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

private func entry(_ path: String, _ size: Int64, _ modified: Int64) -> TreeEntry {
    TreeEntry(path: path, isDirectory: false, size: size, modified: modified)
}

private func folder(_ path: String) -> TreeEntry {
    TreeEntry(path: path, isDirectory: true, size: 0, modified: 0)
}

@Suite(.timeLimit(.minutes(1)))
struct SSHConfigImportTests {
    static let config = """
        # Personal servers
        Host web prod-db
            HostName %h.example.com
            User deploy
            IdentityFile ~/.ssh/id_deploy

        Host internal
            HostName=10.0.0.5
            Port 2222
            ProxyJump bastion.example.com

        Host bastion
            HostName "bastion.example.com"
            ProxyCommand ssh -W %h:%p gateway

        Match host *.corp
            User ignored

        Host *.example.org !skip.example.org
            User org-user

        Host *
            User fallback
            Port 22
        """

    @Test func namedHostsTakeTheFirstValueFromEveryMatchingBlock() {
        let hosts = SSHConfigImport.parse(Self.config, home: "/home/me")
        #expect(hosts.map(\.alias) == ["web", "prod-db", "internal", "bastion"])
        #expect(hosts[0].hostName == "web.example.com")
        #expect(hosts[0].user == "deploy")
        #expect(hosts[0].identityFile == "/home/me/.ssh/id_deploy")
        #expect(hosts[1].hostName == "prod-db.example.com")
        #expect(hosts[2].hostName == "10.0.0.5")
        #expect(hosts[2].port == 2222)
        #expect(hosts[2].user == "fallback")
        #expect(hosts[2].proxyJump == "bastion.example.com")
        #expect(hosts[3].hostName == "bastion.example.com")
        #expect(hosts[3].notes.count == 1)
        let site = hosts[2].profile(localUser: "me")
        #expect(site.name == "internal" && site.host == "10.0.0.5" && site.port == 2222)
        #expect(site.proxyJump == "bastion.example.com")
        #expect(site.isValid)
        #expect(hosts[2].isSaved(in: [site], localUser: "me"))
        #expect(!hosts[0].isSaved(in: [], localUser: "me"))
    }

    @Test func negatedPatternsAndIncludes() throws {
        let fm = FileManager.default
        let home = try temporaryFolder("stscp-ssh-config")
        defer { try? fm.removeItem(at: home) }
        let configD = home.appendingPathComponent(".ssh/config.d")
        try fm.createDirectory(at: configD, withIntermediateDirectories: true)
        try "Host build\n  HostName build.example.org\n".write(to: configD.appendingPathComponent("work"), atomically: true, encoding: .utf8)
        try "Host skip.example.org\n".write(to: configD.appendingPathComponent("skip"), atomically: true, encoding: .utf8)
        let text = "Include config.d/*\nHost *.example.org !skip.example.org\n  User org-user\nHost build\n  User later\n"
        let hosts = SSHConfigImport.parse(text, home: home.path)
        let build = try #require(hosts.first { $0.alias == "build" })
        #expect(build.user == "later")
        #expect(build.hostName == "build.example.org")
        let skip = try #require(hosts.first { $0.alias == "skip.example.org" })
        #expect(skip.user == nil)
    }

    @Test func proxyJumpNoneAndCommentsAreIgnored() {
        let hosts = SSHConfigImport.parse("Host a # comment\n ProxyJump none\n Port nope\n", home: "/h")
        #expect(hosts.map(\.alias) == ["a"])
        #expect(hosts[0].proxyJump == nil)
        #expect(hosts[0].port == nil)
    }

    @Test func jumpHostsReachSshAndScpAsAnOption() async throws {
        let calls = CallLog()
        let session = SSHSession(run: { executable, arguments in
            await calls.append(executable, arguments)
            return ProcessResult(exitCode: 0, stdout: "", stderr: "")
        })
        var profile = testProfile()
        profile.proxyJump = " admin@bastion:2200 "
        #expect(profile.isValid)
        try await session.connect(profile)
        let master = try #require(await calls.all.first)
        #expect(master.1.contains("ProxyJump=admin@bastion:2200"))
        profile.proxyJump = "-oProxyCommand=evil"
        #expect(!profile.isValid)
    }
}

private actor CallLog {
    private(set) var all: [(String, [String])] = []
    func append(_ executable: String, _ arguments: [String]) { all.append((executable, arguments)) }
}

@Suite(.timeLimit(.minutes(1)))
@MainActor
struct BatchRenameTests {
    private func paths(_ names: [String]) -> [String] { names.map { "/data/photos/\($0)" } }

    @Test func templatesCountersAndCase() throws {
        var rule = BatchRename.Rule()
        rule.template = "[P]-[C:3][E]"
        rule.counterStart = 9
        rule.caseChange = .lower
        let rows = try BatchRename.preview(paths(["IMG_1.JPG", "IMG_2.jpg", ".hidden"]), rule: rule, taken: [:])
        #expect(rows.map(\.newName) == ["photos-009.jpg", "photos-010.jpg", "photos-011"])
        var other = BatchRename.Rule()
        other.template = "[N] [X] [c]"
        #expect(try BatchRename.preview(paths(["a.tar.gz"]), rule: other, taken: [:]).map(\.newName) == ["a.tar [X] 1"])
    }

    @Test func findAndReplacePlainAndRegex() throws {
        var plain = BatchRename.Rule()
        plain.find = "img"
        plain.replace = "$1 "
        plain.ignoreCase = true
        #expect(try BatchRename.preview(paths(["IMG_1.jpg"]), rule: plain, taken: [:]).map(\.newName) == ["$1 _1.jpg"])
        var regex = BatchRename.Rule()
        regex.find = #"^IMG_(\d+)"#
        regex.replace = "photo-$1"
        regex.regex = true
        let rows = try BatchRename.preview(paths(["IMG_12.jpg", "other.jpg"]), rule: regex, taken: [:])
        #expect(rows.map(\.newName) == ["photo-12.jpg", "other.jpg"])
        #expect(rows[0].willRename && !rows[1].willRename)
        var broken = BatchRename.Rule()
        broken.find = "("
        broken.regex = true
        #expect(throws: (any Error).self) { try BatchRename.preview(paths(["a"]), rule: broken, taken: [:]) }
    }

    @Test func problemsBlockOnlyTheirItems() throws {
        var same = BatchRename.Rule()
        same.template = "same"
        #expect(try BatchRename.preview(paths(["a", "b"]), rule: same, taken: [:]).allSatisfy { $0.problem != nil })
        var slash = BatchRename.Rule()
        slash.find = "a"
        slash.replace = "/"
        let rows = try BatchRename.preview(paths(["a", "b"]), rule: slash, taken: [:])
        #expect(rows[0].problem != nil && rows[1].problem == nil)
        var suffix = BatchRename.Rule()
        suffix.template = "[N]2"
        let taken = try BatchRename.preview(paths(["a", "b"]), rule: suffix, taken: ["/data/photos": ["b2"]])
        #expect(taken[0].problem == nil)
        #expect(taken[1].problem == "An item with this name already exists.")
    }

    @Test func swapsOnARealShellGoThroughTemporaryNames() async throws {
        let fm = FileManager.default
        let root = try temporaryFolder("stscp-batch")
        defer { try? fm.removeItem(at: root) }
        let work = root.appendingPathComponent("work dir")
        try fm.createDirectory(at: work, withIntermediateDirectories: true)
        try "A".write(to: work.appendingPathComponent("a.txt"), atomically: true, encoding: .utf8)
        try "B".write(to: work.appendingPathComponent("b.txt"), atomically: true, encoding: .utf8)
        try "T".write(to: work.appendingPathComponent("taken"), atomically: true, encoding: .utf8)
        let session = try await localServer(home: root)
        let path = { (name: String) in work.appendingPathComponent(name).path }

        var rows = try BatchRename.preview([path("a.txt"), path("b.txt")], rule: BatchRename.Rule(), taken: [:])
        rows[0].newName = "b.txt"
        rows[1].newName = "a.txt"
        let outcome = await BatchRename.execute(rows, tag: "t") { batch in
            (try? await session.renameMany(batch)) ?? batch.map { _ -> String? in "failed" }
        }
        #expect(outcome.count == 2)
        #expect(outcome.errors.isEmpty)
        #expect(outcome.renamed.count == 4)
        #expect(try String(contentsOf: work.appendingPathComponent("a.txt"), encoding: .utf8) == "B")

        let results = try await session.renameMany([(from: path("a.txt"), to: path("taken")),
                                                    (from: path("missing"), to: path("x"))])
        #expect(results == ["An item with the new name already exists.", "The item no longer exists."])
        #expect(try String(contentsOf: work.appendingPathComponent("taken"), encoding: .utf8) == "T")

        let local = BatchRename.renameLocal([(from: path("a.txt"), to: path("b.txt")),
                                             (from: path("a.txt"), to: path("c.txt"))])
        #expect(local[0] != nil && local[1] == nil)
    }
}

@Suite(.timeLimit(.minutes(1)))
@MainActor
struct BatchRenameModelTests {
    @Test func swapOnTheServerIsOneUndoStep() async throws {
        let fm = FileManager.default
        let root = try temporaryFolder("stscp-model-rename")
        defer { try? fm.removeItem(at: root) }
        let work = root.appendingPathComponent("work")
        try fm.createDirectory(at: work, withIntermediateDirectories: true)
        try "A".write(to: work.appendingPathComponent("a.txt"), atomically: true, encoding: .utf8)
        try "B".write(to: work.appendingPathComponent("b.txt"), atomically: true, encoding: .utf8)
        let model = RemotePanelModel(makeSession: { localShell(home: root) })
        await model.connect(to: testProfile())
        #expect(model.isConnected)
        await model.navigate(to: work.path)
        let paths = model.visibleItems.filter { !$0.isParentNavigation }.map(\.path)
        #expect(paths.count == 2)
        var rows = try BatchRename.preview(paths, rule: BatchRename.Rule(), taken: [:])
        rows[0].newName = "b.txt"
        rows[1].newName = "a.txt"
        await model.renameBatch(rows)
        #expect(model.error == nil)
        #expect(try String(contentsOf: work.appendingPathComponent("a.txt"), encoding: .utf8) == "B")
        #expect(model.journal.last?.title == "Rename 2 items")
        await model.undoLast()
        #expect(model.error == nil)
        #expect(try String(contentsOf: work.appendingPathComponent("a.txt"), encoding: .utf8) == "A")
        #expect(try String(contentsOf: work.appendingPathComponent("b.txt"), encoding: .utf8) == "B")
        #expect(model.journal.last == nil)
        #expect(try fm.contentsOfDirectory(atPath: work.path).count == 2)
    }
}

@Suite(.timeLimit(.minutes(1)))
struct FolderSyncTests {
    private func sample() -> [FolderSync.Row] {
        let local = [entry("same.txt", 5, 1000), entry("newer-here.txt", 5, 2000), entry("older-here.txt", 5, 1000),
                     entry("size.txt", 5, 1000), folder("new"), entry("new/a.txt", 1, 1), entry("mixed", 1, 1),
                     entry("only-here.txt", 1, 1)]
        let remote = [entry("same.txt", 5, 1001), entry("newer-here.txt", 5, 1000), entry("older-here.txt", 5, 2000),
                      entry("size.txt", 6, 1000), folder("mixed"), entry("mixed/x", 1, 1), folder("gone"),
                      entry("gone/b.txt", 1, 1)]
        return FolderSync.compare(local: local, remote: remote)
    }

    @Test func statusesAndFoldersCarryingTheirContents() throws {
        let rows = sample()
        let status = { (path: String) in rows.first { $0.path == path }?.status }
        #expect(status("same.txt") == .same)
        #expect(status("newer-here.txt") == .localNewer)
        #expect(status("older-here.txt") == .remoteNewer)
        #expect(status("size.txt") == .differs)
        #expect(status("mixed") == .kindMismatch)
        #expect(status("new") == .localOnly)
        #expect(rows.first { $0.path == "new/a.txt" }?.inside == "new")
        #expect(rows.first { $0.path == "mixed/x" }?.inside == "mixed")
        let order = rows.map(\.path)
        let new = try #require(order.firstIndex(of: "new"))
        #expect(order[new + 1] == "new/a.txt")
    }

    @Test func plansFollowTheDirection() {
        let rows = sample()
        let up = FolderSync.plan(rows, direction: .upload, deleteExtra: false)
        #expect(up.uploads.map(\.path) == ["new", "newer-here.txt", "only-here.txt", "size.txt"])
        #expect(up.downloads.isEmpty && up.deleteRemote.isEmpty)
        #expect(up.replaced == 2)
        #expect(up.skipped == 3)
        #expect(FolderSync.plan(rows, direction: .upload, deleteExtra: true).deleteRemote == ["gone"])
        let down = FolderSync.plan(rows, direction: .download, deleteExtra: true)
        #expect(down.downloads.map(\.path) == ["gone", "older-here.txt", "size.txt"])
        #expect(down.deleteLocal == ["new", "only-here.txt"])
        let both = FolderSync.plan(rows, direction: .both, deleteExtra: true)
        #expect(both.uploads.map(\.path) == ["new", "newer-here.txt", "only-here.txt"])
        #expect(both.downloads.map(\.path) == ["gone", "older-here.txt"])
        #expect(both.deleteLocal.isEmpty && both.deleteRemote.isEmpty)
        #expect(both.summary.contains { $0.hasPrefix("Skip 2") })
    }

    @Test func readsGnuAndBsdTreeListings() {
        let gnu = "d 4096 1700000000.25 docs\0f 12 1700000001.0000000000 docs/a b.txt\0"
        let (entries, truncated) = SSHSession.parseTree(gnu, limit: 10)
        #expect(!truncated)
        #expect(entries == [TreeEntry(path: "docs", isDirectory: true, size: 4096, modified: 1_700_000_000),
                            TreeEntry(path: "docs/a b.txt", isDirectory: false, size: 12, modified: 1_700_000_001)])
        let bsd = "drwxr-xr-x 64 1700000000 ./docs\0-rw-r--r-- 12 1700000001 ./docs/a.txt\0"
        #expect(SSHSession.parseTree(bsd, limit: 10).0[1].path == "docs/a.txt")
        let cut = SSHSession.parseTree(bsd, limit: 1)
        #expect(cut.0.count == 1 && cut.1)
    }

    @Test func treesAndStampsMatchOnARealShell() async throws {
        let fm = FileManager.default
        let root = try temporaryFolder("stscp-tree")
        defer { try? fm.removeItem(at: root) }
        let work = root.appendingPathComponent("work dir")
        try fm.createDirectory(at: work.appendingPathComponent("sub/.git"), withIntermediateDirectories: true)
        try "one".write(to: work.appendingPathComponent("a b.txt"), atomically: true, encoding: .utf8)
        try "three!".write(to: work.appendingPathComponent("sub/c"), atomically: true, encoding: .utf8)
        try "".write(to: work.appendingPathComponent("sub/.git/x"), atomically: true, encoding: .utf8)
        try fm.createSymbolicLink(atPath: work.appendingPathComponent("link").path, withDestinationPath: "a b.txt")
        let session = try await localServer(home: root)

        let (remote, truncated) = try await session.listTree(work.path, exclude: [".git"], limit: 100)
        #expect(!truncated)
        #expect(remote.map(\.path).sorted() == ["a b.txt", "sub", "sub/c"])
        let (local, _) = try FolderSync.listLocal(work, exclude: FolderSync.parseExclude(".git, *.tmp"), limit: 100)
        #expect(local.map(\.path).sorted() == ["a b.txt", "sub", "sub/c"])
        // Both sides see the same files the same way.
        let rows = FolderSync.compare(local: local, remote: remote)
        #expect(rows.allSatisfy { $0.status == .same })
        let stamp = try #require(await session.fileStamp(at: work.appendingPathComponent("sub/c").path))
        #expect(stamp.size == 6)
        #expect(stamp.modified == remote.first { $0.path == "sub/c" }?.modified)
        #expect(await session.fileStamp(at: work.appendingPathComponent("missing").path) == nil)
    }
}

@Suite(.timeLimit(.minutes(1)))
struct QuickViewAndEditTests {
    @Test func kindsAndLogNames() {
        #expect(QuickView.kind("Photo.JPG") == .image)
        #expect(QuickView.kind("notes.txt") == .text)
        #expect(QuickView.kind(".png") == .text)
        for name in ["app.log", "app.log.1", "syslog", "syslog.2", "access.log.2.gz", "messages"] {
            #expect(QuickView.readsFromEnd(name), "\(name)")
        }
        for name in ["catalog", "blog.txt", "notes.md"] {
            #expect(!QuickView.readsFromEnd(name), "\(name)")
        }
    }

    @Test func textDropsCutLinesAndRefusesBinaries() throws {
        #expect(try QuickView.text("a\nb\nc", size: 5, fromEnd: true) == "a\nb\nc")
        #expect(try QuickView.text("tial\nnew\n", size: 100, fromEnd: true) == "new\n")
        #expect(try QuickView.text("first\nsec", size: 100, fromEnd: false) == "first\n")
        #expect(throws: (any Error).self) { try QuickView.text("PNG\0\0", size: 5, fromEnd: false) }
    }

    @Test func onlyRealChangesCountAndServerChangesAreNoticed() throws {
        let fm = FileManager.default
        let dir = try temporaryFolder("stscp-edit-test")
        let file = dir.appendingPathComponent("app.conf")
        try "a = 1\n".write(to: file, atomically: false, encoding: .utf8)
        var edit = EditedFile(remotePath: "/etc/app.conf", local: file, remoteStamp: RemoteStamp(size: 6, modified: 100))
        #expect(edit.savedChanges() == nil)
        // Same content written again (a new modification time) is not a change.
        try "a = 1\n".write(to: file, atomically: false, encoding: .utf8)
        try fm.setAttributes([.modificationDate: Date().addingTimeInterval(10)], ofItemAtPath: file.path)
        #expect(edit.savedChanges() == nil)
        try "a = 2\n".write(to: file, atomically: false, encoding: .utf8)
        try fm.setAttributes([.modificationDate: Date().addingTimeInterval(20)], ofItemAtPath: file.path)
        let changed = edit.savedChanges()
        let hash = try #require(changed)
        #expect(!edit.changedOnServer(RemoteStamp(size: 6, modified: 100)))
        #expect(edit.changedOnServer(RemoteStamp(size: 6, modified: 101)))
        #expect(!edit.changedOnServer(nil))
        edit.markSynced(hash, remoteStamp: RemoteStamp(size: 6, modified: 200))
        #expect(edit.remoteStamp == RemoteStamp(size: 6, modified: 200))
        #expect(edit.savedChanges() == nil)
        edit.removeCopy()
        #expect(!fm.fileExists(atPath: dir.path))
    }
}
