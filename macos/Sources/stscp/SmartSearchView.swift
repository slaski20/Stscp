// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// What an assistant feature does and how to set up a model (port of `command_bar::setup_view`).
struct AssistantSetupView: View {
    let explanation: String
    let onClose: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Set up the assistant first")
                .font(.title3.bold())
            Text(explanation)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Close", action: onClose)
                    .keyboardShortcut(.cancelAction)
                if #available(macOS 14, *) {
                    SettingsLink { Text("Open Settings…") }
                        .keyboardShortcut(.defaultAction)
                } else {
                    Button("Open Settings…") {
                        NSApp.sendAction(Selector(("showSettingsWindow:")), to: nil, from: nil)
                    }
                    .keyboardShortcut(.defaultAction)
                }
            }
        }
        .padding(20)
        .frame(width: 480)
    }
}

/// The smart search sheet's state (port of `ui/smart_search.rs`).
@MainActor
final class SmartSearchModel: ObservableObject {
    @Published var request = "" {
        // A changed request needs a new command before anything runs.
        didSet { if request != oldValue { plan = nil } }
    }
    @Published private(set) var status = ""
    @Published private(set) var statusIsError = false
    @Published private(set) var isRunning = false
    @Published private(set) var plan: SmartSearch.Plan?
    private(set) var preparedRequest = ""

    let languageModel: (any LanguageModel)?
    let setupHint: String
    private(set) var context: SmartSearch.Context
    private let session: SSHSession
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

    func start() {
        let request = request.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let languageModel, !request.isEmpty else { return }
        task?.cancel()
        plan = nil
        statusIsError = false
        status = "Asking \(languageModel.name)…"
        isRunning = true
        task = Task {
            // The remote home lets the model resolve "~"; the panel folder stands in if it is unknown.
            if !resolvedHome {
                if let home = try? await session.remoteHomeDirectory() { context.home = home }
                resolvedHome = true
            }
            do {
                let outcome = try await SmartSearch.prepare(model: languageModel, context: context, request: request)
                guard !Task.isCancelled else { return }
                switch outcome {
                case .plan where self.request.trimmingCharacters(in: .whitespacesAndNewlines) != request:
                    status = "The request changed meanwhile; press Prepare again."
                case .plan(let found):
                    plan = found
                    preparedRequest = request
                    status = "Check the command, then press Run Search."
                case .message(let text):
                    status = text
                }
            } catch {
                guard !Task.isCancelled, !(error is CancellationError) else { return }
                statusIsError = true
                status = error.localizedDescription
            }
            isRunning = false
        }
    }

    func cancel() {
        task?.cancel()
        task = nil
    }
}

/// The smart search sheet (⌘⇧F; port of `ui/smart_search.rs`): a description of the files,
/// the `find` command it turns into, and "Run Search". Nothing runs on the server before that.
struct SmartSearchView: View {
    @StateObject private var model: SmartSearchModel
    /// Gets the accepted search and the request it came from.
    let onRun: (SmartSearch.Plan, String) -> Void
    let onClose: () -> Void

    init(context: SmartSearch.Context, session: SSHSession,
         onRun: @escaping (SmartSearch.Plan, String) -> Void, onClose: @escaping () -> Void) {
        _model = StateObject(wrappedValue: SmartSearchModel(context: context, session: session))
        self.onRun = onRun
        self.onClose = onClose
    }

    private static let examples = "For example: “files larger than 500 MB changed yesterday”, “PHP files changed in the "
        + "last 3 days in ~/www, without vendor”, “logs older than a month in /var/log”."

    var body: some View {
        Group {
            if model.languageModel == nil {
                AssistantSetupView(
                    explanation: "Smart search turns a description such as “files larger than 500 MB changed "
                        + "yesterday” into a find command on the server, using Claude or a local Ollama model. "
                        + model.setupHint,
                    onClose: onClose)
            } else {
                search
            }
        }
        .onDisappear { model.cancel() }
    }

    private var search: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Search on \(model.context.site) in \(model.context.folder)")
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            HStack {
                TextField("Which files are you looking for?", text: $model.request)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { model.start() }
                Button("Prepare") { model.start() }
                    .disabled(model.isRunning || model.request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            Text(Self.examples)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: 8) {
                if model.isRunning { ProgressView().controlSize(.small) }
                Text(model.status)
                    .foregroundStyle(model.statusIsError ? Color.red : Color.primary)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }

            if let plan = model.plan {
                if !plan.summary.isEmpty {
                    Text(plan.summary)
                        .font(.headline)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text(plan.command)
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(8)
                    .background(Color(nsColor: .textBackgroundColor))
                    .clipShape(RoundedRectangle(cornerRadius: 6))
                Text("stscp runs this read-only search itself, with every value quoted, and lists each match with ls. "
                    + "The remote panel then shows at most \(SmartSearch.resultLimit) matches; .. goes back to the folder.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            Text("Your request and the folder paths go to \(model.languageModel?.destination ?? "the model"). Nothing "
                + "runs on the server until you press Run Search, and the results stay in stscp.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            HStack {
                Spacer()
                Button("Cancel") {
                    model.cancel()
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
                Button("Run Search") {
                    guard let plan = model.plan else { return }
                    let request = model.preparedRequest
                    model.cancel()
                    onClose()
                    onRun(plan, request)
                }
                .buttonStyle(.borderedProminent)
                .disabled(model.plan == nil)
            }
        }
        .padding(16)
        .frame(width: 680)
    }
}
