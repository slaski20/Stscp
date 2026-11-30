// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// A minimal Claude API client: one HTTPS `POST /v1/messages` through `URLSession` (port of
/// `claude.rs`). The API key comes from `ANTHROPIC_API_KEY` or from
/// `~/Library/Application Support/Stscp/anthropic-api-key` (owner-only). It travels only in the
/// request header. A file rather than the Keychain: ad-hoc signed builds change signature on
/// every build, and the Keychain would then ask for access again each time.
enum ClaudeAPI {
    static let model = "claude-opus-5-5"
    static let envKey = "ANTHROPIC_API_KEY"
    static let apiVersion = "2026-10-21"
    /// Lets the API rerun a declined request on a fallback model (`fallbacks: "default"`).
    static let fallbackBeta = "server-side-fallback-2026-07-01"
    static let endpoint = URL(string: "https://api.anthropic.com/v1/messages")!

    enum KeySource: Equatable {
        case environment
        case saved
        case missing
    }

    static var keyURL: URL {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return appSupport.appendingPathComponent("Stscp", isDirectory: true).appendingPathComponent("anthropic-api-key")
    }

    private static func trimmed(_ value: String?) -> String? {
        guard let value = value?.trimmingCharacters(in: .whitespacesAndNewlines), !value.isEmpty else { return nil }
        return value
    }

    static var environmentKey: String? { trimmed(ProcessInfo.processInfo.environment[envKey]) }

    static var savedKey: String? { trimmed(try? String(contentsOf: keyURL, encoding: .utf8)) }

    /// The environment wins, like the official SDKs and CLI.
    static var apiKey: String? { environmentKey ?? savedKey }

    static var keySource: KeySource {
        if environmentKey != nil { return .environment }
        if savedKey != nil { return .saved }
        return .missing
    }

    /// A key goes into an HTTP header, so anything but visible ASCII is refused.
    static func isPlausibleKey(_ key: String) -> Bool {
        !key.isEmpty && key.utf8.count < 512 && key.utf8.allSatisfy { $0 > 0x20 && $0 < 0x7f }
    }

    /// Saves the key with owner-only permissions; an empty key removes the file.
    static func saveKey(_ key: String) throws {
        let key = key.trimmingCharacters(in: .whitespacesAndNewlines)
        let fileManager = FileManager.default
        if key.isEmpty {
            if fileManager.fileExists(atPath: keyURL.path) { try fileManager.removeItem(at: keyURL) }
            return
        }
        guard isPlausibleKey(key) else { throw ClaudeError("The API key contains invalid characters.") }
        let folder = keyURL.deletingLastPathComponent()
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        // Created private first, then filled, so the key is never readable by others.
        let temporary = folder.appendingPathComponent("anthropic-api-key.tmp-\(ProcessInfo.processInfo.processIdentifier)")
        try? fileManager.removeItem(at: temporary)
        guard fileManager.createFile(atPath: temporary.path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
            throw ClaudeError("Cannot write \(temporary.path).")
        }
        do {
            try Data("\(key)\n".utf8).write(to: temporary)
            if fileManager.fileExists(atPath: keyURL.path) {
                _ = try fileManager.replaceItemAt(keyURL, withItemAt: temporary)
            } else {
                try fileManager.moveItem(at: temporary, to: keyURL)
            }
            try fileManager.setAttributes([.posixPermissions: 0o600], ofItemAtPath: keyURL.path)
        } catch {
            try? fileManager.removeItem(at: temporary)
            throw error
        }
    }

    /// The text blocks of a response, joined.
    static func responseText(_ response: JSONValue) -> String {
        (response["content"].arrayValue ?? [])
            .filter { $0["type"] == "text" }
            .compactMap { $0["text"].stringValue }
            .joined(separator: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// The user's language for answers, e.g. `pl-PL`.
    static var userLanguage: String {
        Locale.preferredLanguages.first ?? "en"
    }
}

struct ClaudeError: LocalizedError, Equatable {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

/// Sends a JSON body with the API key and returns the HTTP status and the response body.
typealias ClaudeTransport = @Sendable (_ key: String, _ body: Data) async throws -> (Int, Data)

struct ClaudeClient: Sendable {
    private let key: String
    private let transport: ClaudeTransport
    private let retryDelay: UInt64

    init(key: String, transport: @escaping ClaudeTransport = ClaudeClient.urlSessionPost, retryDelayNanoseconds: UInt64 = 2_000_000_000) {
        self.key = key
        self.transport = transport
        self.retryDelay = retryDelayNanoseconds
    }

    /// `nil` when no key is configured.
    static func fromSettings() -> ClaudeClient? {
        ClaudeAPI.apiKey.map { ClaudeClient(key: $0) }
    }

    /// Adds the model and the refusal fallback, then posts to `/v1/messages`. Overloads and
    /// rate limits are retried twice; other errors come back as a readable message.
    func send(_ body: JSONValue) async throws -> JSONValue {
        guard ClaudeAPI.isPlausibleKey(key) else {
            throw ClaudeError("The Anthropic API key contains invalid characters. Check it in Settings.")
        }
        var body = body
        body["model"] = .string(ClaudeAPI.model)
        body["fallbacks"] = "default"
        let data = try body.encoded()
        var attempt: UInt64 = 0
        while true {
            attempt += 1
            let outcome: Result<(Int, Data), Error>
            do {
                outcome = .success(try await transport(key, data))
            } catch {
                outcome = .failure(error)
            }
            let retryable: Bool
            switch outcome {
            case .success(let (status, _)): retryable = [408, 429, 500, 502, 503, 504, 529].contains(status)
            case .failure(let error): retryable = !(error is CancellationError)
            }
            if retryable, attempt <= 2 {
                try await Task.sleep(nanoseconds: retryDelay * attempt)
                continue
            }
            let status: Int
            let response: Data
            switch outcome {
            case .success(let value): (status, response) = value
            case .failure(let error):
                if error is CancellationError { throw error }
                throw ClaudeError("Cannot reach the Claude API: \(error.localizedDescription)")
            }
            let value = JSONValue.decode(response)
            if status == 200 { return value }
            let detail = value["error"]["message"].stringValue ?? ""
            switch status {
            case 401: throw ClaudeError("The Anthropic API key was rejected. Check it in Settings.")
            case 403: throw ClaudeError("This API key may not use \(ClaudeAPI.model). \(detail)")
            case 429: throw ClaudeError("The Claude API rate limit was reached. Try again in a minute.")
            case 503, 529: throw ClaudeError("The Claude API is overloaded right now. Try again shortly.")
            default:
                throw ClaudeError(detail.isEmpty ? "The Claude API returned HTTP \(status)." : "Claude API error (\(status)): \(detail)")
            }
        }
    }

    @Sendable static func urlSessionPost(key: String, body: Data) async throws -> (Int, Data) {
        var request = URLRequest(url: ClaudeAPI.endpoint)
        request.httpMethod = "POST"
        // Planning turns can think a while.
        request.timeoutInterval = 300
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue(key, forHTTPHeaderField: "x-api-key")
        request.setValue(ClaudeAPI.apiVersion, forHTTPHeaderField: "anthropic-version")
        request.setValue(ClaudeAPI.fallbackBeta, forHTTPHeaderField: "anthropic-beta")
        request.httpBody = body
        let (data, response) = try await URLSession.shared.data(for: request)
        return ((response as? HTTPURLResponse)?.statusCode ?? 0, data)
    }
}
