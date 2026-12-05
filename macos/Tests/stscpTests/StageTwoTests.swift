// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import stscp

/// Answers each Claude request with the next scripted assistant content and records the bodies.
private actor Script {
    private(set) var requests: [JSONValue] = []
    private var turns: [JSONValue]

    init(_ turns: [JSONValue]) { self.turns = turns }

    func answer(_ body: Data) -> (Int, Data) {
        requests.append(JSONValue.decode(body))
        let content = turns.isEmpty ? [] : turns.removeFirst()
        let usesTools = (content.arrayValue ?? []).contains { $0["type"] == "tool_use" }
        let response: JSONValue = ["content": content, "stop_reason": .string(usesTools ? "tool_use" : "end_turn")]
        return (200, (try? response.encoded()) ?? Data())
    }

    var model: ClaudeModel {
        ClaudeModel(client: ClaudeClient(key: "test-key", transport: { _, body in await self.answer(body) },
                                         retryDelayNanoseconds: 0))
    }
}

private func toolUse(_ name: String, _ input: JSONValue, id: String = "t1") -> JSONValue {
    [["type": "tool_use", "id": .string(id), "name": .string(name), "input": input]]
}

private func text(_ value: String) -> JSONValue { [["type": "text", "text": .string(value)]] }

private func testProfile() -> SiteProfile {
    var value = SiteProfile()
    value.host = "first.example"
    value.username = "tester"
    return value
}

/// Remote commands run in a local `/bin/sh` (on macOS this exercises the BSD `find`/`stat` paths).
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

private func candidate(_ path: String, _ category: Cleanup.Category, group: Int? = nil,
                       directory: Bool = false) -> Cleanup.Candidate {
    Cleanup.Candidate(path: path, isDirectory: directory, size: 2048, modified: 0, category: category, group: group)
}

/// 2026-11-24 10:00 in UTC+01:00.
private func context() -> SmartSearch.Context {
    SmartSearch.Context(now: "2026-11-24 10:00 (Tuesday, UTC+01:00)",
                        nowEpoch: SmartSearch.parseLocalTime("2026-11-24 10:00", utcOffsetMinutes: 60)!,
                        utcOffsetMinutes: 60, language: "pl_PL", site: "u@srv:22", home: "/home/u", folder: "/srv")
}

@Suite("Cleanup plans")
struct CleanupTests {
    @Test func plansUseOnlyCandidatesAndKeepOneCopy() throws {
        let candidates = [
            candidate("/srv/a.txt", .duplicate, group: 0),
            candidate("/srv/copy/a.txt", .duplicate, group: 0),
            candidate("/srv/.cache", .cache, directory: true),
            candidate("/srv/.cache/x.bin", .cache),
        ]
        let plan = try Cleanup.checkPlan(["summary": "S", "items": [
            ["path": "/srv/copy/a.txt", "reason": "kopia"],
            ["path": "/srv/.cache/x.bin", "reason": "cache"],
            ["path": "/srv/.cache", "reason": "cache"],
            ["path": "/srv/copy/a.txt", "reason": "again"],
        ]], candidates: candidates)
        #expect(plan.items.map(\.candidate.path) == ["/srv/copy/a.txt", "/srv/.cache"])
        #expect(plan.items[0].reason == "kopia")
        #expect(throws: ToolFailure.self) {
            try Cleanup.checkPlan(["summary": "", "items": [["path": "/srv/a.txt", "reason": ""],
                                                             ["path": "/srv/copy/a.txt", "reason": ""]]],
                                  candidates: candidates)
        }
        #expect(throws: ToolFailure.self) {
            try Cleanup.checkPlan(["summary": "", "items": [["path": "/etc/passwd", "reason": ""]]], candidates: candidates)
        }
    }

    @Test func readsSectionsRecordsAndSizes() {
        let parts = Cleanup.sections("#df\n/dev/sda1 100 50 50 50% /\n#junk\n2048 1700000000.5 var/x.log.1\n4096 1700000001 ./b c\n#empty\n")
        #expect(parts["df"]?.count == 1)
        #expect(parts["empty"] == [])
        let first = Cleanup.record(parts["junk"]![0])
        #expect(first?.size == 2048 && first?.modified == 1_700_000_000 && first?.path == "var/x.log.1")
        #expect(Cleanup.record(parts["junk"]![1])?.path == "b c")
        #expect(Cleanup.record("0 1 .") == nil)
        #expect(Cleanup.human(512) == "512 bytes")
        #expect(Cleanup.human(1536 * 1024) == "1.5 MB")
    }

    @Test func asksTheModelForACheckedPlan() async throws {
        let script = Script([
            toolUse("propose_cleanup", ["summary": "Logi", "items": [["path": "/nope", "reason": "x"]]]),
            toolUse("propose_cleanup", ["summary": "Logi zajmują 2 KB.", "items": [["path": "/var/log/a.log.1",
                                                                                     "reason": "stary"]]], id: "t2"),
        ])
        let candidates = [candidate("/var/log/a.log.1", .log)]
        let report = Cleanup.Report(text: "Candidates:\n" + Cleanup.describe(candidates, utcOffsetMinutes: 0),
                                    candidates: candidates, hidden: 0)
        let answer = try await Cleanup.propose(await script.model, mode: .space, report: report,
                                               question: "co zajmuje miejsce?", language: "pl_PL")
        guard case .value(let plan) = answer else { Issue.record("no plan"); return }
        #expect(plan.summary == "Logi zajmują 2 KB.")
        #expect(plan.total == 2048)
        let requests = await script.requests
        #expect(requests.count == 2)
        let first = requests[0].compactString
        #expect(first.contains("/var/log/a.log.1\\t2.0 KB\\t?\\tlog") && first.contains("co zajmuje miejsce?"))
        #expect(requests[1].compactString.contains("not in the candidate list"))
    }
}

@Suite("Disk usage and duplicates")
struct DiskUsageDuplicatesTests {
    @Test func readsDiskFoldersAndCandidates() {
        let output = "#df\n/dev/sda1 1000 600 400 60% /\n#du\n10\t./a\n2048\t./var/cache\n4096\t./var\n8192\t.\n"
            + "#junk\n2000000 1700000000.1 var/log/app.log.1\n3000000 1700000000 var/cache/x.bin\n"
            + "#big\n200000000 1700000000 data/dump.sql\n3000000 1700000000 var/cache/x.bin\n"
        let usage = DiskUsage.parse(output, folder: "/srv")
        #expect(usage.filesystem?.mount == "/" && usage.filesystem?.used == 600 * 1024)
        #expect(usage.total == Int64(8_388_608))
        #expect(usage.folders.first?.path == "/srv/var")
        #expect(usage.candidates.map(\.path) == ["/srv/data/dump.sql", "/srv/var/cache/x.bin", "/srv/var/cache",
                                                 "/srv/var/log/app.log.1"])
        #expect(usage.candidates.map(\.category) == [.large, .cache, .cache, .log])
        #expect(usage.candidates[2].isDirectory)
        let report = DiskUsage.report(usage, exclusions: AIExclusions(["*.sql"]), home: "/home/u", utcOffsetMinutes: 0)
        #expect(report.candidates.count == 3 && report.hidden == 1)
        #expect(report.text.contains("600.0 KB of 1000.0 KB used (60%)"))
        #expect(!report.text.contains("dump.sql") && report.text.contains("1 items are hidden"))
        #expect(DiskUsage.category("log/syslog.2.gz") == .log)
        #expect(DiskUsage.category("core.1234") == .dump)
        #expect(DiskUsage.category("tmp/upload") == .cache)
        #expect(DiskUsage.category("notes.bak") == .temporary)
        #expect(DiskUsage.category("video.mp4") == .large)
    }

    @Test func hashesEqualSizesAndGroupsEqualHashes() {
        let listing = Duplicates.parseListing(
            "#files\n5000 100 a/x.iso\n5000 50 b/x.iso\n5000 70 c/other\n2048 1 solo\n#empty\n0 5 old/empty\n#temp\n1 9 a/.x.swp\n")
        let hashed = Duplicates.toHash(listing)
        #expect(hashed.map(\.path) == ["a/x.iso", "b/x.iso", "c/other"])
        let same = String(repeating: "a", count: 64)
        let hashes = Duplicates.parseHashes("\(same)\n\(same.uppercased())\n-\n")
        #expect(hashes.count == 3 && hashes[2] == nil)
        let scan = Duplicates.build(folder: "/srv", listing: listing, hashed: hashed, hashes: hashes)
        #expect(scan.groups.count == 1)
        #expect(scan.groups[0].map(\.path) == ["/srv/b/x.iso", "/srv/a/x.iso"])
        #expect(scan.wasted == 5000 && scan.compared == 2)
        #expect(scan.emptyFolders.first?.path == "/srv/old/empty")
        let report = Duplicates.report(scan, exclusions: AIExclusions([]), home: nil, utcOffsetMinutes: 0)
        #expect(report.candidates.count == 4 && report.hidden == 0)
        #expect(report.candidates[0].group == 0 && report.candidates[2].category == .emptyFolder)
        #expect(report.text.contains("1 groups of identical files (4.9 KB wasted"))
        let hiding = Duplicates.report(scan, exclusions: AIExclusions(["/srv/a"]), home: nil, utcOffsetMinutes: 0)
        #expect(hiding.candidates.count == 1 && hiding.hidden == 2)
    }

    @Test func scansHashesAndLogLinesRunInARealShell() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("stscp-cleanup-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let work = root.appendingPathComponent("work dir")
        let fm = FileManager.default
        for folder in ["copy", "empty one", "only git/.git", ".cache"] {
            try fm.createDirectory(at: work.appendingPathComponent(folder), withIntermediateDirectories: true)
        }
        let big = Data(String(repeating: "x", count: 3000).utf8)
        try big.write(to: work.appendingPathComponent("-a.bin"))
        try big.write(to: work.appendingPathComponent("copy/-a.bin"))
        try Data(String(repeating: "y", count: 3000).utf8).write(to: work.appendingPathComponent("other.bin"))
        try Data("old".utf8).write(to: work.appendingPathComponent("notes.txt~"))
        try Data(repeating: UInt8(ascii: "l"), count: 1_100_000).write(to: work.appendingPathComponent("app.log.1"))
        try Data(("Nov 23 02:59:59 a: before\nNov 23 03:00:01 cron[1]: password=x run\nNov 23 03:01:00 b: after\n"
            + "2026-11-23T03:00:05 c: iso\n").utf8).write(to: work.appendingPathComponent("syslog"))
        let session = try await localServer(home: root)
        func path(_ name: String) -> String { name.isEmpty ? work.path : work.appendingPathComponent(name).path }

        let scan = try await session.scanDuplicates(path(""))
        #expect(scan.groups.count == 1)
        #expect(scan.groups.first?.map(\.path).sorted() == [path("-a.bin"), path("copy/-a.bin")])
        let empty = scan.emptyFolders.map(\.path)
        #expect(empty.contains(path(".cache")) && empty.contains(path("empty one")))
        #expect(!empty.contains { $0.contains("only git") })
        #expect(scan.temporary.map(\.path) == [path("notes.txt~")])

        let usage = try await session.diskUsage(path(""))
        #expect(usage.filesystem != nil && (usage.total ?? 0) > 1_000_000)
        #expect(usage.candidates.contains { $0.path == path("app.log.1") && $0.category == .log })
        await #expect(throws: (any Error).self) { try await session.diskUsage(path("missing")) }

        let fragments = try await session.logLines([path("syslog"), path("missing")],
                                                   prefixes: ["Nov 23 03:00", "2026-11-23T03:00"], perFile: 4096)
        #expect(fragments.count == 2)
        #expect(fragments.first?.text == "Nov 23 03:00:01 cron[1]: password=x run\n2026-11-23T03:00:05 c: iso\n")
        #expect(fragments.last?.path == path("missing") && fragments.last?.text == "")
    }
}

@Suite("Log window")
struct LogWindowTests {
    @Test func buildsTheWindowAndItsPrefixes() throws {
        let query = try LogWindow.build(["summary": "Wczoraj o 3", "start": "2026-11-23 02:59", "end": "2026-11-23 03:01"],
                                        context: context())
        #expect(query.folder == "/var/log")
        #expect(query.window == "2026-11-23 02:59 – 2026-11-23 03:01")
        let prefixes = query.prefixes
        #expect(prefixes.count == 10)
        for expected in ["Nov 23 02:59", "2026-11-23T03:00", "23/Nov/2026:03:00", "2026/11/23 02:59"] {
            #expect(prefixes.contains(expected))
        }
        #expect(!prefixes.contains { $0.contains("03:01") })
        #expect(query.find.modifiedWithinMinutes == 31 * 60 + 1 + 1440)

        let day = try LogWindow.build(["summary": "", "start": "2026-11-03 00:00", "end": "2026-11-04 00:00",
                                       "folder": "~/logs"], context: context())
        #expect(day.folder == "/home/u/logs")
        #expect(day.prefixes.count == 24 * 5)
        #expect(day.prefixes.contains("Nov  3 07:"))

        let bad: [JSONValue] = [
            ["start": "2026-11-23 04:00", "end": "2026-11-23 03:00"],
            ["start": "2026-11-20 00:00", "end": "2026-11-23 03:00"],
            ["start": "2026-12-23 00:00", "end": "2026-12-23 03:00"],
            ["start": "wczoraj", "end": "2026-11-23 03:00"],
            ["start": "2026-11-23 02:00", "end": "2026-11-23 03:00", "name_patterns": ["/etc/x"]],
        ]
        for input in bad {
            #expect(throws: ToolFailure.self) { try LogWindow.build(input, context: context()) }
        }
    }

    @Test func readsFragmentsAndAsksWithSecretsHidden() async throws {
        let output = "\u{1e}/var/log/syslog\nNov 23 03:00:01 cron[1]: run\nNov 23 03:00:02 app: password=hunter2\n"
            + "\u{1e}/var/log/empty.log\n"
        let fragments = LogWindow.parseFragments(output, limit: 1000)
        #expect(fragments.count == 2 && !fragments[0].truncated && fragments[1].text.isEmpty)
        let cut = LogWindow.parseFragments("\u{1e}/a\nline 1\nline 2 is long", limit: 20)
        #expect(cut[0].text == "line 1\n" && cut[0].truncated)
        #expect(!LogWindow.isReadable("/var/log/syslog.2.gz") && LogWindow.isReadable("/var/log/syslog.1"))
        #expect(LogWindow.perFile(2) == 32 * 1024 && LogWindow.perFile(100) == 4 * 1024)

        let query = try LogWindow.build(["summary": "", "start": "2026-11-23 02:30", "end": "2026-11-23 03:30"],
                                        context: context())
        let script = Script([text("O 3:00 cron.")])
        let answer = try await LogWindow.answer(await script.model, query: query, request: "co się działo o 3?",
                                                files: ["/var/log/syslog"], fragments: fragments, language: "pl_PL")
        #expect(answer == "O 3:00 cron.")
        let sent = await script.requests[0].compactString
        #expect(sent.contains("cron[1]: run") && sent.contains("co się działo o 3?") && sent.contains("no lines in the window"))
        #expect(!sent.contains("hunter2"))
    }
}

@Suite("AI preview of several files and rename suggestions")
struct StageTwoPreviewTests {
    @Test func hidesInlineSecretsAndPicksPromptsBySampleCount() async throws {
        let (redacted, hidden) = AIPreview.redact("GET /login?user=me&api_key=abc123 HTTP/1.1\nFailed password for root")
        #expect(hidden == 1 && !redacted.contains("abc123") && redacted.contains("Failed password for root"))
        #expect(AIPreview.Kind.summarize.bytes(forCount: 1) == AIPreview.sampleBytes)
        #expect(AIPreview.Kind.summarize.bytes(forCount: 8) == 12 * 1024)
        #expect(AIPreview.systemPrompt(.summarize, count: 3).contains("several files"))
        #expect(AIPreview.systemPrompt(.compare, count: 2).contains("one on this computer"))
        #expect(AIPreview.systemPrompt(.review, count: 2).contains("about to upload"))
        #expect(AIPreview.isConfigName("nginx.conf") && AIPreview.isConfigName("sshd_config")
            && AIPreview.isConfigName(".bashrc") && !AIPreview.isConfigName("photo.jpg"))

        let local = AIPreview.Sample(label: "a.conf on this computer", text: "port = 1\n", size: 9, truncated: false,
                                     fromEnd: false)
        let server = AIPreview.Sample(label: "a.conf on the server", text: "port = 1\n", size: 9, truncated: false,
                                      fromEnd: false)
        let script = Script([])
        let model = await script.model
        let same = try await AIPreview.ask(model, kind: .review, samples: [local, server, local, server], focus: "",
                                           language: "pl")
        #expect(same.contains("identical"))
        #expect(await script.requests.isEmpty)
    }

    @Test func suggestedNamesGoThroughTheSameChecks() async throws {
        let paths = ["IMG_1.jpg", "IMG_2.jpg", "notes.txt"].map { "/data/photos/\($0)" }
        let script = Script([
            toolUse("propose_names", ["names": [["item": 4, "new_name": "x"]]]),
            toolUse("propose_names", ["names": [["item": 1, "new_name": "Tatry 1.jpg"],
                                                ["item": 2, "new_name": "notes.txt"]]], id: "t2"),
        ])
        let answer = try await BatchRename.suggest(await script.model, request: "nazwij po wycieczce", paths: paths,
                                                   language: "pl_PL")
        guard case .value(let suggested) = answer else { Issue.record("no names"); return }
        let requests = await script.requests
        #expect(requests[0].compactString.contains("1. IMG_1.jpg") && !requests[0].compactString.contains("/data"))
        #expect(requests[1].compactString.contains("There is no item 4"))
        var rule = BatchRename.Rule()
        rule.suggested = suggested
        let rows = try BatchRename.preview(paths, rule: rule, taken: [:])
        #expect(rows[0].newName == "Tatry 1.jpg" && rows[0].willRename)
        #expect(rows[1].problem == "Another item gets the same name.")
        #expect(throws: ToolFailure.self) {
            try BatchRename.checkSuggestions(["names": [["item": 1, "new_name": "a/b"]]], paths: paths)
        }
    }
}
