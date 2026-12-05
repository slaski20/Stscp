// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// The log window sheet's state (port of `ui/log_window.rs`).
@MainActor
final class LogWindowModel: ObservableObject {
    @Published var request = "" {
        // A changed question needs a new window before anything runs.
        didSet { if request != oldValue { query = nil } }
    }
    @Published private(set) var query: LogWindow.Query?
    @Published private(set) var status = ""
    @Published private(set) var answer = ""
    @Published private(set) var answerIsError = false
    @Published private(set) var isRunning = false

    let languageModel: (any LanguageModel)?
    let setupHint: String
    private(set) var context: SmartSearch.Context
    private let session: SSHSession
    private var preparedRequest = ""
    private var task: Task<Void, Never>?
    private var resolvedHome = false

    init(context: SmartSearch.Context, session: SSHSession) {
        do {
            languageModel = try AssistantSettings.currentModel()
            setupHint = ""
        } catch {
            languageModel = nil
            setupHint = error.localizedDescription
        }
        self.context = context
        self.session = session
    }

    var planText: String {
        guard let query else { return "" }
        let prefixes = query.prefixes
        return "\(query.summary.isEmpty ? "Log search" : query.summary)\nWindow (server clock): \(query.window). Lines "
            + "are read when they contain one of \(prefixes.count) timestamp prefixes, e.g. “\(prefixes.first ?? "")”."
    }

    func prepare() {
        let request = request.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let languageModel, !request.isEmpty else { return }
        task?.cancel()
        query = nil
        answer = ""
        answerIsError = false
        status = "Asking \(languageModel.name)…"
        isRunning = true
        task = Task {
            if !resolvedHome, let home = try? await session.remoteHomeDirectory() {
                context.home = home
                resolvedHome = true
            }
            do {
                let result = try await LogWindow.prepare(languageModel, context: context, request: request)
                guard !Task.isCancelled else { return }
                status = ""
                switch result {
                case .value(let found):
                    query = found
                    preparedRequest = request
                case .message(let text):
                    answer = text
                }
            } catch {
                guard !Task.isCancelled, !(error is CancellationError) else { return }
                answer = error.localizedDescription
                answerIsError = true
                status = ""
            }
            isRunning = false
        }
    }

    func run() {
        guard let languageModel, let query else { return }
        task?.cancel()
        answer = ""
        answerIsError = false
        status = "Looking for log files…"
        isRunning = true
        let (session, request, home) = (self.session, preparedRequest, context.home)
        task = Task {
            do {
                let exclusions = AIExclusions.current()
                let (entries, _) = try await session.find(query.find, limit: LogWindow.fileLimit)
                let files = entries
                    .filter { !$0.isDirectory && LogWindow.isReadable($0.name) && !exclusions.excludes($0.name, home: home) }
                    .sorted { $0.name < $1.name }
                let formatter = ByteCountFormatter()
                let listed = files.map { "\($0.name) (\(formatter.string(fromByteCount: $0.size)))" }
                let read = Array(files.prefix(LogWindow.readFiles).map(\.name))
                var fragments: [LogWindow.Fragment] = []
                if !read.isEmpty {
                    status = "Reading \(read.count) log files…"
                    fragments = try await session.logLines(read, prefixes: query.prefixes,
                                                           perFile: LogWindow.perFile(read.count))
                }
                guard !Task.isCancelled else { return }
                status = "Asking \(languageModel.name)…"
                let text = try await LogWindow.answer(languageModel, query: query, request: request, files: listed,
                                                      fragments: fragments, language: ClaudeAPI.userLanguage)
                guard !Task.isCancelled else { return }
                answer = text
                let lines = fragments.reduce(0) { $0 + $1.text.split(separator: "\n").count }
                let bytes = Int64(fragments.reduce(0) { $0 + $1.text.utf8.count })
                status = "Sent \(lines) log lines (\(formatter.string(fromByteCount: bytes))) from \(fragments.count) "
                    + "files and the list of changed log files to \(languageModel.destination)."
            } catch {
                guard !Task.isCancelled, !(error is CancellationError) else { return }
                answer = error.localizedDescription
                answerIsError = true
                status = ""
            }
            isRunning = false
        }
    }

    func cancel() {
        task?.cancel()
        task = nil
    }
}

/// "What Happened Then?" (port of `ui/log_window.rs`): a question about a time on the server, the
/// `find` command and timestamp window the model's fields turn into, and Read Logs and Ask,
/// which runs the read-only search and `grep`, then sends the matching lines.
struct LogWindowView: View {
    @StateObject private var model: LogWindowModel
    let onClose: () -> Void

    init(context: SmartSearch.Context, session: SSHSession, onClose: @escaping () -> Void) {
        _model = StateObject(wrappedValue: LogWindowModel(context: context, session: session))
        self.onClose = onClose
    }

    var body: some View {
        Group {
            if model.languageModel == nil {
                AssistantSetupView(
                    explanation: "This window answers questions such as “what happened on the server yesterday at "
                        + "3:00?” from the server's logs, using Claude or a local Ollama model. " + model.setupHint,
                    onClose: onClose)
            } else {
                content
            }
        }
        .onDisappear { model.cancel() }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("What Happened Then?").font(.title3.bold())
            Text("Logs on \(model.context.site)").foregroundStyle(.secondary)
            HStack {
                TextField("e.g. “what happened on the server yesterday at 3:00?”", text: $model.request)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { model.prepare() }
                Button("Prepare") { model.prepare() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.isRunning || model.request.trimmingCharacters(in: .whitespaces).isEmpty)
                if model.isRunning { ProgressView().controlSize(.small) }
            }
            if let query = model.query {
                Text(model.planText).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                Text(query.find.displayCommand)
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                Button("Read Logs and Ask") { model.run() }
                    .disabled(model.isRunning)
            }
            if !model.status.isEmpty {
                Text(model.status).font(.caption).foregroundStyle(.secondary)
            }
            ScrollView {
                Text(model.answer)
                    .foregroundStyle(model.answerIsError ? Color.red : Color.primary)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(minHeight: 220)
            Text("Prepare sends your question, the date and the panel folder to "
                + "\(model.languageModel?.destination ?? "the model"). Read Logs and Ask lists the log files changed "
                + "since then and reads only lines containing a timestamp from the window (grep -F), at most "
                + "\(LogWindow.totalBytes / 1024) KB from at most \(LogWindow.readFiles) files; compressed logs and files "
                + "on the AI exclusion list are skipped, and secret values are hidden before the lines are sent.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Copy Answer") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(model.answer, forType: .string)
                }
                .disabled(model.answer.isEmpty || model.answerIsError)
                Button("Close") {
                    model.cancel()
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(16)
        .frame(width: 720, height: 600)
    }
}
