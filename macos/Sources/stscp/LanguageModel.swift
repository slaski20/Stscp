// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// The language model behind the command bar and Explain (port of `llm.rs`): Claude through
/// the Anthropic API, or a local model served by Ollama. Both speak the same small interface:
/// one chat turn with tools, tool results, and a plain completion. Messages are kept in each
/// provider's own format, so the conversation goes back to it unchanged.
protocol LanguageModel: Sendable {
    /// Shown in progress and errors, e.g. "Claude" or "qwen3:8b (Ollama)".
    var name: String { get }
    /// Where requests go, for the privacy note: "Anthropic" or "your Ollama server (…)".
    var destination: String { get }
    func userMessage(_ text: String) -> JSONValue
    /// Tools are described once, Anthropic style: `name`, `description`, `input_schema`.
    func chat(system: String, tools: JSONValue, messages: [JSONValue], effort: String) async throws -> ModelTurn
    /// The messages that answer `results`, in order; failures are reported as tool errors.
    func toolResults(_ results: [(ToolCall, Result<String, Error>)]) -> [JSONValue]
    /// A single answer without tools, for Explain.
    func complete(system: String, prompt: String) async throws -> String
}

extension LanguageModel {
    func userMessage(_ text: String) -> JSONValue {
        ["role": "user", "content": .string(text)]
    }
}

struct ToolCall: Equatable, Sendable {
    let id: String
    let name: String
    let input: JSONValue
}

enum StopReason: Equatable, Sendable {
    case done
    case maxTokens
    case refusal
}

/// One assistant turn. `message` is the provider's own assistant message, appended to the
/// conversation as it is (thinking blocks included).
struct ModelTurn: Equatable, Sendable {
    let text: String
    let calls: [ToolCall]
    let stop: StopReason
    let message: JSONValue
}

/// What the model answered to a one-tool request.
enum ToolAnswer<Value: Sendable>: Sendable {
    /// The tool input, checked.
    case value(Value)
    /// The model replied in words instead.
    case message(String)
}

struct ToolFailure: LocalizedError, Equatable {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

/// Asks for one call of the single tool in `tools`; `check` turns its input into a value or
/// throws an error that goes back to the model (at most three turns; port of `llm::call_tool`).
func callTool<Value: Sendable>(_ model: any LanguageModel, system: String, tools: JSONValue, prompt: String,
                               effort: String,
                               check: (JSONValue) throws -> Value) async throws -> ToolAnswer<Value> {
    let name = model.name
    let toolName = tools[0]["name"].stringValue ?? ""
    var messages = [model.userMessage(prompt)]
    for _ in 0..<3 {
        let turn = try await model.chat(system: system, tools: tools, messages: messages, effort: effort)
        try Task.checkCancellation()
        if turn.stop == .refusal { throw ToolFailure("\(name) declined this request.") }
        messages.append(turn.message)
        if turn.calls.isEmpty {
            if turn.stop == .maxTokens {
                throw ToolFailure("\(name)'s answer was cut off. Try a smaller folder or a shorter request.")
            }
            let text = turn.text.trimmingCharacters(in: .whitespacesAndNewlines)
            return .message(text.isEmpty ? "\(name) did not answer." : turn.text)
        }
        var results: [(ToolCall, Result<String, Error>)] = []
        for call in turn.calls {
            guard call.name == toolName else {
                results.append((call, .failure(ToolFailure("Unknown tool \(call.name)."))))
                continue
            }
            do {
                return .value(try check(call.input))
            } catch {
                results.append((call, .failure(ToolFailure(
                    "\(error.localizedDescription) Fix it and call \(toolName) again."))))
            }
        }
        messages += model.toolResults(results)
    }
    throw ToolFailure("\(name) could not give a valid answer. Try again or say it differently.")
}

/// Which model answers, stored in user defaults (the keys match the Settings section).
enum AssistantSettings {
    static let providerKey = "assistantProvider"
    static let ollamaURLKey = "ollamaURL"
    static let ollamaModelKey = "ollamaModel"
    /// Settings > Never send to the AI: one pattern per line (see `AIExclusions`).
    static let exclusionsKey = "aiExclusions"
    static let defaultOllamaURL = "http://localhost:11434"

    enum Provider: String, CaseIterable, Identifiable {
        case claude
        case ollama
        var id: String { rawValue }
    }

    /// The model chosen in Settings; the error says what to set up.
    static func currentModel(defaults: UserDefaults = .standard) throws -> any LanguageModel {
        switch Provider(rawValue: defaults.string(forKey: providerKey) ?? "") ?? .claude {
        case .claude:
            guard let client = ClaudeClient.fromSettings() else {
                throw ClaudeError("Add an Anthropic API key in Settings, or start stscp with ANTHROPIC_API_KEY set.")
            }
            return ClaudeModel(client: client)
        case .ollama:
            let model = (defaults.string(forKey: ollamaModelKey) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !model.isEmpty else { throw ClaudeError("Choose an Ollama model in Settings.") }
            let url = try OllamaModel.baseURL(defaults.string(forKey: ollamaURLKey) ?? defaultOllamaURL)
            return OllamaModel(baseURL: url, model: model)
        }
    }
}

// MARK: - Claude

struct ClaudeModel: LanguageModel {
    let client: ClaudeClient

    var name: String { "Claude" }
    var destination: String { "Anthropic" }

    func chat(system: String, tools: JSONValue, messages: [JSONValue], effort: String) async throws -> ModelTurn {
        let response = try await client.send([
            "max_tokens": 16000,
            "system": .string(system),
            "tools": tools,
            "tool_choice": ["type": "auto"],
            "output_config": ["effort": .string(effort)],
            "cache_control": ["type": "ephemeral"],
            "messages": .array(messages),
        ])
        let content = response["content"]
        let calls = (content.arrayValue ?? []).filter { $0["type"] == "tool_use" }.map {
            ToolCall(id: $0["id"].stringValue ?? "", name: $0["name"].stringValue ?? "", input: $0["input"])
        }
        let stop: StopReason
        switch response["stop_reason"].stringValue {
        case "refusal": stop = .refusal
        case "max_tokens": stop = .maxTokens
        default: stop = .done
        }
        return ModelTurn(text: ClaudeAPI.responseText(response), calls: calls, stop: stop,
                         message: ["role": "assistant", "content": content])
    }

    func toolResults(_ results: [(ToolCall, Result<String, Error>)]) -> [JSONValue] {
        let blocks: [JSONValue] = results.map { call, outcome in
            switch outcome {
            case .success(let text):
                return ["type": "tool_result", "tool_use_id": .string(call.id), "content": .string(text)]
            case .failure(let error):
                return ["type": "tool_result", "tool_use_id": .string(call.id),
                        "content": .string(error.localizedDescription), "is_error": true]
            }
        }
        // All results of one turn go back in a single user message.
        return [["role": "user", "content": .array(blocks)]]
    }

    func complete(system: String, prompt: String) async throws -> String {
        let response = try await client.send([
            "max_tokens": 16000,
            "system": .string(system),
            "output_config": ["effort": "low"],
            "messages": [["role": "user", "content": .string(prompt)]],
        ])
        if response["stop_reason"] == "refusal" {
            throw ClaudeError("Claude declined to answer this question.")
        }
        return ClaudeAPI.responseText(response)
    }
}

// MARK: - Ollama

/// Sends `method path` with an optional JSON body; returns the HTTP status and body.
typealias OllamaTransport = @Sendable (_ method: String, _ path: String, _ body: Data?) async throws -> (Int, Data)

struct OllamaModel: LanguageModel {
    let baseURL: URL
    let model: String
    private let transport: OllamaTransport

    /// Local models can be slow on a laptop, so a turn may take minutes.
    static let timeout: TimeInterval = 600

    init(baseURL: URL, model: String, transport: OllamaTransport? = nil) {
        self.baseURL = baseURL
        self.model = model
        self.transport = transport ?? { method, path, body in
            try await OllamaModel.urlSessionRequest(baseURL, method: method, path: path, body: body, timeout: OllamaModel.timeout)
        }
    }

    var name: String { "\(model) (Ollama)" }
    var destination: String { "your Ollama server (\(baseURL.absoluteString))" }

    /// `http://localhost:11434`, `https://gpu.example/ollama`, or `localhost:11434`.
    static func baseURL(_ text: String) throws -> URL {
        var text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !text.contains("://") { text = "http://" + text }
        while text.hasSuffix("/") { text.removeLast() }
        guard let url = URL(string: text), let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
              let host = url.host, !host.isEmpty, url.user == nil else {
            throw ClaudeError("“\(text)” is not a valid http:// or https:// address.")
        }
        return url
    }

    @Sendable static func urlSessionRequest(_ base: URL, method: String, path: String, body: Data?,
                                            timeout: TimeInterval) async throws -> (Int, Data) {
        var request = URLRequest(url: URL(string: base.absoluteString + path)!)
        request.httpMethod = method
        request.timeoutInterval = timeout
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        return ((response as? HTTPURLResponse)?.statusCode ?? 0, data)
    }

    private func postChat(_ body: JSONValue) async throws -> JSONValue {
        let status: Int
        let data: Data
        do {
            (status, data) = try await transport("POST", "/api/chat", try body.encoded())
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw ClaudeError("Cannot reach Ollama at \(baseURL.absoluteString): \(error.localizedDescription). "
                + "Is it running (`ollama serve`)?")
        }
        let value = JSONValue.decode(data)
        if status == 200 { return value }
        let detail = value["error"].stringValue ?? ""
        if status == 404 || detail.contains("not found") {
            throw ClaudeError("Ollama has no model “\(model)”. Install it with `ollama pull \(model)` or choose another in Settings.")
        }
        if detail.contains("does not support tools") {
            throw ClaudeError("The model “\(model)” does not support tools, which the command bar needs. "
                + "Choose one that does, such as qwen3 or llama3.1.")
        }
        throw ClaudeError(detail.isEmpty ? "Ollama returned HTTP \(status)." : "Ollama error (\(status)): \(detail)")
    }

    /// Ollama's tool format: `{"type": "function", "function": {name, description, parameters}}`.
    static func tools(_ tools: JSONValue) -> JSONValue {
        .array((tools.arrayValue ?? []).map { tool in
            ["type": "function", "function": [
                "name": tool["name"], "description": tool["description"], "parameters": tool["input_schema"],
            ]]
        })
    }

    func chat(system: String, tools: JSONValue, messages: [JSONValue], effort: String) async throws -> ModelTurn {
        let response = try await postChat([
            "model": .string(model),
            "messages": .array([["role": "system", "content": .string(system)]] + messages),
            "tools": Self.tools(tools),
            "stream": false,
        ])
        let message = response["message"]
        let rawCalls = message["tool_calls"].arrayValue ?? []
        let calls = rawCalls.enumerated().map { index, call -> ToolCall in
            let function = call["function"]
            // Arguments are an object; some models send a JSON string instead.
            let input: JSONValue
            if let text = function["arguments"].stringValue {
                input = JSONValue.decode(Data(text.utf8))
            } else {
                input = function["arguments"]
            }
            return ToolCall(id: call["id"].stringValue ?? "call_\(index)", name: function["name"].stringValue ?? "", input: input)
        }
        let content = message["content"].stringValue ?? ""
        return ModelTurn(
            text: content.trimmingCharacters(in: .whitespacesAndNewlines),
            calls: calls,
            stop: response["done_reason"] == "length" ? .maxTokens : .done,
            message: ["role": "assistant", "content": .string(content), "tool_calls": .array(rawCalls)]
        )
    }

    func toolResults(_ results: [(ToolCall, Result<String, Error>)]) -> [JSONValue] {
        results.map { call, outcome in
            let content: String
            switch outcome {
            case .success(let text): content = text
            case .failure(let error): content = "Error: \(error.localizedDescription)"
            }
            return ["role": "tool", "tool_name": .string(call.name), "content": .string(content)]
        }
    }

    func complete(system: String, prompt: String) async throws -> String {
        let response = try await postChat([
            "model": .string(model),
            "messages": [["role": "system", "content": .string(system)], ["role": "user", "content": .string(prompt)]],
            "stream": false,
        ])
        return (response["message"]["content"].stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// The models installed on an Ollama server (`GET /api/tags`), for Settings.
    static func installedModels(at text: String) async throws -> [String] {
        let base = try baseURL(text)
        let status: Int
        let data: Data
        do {
            (status, data) = try await urlSessionRequest(base, method: "GET", path: "/api/tags", body: nil, timeout: 10)
        } catch {
            throw ClaudeError("Cannot reach Ollama at \(base.absoluteString): \(error.localizedDescription)")
        }
        guard status == 200 else { throw ClaudeError("Ollama at \(base.absoluteString) returned HTTP \(status).") }
        return (JSONValue.decode(data)["models"].arrayValue ?? []).compactMap { $0["name"].stringValue }.sorted()
    }
}
