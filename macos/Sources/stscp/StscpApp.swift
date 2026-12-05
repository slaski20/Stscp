// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// Running via `swift run` / the raw debug binary (no `.app` bundle, no `Info.plist`) makes macOS
/// treat the process as background-only by default: no Dock icon, no Cmd+Tab entry, no app menu
/// bar. Forcing `.regular` + activating brings it to the front like a normal app.
final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }
}

@main
struct StscpApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    var body: some Scene {
        WindowGroup(id: WindowTabs.windowID) {
            CommanderView()
                .frame(minWidth: 1080, minHeight: 660)
        }
        .windowStyle(.titleBar)
        .commands {
            CommandGroup(after: .newItem) {
                NewTabCommand()
            }
            CommandMenu("Commander") {
                Button("All Commands...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.palette)
                }
                .keyboardShortcut("p", modifiers: [.command, .shift])

                Divider()

                Button("Focus local panel") {
                    NotificationCenter.default.post(name: .focusCommanderPanel, object: PanelSide.local)
                }
                .keyboardShortcut("1", modifiers: [.command])

                Button("Focus remote panel") {
                    NotificationCenter.default.post(name: .focusCommanderPanel, object: PanelSide.remote)
                }
                .keyboardShortcut("2", modifiers: [.command])

                Divider()

                Button("Command...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.commandBar)
                }
                .keyboardShortcut("k", modifiers: [.command])

                Button("Smart Search...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.smartSearch)
                }
                .keyboardShortcut("f", modifiers: [.command, .shift])

                Button("Site Manager...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.siteManager)
                }
                .keyboardShortcut("s", modifiers: [.command, .shift])

                Button("Disconnect") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.disconnect)
                }
                .keyboardShortcut("d", modifiers: [.command, .shift])

                Divider()

                // Like a two-panel commander: F5 copies and F6 moves from the active panel to the other one.
                Button("Copy to Other Panel") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.copy)
                }
                .keyboardShortcut(Self.functionKey(NSF5FunctionKey), modifiers: [])

                Button("Move to Other Panel") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.move)
                }
                .keyboardShortcut(Self.functionKey(NSF6FunctionKey), modifiers: [])

                Button("Rename") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.rename)
                }
                .keyboardShortcut(.return, modifiers: [.command])

                Button("Rename Items...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.batchRename)
                }
                .keyboardShortcut(Self.functionKey(NSF2FunctionKey), modifiers: [.shift])

                Button("Permissions...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.changePermissions)
                }

                Button("Compare & Sync Folders...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.compareFolders)
                }
                .keyboardShortcut("c", modifiers: [.command, .shift])

                Button("Versions...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.versions)
                }
                .keyboardShortcut("v", modifiers: [.command, .shift])

                Button("Copy to Another Server...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.copyToServer)
                }
                .keyboardShortcut("x", modifiers: [.command, .shift])

                Button("Send to Servers...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.sendToServers)
                }
                .keyboardShortcut("u", modifiers: [.command, .shift])

                Button("New Folder") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.newFolder)
                }
                .keyboardShortcut("n", modifiers: [.command, .shift])

                Button("Delete") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.delete)
                }
                .keyboardShortcut(.delete, modifiers: [.command])

                Button("Refresh") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.refresh)
                }
                .keyboardShortcut("r", modifiers: [.command])

                // ⌘Z stays with text fields; server changes are undone with ⌥⌘Z.
                Button("Undo Last Server Change") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.undo)
                }
                .keyboardShortcut("z", modifiers: [.command, .option])

                Button("Operation Log...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.operationLog)
                }

                Button("Activity Summary...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.activitySummary)
                }

                Button("Empty Server Trash...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.emptyTrash)
                }

                Divider()

                // Local panel: Terminal in the current folder; remote panel: ssh into the current remote folder.
                Button("Open Terminal") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.openTerminal)
                }
                .keyboardShortcut("t", modifiers: [.command, .option])

                Button("View in Editor") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.viewFile)
                }
                .keyboardShortcut(Self.functionKey(NSF3FunctionKey), modifiers: [])

                // A remote file is uploaded again each time the editor saves it.
                Button("Edit in Editor") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.editFile)
                }
                .keyboardShortcut(Self.functionKey(NSF4FunctionKey), modifiers: [])

                Button("Quick View") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.quickView)
                }
                .keyboardShortcut("y", modifiers: [.command])

                Button("AI Preview...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.aiPreview)
                }
                .keyboardShortcut(Self.functionKey(NSF3FunctionKey), modifiers: [.shift])

                Divider()

                Button("What Takes Space on the Server?...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.serverSpace)
                }

                Button("Duplicates and Junk...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.duplicates)
                }

                Button("What Happened Then? (Logs)...") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.logWindow)
                }

                Divider()

                Button("Show or Hide the Function Key Bar") {
                    NotificationCenter.default.post(name: .commanderAction, object: CommanderAction.toggleFunctionBar)
                }
            }
        }

        Settings {
            SettingsView()
        }
    }
}

extension StscpApp {
    static func functionKey(_ code: Int) -> KeyEquivalent {
        KeyEquivalent(Character(UnicodeScalar(UInt16(code))!))
    }
}

enum PanelSide: String, Hashable {
    case local
    case remote
}

enum CommanderAction {
    /// Transfers the active panel's selection to the other panel (upload or download).
    case copy
    /// Like `copy`, then removes the source once the copy is verified.
    case move
    case rename
    case delete
    case newFolder
    case refresh
    /// Opens Terminal in the active panel's folder: locally, or over SSH for the remote panel.
    case openTerminal
    /// Opens the selected file in the editor chosen in Settings (remote files via a temporary copy).
    case viewFile
    case siteManager
    case disconnect
    /// Asks Claude to plan a request in plain words; runs only what the user approves.
    case commandBar
    /// Turns a description of files into a `find` on the server (⌘⇧F); runs it once accepted.
    case smartSearch
    /// Summarizes, explains or compares the selected file with the model (⇧F3).
    case aiPreview
    /// Reverses the newest change on the server: restores deleted items from the server trash,
    /// renames back, removes a new (still empty) folder, restores permissions (⌥⌘Z).
    case undo
    /// Lists the logged changes on the server, newest first.
    case operationLog
    /// Permanently deletes the server trash (asks first).
    case emptyTrash
    /// Compares the local and the remote folder and synchronizes them after a preview (⌘⇧C).
    case compareFolders
    /// Opens the selected file in the editor; a remote file is uploaded again after every save (F4).
    case editFile
    /// Shows or hides the quick view panel for text, logs and images (⌘Y).
    case quickView
    /// Renames the selected items by a template or a regular expression, with a preview (⇧F2).
    case batchRename
    /// Changes the permissions (chmod) of the active panel's selection; server changes can be undone.
    case changePermissions
    /// Measures a server folder; the model explains it and proposes a cleanup plan.
    case serverSpace
    /// Finds identical files, empty folders and temporary files; the model proposes a plan.
    case duplicates
    /// Answers "what happened at that time?" from the server logs of a time window.
    case logWindow
    /// Summarizes this window's transfers and server changes with built-in tips; the model only on request.
    case activitySummary
    /// Versions of the selected server file kept before it was replaced, with a diff and Restore (⌘⇧V).
    case versions
    /// Copies the remote selection to another server, streamed through this Mac (⌘⇧X).
    case copyToServer
    /// Sends the local selection to several servers after a preview per server (⌘⇧U).
    case sendToServers
    /// All Commands: a searchable list of every command (⌘⇧P).
    case palette
    case toggleHidden
    case focusLocal
    case focusRemote
    /// Opens a commander in a new window tab (⌘T).
    case newTab
    case toggleFunctionBar
}

extension Notification.Name {
    static let focusCommanderPanel = Notification.Name("focusCommanderPanel")
    static let commanderAction = Notification.Name("commanderAction")
}
