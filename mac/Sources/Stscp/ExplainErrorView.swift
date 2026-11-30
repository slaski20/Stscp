// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// "Explain" for a failed operation (port of `ui/explain.rs`): the built-in explanation at once,
/// and the configured model's on request, or straight away when no built-in rule matches.
struct ExplainErrorView: View {
    let report: ErrorHelp.Report
    let onClose: () -> Void

    @State private var answer: String?
    @State private var failure: String?
    @State private var isAsking = false
    @State private var askTask: Task<Void, Never>?
    private let client = try? AssistantSettings.currentModel()

    private var builtin: ErrorHelp.Explanation? {
        ErrorHelp.explain(report.message, host: report.host)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    Text(report.title)
                        .font(.title3.bold())
                    Text(report.message.trimmingCharacters(in: .whitespacesAndNewlines))
                        .font(.system(.callout, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)

                    if let builtin {
                        heading("Likely cause")
                        paragraph(builtin.cause)
                        heading("How to fix it")
                        paragraph(builtin.fix)
                    } else {
                        Text("Stscp has no built-in explanation for this message.")
                            .foregroundStyle(.secondary)
                    }

                    if let client {
                        heading(client.name)
                        HStack(spacing: 8) {
                            Button(answer == nil ? "Ask \(client.name)" : "Ask Again", action: ask)
                                .disabled(isAsking)
                            if isAsking { ProgressView().controlSize(.small) }
                        }
                        if let answer { paragraph(answer) }
                        if let failure {
                            Text(failure)
                                .foregroundStyle(.red)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        caption("Sends this message and the site's address to \(client.destination); never passwords or keys.")
                    } else {
                        caption("To ask an AI model about messages like this, set up Claude or Ollama in Settings (⌘,).")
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
        .frame(width: 560)
        .frame(minHeight: 260, maxHeight: 640)
        .onAppear {
            // Nothing built in to show: ask straight away.
            if builtin == nil, client != nil { ask() }
        }
        .onDisappear { askTask?.cancel() }
    }

    private func heading(_ text: String) -> some View {
        Text(text)
            .font(.headline)
            .padding(.top, 6)
    }

    /// Backtick spans such as `ssh-keygen -R host` render as code.
    private func paragraph(_ text: String) -> some View {
        Text((try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
             ?? AttributedString(text))
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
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
        let report = report
        askTask = Task {
            do {
                let text = try await ErrorHelp.ask(client, report: report, language: ClaudeAPI.userLanguage)
                answer = text
            } catch is CancellationError {
            } catch {
                failure = error.localizedDescription
            }
            isAsking = false
        }
    }
}
