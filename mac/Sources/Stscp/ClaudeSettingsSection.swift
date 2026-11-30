// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// Settings for the Claude features: the API key (port of the Claude part of `settings_window.rs`).
struct ClaudeSettingsSection: View {
    @State private var keyText = ""
    @State private var note: String?
    /// Bumped after saving or removing, so the status re-reads the key file.
    @State private var revision = 0

    var body: some View {
        Section {
            HStack {
                SecureField("Anthropic API key (sk-ant-…)", text: $keyText)
                    .onSubmit(save)
                Button("Save", action: save)
                    .disabled(keyText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                Button("Remove", action: remove)
                    .disabled(source != .saved)
            }
            Text(status)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .id(revision)
        } header: {
            Text("Claude (command bar ⌘K and Explain)")
        } footer: {
            Text("Uses \(ClaudeAPI.model). The command bar sends your request, the panels' folder paths, the selection, "
                + "and the names, sizes and dates of the files Claude lists or searches to Anthropic; it changes nothing "
                + "before you approve its plan. Explain sends the error message and the site's address, user name and "
                + "sign-in method. Passwords and key files are never sent.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var source: ClaudeAPI.KeySource {
        _ = revision
        return ClaudeAPI.keySource
    }

    private var status: String {
        let text: String
        switch source {
        case .environment: text = "Using \(ClaudeAPI.envKey) from the environment."
        case .saved: text = "A key is saved in \(ClaudeAPI.keyURL.path), readable only by you."
        case .missing: text = "No key: the command bar and Ask Claude are off."
        }
        return note.map { "\($0) \(text)" } ?? text
    }

    private func save() {
        let key = keyText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty else { return }
        do {
            try ClaudeAPI.saveKey(key)
            keyText = ""
            note = "Saved."
        } catch {
            note = "Not saved: \(error.localizedDescription)"
        }
        revision += 1
    }

    private func remove() {
        do {
            try ClaudeAPI.saveKey("")
            note = "Removed."
        } catch {
            note = "Not removed: \(error.localizedDescription)"
        }
        revision += 1
    }
}
