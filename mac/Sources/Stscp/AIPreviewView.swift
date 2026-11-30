// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// A file on either side, for the AI preview.
enum PreviewFile: Sendable {
    case local(URL)
    case remote(SSHSession, String)

    var label: String {
        switch self {
        case .local(let url): return "\(url.path) on this computer"
        case .remote(_, let path): return "\(path) on the server"
        }
    }

    var name: String {
        switch self {
        case .local(let url): return url.lastPathComponent
        case .remote(_, let path): return (path as NSString).lastPathComponent
        }
    }

    var isRemote: Bool {
        if case .remote = self { return true }
        return false
    }

    func read(limit: Int, fromEnd: Bool) async throws -> AIPreview.Sample {
        let label = self.label
        let read: (text: String, size: Int64)
        switch self {
        case .local(let url):
            read = try await Task.detached { try AIPreview.readLocal(url, maxBytes: limit, fromEnd: fromEnd) }.value
        case .remote(let session, let path):
            read = try await session.readSample(path, maxBytes: limit, fromEnd: fromEnd)
        }
        return try AIPreview.sample(label: label, raw: read.text, size: read.size, fromEnd: fromEnd)
    }
}

/// What the AI preview works on.
enum PreviewMode: Sendable {
    /// One file; `counterpart` is the same file in the other panel, for Compare.
    case single(PreviewFile, counterpart: PreviewFile?)
    /// Several selected files (at most `AIPreview.maxFiles`); `leftOut` names the selected files
    /// on the AI exclusion list.
    case many([PreviewFile], leftOut: [String])
    /// Configuration files an upload would replace: (local, server) pairs.
    case review([(local: PreviewFile, server: PreviewFile)])
}

/// The AI preview sheet's state (port of `ui/ai_preview.rs`).
@MainActor
final class AIPreviewModel: ObservableObject {
    struct Action: Identifiable {
        let id: String
        let title: String
        let help: String
        let kind: AIPreview.Kind
        /// `nil`: not available (no counterpart for Compare).
        let files: [PreviewFile]?
    }

    @Published var focus = ""
    @Published private(set) var status = ""
    @Published private(set) var answer = ""
    @Published private(set) var answerIsError = false
    @Published private(set) var isRunning = false

    let languageModel: (any LanguageModel)?
    let setupHint: String
    let mode: PreviewMode
    private var task: Task<Void, Never>?

    init(mode: PreviewMode) {
        do {
            languageModel = try AssistantSettings.currentModel()
            setupHint = ""
        } catch {
            languageModel = nil
            setupHint = error.localizedDescription
        }
        self.mode = mode
    }

    var title: String {
        switch mode {
        case .single(let file, _): return "AI Preview — \(file.name)"
        case .many(let files, _): return "AI Preview — \(files.count) files"
        case .review: return "Check Before Overwriting"
        }
    }

    var heading: String {
        switch mode {
        case .single(let file, _): return file.label
        case .many(let files, let leftOut):
            let names = files.map(\.name).joined(separator: ", ")
            return leftOut.isEmpty ? names
                : "\(names) (left out, on the AI exclusion list: \(leftOut.joined(separator: ", ")))"
        case .review(let pairs):
            return "Uploading replaces on the server: " + pairs.map { pair -> String in
                if case .remote(_, let path) = pair.server { return path }
                return pair.server.name
            }.joined(separator: ", ")
        }
    }

    var placeholder: String {
        switch mode {
        case .single: return "Optional focus, e.g. “the latest errors” or “what does keepalive do?”"
        case .many: return "Optional question, e.g. “which errors repeat in these logs?” or “how do these configurations differ?”"
        case .review: return "Optional focus, e.g. “can I still log in over SSH?”"
        }
    }

    var isReview: Bool {
        if case .review = mode { return true }
        return false
    }

    var actions: [Action] {
        switch mode {
        case .single(let file, let counterpart):
            // The local version first, so the model reads "this computer" before "the server".
            let pair = counterpart.map { other in [file, other].sorted { !$0.isRemote && $1.isRemote } }
            return [
                Action(id: "summarize", title: "Summarize", help: "What happened recently, errors first (reads the end of the file)",
                       kind: .summarize, files: [file]),
                Action(id: "explain", title: "Explain", help: "What the file is and what its settings do", kind: .explain,
                       files: [file]),
                Action(id: "compare", title: file.isRemote ? "Compare with Local" : "Compare with Remote",
                       help: counterpart.map { "Differences from \($0.label)" }
                           ?? "Select the other version in the other panel, or open its folder there; it must have the same name.",
                       kind: .compare, files: pair),
            ]
        case .many(let files, _):
            return [
                Action(id: "together", title: "Summarize Together",
                       help: "Errors and problems across all files, newest first (reads the end of each)",
                       kind: .summarize, files: files),
                Action(id: "compareAll", title: "Compare Files", help: "How the files differ (reads the start of each)",
                       kind: .compareAll, files: files),
            ]
        case .review(let pairs):
            return [Action(id: "review", title: "Review Changes", help: "What the upload changes and what could go wrong",
                           kind: .review, files: pairs.flatMap { [$0.local, $0.server] })]
        }
    }

    var budgetNote: String {
        let destination = languageModel?.destination ?? "the model"
        switch mode {
        case .single:
            return "Nothing is sent until you press a button. Then at most \(AIPreview.sampleBytes / 1024) KB of the file "
                + "goes to \(destination) (the end of it for Summarize, \(AIPreview.compareBytes / 1024) KB of each "
                + "version for Compare)."
        case .many(let files, _):
            return "Nothing is sent until you press a button. Then at most "
                + "\(AIPreview.Kind.summarize.bytes(forCount: files.count) / 1024) KB of each file goes to \(destination)."
        case .review(let pairs):
            return "The review starts when the sheet opens. At most "
                + "\(AIPreview.Kind.review.bytes(forCount: pairs.count * 2) / 1024) KB of each version goes to \(destination)."
        }
    }

    func run(_ action: Action) {
        guard let languageModel, let files = action.files else { return }
        let kind = action.kind
        task?.cancel()
        answer = ""
        answerIsError = false
        status = files.count == 1 ? "Reading the file…" : "Reading the files…"
        isRunning = true
        let focus = self.focus
        let (limit, fromEnd) = (kind.bytes(forCount: files.count), kind.readsFromEnd)
        task = Task {
            do {
                var samples: [AIPreview.Sample] = []
                for file in files { samples.append(try await file.read(limit: limit, fromEnd: fromEnd)) }
                guard !Task.isCancelled else { return }
                status = "Asking \(languageModel.name)…"
                let text = try await AIPreview.ask(languageModel, kind: kind, samples: samples, focus: focus,
                                                   language: ClaudeAPI.userLanguage)
                guard !Task.isCancelled else { return }
                answer = text
                let local = kind != .summarize && kind != .explain
                    && (AIPreview.identical(samples) != nil || (kind == .review && AIPreview.reviewUnchanged(samples)))
                status = local ? "Compared in Stscp; nothing was sent."
                    : Self.sentNote(samples, destination: languageModel.destination)
            } catch {
                guard !Task.isCancelled, !(error is CancellationError) else { return }
                answerIsError = true
                answer = error.localizedDescription
                status = ""
            }
            isRunning = false
        }
    }

    func cancel() {
        task?.cancel()
        task = nil
    }

    static func sentNote(_ samples: [AIPreview.Sample], destination: String) -> String {
        let formatter = ByteCountFormatter()
        let parts = samples.map { sample -> String in
            let size = formatter.string(fromByteCount: sample.size)
            let sent = formatter.string(fromByteCount: Int64(sample.text.utf8.count))
            switch (sample.truncated, sample.fromEnd) {
            case (false, _): return "all of \(sample.label) (\(size))"
            case (true, true): return "the last \(sent) of \(sample.label) (\(size))"
            case (true, false): return "the first \(sent) of \(sample.label) (\(size))"
            }
        }
        let hidden: String
        switch AIPreview.hiddenCount(samples) {
        case 0: hidden = ""
        case 1: hidden = " One secret value was hidden."
        case let count: hidden = " \(count) secret values were hidden."
        }
        let joined = parts.count <= 2 ? parts.joined(separator: " and ")
            : parts.dropLast().joined(separator: ", ") + " and " + parts[parts.count - 1]
        return "Sent \(joined) to \(destination).\(hidden)"
    }
}

/// The AI preview sheet (⇧F3; port of `ui/ai_preview.rs`): Summarize, Explain, or Compare the
/// selected file with its version in the other panel; with several files selected, Summarize
/// Together or Compare Files; before an upload replaces configuration files, Review Changes.
/// Nothing is sent when the sheet opens, except the review, which the user asked for.
struct AIPreviewView: View {
    @StateObject private var model: AIPreviewModel
    let onClose: () -> Void

    init(mode: PreviewMode, onClose: @escaping () -> Void) {
        _model = StateObject(wrappedValue: AIPreviewModel(mode: mode))
        self.onClose = onClose
    }

    var body: some View {
        Group {
            if model.languageModel == nil {
                AssistantSetupView(
                    explanation: "AI preview summarizes logs, explains configuration files and compares versions of "
                        + "files, using Claude or a local Ollama model. " + model.setupHint,
                    onClose: onClose)
            } else {
                preview
            }
        }
        .onAppear {
            if model.isReview, let first = model.actions.first { model.run(first) }
        }
        .onDisappear { model.cancel() }
    }

    private var preview: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(model.title)
                .font(.title3.bold())
            Text(model.heading)
                .foregroundStyle(.secondary)
                .lineLimit(2)
                .truncationMode(.middle)
                .textSelection(.enabled)
            TextField(model.placeholder, text: $model.focus)
                .textFieldStyle(.roundedBorder)

            HStack(spacing: 8) {
                ForEach(model.actions) { action in
                    Button(action.title) { model.run(action) }
                        .disabled(action.files == nil)
                        .help(action.help)
                }
                if model.isRunning { ProgressView().controlSize(.small) }
            }
            .disabled(model.isRunning)

            if !model.status.isEmpty {
                Text(model.status)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ScrollView {
                Text(model.answer)
                    .foregroundStyle(model.answerIsError ? Color.red : Color.primary)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(minHeight: 260)

            Text(model.budgetNote + " Binary files and private keys are refused, and values of settings such as "
                + "password, secret, token or api_key are replaced by [hidden by Stscp].")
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
                Button(model.isReview ? "Back to the Question" : "Close") {
                    model.cancel()
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(16)
        .frame(width: 720, height: 560)
    }
}
