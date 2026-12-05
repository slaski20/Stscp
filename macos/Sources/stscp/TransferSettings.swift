// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// How transfers run and how the window looks; stored in user defaults.
@MainActor
final class TransferSettings: ObservableObject {
    static let shared = TransferSettings()
    nonisolated static let defaultParallelTransfers = 3
    static let parallelRange = 1...4
    static let parallelKey = "parallelTransfers"
    static let compressKey = "compressFolderTransfers"
    static let keepVersionsKey = "keepVersions"
    static let verifyKey = "verifyTransfers"
    static let functionBarKey = "showFunctionBar"
    static let toolbarLabelsKey = "toolbarLabels"

    private let defaults: UserDefaults

    @Published var parallelTransfers: Int {
        didSet {
            let clamped = Self.clamp(parallelTransfers)
            if clamped != parallelTransfers { parallelTransfers = clamped; return }
            defaults.set(parallelTransfers, forKey: Self.parallelKey)
        }
    }

    /// gzip for folder (`tar`) transfers: helps on slow links with compressible data, costs CPU on fast ones.
    @Published var compressFolderTransfers: Bool {
        didSet { defaults.set(compressFolderTransfers, forKey: Self.compressKey) }
    }

    /// Keep the old content of a server file before an upload replaces it (see `FileVersions`).
    @Published var keepVersions: Bool {
        didSet { defaults.set(keepVersions, forKey: Self.keepVersionsKey) }
    }

    /// Compare SHA-256 sums of both copies after each file transfer.
    @Published var verifyTransfers: Bool {
        didSet { defaults.set(verifyTransfers, forKey: Self.verifyKey) }
    }

    /// The F3–F8 button bar at the bottom; the keys work either way.
    @Published var showFunctionBar: Bool {
        didSet { defaults.set(showFunctionBar, forKey: Self.functionBarKey) }
    }

    /// Text under the toolbar icons.
    @Published var toolbarLabels: Bool {
        didSet { defaults.set(toolbarLabels, forKey: Self.toolbarLabelsKey) }
    }

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        parallelTransfers = Self.clamp(defaults.object(forKey: Self.parallelKey) as? Int ?? Self.defaultParallelTransfers)
        compressFolderTransfers = defaults.bool(forKey: Self.compressKey)
        keepVersions = defaults.object(forKey: Self.keepVersionsKey) as? Bool ?? true
        verifyTransfers = defaults.object(forKey: Self.verifyKey) as? Bool ?? true
        showFunctionBar = defaults.bool(forKey: Self.functionBarKey)
        toolbarLabels = defaults.bool(forKey: Self.toolbarLabelsKey)
    }

    private static func clamp(_ value: Int) -> Int {
        min(parallelRange.upperBound, max(parallelRange.lowerBound, value))
    }
}

struct TransferSettingsSection: View {
    @ObservedObject var settings: TransferSettings

    var body: some View {
        Section {
            Stepper(value: $settings.parallelTransfers, in: TransferSettings.parallelRange) {
                Text("Parallel transfers: \(settings.parallelTransfers)")
            }
            Toggle("Compress folder transfers (gzip)", isOn: $settings.compressFolderTransfers)
            Toggle("Keep versions of replaced server files", isOn: $settings.keepVersions)
                .help("Before an upload replaces a file on the server, its old content is kept in "
                    + "~/.stscp-trash/versions (the newest \(FileVersions.kept) per file).")
            Toggle("Verify transfers with SHA-256", isOn: $settings.verifyTransfers)
                .help("After each file transfer, both copies are compared; a difference fails the transfer.")
        } header: {
            Text("Transfers")
        }
        Section {
            Toggle("Show the function key bar (F3–F8)", isOn: $settings.showFunctionBar)
            Toggle("Show labels on toolbar buttons", isOn: $settings.toolbarLabels)
        } header: {
            Text("Window")
        }
    }
}

struct SettingsView: View {
    var body: some View {
        Form {
            EditorSettingsSection(settings: EditorSettings.shared)
            TerminalSettingsSection(settings: TerminalSettings.shared)
            TransferSettingsSection(settings: TransferSettings.shared)
            AssistantSettingsSection()
        }
        .padding(20)
        .frame(width: 480)
    }
}
