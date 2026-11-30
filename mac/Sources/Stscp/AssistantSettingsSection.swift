// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// Settings for the command bar and Explain: Claude (API key) or a local Ollama model (port of
/// the assistant part of `settings_window.rs`). Explanations live in the README.
struct AssistantSettingsSection: View {
    @AppStorage(AssistantSettings.providerKey) private var provider = AssistantSettings.Provider.claude.rawValue
    @AppStorage(AssistantSettings.ollamaURLKey) private var ollamaURL = AssistantSettings.defaultOllamaURL
    @AppStorage(AssistantSettings.ollamaModelKey) private var ollamaModel = ""
    @AppStorage(AssistantSettings.exclusionsKey) private var exclusionsText = AIExclusions.defaultPatterns.joined(separator: "\n")

    @State private var keyText = ""
    @State private var keyNote: String?
    /// Bumped after saving or removing, so the status re-reads the key file.
    @State private var revision = 0
    @State private var installed: [String] = []
    @State private var ollamaNote: String?
    @State private var isLoadingModels = false

    var body: some View {
        Section {
            Picker("Model", selection: $provider) {
                Text("Claude (\(ClaudeAPI.model))").tag(AssistantSettings.Provider.claude.rawValue)
                Text("Ollama (local model)").tag(AssistantSettings.Provider.ollama.rawValue)
            }
            if provider == AssistantSettings.Provider.ollama.rawValue {
                ollamaFields
            } else {
                claudeFields
            }
        } header: {
            Text("Assistant (command bar ⌘K and Explain)")
        } footer: {
            Text("Details and what is sent where: see docs/assistant.md and docs/privacy.md.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }

        Section {
            TextEditor(text: $exclusionsText)
                .font(.system(.body, design: .monospaced))
                .frame(minHeight: 110)
        } header: {
            Text("Never send to the AI")
        }
    }

    // MARK: - Claude

    @ViewBuilder
    private var claudeFields: some View {
        HStack {
            SecureField("Anthropic API key (sk-ant-…)", text: $keyText)
                .onSubmit(saveKey)
            Button("Save", action: saveKey)
                .disabled(keyText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            Button("Remove", action: removeKey)
                .disabled(keySource != .saved)
        }
        Text(keyStatus)
            .font(.caption)
            .foregroundStyle(.secondary)
            .id(revision)
    }

    private var keySource: ClaudeAPI.KeySource {
        _ = revision
        return ClaudeAPI.keySource
    }

    private var keyStatus: String {
        let text: String
        switch keySource {
        case .environment: text = "Using \(ClaudeAPI.envKey) from the environment."
        case .saved: text = "Key saved (readable only by you)."
        case .missing: text = "No key yet."
        }
        return keyNote.map { "\($0) \(text)" } ?? text
    }

    private func saveKey() {
        let key = keyText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty else { return }
        do {
            try ClaudeAPI.saveKey(key)
            keyText = ""
            keyNote = "Saved."
        } catch {
            keyNote = "Not saved: \(error.localizedDescription)"
        }
        revision += 1
    }

    private func removeKey() {
        do {
            try ClaudeAPI.saveKey("")
            keyNote = "Removed."
        } catch {
            keyNote = "Not removed: \(error.localizedDescription)"
        }
        revision += 1
    }

    // MARK: - Ollama

    @ViewBuilder
    private var ollamaFields: some View {
        TextField("Server", text: $ollamaURL, prompt: Text(AssistantSettings.defaultOllamaURL))
        HStack {
            TextField("Model", text: $ollamaModel, prompt: Text("with tool support, e.g. qwen3:8b"))
            Menu("Installed") {
                if isLoadingModels {
                    Text("Loading…")
                } else if installed.isEmpty {
                    Text("No models found")
                }
                ForEach(installed, id: \.self) { name in
                    Button(name) { ollamaModel = name }
                }
                Divider()
                Button("Refresh List", action: loadModels)
            }
            .fixedSize()
        }
        .onAppear(perform: loadModels)
        if let ollamaNote {
            Text(ollamaNote)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func loadModels() {
        guard !isLoadingModels else { return }
        isLoadingModels = true
        let url = ollamaURL
        Task {
            do {
                installed = try await OllamaModel.installedModels(at: url)
                ollamaNote = installed.isEmpty
                    ? "Connected, but no models are installed. Install one with `ollama pull qwen3:8b`."
                    : "Connected: \(installed.count) model(s) installed."
            } catch {
                installed = []
                ollamaNote = error.localizedDescription
            }
            isLoadingModels = false
        }
    }
}
