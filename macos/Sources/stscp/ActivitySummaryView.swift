// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// What the Activity Summary shows and, on request, sends to the model (already filtered).
struct ActivitySummaryRequest: Identifiable {
    let id = UUID()
    let summary: ActivitySummary.Summary
    let prompt: String
}

/// The Activity Summary (port of `ui/activity.rs`): the built-in summary and tips at once, and the
/// configured model's summary and suggestions only when its button is pressed.
struct ActivitySummaryView: View {
    let request: ActivitySummaryRequest
    let onClose: () -> Void

    @State private var answer: String?
    @State private var failure: String?
    @State private var isAsking = false
    @State private var askTask: Task<Void, Never>?
    private let client = try? AssistantSettings.currentModel()

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    Text("Activity Summary")
                        .font(.title3.bold())
                    ForEach(Array(request.summary.lines.enumerated()), id: \.offset) { _, line in
                        Text(verbatim: line).textSelection(.enabled)
                    }

                    heading("Tips")
                    if request.summary.tips.isEmpty {
                        Text("No suggestions: nothing in this activity calls for a change.")
                            .foregroundStyle(.secondary)
                    }
                    ForEach(Array(request.summary.tips.enumerated()), id: \.offset) { _, tip in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(verbatim: tip.title).bold().textSelection(.enabled)
                            Text(verbatim: tip.detail).foregroundStyle(.secondary).textSelection(.enabled)
                        }
                    }

                    if let client {
                        heading(client.name)
                        HStack(spacing: 8) {
                            Button(answer == nil ? "Summarize and Suggest with \(client.name)" : "Ask Again", action: ask)
                                .disabled(isAsking)
                            if isAsking { ProgressView().controlSize(.small) }
                        }
                        if let answer { paragraph(answer).textSelection(.enabled) }
                        if let failure {
                            Text(failure)
                                .foregroundStyle(.red)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        caption("Sends the summary and the last \(ActivitySummary.promptTransfers) transfers (paths, sizes, "
                                + "times, errors) and the server changes to \(client.destination). Items on the Never send "
                                + "to the AI list are hidden.")
                    } else {
                        caption("To get a summary and suggestions from an AI model, set up Claude or Ollama in Settings (⌘,).")
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(20)
            }
            Divider()
            HStack {
                Spacer()
                Button("Close") {
                    askTask?.cancel()
                    onClose()
                }
                .keyboardShortcut(.defaultAction)
            }
            .padding(12)
        }
        .frame(width: 600)
        .frame(minHeight: 260, maxHeight: 680)
        .onDisappear { askTask?.cancel() }
    }

    private func heading(_ text: String) -> some View {
        Text(text)
            .font(.headline)
            .padding(.top, 6)
    }

    /// The model's answer: backtick spans render as code.
    private func paragraph(_ text: String) -> Text {
        Text((try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
             ?? AttributedString(text))
    }

    private func caption(_ text: String) -> some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func ask() {
        guard let client, !isAsking else { return }
        isAsking = true
        failure = nil
        let prompt = request.prompt
        askTask = Task {
            do {
                answer = try await ActivitySummary.ask(client, prompt: prompt)
            } catch is CancellationError {
            } catch {
                failure = error.localizedDescription
            }
            isAsking = false
        }
    }
}
