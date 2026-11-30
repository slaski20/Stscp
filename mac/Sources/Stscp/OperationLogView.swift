// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// The operation log (port of the Operation Log dialog in `ui/window.rs`): changes on the server,
/// newest first, with Undo for the newest and a way to empty the server trash.
struct OperationLogView: View {
    @ObservedObject var model: RemotePanelModel
    let onClose: () -> Void

    @State private var confirmEmptyTrash = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Operation Log")
                .font(.title3.bold())

            if model.journal.entries.isEmpty {
                Text("No changes on the server yet. Deletes, renames, new folders and permission changes appear here, also those from ⌘K plans and search results. Deleted items go to ~/\(SSHSession.trashFolder) on the server.")
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                List(Array(model.journal.entries.reversed())) { entry in
                    VStack(alignment: .leading, spacing: 2) {
                        HStack {
                            Text(entry.title).bold()
                            Spacer()
                            Text(entry.date, style: .time).foregroundStyle(.secondary)
                        }
                        ForEach(Array(entry.details.prefix(5).enumerated()), id: \.offset) { _, line in
                            Text(line)
                                .font(.system(.caption, design: .monospaced))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        if entry.details.count > 5 {
                            Text("…and \(entry.details.count - 5) more")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 2)
                }
                .frame(minHeight: 220)
            }

            HStack {
                Button("Empty Server Trash…", role: .destructive) { confirmEmptyTrash = true }
                    .disabled(!model.isConnected)
                Spacer()
                if model.isUndoing { ProgressView().controlSize(.small) }
                Button("Close", action: onClose)
                    .keyboardShortcut(.cancelAction)
                Button("Undo Newest") { Task { await model.undoLast() } }
                    .disabled(!model.canUndo)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 560)
        .alert("Empty the server trash?", isPresented: $confirmEmptyTrash) {
            Button("Cancel", role: .cancel) {}
            Button("Empty Trash", role: .destructive) { Task { await model.emptyTrash() } }
        } message: {
            Text("Everything in ~/\(SSHSession.trashFolder) on this server is deleted for good, and deletes in the operation log can no longer be undone.")
        }
    }
}
