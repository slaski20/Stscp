// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import Stscp

/// Answers each Claude request with the next scripted assistant content and records the bodies.
private actor ScriptedClaude {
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

    var client: ClaudeClient {
        ClaudeClient(key: "test-key", transport: { _, body in await self.answer(body) }, retryDelayNanoseconds: 0)
    }

    var model: ClaudeModel { ClaudeModel(client: client) }
}

private actor Recorder {
    private(set) var calls: [String] = []
    func add(_ call: String) { calls.append(call) }
}

private struct FakeWorkspace: CommandWorkspace {
    let recorder = Recorder()

    func list(_ side: CommandAgent.Side, _ path: String) async throws -> [CommandAgent.Entry] {
        await recorder.add("list \(side.rawValue) \(path)")
        func entry(_ name: String, _ folder: Bool) -> CommandAgent.Entry {
            CommandAgent.Entry(path: "\(path)/\(name)", isDirectory: folder, size: folder ? nil : 10, modified: "Nov 21 10:00")
        }
        return [entry("access.log", false), entry("error.log", false), entry("old", true)]
    }

    func find(_ side: CommandAgent.Side, _ query: FindQuery, limit: Int) async throws -> ([CommandAgent.Entry], Bool) {
        await recorder.add("find \(side.rawValue) \(query.path) \(query.modifiedWithinMinutes.map(String.init) ?? "nil")")
        return ([], false)
    }

    func kinds(_ side: CommandAgent.Side, _ paths: [String]) async throws -> [Bool?] {
        await recorder.add("kinds \(side.rawValue) \(paths.joined(separator: ","))")
        return paths.map { $0.hasSuffix("Downloads") || $0 == "/srv" ? true : nil }
    }
}

private func agentContext() -> CommandAgent.Context {
    CommandAgent.Context(
        now: "2026-11-22 13:40 (UTC+01:00)",
        language: "pl-PL",
        localHome: "/home/me",
        localPlaces: [("Downloads", "/home/me/Downloads")],
        localFolder: "/home/me/project",
        localSelection: [],
        remote: CommandAgent.RemoteContext(site: "tester@srv:22", home: "/home/tester", folder: "/srv/logs", selection: []),
        active: .remote
    )
}

private func toolUse(_ id: String, _ name: String, _ input: JSONValue) -> JSONValue {
    ["type": "tool_use", "id": .string(id), "name": .string(name), "input": input]
}

private func sitesProfile() -> SiteProfile {
    var value = SiteProfile()
    value.host = "first.example"
    value.username = "tester"
    return value
}

@Suite(.timeLimit(.minutes(1)))
struct AssistantRegressionTests {
    @Test func exclusionsMatchHomePathsNamesAndFolderSequences() {
        #expect(AIExclusions.glob("*.pem", "Server.PEM"))
        #expect(AIExclusions.glob("a*b*c", "aXbYbZc"))
        #expect(!AIExclusions.glob(".env", ".envrc"))
        let exclusions = AIExclusions(AIExclusions.defaultPatterns)
        #expect(exclusions.excludes("/home/u/.ssh/id_ed25519", home: "/home/u"))
        #expect(!exclusions.excludes("/home/u/.sshrc", home: "/home/u"))
        #expect(!exclusions.excludes("/home/other/.ssh/config", home: "/home/u"))
        #expect(!exclusions.excludes("/home/u/.ssh", home: nil))
        #expect(exclusions.excludes("/srv/app/.env.production", home: nil))
        #expect(exclusions.excludes("/var/backups/backup-1/db.sql", home: nil))
        #expect(!exclusions.excludes("/srv/app/main.swift", home: "/home/u"))
        let custom = AIExclusions(["/etc/ssl/private/", "config/secrets", "  "])
        #expect(custom.excludes("/etc/ssl/private/a.pem", home: nil))
        #expect(!custom.excludes("/etc/ssl/privateX", home: nil))
        #expect(custom.excludes("/srv/app/config/secrets/db.yml", home: nil))
        #expect(AIExclusions.parseLines("~/.ssh\n\n  *.pem  \n# comment\n.env\n") == ["~/.ssh", "*.pem", ".env"])
        let message = "rm: cannot remove '/home/u/.ssh/id_rsa': Permission denied\n"
            + "scp: tester@host:/srv/app/.env: No such file\nCannot read backup.tar. Other /srv/ok.txt"
        #expect(exclusions.redact(message, homes: ["/home/u"]) == "rm: cannot remove '[excluded by Stscp]': Permission denied\n"
            + "scp: tester@host:[excluded by Stscp]: No such file\nCannot read [excluded by Stscp]. Other /srv/ok.txt")
    }

    @MainActor
    @Test func excludedItemsNeverReachTheModelAndAreNotActedOn() async throws {
        var context = agentContext()
        context.exclusions = AIExclusions(["error.log", "~/.ssh"])
        context.remote?.selection = ["/srv/logs/error.log", "/srv/logs/access.log"]
        #expect(!context.describe.contains("error.log"))
        #expect(context.describe.contains("/srv/logs/access.log (and 1 hidden by the user's AI exclusion list)"))

        let workspace = FakeWorkspace()
        var observed = CommandAgent.Observed()
        let listing = try await CommandAgent.runTool("list_directory", input: ["side": "remote", "path": "."],
                                                     workspace: workspace, context: context, observed: &observed,
                                                     progress: { _ in })
        #expect(listing.contains("access.log") && !listing.contains("error.log"))
        #expect(listing.contains("1 more hidden"))
        await #expect(throws: CommandAgent.Failure.self) {
            var seen = CommandAgent.Observed()
            _ = try await CommandAgent.runTool("list_directory", input: ["side": "remote", "path": "~/.ssh"],
                                               workspace: workspace, context: context, observed: &seen,
                                               progress: { _ in })
        }
        let calls = await workspace.recorder.calls
        #expect(!calls.contains(where: { $0.contains(".ssh") }))

        let plan = await CommandAgent.validate(workspace: workspace, context: context, observed: observed, summary: "x",
                                               proposed: [CommandAgent.Proposed(kind: .download, path: "/srv/logs/error.log",
                                                                                destination: "~/Downloads", exclude: [],
                                                                                isMove: false)])
        #expect(plan.items.first?.problem?.contains("exclusion list") == true)
    }

    @Test func jsonRoundTripsAndWritesWholeNumbers() throws {
        let value: JSONValue = ["max_tokens": 16000, "ratio": 0.5, "on": true, "list": ["a", nil], "text": "zażółć"]
        let text = String(decoding: try value.encoded(), as: UTF8.self)
        #expect(text == #"{"list":["a",null],"max_tokens":16000,"on":true,"ratio":0.5,"text":"zażółć"}"#)
        #expect(JSONValue.decode(Data(text.utf8)) == value)
        #expect(value["missing"]["deeper"].isNull)
        #expect(value["list"][5].isNull)
    }

    @Test func claudeClientRetriesOverloadsAndReportsErrors() async throws {
        let attempts = Recorder()
        let client = ClaudeClient(key: "test-key", transport: { key, body in
            #expect(key == "test-key")
            let sent = JSONValue.decode(body)
            #expect(sent["model"] == .string(ClaudeAPI.model))
            #expect(sent["fallbacks"] == "default")
            await attempts.add("try")
            if await attempts.calls.count == 1 {
                return (529, Data(#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#.utf8))
            }
            return (200, Data(#"{"content":[{"type":"thinking","thinking":""},{"type":"text","text":" Hi "}]}"#.utf8))
        }, retryDelayNanoseconds: 0)
        let response = try await client.send(["max_tokens": 10, "messages": []])
        #expect(ClaudeAPI.responseText(response) == "Hi")
        #expect(await attempts.calls.count == 2)

        let rejected = ClaudeClient(key: "test-key", transport: { _, _ in
            (400, Data(#"{"error":{"message":"messages: bad shape"}}"#.utf8))
        }, retryDelayNanoseconds: 0)
        await #expect(throws: ClaudeError("Claude API error (400): messages: bad shape")) {
            try await rejected.send([:])
        }
        let unauthorized = ClaudeClient(key: "test-key", transport: { _, _ in (401, Data()) }, retryDelayNanoseconds: 0)
        await #expect(throws: ClaudeError("The Anthropic API key was rejected. Check it in Settings.")) {
            try await unauthorized.send([:])
        }
        #expect(ClaudeAPI.isPlausibleKey("sk-ant-api03-abc_DEF"))
        #expect(!ClaudeAPI.isPlausibleKey("sk-ant\r\nX-Injected: 1"))
        #expect(!ClaudeAPI.isPlausibleKey("with space"))
    }

    @Test func explainsCommonSSHFailures() throws {
        let cases = [
            ("Connection failed: Host key verification failed.", "host key"),
            ("tester@host: Permission denied (publickey).", "only SSH keys"),
            ("Permission denied, please try again.", "password"),
            ("ssh: Could not resolve hostname exmaple.com: nodename nor servname provided, or not known", "cannot be found"),
            ("ssh: connect to host h port 2222: Connection refused", "nothing accepts"),
            ("ssh: connect to host h port 22: Operation timed out", "did not answer"),
            ("scp: Connection closed", "closed the connection"),
            ("subsystem request failed on channel 0\r\nscp: Connection closed", "SFTP turned off"),
            ("This account is currently not available.", "login shell"),
            ("rm: /etc/x: Permission denied", "not allowed"),
            ("ls: /nope: No such file or directory", "does not exist"),
        ]
        for (message, expected) in cases {
            let explanation = try #require(ErrorHelp.explain(message, host: "example.org"), "no rule for \(message)")
            #expect(explanation.cause.contains(expected), "\(message) → \(explanation.cause)")
        }
        #expect(ErrorHelp.explain("Host key verification failed.", host: "example.org")?.fix.contains("ssh-keygen -R example.org") == true)
        #expect(ErrorHelp.explain("Something entirely new happened", host: nil) == nil)
    }

    @Test func claudeExplanationCarriesNoSecrets() async throws {
        var profile = sitesProfile()
        profile.authMethod = .password
        profile.identityFile = "/Users/tester/.ssh/secret_key"
        let report = ErrorHelp.Report(title: "Connection failed",
                                      message: "kex_exchange_identification: read: Connection reset by peer",
                                      site: ErrorHelp.siteSummary(profile), host: profile.host)
        let claude = ScriptedClaude([[["type": "text", "text": "Przyczyna: ..."]]])
        #expect(try await ErrorHelp.ask(claude.model, report: report, language: "pl-PL") == "Przyczyna: ...")
        let body = await claude.requests[0].compactString
        #expect(body.contains("tester@first.example:22, sign-in: password"))
        #expect(body.contains("pl-PL"))
        #expect(!body.contains("secret_key"))

        let refusing = ClaudeClient(key: "test-key", transport: { _, _ in
            (200, Data(#"{"stop_reason":"refusal","content":[]}"#.utf8))
        }, retryDelayNanoseconds: 0)
        await #expect(throws: ClaudeError.self) {
            try await ErrorHelp.ask(ClaudeModel(client: refusing), report: report, language: "en")
        }
    }

    @Test func globsMatchLikeTheShell() {
        #expect(CommandAgent.globMatch("*.log", "access.log"))
        #expect(CommandAgent.globMatch("access.log*", "access.log.2.gz"))
        #expect(!CommandAgent.globMatch("*.log", "access.log.1"))
        #expect(CommandAgent.globMatch("file?.txt", "file1.txt"))
        #expect(CommandAgent.globMatch("[ab]*", "beta"))
        #expect(!CommandAgent.globMatch("[!ab]*", "beta"))
        #expect(CommandAgent.globMatch("node_modules", "node_modules"))
        #expect(!CommandAgent.globMatch("node_modules", "node_modules2"))
    }

    @Test func localFindFiltersByNameAgeKindAndExclusions() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("stscp-find-\(UUID().uuidString)").path
        defer { try? FileManager.default.removeItem(atPath: root) }
        for folder in ["src", "node_modules/pkg", ".git"] {
            try FileManager.default.createDirectory(atPath: "\(root)/\(folder)", withIntermediateDirectories: true)
        }
        for file in ["a.tmp", "src/b.tmp", "src/keep.rs", "node_modules/pkg/c.tmp", ".git/d.tmp"] {
            try Data("x".utf8).write(to: URL(fileURLWithPath: "\(root)/\(file)"))
        }
        var query = FindQuery(path: root)
        query.namePatterns = ["*.tmp"]
        query.excludeNames = ["node_modules", ".git"]
        query.kind = .file
        func names(_ entries: [CommandAgent.Entry]) -> [String] {
            entries.map { String($0.path.dropFirst(root.count)) }.sorted()
        }
        let (found, truncated) = try CommandAgent.localFind(query, limit: 10)
        #expect(names(found) == ["/a.tmp", "/src/b.tmp"])
        #expect(!truncated)
        #expect(found.first?.size == 1)

        query.maxDepth = 1
        #expect(names(try CommandAgent.localFind(query, limit: 10).0) == ["/a.tmp"])
        query.maxDepth = 5
        #expect(try CommandAgent.localFind(query, limit: 1).1)
        // "Older than a week", seen from eight days in the future.
        query.modifiedOlderThanMinutes = 7 * 1440
        #expect(names(try CommandAgent.localFind(query, limit: 10, now: Date().addingTimeInterval(8 * 86_400)).0)
            == ["/a.tmp", "/src/b.tmp"])
        #expect(try CommandAgent.localFind(query, limit: 10).0.isEmpty)
        #expect(throws: CommandAgent.Failure.self) { try CommandAgent.localFind(FindQuery(path: root + "/missing"), limit: 1) }
    }

    @Test func remoteFindQuotesEveryArgumentAndParsesFullPaths() async throws {
        let lines = "-rw-r--r-- 1 0 0 1200 Nov 20 10:15 /var/log/nginx/access.log\n"
            + "-rw-r--r-- 1 0 0 88 Nov 21 08:00 /var/log/nginx/it's error.log\n"
            + "-rw-r--r-- 1 0 0 5 Nov 21 08:01 /var/log/nginx/third.log\n"
        let recorded = CallLog()
        let session = SSHSession(run: { executable, arguments in
            await recorded.add(arguments)
            if arguments.contains("'/bin/sh'") { return ProcessResult(exitCode: 0, stdout: lines, stderr: "") }
            return ProcessResult(exitCode: 0, stdout: "/home/test\n", stderr: "")
        })
        try await session.connect(sitesProfile())
        var query = FindQuery(path: "/var/log/nginx")
        query.namePatterns = ["*.log", "*.gz"]
        query.excludeNames = ["old; rm -rf ~"]
        query.kind = .file
        query.modifiedWithinMinutes = 3 * 1440
        query.maxDepth = 2
        let (entries, truncated) = try await session.find(query, limit: 2)
        #expect(truncated)
        #expect(entries.map(\.name) == ["/var/log/nginx/access.log", "/var/log/nginx/it's error.log"])
        #expect(entries.first?.size == 1200)
        let call = try #require(await recorded.calls.first { $0.contains("'/bin/sh'") })
        let tail = Array(call.drop { $0 != "'sh'" })
        #expect(tail == [
            "'sh'", "'/var/log/nginx'", "'-mindepth'", "'1'", "'-maxdepth'", "'2'", "'('", "'-name'",
            "'old; rm -rf ~'", "')'", "'-prune'", "'-o'", "'-type'", "'f'", "'('", "'-name'", "'*.log'", "'-o'",
            "'-name'", "'*.gz'", "')'", "'-mmin'", "'-4320'", "'-exec'", "'/bin/ls'", "'-ldn'", "'--'", "'{}'", "'+'",
        ])
        #expect(call.contains { $0.contains("head -n 3") })
    }

    @Test func folderUploadPassesExclusionsToTarAndRefusesScpFallback() async throws {
        let recorded = CallLog()
        let session = SSHSession(run: { executable, arguments in
            await recorded.add([executable] + arguments)
            // A server without tar: the remote side of the pipeline exits 127.
            if executable == "/usr/bin/ssh", arguments.contains("'tar'") {
                return ProcessResult(exitCode: 127, stdout: "", stderr: "tar: not found")
            }
            return ProcessResult(exitCode: 0, stdout: "/home/test\n", stderr: "")
        })
        try await session.connect(sitesProfile())
        await #expect(throws: SSHError.self) {
            try await session.upload(localPath: "/local/app", remotePath: "/srv/app", isDirectory: true,
                                     exclude: ["node_modules", ".git"])
        }
        let calls = await recorded.calls
        let tar = try #require(calls.first { $0.first == "/usr/bin/tar" })
        #expect(tar.contains("--exclude=node_modules") && tar.contains("--exclude=.git"))
        #expect(!calls.contains { $0.first == "/usr/bin/scp" })
    }

    @Test @MainActor func plansAfterLookingAndRejectsInventedDeletesOnce() async throws {
        let planInput: JSONValue = [
            "summary": "Pobiorę 2 logi.",
            "actions": [
                ["type": "download", "path": "/srv/logs/access.log", "destination": "~/Downloads"],
                ["type": "download", "path": "error.log", "destination": "/home/me/Downloads"],
                ["type": "delete_remote", "path": "/srv/logs/invented.log"],
                ["type": "delete_remote", "path": "/srv/logs/old"],
                ["type": "delete_remote", "path": "/srv/logs/access.log"],
            ],
        ]
        let claude = ScriptedClaude([
            [["type": "thinking", "thinking": "", "signature": "sig"],
             toolUse("t1", "list_directory", ["side": "remote", "path": "."])],
            [toolUse("t2", "propose_plan", planInput)],
            [toolUse("t3", "propose_plan", planInput)],
        ])
        var steps: [String] = []
        let outcome = try await CommandAgent.plan(model: claude.model, workspace: FakeWorkspace(), context: agentContext(),
                                                  request: "ściągnij logi do Pobrane", progress: { steps.append($0) })
        guard case .plan(let plan) = outcome else {
            Issue.record("expected a plan, got \(outcome)")
            return
        }
        #expect(plan.summary == "Pobiorę 2 logi.")
        let items = plan.items.map { "\($0.source) \($0.destination ?? "-") \($0.problem == nil)" }
        #expect(items == [
            "/srv/logs/access.log /home/me/Downloads/access.log true",
            "/srv/logs/error.log /home/me/Downloads/error.log true",
            "/srv/logs/invented.log - false",
            "/srv/logs/old - true",
            "/srv/logs/access.log - false",
        ])
        #expect(plan.items[3].isDirectory)
        #expect(steps.contains { $0.contains("Listing /srv/logs on the server") })

        let requests = await claude.requests
        #expect(requests.count == 3)
        #expect(requests[0]["messages"][0]["content"].stringValue?.contains("Request: ściągnij logi do Pobrane") == true)
        // The assistant turn goes back unchanged, and the first proposal is bounced with the reasons.
        #expect(requests[1]["messages"][1]["content"][0]["signature"] == "sig")
        #expect(requests[1]["messages"][2]["content"][0]["content"].stringValue?.contains("\t/srv/logs/access.log") == true)
        let bounce = requests[2]["messages"][4]["content"][0]
        #expect(bounce["is_error"] == true)
        #expect(bounce["content"].stringValue?.contains("/srv/logs/invented.log: Not seen") == true)
    }

    @Test @MainActor func textAnswersAndOfflineSides() async throws {
        let answering = ScriptedClaude([[["type": "text", "text": "Nie znalazłem plików .tmp."]]])
        let workspace = FakeWorkspace()
        let outcome = try await CommandAgent.plan(model: answering.model, workspace: workspace, context: agentContext(),
                                                  request: "usuń .tmp", progress: { _ in })
        #expect(outcome == .message("Nie znalazłem plików .tmp."))

        var offline = agentContext()
        offline.remote = nil
        let claude = ScriptedClaude([
            [toolUse("t1", "find_files", ["side": "remote", "path": "/var/log", "modified_within_days": 3])],
            [toolUse("t2", "find_files", ["side": "local", "path": "~", "modified_within_days": 3])],
            [["type": "text", "text": "Brak połączenia."]],
        ])
        _ = try await CommandAgent.plan(model: claude.model, workspace: workspace, context: offline, request: "x",
                                        progress: { _ in })
        let requests = await claude.requests
        #expect(requests[1]["messages"][2]["content"][0]["content"] == "Not connected to a server.")
        #expect(requests[0]["messages"][0]["content"].stringValue?.contains("Server: not connected") == true)
        let calls = await workspace.recorder.calls
        #expect(calls.contains("find local /home/me 4320"))
        #expect(!calls.contains { $0.contains("remote") })
    }

    @Test func ollamaTurnsConvertToolsCallsAndResults() async throws {
        let sent = OllamaLog()
        let model = OllamaModel(baseURL: URL(string: "http://localhost:11434")!, model: "qwen3:8b") { method, path, body in
            #expect(method == "POST" && path == "/api/chat")
            await sent.add(JSONValue.decode(body ?? Data()))
            let reply: JSONValue = ["done": true, "done_reason": "stop", "message": [
                "role": "assistant", "content": "",
                "tool_calls": [
                    ["function": ["name": "list_directory", "arguments": ["side": "remote", "path": "/srv"]]],
                    ["function": ["name": "find_files", "arguments": #"{"side":"local","path":"~"}"#]],
                ],
            ]]
            return (200, try reply.encoded())
        }
        let tools: JSONValue = [["name": "list_directory", "description": "List", "input_schema": ["type": "object"]]]
        let turn = try await model.chat(system: "SYSTEM", tools: tools, messages: [model.userMessage("hi")], effort: "medium")
        #expect(turn.calls.map(\.name) == ["list_directory", "find_files"])
        #expect(turn.calls[0].input["path"] == "/srv")
        #expect(turn.calls[1].input["side"] == "local")
        #expect(turn.calls[1].id == "call_1")
        #expect(turn.stop == .done)
        #expect(turn.message["tool_calls"].arrayValue?.count == 2)

        let body = try #require(await sent.bodies.first)
        #expect(body["model"] == "qwen3:8b")
        #expect(body["stream"] == false)
        #expect(body["messages"][0] == ["role": "system", "content": "SYSTEM"])
        #expect(body["messages"][1]["content"] == "hi")
        #expect(body["tools"][0]["function"]["parameters"] == ["type": "object"])

        let results = model.toolResults([(turn.calls[0], .success("ok")),
                                         (turn.calls[1], .failure(CommandAgent.Failure("bad")))])
        #expect(results[0] == ["role": "tool", "tool_name": "list_directory", "content": "ok"])
        #expect(results[1]["content"] == "Error: bad")
    }

    @Test func ollamaErrorsSayWhatToDo() async throws {
        func model(_ status: Int, _ body: String) -> OllamaModel {
            OllamaModel(baseURL: URL(string: "http://localhost:11434")!, model: "qwen9") { _, _, _ in (status, Data(body.utf8)) }
        }
        await #expect(throws: ClaudeError("Ollama has no model “qwen9”. Install it with `ollama pull qwen9` or choose another in Settings.")) {
            try await model(404, #"{"error":"model 'qwen9' not found"}"#).complete(system: "s", prompt: "p")
        }
        do {
            _ = try await model(400, #"{"error":"registry.ollama.ai/library/gemma does not support tools"}"#)
                .chat(system: "s", tools: [], messages: [], effort: "low")
            Issue.record("expected an error")
        } catch {
            #expect(error.localizedDescription.contains("does not support tools"))
        }
        let offline = OllamaModel(baseURL: URL(string: "http://localhost:11434")!, model: "qwen3") { _, _, _ in
            throw URLError(.cannotConnectToHost)
        }
        do {
            _ = try await offline.complete(system: "s", prompt: "p")
            Issue.record("expected an error")
        } catch {
            #expect(error.localizedDescription.contains("ollama serve"))
        }
        #expect(try await model(200, #"{"message":{"role":"assistant","content":" Przyczyna "}}"#)
            .complete(system: "s", prompt: "p") == "Przyczyna")
    }

    @Test func assistantSettingsChooseTheProvider() throws {
        let defaults = try #require(UserDefaults(suiteName: "stscp-tests-\(UUID().uuidString)"))
        defaults.set("ollama", forKey: AssistantSettings.providerKey)
        #expect(throws: ClaudeError("Choose an Ollama model in Settings.")) {
            try AssistantSettings.currentModel(defaults: defaults)
        }
        defaults.set("qwen3:8b", forKey: AssistantSettings.ollamaModelKey)
        #expect(try AssistantSettings.currentModel(defaults: defaults).name == "qwen3:8b (Ollama)")
        defaults.set("ftp://nope", forKey: AssistantSettings.ollamaURLKey)
        #expect(throws: ClaudeError.self) { try AssistantSettings.currentModel(defaults: defaults) }
        #expect(try OllamaModel.baseURL("localhost:11434/").absoluteString == "http://localhost:11434")
        #expect(try OllamaModel.baseURL("https://gpu.example/ollama").absoluteString == "https://gpu.example/ollama")
    }

    @Test func deletesOfHomeOrRootAreRefused() {
        #expect(CommandAgent.isProtected("/", home: nil))
        #expect(CommandAgent.isProtected("/Users/me", home: "/Users/me"))
        #expect(CommandAgent.isProtected("/Users", home: "/Users/me"))
        #expect(!CommandAgent.isProtected("/Users/me/tmp", home: "/Users/me"))
        #expect(!CommandAgent.isProtected("/Users/mex", home: "/Users/me"))
    }
}

private actor OllamaLog {
    private(set) var bodies: [JSONValue] = []
    func add(_ body: JSONValue) { bodies.append(body) }
}

private actor CallLog {
    private(set) var calls: [[String]] = []
    func add(_ call: [String]) { calls.append(call) }
}
