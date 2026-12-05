// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// All Commands (⌘⇧P): every command of the window in one searchable list, so the toolbar and
/// menus can stay small. Typing filters by name and keywords; Return runs the first match. No AI:
/// the plain-words command bar is ⌘K. Port of `ui/palette.rs`.
enum CommandPalette {
    struct Command: Identifiable {
        let title: String
        let keys: String
        let action: CommanderAction
        let keywords: String
        var id: String { title }
    }

    static let commands: [Command] = [
        Command(title: "Copy to the Other Panel", keys: "F5", action: .copy, keywords: "upload download transfer"),
        Command(title: "Move to the Other Panel", keys: "F6", action: .move, keywords: "upload download transfer"),
        Command(title: "View in Editor", keys: "F3", action: .viewFile, keywords: "open read"),
        Command(title: "Edit (Upload on Save)", keys: "F4", action: .editFile, keywords: "open change"),
        Command(title: "Rename", keys: "⌘↩", action: .rename, keywords: "name"),
        Command(title: "Rename Items (Batch)", keys: "⇧F2", action: .batchRename, keywords: "rename many regex pattern"),
        Command(title: "New Folder", keys: "⌘⇧N", action: .newFolder, keywords: "mkdir directory create"),
        Command(title: "Delete", keys: "⌘⌫", action: .delete, keywords: "remove trash rm"),
        Command(title: "Refresh", keys: "⌘R", action: .refresh, keywords: "reload"),
        Command(title: "Show Hidden Files", keys: "", action: .toggleHidden, keywords: "dotfiles"),
        Command(title: "Quick View", keys: "⌘Y", action: .quickView, keywords: "preview image log"),
        Command(title: "Permissions…", keys: "", action: .changePermissions, keywords: "chmod mode rights"),
        Command(title: "Versions of This File…", keys: "⌘⇧V", action: .versions,
                keywords: "history restore older backup diff compare overwritten"),
        Command(title: "Compare & Sync Folders…", keys: "⌘⇧C", action: .compareFolders, keywords: "synchronize diff mirror"),
        Command(title: "Copy to Another Server…", keys: "⌘⇧X", action: .copyToServer,
                keywords: "server to server transfer relay migrate"),
        Command(title: "Send to Servers…", keys: "⌘⇧U", action: .sendToServers, keywords: "deploy multiple servers upload many"),
        Command(title: "Undo Last Server Change", keys: "⌥⌘Z", action: .undo, keywords: "revert restore"),
        Command(title: "Operation Log", keys: "", action: .operationLog, keywords: "history journal undo"),
        Command(title: "Empty Server Trash…", keys: "", action: .emptyTrash, keywords: "delete permanently"),
        Command(title: "Open Terminal", keys: "⌥⌘T", action: .openTerminal, keywords: "shell ssh console"),
        Command(title: "Site Manager", keys: "⌘⇧S", action: .siteManager, keywords: "connect servers hosts"),
        Command(title: "Disconnect", keys: "⌘⇧D", action: .disconnect, keywords: "close connection"),
        Command(title: "Focus Local Panel", keys: "⌘1", action: .focusLocal, keywords: "left"),
        Command(title: "Focus Remote Panel", keys: "⌘2", action: .focusRemote, keywords: "right"),
        Command(title: "New Tab", keys: "⌘T", action: .newTab, keywords: "open"),
        Command(title: "Command Bar (AI)", keys: "⌘K", action: .commandBar, keywords: "assistant ask plain words"),
        Command(title: "Smart Search (AI)", keys: "⌘⇧F", action: .smartSearch, keywords: "find assistant"),
        Command(title: "AI Preview", keys: "⇧F3", action: .aiPreview, keywords: "summarize explain compare assistant"),
        Command(title: "What Takes Space on the Server?", keys: "", action: .serverSpace, keywords: "disk usage du cleanup assistant"),
        Command(title: "Duplicates and Junk", keys: "", action: .duplicates, keywords: "identical cleanup assistant"),
        Command(title: "What Happened Then? (Logs)", keys: "", action: .logWindow, keywords: "logs time assistant"),
        Command(title: "Activity Summary", keys: "", action: .activitySummary, keywords: "tips statistics"),
        Command(title: "Show or Hide the Function Key Bar", keys: "", action: .toggleFunctionBar, keywords: "buttons bottom layout"),
    ]

    /// How well `query` matches: words must all appear (title, keywords or keys); a title that
    /// starts with the query ranks first. `nil` when it does not match.
    static func score(_ query: String, _ command: Command) -> Int? {
        let query = query.trimmingCharacters(in: .whitespaces).lowercased()
        if query.isEmpty { return 0 }
        let title = command.title.lowercased()
        let haystack = "\(title) \(command.keywords) \(command.keys.lowercased())"
        guard query.split(separator: " ").allSatisfy({ haystack.contains($0) }) else { return nil }
        if title.hasPrefix(query) { return 0 }
        if title.split(whereSeparator: { !$0.isLetter && !$0.isNumber }).contains(where: { $0.hasPrefix(query) }) { return 1 }
        if title.contains(query) { return 2 }
        return 3
    }

    /// The matching commands, best first, keeping the list order among equals.
    static func filter(_ query: String) -> [Command] {
        commands.enumerated()
            .compactMap { index, command in score(query, command).map { (score: $0, index: index, command: command) } }
            .sorted { ($0.score, $0.index) < ($1.score, $1.index) }
            .map(\.command)
    }
}

struct CommandPaletteView: View {
    let onRun: (CommanderAction) -> Void
    let onClose: () -> Void

    @State private var query = ""
    @State private var selection = 0
    @FocusState private var focused: Bool

    private var matches: [CommandPalette.Command] { CommandPalette.filter(query) }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Type a command…", text: $query)
                .textFieldStyle(.roundedBorder)
                .focused($focused)
                .onSubmit(runSelected)
                .onChange(of: query) { _ in selection = 0 }
            ScrollViewReader { proxy in
                List {
                    ForEach(Array(matches.enumerated()), id: \.element.id) { index, command in
                        HStack {
                            Text(command.title)
                            Spacer()
                            Text(command.keys).foregroundStyle(.secondary)
                        }
                        .padding(.vertical, 2)
                        .listRowBackground(index == selection ? Color.accentColor.opacity(0.25) : Color.clear)
                        .contentShape(Rectangle())
                        .onTapGesture { run(command) }
                        .id(index)
                    }
                }
                .onChange(of: selection) { proxy.scrollTo($0) }
            }
            Text("Return runs the selected command · Esc closes · ⌘K asks the assistant in plain words")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .padding(12)
        .frame(width: 520, height: 420)
        .onAppear { focused = true }
        .onExitCommand(perform: onClose)
        .background(ArrowKeyMonitor(whileTyping: true) { delta, _ in
            selection = max(0, min(matches.count - 1, selection + delta))
        })
    }

    private func runSelected() {
        guard matches.indices.contains(selection) else { return }
        run(matches[selection])
    }

    private func run(_ command: CommandPalette.Command) {
        onClose()
        // After the sheet is gone, so the next sheet can open.
        DispatchQueue.main.async { onRun(command.action) }
    }
}
