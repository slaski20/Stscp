// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Follows the remote files open in the editor (F4; the Linux port does this in
/// `ui/window.rs`): every second it looks for saved changes, checks that the server copy did not
/// change meanwhile (or asks), and uploads through the transfer queue.
@MainActor
final class RemoteEditController: ObservableObject {
    final class Edit {
        var file: EditedFile
        let session: SSHSession
        /// The running upload and the content hash it carries.
        var upload: (task: TransferTask, hash: Data)?
        /// Checking the server or waiting for the user's answer.
        var busy = false
        /// The connection changed: no longer watched (the copy stays until the window closes).
        var stopped = false

        init(file: EditedFile, session: SSHSession) {
            self.file = file
            self.session = session
        }
    }

    /// A save that would replace a server file changed by someone else.
    struct Conflict: Identifiable {
        let id = UUID()
        let edit: Edit
        let hash: Data
        var name: String { (edit.file.remotePath as NSString).lastPathComponent }
        var path: String { edit.file.remotePath }
    }

    @Published var conflict: Conflict?

    private var edits: [Edit] = []
    private var polling: Task<Void, Never>?

    /// The remote panel's connected session, if any.
    var currentSession: @MainActor () -> SSHSession? = { nil }
    var queue: TransferQueue?
    /// Called after an upload finished (to refresh the remote panel).
    var onUploaded: @MainActor () -> Void = {}

    /// The copy of `path` already being edited over `session`, if any.
    func openCopy(of path: String, on session: SSHSession) -> URL? {
        edits.first { !$0.stopped && $0.session === session && $0.file.remotePath == path }?.file.local
    }

    /// Starts following a freshly downloaded copy.
    func add(_ file: EditedFile, session: SSHSession) {
        edits.append(Edit(file: file, session: session))
        guard polling == nil else { return }
        polling = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard let self else { return }
                self.poll()
                if self.edits.allSatisfy(\.stopped) {
                    self.polling = nil
                    return
                }
            }
        }
    }

    /// Deletes every copy (the window is closing).
    func removeAllCopies() {
        polling?.cancel()
        polling = nil
        for edit in edits { edit.file.removeCopy() }
        edits = []
    }

    private func poll() {
        let current = currentSession()
        for edit in edits where !edit.stopped {
            // Another connection may point at another server: stop uploading there.
            guard let current, edit.session === current else {
                edit.stopped = true
                continue
            }
            if let upload = edit.upload {
                switch upload.task.state {
                case .completed:
                    edit.upload = nil
                    edit.busy = true
                    Task {
                        let stamp = await edit.session.fileStamp(at: edit.file.remotePath)
                        edit.file.markSynced(upload.hash, remoteStamp: stamp)
                        edit.busy = false
                    }
                case .failed:
                    // The next save tries again; the transfer list shows why it failed.
                    edit.upload = nil
                default:
                    break
                }
                continue
            }
            guard !edit.busy, let hash = edit.file.savedChanges() else { continue }
            edit.busy = true
            Task {
                let now = await edit.session.fileStamp(at: edit.file.remotePath)
                if edit.file.changedOnServer(now) {
                    conflict = Conflict(edit: edit, hash: hash)
                } else {
                    startUpload(edit, hash: hash)
                }
            }
        }
    }

    /// The answer to `conflict`: upload anyway, stop editing, or wait for the next save.
    func answer(_ conflict: Conflict, upload: Bool, stop: Bool) {
        self.conflict = nil
        if upload {
            startUpload(conflict.edit, hash: conflict.hash)
        } else {
            conflict.edit.stopped = stop
            conflict.edit.busy = false
        }
    }

    private func startUpload(_ edit: Edit, hash: Data) {
        guard let queue, let current = currentSession(), edit.session === current else {
            edit.busy = false
            return
        }
        let onUploaded = onUploaded
        let task = queue.enqueueUpload(session: edit.session, localURL: edit.file.local,
                                       remotePath: edit.file.remotePath, isDirectory: false) {
            onUploaded()
        }
        edit.upload = (task, hash)
        edit.busy = false
    }
}
