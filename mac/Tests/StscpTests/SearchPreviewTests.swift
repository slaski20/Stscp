// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import Stscp

/// Answers each Claude request with the next scripted assistant content and records the bodies.
private actor ScriptedTurns {
    private(set) var requests: [JSONValue] = []
    private var turns: [JSONValue]

    init(_ turns: [JSONValue]) {
        self.turns = turns
    }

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

private actor Calls {
    private(set) var calls: [[String]] = []
    func add(_ call: [String]) { calls.append(call) }
}

private func testProfile() -> SiteProfile {
    var value = SiteProfile()
    value.host = "first.example"
    value.username = "tester"
    return value
}

/// 2026-11-22 13:40 in UTC+01:00.
private func searchContext() -> SmartSearch.Context {
    SmartSearch.Context(
        now: "2026-11-22 13:40 (Sunday, UTC+01:00)",
        nowEpoch: SmartSearch.parseLocalTime("2026-11-22 13:40", utcOffsetMinutes: 60)!,
        utcOffsetMinutes: 60,
        language: "pl_PL",
        site: "tester@srv:22",
        home: "/home/tester",
        folder: "/srv/data"
    )
}

@Suite(.timeLimit(.minutes(1)))
struct SearchPreviewTests {
    @Test func sizeFiltersMeanFilesAndTheShownCommandIsReadable() {
        var query = FindQuery(path: "/srv/my data")
        query.largerThanBytes = 500 * 1024 * 1024
        query.smallerThanBytes = 2 << 30
        query.namePatterns = ["*.iso"]
        query.modifiedWithinMinutes = 2880
        query.modifiedOlderThanMinutes = 1440
        query.maxDepth = 12
        #expect(query.displayCommand == "find '/srv/my data' -mindepth 1 -maxdepth 12 -type f '(' -name '*.iso' ')' "
            + "-size +524288000c -size -2147483648c -mmin -2880 -mmin +1440")
        #expect(Array(query.expression.suffix(6)) == ["-exec", "/bin/ls", "-ldn", "--", "{}", "+"])
        query.kind = .directory
        #expect(query.displayCommand.contains("-type f"))
        query.largerThanBytes = nil
        query.smallerThanBytes = nil
        #expect(query.displayCommand.contains("-type d"))
    }

    @Test func readsSizesAndLocalTimes() throws {
        #expect(try SmartSearch.parseSize("500 MB") == 500 * 1024 * 1024)
        #expect(try SmartSearch.parseSize("1,5G") == 1_610_612_736)
        #expect(try SmartSearch.parseSize("200k") == 204_800)
        #expect(try SmartSearch.parseSize(.number(1234)) == 1234)
        #expect(try SmartSearch.parseSize(.null) == nil)
        #expect(throws: SmartSearch.Failure.self) { try SmartSearch.parseSize("5 parsecs") }
        #expect(throws: SmartSearch.Failure.self) { try SmartSearch.parseSize(.number(-1)) }

        #expect(SmartSearch.parseLocalTime("1970-01-01 00:00", utcOffsetMinutes: 0) == 0)
        #expect(SmartSearch.parseLocalTime("2026-11-22", utcOffsetMinutes: 0) == 1_795_305_600)
        #expect(SmartSearch.parseLocalTime("2026-11-22 01:00", utcOffsetMinutes: 60) == 1_795_305_600)
        #expect(SmartSearch.parseLocalTime("2024-02-29 12:30", utcOffsetMinutes: 0) == 1_709_209_800)
        #expect(SmartSearch.parseLocalTime("yesterday", utcOffsetMinutes: 0) == nil)
        #expect(SmartSearch.parseLocalTime("2026-13-01 00:00", utcOffsetMinutes: 0) == nil)
    }

    @Test func buildsYesterdayAndSizeIntoFindArguments() throws {
        let input: JSONValue = [
            "summary": "Pliki większe niż 500 MB zmienione wczoraj w /srv/data.",
            "larger_than": "500 MB",
            "modified_after": "2026-11-21 00:00",
            "modified_before": "2026-11-22 00:00",
        ]
        let plan = try SmartSearch.build(input, context: searchContext())
        #expect(plan.query.path == "/srv/data")
        #expect(plan.query.largerThanBytes == 524_288_000)
        // 13:40 today: yesterday 00:00 was 37 h 40 min ago, today 00:00 13 h 40 min ago.
        #expect(plan.query.modifiedWithinMinutes == 2260)
        #expect(plan.query.modifiedOlderThanMinutes == 820)
        #expect(plan.query.maxDepth == 12)
        #expect(plan.command == "find /srv/data -mindepth 1 -maxdepth 12 -type f -size +524288000c -mmin -2260 -mmin +820")
    }

    @Test func rejectsBadSearchFields() throws {
        let bad: [JSONValue] = [
            ["summary": "", "modified_after": "2026-11-23 00:00"],
            ["summary": "", "modified_after": "2026-11-22 10:00", "modified_before": "2026-11-21 00:00"],
            ["summary": "", "larger_than": "2 GB", "smaller_than": "1 GB"],
            ["summary": "", "name_patterns": ["../*.log"]],
            ["summary": "", "modified_after": "last week"],
        ]
        for input in bad {
            #expect(throws: SmartSearch.Failure.self) { try SmartSearch.build(input, context: searchContext()) }
        }
        let plan = try SmartSearch.build(["summary": "", "path": "~/logs", "max_depth": 99, "modified_before": "2030-01-01"],
                                         context: searchContext())
        #expect(plan.query.path == "/home/tester/logs")
        #expect(plan.query.maxDepth == 30)
        #expect(plan.query.modifiedOlderThanMinutes == nil)
        #expect(try SmartSearch.build(["path": "logs"], context: searchContext()).query.path == "/srv/data/logs")
    }

    @Test func asksAgainAfterInvalidFieldsAndPassesTextAnswersThrough() async throws {
        func call(_ id: String, _ input: JSONValue) -> JSONValue {
            [["type": "tool_use", "id": .string(id), "name": "search_files", "input": input]]
        }
        let scripted = ScriptedTurns([
            call("t1", ["summary": "x", "larger_than": "500 parsecs"]),
            call("t2", ["summary": "Duże pliki", "larger_than": "500 MB"]),
        ])
        let outcome = try await SmartSearch.prepare(model: await scripted.model, context: searchContext(),
                                                    request: "pliki większe niż 500 MB")
        guard case .plan(let plan) = outcome else {
            Issue.record("expected a search")
            return
        }
        #expect(plan.summary == "Duże pliki")
        let requests = await scripted.requests
        #expect(requests[0]["messages"][0]["content"].stringValue?.contains("remote panel folder: /srv/data") == true)
        let bounce = requests[1]["messages"][2]["content"][0]
        #expect(bounce["is_error"] == true)
        #expect(bounce["content"].stringValue?.contains("Unknown size unit") == true)

        let talker = ScriptedTurns([[["type": "text", "text": "To nie jest wyszukiwanie."]]])
        let message = try await SmartSearch.prepare(model: await talker.model, context: searchContext(), request: "usuń wszystko")
        #expect(message == .message("To nie jest wyszukiwanie."))
    }

    @Test func readsFileSamplesWithPositionalArguments() async throws {
        let recorded = Calls()
        let session = SSHSession(run: { _, arguments in
            await recorded.add(arguments)
            if arguments.contains("'/bin/sh'") {
                if arguments.contains("'/etc/missing'") {
                    return ProcessResult(exitCode: 2, stdout: "", stderr: "Not a regular file: /etc/missing\n")
                }
                return ProcessResult(exitCode: 0, stdout: "   1234\nline one\nline two\n", stderr: "")
            }
            return ProcessResult(exitCode: 0, stdout: "/home/test\n", stderr: "")
        })
        try await session.connect(testProfile())
        let (text, size) = try await session.readSample("/var/log/it's.log", maxBytes: 4096, fromEnd: true)
        #expect(text == "line one\nline two\n")
        #expect(size == 1234)
        let call = try #require(await recorded.calls.first { $0.contains("'/bin/sh'") })
        #expect(Array(call.drop { $0 != "'sh'" }) == ["'sh'", "'/var/log/it'\\''s.log'", "'end'", "'4096'"])
        await #expect(throws: SSHError.self) { try await session.readSample("/etc/missing", maxBytes: 10, fromEnd: false) }
    }

    @Test @MainActor func searchResultsReplaceTheFolderUntilGoingBack() async throws {
        let session = { SSHSession(run: { _, arguments in
            // Deletes go to the server trash: answer the trash script with the batch folder.
            if arguments.contains(where: { $0.contains("stscp-trash\"; b=") }) {
                return ProcessResult(exitCode: 0, stdout: "t/home/test/.stscp-trash/b/1\n", stderr: "")
            }
            if arguments.contains("'/bin/sh'"), arguments.contains("'-size'") {
                return ProcessResult(exitCode: 0, stdout: "-rw-r--r-- 1 0 0 700000000 Nov 21 10:15 /home/test/iso/big.iso\n"
                    + "-rw-r--r-- 1 0 0 900000000 Nov 21 11:00 /home/test/backup.tar\n", stderr: "")
            }
            if arguments.contains("'/bin/ls'") {
                return ProcessResult(exitCode: 0, stdout: "-rw-r--r-- 1 0 0 5 Nov 21 08:01 file.txt\n", stderr: "")
            }
            return ProcessResult(exitCode: 0, stdout: "/home/test\n", stderr: "")
        }) }
        let model = RemotePanelModel(makeSession: session)
        await model.connect(to: testProfile())
        var query = FindQuery(path: "/home/test")
        query.largerThanBytes = 500 << 20
        await model.runSearch(query, title: "big files", limit: 100)
        #expect(model.visibleItems.map(\.path) == ["/home/test", "/home/test/backup.tar", "/home/test/iso/big.iso"])
        #expect(model.visibleItems.map(\.name).dropFirst() == ["backup.tar", "iso/big.iso"])
        model.selection = ["/home/test/iso/big.iso"]
        // A reload of the folder underneath keeps the results and their selection.
        await model.reload()
        #expect(model.search != nil)
        #expect(model.selectedItems.count == 1)
        await model.deleteSelected()
        #expect(model.visibleItems.count == 2)
        #expect(model.journal.last?.title == "Delete big.iso")
        #expect(model.journal.last?.operations == [.trash([
            OperationJournal.TrashedItem(original: "/home/test/iso/big.iso", trashed: "/home/test/.stscp-trash/b/1/big.iso"),
        ])])
        #expect(model.canUndo)

        await model.open(model.visibleItems[0])
        #expect(model.search == nil)
        #expect(model.currentPath == "/home/test")
        #expect(model.visibleItems.map(\.name) == ["...", "file.txt"])
    }

    @Test func previewHidesSecretValuesOnly() {
        let config = "listen 80;\nDB_PASSWORD=hunter2\napi_key: \"abc\"\nexport AWS_SECRET_ACCESS_KEY=xyz\n"
            + "Nov 22 10:00:01 sshd[1]: Failed password for root\ntoken =\nuser = admin"
        let (redacted, hidden) = AIPreview.redact(config)
        #expect(hidden == 3)
        #expect(!redacted.contains("hunter2") && !redacted.contains("abc") && !redacted.contains("xyz"))
        #expect(redacted.contains("DB_PASSWORD= [hidden by Stscp]"))
        #expect(redacted.contains("Failed password for root"))
        #expect(redacted.contains("user = admin") && redacted.contains("token ="))
    }

    @Test func previewSamplesRefuseBinariesAndKeysAndTrimCutLines() throws {
        #expect(throws: AIPreview.Failure.self) { try AIPreview.sample(label: "a", raw: "x\0y", size: 3, fromEnd: false) }
        #expect(throws: AIPreview.Failure.self) {
            try AIPreview.sample(label: "k", raw: "-----BEGIN OPENSSH PRIVATE KEY-----\nabc", size: 40, fromEnd: false)
        }
        let tail = try AIPreview.sample(label: "log", raw: "half line\r\nline 2\r\nline 3\r\n", size: 1000, fromEnd: true)
        #expect(tail.text == "line 2\r\nline 3\r\n")
        #expect(tail.truncated)
        let head = try AIPreview.sample(label: "cfg", raw: "line 1\nline 2\nhalf", size: 1000, fromEnd: false)
        #expect(head.text == "line 1\nline 2\n")
        let whole = try AIPreview.sample(label: "cfg", raw: "a\nb", size: 3, fromEnd: false)
        #expect(whole.text == "a\nb" && !whole.truncated)
    }

    @Test func previewReadsTheEndOfLocalFiles() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("stscp-preview-\(UUID().uuidString)")
        try "first\nsecond\nthird\n".write(to: url, atomically: true, encoding: .utf8)
        let end = try AIPreview.readLocal(url, maxBytes: 7, fromEnd: true)
        #expect(end.text == "\nthird\n" && end.size == 19)
        #expect(try AIPreview.readLocal(url, maxBytes: 5, fromEnd: false).text == "first")
        try FileManager.default.removeItem(at: url)
        #expect(throws: AIPreview.Failure.self) { try AIPreview.readLocal(url, maxBytes: 5, fromEnd: false) }
        #expect(throws: AIPreview.Failure.self) {
            try AIPreview.readLocal(FileManager.default.temporaryDirectory, maxBytes: 5, fromEnd: false)
        }
    }

    @Test func previewAsksWithHiddenSecretsAndComparesEqualFilesLocally() async throws {
        let scripted = ScriptedTurns([[["type": "text", "text": "Ustawia port."]]])
        let model = await scripted.model
        let config = try AIPreview.sample(label: "/etc/app.conf on the server", raw: "port = 8080\npassword = s3cret\n",
                                          size: 30, fromEnd: false)
        #expect(try await AIPreview.ask(model, kind: .explain, samples: [config], focus: "co robi port?",
                                        language: "pl_PL") == "Ustawia port.")
        let body = (await scripted.requests)[0].compactString
        #expect(body.contains("port = 8080") && body.contains("co robi port?") && body.contains("pl_PL"))
        #expect(!body.contains("s3cret"))
        #expect(body.contains("the whole file"))

        let other = AIPreview.Sample(label: "/Users/me/app.conf on this computer", text: config.text, size: config.size,
                                     truncated: false, fromEnd: false)
        #expect(try await AIPreview.ask(model, kind: .compare, samples: [other, config], focus: "",
                                        language: "pl") == "The two files are identical.")
        #expect(await scripted.requests.count == 1)
    }
}
