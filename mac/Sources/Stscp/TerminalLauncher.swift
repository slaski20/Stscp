// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

enum TerminalLauncherError: LocalizedError {
    case terminalNotFound

    var errorDescription: String? {
        "Cannot find the terminal application. Choose one in Settings."
    }
}

/// The terminal app for Open Terminal (⌥⌘T). Only the app's path is stored, in user defaults.
@MainActor
final class TerminalSettings: ObservableObject {
    static let shared = TerminalSettings()
    static let defaultsKey = "preferredTerminalPath"
    static let defaultBundleID = "com.apple.Terminal"

    /// Terminals offered in Settings when installed. Each opens a folder in a new window and runs
    /// an executable file it is asked to open; other apps can still be picked with Choose….
    static let knownBundleIDs = [defaultBundleID, "com.googlecode.iterm2"]

    private let defaults: UserDefaults

    /// `nil` means the built-in default (Terminal).
    @Published var terminalPath: String? {
        didSet { defaults.set(terminalPath, forKey: Self.defaultsKey) }
    }

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        self.terminalPath = defaults.string(forKey: Self.defaultsKey)
    }

    /// The chosen terminal if it is still installed, otherwise Terminal.
    var terminalURL: URL? {
        if let terminalPath, FileManager.default.fileExists(atPath: terminalPath) {
            return URL(fileURLWithPath: terminalPath)
        }
        return NSWorkspace.shared.urlForApplication(withBundleIdentifier: Self.defaultBundleID)
    }

    /// Known terminals found on this Mac, plus the chosen one if it is something else.
    var choices: [URL] {
        var urls = Self.knownBundleIDs.compactMap { NSWorkspace.shared.urlForApplication(withBundleIdentifier: $0) }
        if let current = terminalURL, !urls.contains(where: { $0.path == current.path }) {
            urls.append(current)
        }
        return urls
    }

    func select(_ url: URL) {
        let defaultURL = NSWorkspace.shared.urlForApplication(withBundleIdentifier: Self.defaultBundleID)
        terminalPath = url.path == defaultURL?.path ? nil : url.path
    }

    func chooseTerminal() {
        if let url = ApplicationChooser.choose(title: "Choose Terminal") {
            select(url)
        }
    }
}

/// Opens the chosen terminal either in a local folder or running a command (an `ssh` session).
@MainActor
enum TerminalLauncher {
    /// The terminal opens a new window whose shell starts in the given folder.
    static func openLocal(at folder: URL, settings: TerminalSettings = .shared) async throws {
        try await open(folder, settings: settings)
    }

    /// The command goes into a one-shot script that deletes itself on start. It has no extension:
    /// Terminal and iTerm2 both run an executable file they are asked to open, while iTerm2
    /// ignores `.command` files. The script holds no secrets: only the ssh arguments and socket path.
    static func run(executable: String, arguments: [String], settings: TerminalSettings = .shared) async throws {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("stscp-terminal-\(UUID().uuidString)")
        try Data(commandScript(executable: executable, arguments: arguments).utf8)
            .write(to: url, options: .withoutOverwriting)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        do {
            try await open(url, settings: settings)
        } catch {
            try? FileManager.default.removeItem(at: url)
            throw error
        }
    }

    nonisolated static func commandScript(executable: String, arguments: [String]) -> String {
        let command = ([executable] + arguments).map(SSHSession.shellEscape).joined(separator: " ")
        return "#!/bin/sh\nrm -f -- \"$0\"\nexec \(command)\n"
    }

    private static func open(_ url: URL, settings: TerminalSettings) async throws {
        guard let terminal = settings.terminalURL else { throw TerminalLauncherError.terminalNotFound }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = true
        _ = try await NSWorkspace.shared.open([url], withApplicationAt: terminal, configuration: configuration)
    }
}

struct TerminalSettingsSection: View {
    @ObservedObject var settings: TerminalSettings

    var body: some View {
        Section {
            HStack {
                Picker("Terminal", selection: selection) {
                    ForEach(settings.choices, id: \.path) { url in
                        Label {
                            Text(ApplicationChooser.displayName(of: url))
                        } icon: {
                            Image(nsImage: ApplicationChooser.icon(of: url))
                        }
                        .tag(url.path)
                    }
                }
                Button("Choose…") { settings.chooseTerminal() }
            }
        } header: {
            Text("Terminal for Open Terminal (⌥⌘T)")
        }
    }

    private var selection: Binding<String> {
        Binding(
            get: { settings.terminalURL?.path ?? "" },
            set: { settings.select(URL(fileURLWithPath: $0)) }
        )
    }
}
