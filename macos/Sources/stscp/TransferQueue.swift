// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import CryptoKit
import Foundation

enum TransferDirection {
    case upload
    case download
}

enum TransferState: Equatable {
    case queued
    case running(progress: Double?)
    case completed
    case failed(String)
}

@MainActor
final class TransferTask: Identifiable, ObservableObject {
    let id = UUID()
    let direction: TransferDirection
    let name: String
    /// A move removes the source after the copy has been verified.
    let isMove: Bool
    @Published var state: TransferState = .queued
    /// A copy from the connected server to another one: the target's name.
    var relayTo: String?
    /// Shown after “Done”, e.g. “SHA-256 ✓” or “old version kept”.
    @Published var notes: [String] = []

    /// Done or failed.
    var isFinished: Bool {
        switch state {
        case .completed, .failed: return true
        case .queued, .running: return false
        }
    }

    func updateProgress(_ progress: Double) {
        guard case .running = state else { return }
        state = .running(progress: min(1, max(0, progress)))
    }

    init(direction: TransferDirection, name: String, isMove: Bool = false) {
        self.direction = direction
        self.name = name
        self.isMove = isMove
    }
}

/// Runs up to `maxConcurrent` uploads/downloads at once via `SSHSession`, polling file size on the side
/// (local stat for downloads, remote `stat` for uploads) to approximate progress, since the
/// underlying `scp`/`ssh` processes don't expose a machine-readable progress stream when piped.
@MainActor
final class TransferQueue: ObservableObject {
    @Published var tasks: [TransferTask] = []
    /// Finished transfers for the Activity Summary; kept after the list is cleared, in memory only.
    private(set) var history: [TransferRecord] = []
    /// How many finished transfers the Activity Summary remembers.
    static let historyLimit = 200

    /// Parallel transfers share the SSH master connection; the default stays well below
    /// sshd's usual `MaxSessions` (10) even with progress polling and panel listings.
    var maxConcurrent: Int {
        didSet { processNext() }
    }

    /// Save the old content of a server file before an upload replaces it (Settings).
    var keepVersions = true
    /// Compare SHA-256 sums of both copies after each file transfer (Settings).
    var verifyTransfers = true
    /// Told about every saved version (session, path, version), so the window can log it for Undo.
    var onOverwrite: ((SSHSession, String, String) -> Void)?

    private var pendingWork: [() async -> Void] = []
    private var runningCount = 0

    init(maxConcurrent: Int = TransferSettings.defaultParallelTransfers) {
        self.maxConcurrent = maxConcurrent
    }

    /// With `moveSource`, the local item goes to the Trash once the remote copy has the same size.
    /// Returns the task, so callers can follow it.
    @discardableResult
    func enqueueUpload(session: SSHSession, localURL: URL, remotePath: String, isDirectory: Bool,
                       moveSource: Bool = false, compress: Bool = false, exclude: [String] = [],
                       completion: @escaping () -> Void) -> TransferTask {
        let totalBytes = isDirectory ? nil : localFileSize(localURL)
        let task = TransferTask(direction: .upload, name: localURL.lastPathComponent, isMove: moveSource)
        tasks.append(task)
        let record = TransferRecord(direction: .upload, local: localURL.path, remote: remotePath, isDirectory: isDirectory,
                                    bytes: totalBytes, compressed: compress, isMove: moveSource)

        enqueue { [task] in
            let started = Date()
            task.state = .running(progress: totalBytes != nil ? 0 : nil)
            // The file about to be replaced is kept as a version, so the overwrite can be undone.
            if !isDirectory, self.keepVersions {
                do {
                    if let version = try await session.saveVersion(of: remotePath) {
                        task.notes.append("old version kept")
                        self.onOverwrite?(session, remotePath, version)
                    }
                } catch {
                    task.state = .failed("\(error.localizedDescription) Nothing was uploaded. "
                        + "(Settings > Keep versions of replaced server files)")
                    self.remember(record, task: task, started: started)
                    return
                }
            }

            let pollTask = totalBytes.map { total in
                Task { [weak task] in
                    while !Task.isCancelled {
                        do { try await Task.sleep(nanoseconds: 700_000_000) }
                        catch { return }
                        guard let task, total > 0 else { continue }
                        let current = await session.fileSize(at: remotePath) ?? 0
                        guard !Task.isCancelled else { return }
                        task.updateProgress(Double(current) / Double(total))
                    }
                }
            }

            do {
                try await session.upload(localPath: localURL.path, remotePath: remotePath, isDirectory: isDirectory,
                                         compress: compress, exclude: exclude)
            } catch {
                pollTask?.cancel()
                task.state = .failed(error.localizedDescription)
                self.remember(record, task: task, started: started)
                return
            }
            pollTask?.cancel()
            if !isDirectory, !(await self.verifyCopy(task, session: session, localURL: localURL, remotePath: remotePath)) {
                self.remember(record, task: task, started: started)
                completion()
                return
            }
            if moveSource {
                let verified: Bool
                if let totalBytes {
                    verified = await session.fileSize(at: remotePath) == totalBytes
                } else {
                    verified = true
                }
                await self.removeSource(of: task, verified: verified) {
                    try FileManager.default.trashItem(at: localURL, resultingItemURL: nil)
                }
            }
            self.finish(task)
            self.remember(record, task: task, started: started)
            completion()
        }
        return task
    }

    /// With `moveSource`, the remote item is deleted once the local copy has the same size.
    func enqueueDownload(session: SSHSession, remotePath: String, localURL: URL, remoteSize: Int64?, isDirectory: Bool,
                         moveSource: Bool = false, compress: Bool = false, exclude: [String] = [],
                         completion: @escaping () -> Void) {
        let totalBytes = isDirectory ? nil : remoteSize
        let task = TransferTask(direction: .download, name: localURL.lastPathComponent, isMove: moveSource)
        tasks.append(task)
        let record = TransferRecord(direction: .download, local: localURL.path, remote: remotePath, isDirectory: isDirectory,
                                    bytes: totalBytes, compressed: compress, isMove: moveSource)

        enqueue { [task] in
            let started = Date()
            task.state = .running(progress: totalBytes != nil ? 0 : nil)

            let pollTask = totalBytes.map { total in
                Task { [weak task] in
                    while !Task.isCancelled {
                        do { try await Task.sleep(nanoseconds: 500_000_000) }
                        catch { return }
                        guard let task, total > 0 else { continue }
                        let current = self.localFileSize(localURL) ?? 0
                        guard !Task.isCancelled else { return }
                        task.updateProgress(Double(current) / Double(total))
                    }
                }
            }

            do {
                try await session.download(remotePath: remotePath, localPath: localURL.path, isDirectory: isDirectory,
                                           compress: compress, exclude: exclude)
            } catch {
                pollTask?.cancel()
                task.state = .failed(error.localizedDescription)
                self.remember(record, task: task, started: started)
                return
            }
            pollTask?.cancel()
            if !isDirectory, !(await self.verifyCopy(task, session: session, localURL: localURL, remotePath: remotePath)) {
                self.remember(record, task: task, started: started)
                completion()
                return
            }
            if moveSource {
                let verified: Bool
                if isDirectory {
                    var isFolder: ObjCBool = false
                    verified = FileManager.default.fileExists(atPath: localURL.path, isDirectory: &isFolder) && isFolder.boolValue
                } else {
                    var expected = totalBytes
                    if expected == nil { expected = await session.fileSize(at: remotePath) }
                    verified = expected != nil && self.localFileSize(localURL) == expected
                }
                await self.removeSource(of: task, verified: verified) {
                    try await session.remove(remotePath, isDirectory: isDirectory)
                }
            }
            self.finish(task)
            self.remember(record, task: task, started: started)
            completion()
        }
    }

    /// Copies `sourcePath` from the `source` server into `targetFolder` on the `target` server (see
    /// `SSHSession.relay`); files are verified by SHA-256 on both servers when enabled.
    @discardableResult
    func enqueueRelay(source: SSHSession, target: SSHSession, targetName: String, sourcePath: String,
                      targetFolder: String, isDirectory: Bool, compress: Bool,
                      completion: @escaping (String?) -> Void = { _ in }) -> TransferTask {
        let task = TransferTask(direction: .upload, name: RemotePath.name(sourcePath))
        task.relayTo = targetName
        tasks.append(task)
        enqueue { [task] in
            task.state = .running(progress: nil)
            do {
                try await source.relay(sourcePath, to: target, folder: targetFolder, compress: compress)
            } catch {
                task.state = .failed(error.localizedDescription)
                completion(error.localizedDescription)
                return
            }
            if !isDirectory, self.verifyTransfers {
                let copy = RemotePath.join(targetFolder, RemotePath.name(sourcePath))
                do {
                    let a = try await source.sha256(of: sourcePath)
                    let b = try await target.sha256(of: copy)
                    if let a, let b {
                        if a == b { task.notes.append("SHA-256 ✓") } else { task.state = .failed(Self.mismatch) }
                    } else {
                        task.notes.append("not verified: no sha256sum on a server")
                    }
                } catch {
                    task.state = .failed("Copied, but the copy could not be verified: \(error.localizedDescription)")
                }
            }
            self.finish(task)
            if case .failed(let message) = task.state { completion(message) } else { completion(nil) }
        }
        return task
    }

    static let mismatch = "The SHA-256 sums differ: the copy is not identical to the original (the connection may have "
        + "corrupted it, or the file changed during the transfer). Transfer it again."

    /// SHA-256 of a local file, read in 1 MiB pieces off the main actor; lowercase hex.
    nonisolated static func localSHA256(_ url: URL) async throws -> String {
        try await Task.detached(priority: .utility) {
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            var hasher = SHA256()
            while let chunk = try handle.read(upToCount: 1 << 20), !chunk.isEmpty {
                hasher.update(data: chunk)
            }
            return hasher.finalize().map { String(format: "%02x", $0) }.joined()
        }.value
    }

    /// Runs the SHA-256 comparison when enabled; a mismatch fails the task. Returns whether the
    /// copy may be trusted (also when the server cannot compute sums).
    private func verifyCopy(_ task: TransferTask, session: SSHSession, localURL: URL, remotePath: String) async -> Bool {
        guard verifyTransfers else { return true }
        do {
            guard let remote = try await session.sha256(of: remotePath) else {
                task.notes.append("not verified: no sha256sum on the server")
                return true
            }
            let local = try await Self.localSHA256(localURL)
            if local == remote {
                task.notes.append("SHA-256 ✓")
                return true
            }
            task.state = .failed(Self.mismatch)
            return false
        } catch {
            task.state = .failed("Copied, but the copy could not be verified: \(error.localizedDescription)")
            return false
        }
    }

    /// Never removes a source whose copy could not be confirmed.
    private func removeSource(of task: TransferTask, verified: Bool, remove: () async throws -> Void) async {
        guard verified else {
            task.state = .failed("Copied, but the copy could not be verified. The source was kept.")
            return
        }
        do {
            try await remove()
        } catch {
            task.state = .failed("Copied, but the source could not be removed: \(Self.describe(error))")
        }
    }

    /// macOS privacy protection (TCC) reports blocked folder access as a plain permission error;
    /// say where to grant it, since nothing in the app can fix that by itself.
    static func describe(_ error: Error) -> String {
        if isPrivacyDenial(error) {
            return "Permission denied. macOS privacy protection is likely blocking stscp: allow it in System Settings → "
                + "Privacy & Security → Files and Folders (or Full Disk Access), then try again."
        }
        return error.localizedDescription
    }

    static func isPrivacyDenial(_ error: Error) -> Bool {
        var current: NSError? = error as NSError
        while let nsError = current {
            switch (nsError.domain, nsError.code) {
            case (NSCocoaErrorDomain, NSFileReadNoPermissionError),
                 (NSCocoaErrorDomain, NSFileWriteNoPermissionError),
                 (NSPOSIXErrorDomain, Int(EPERM)),
                 (NSOSStatusErrorDomain, -5000): // afpAccessDenied, what trashItem reports
                return true
            default:
                current = nsError.userInfo[NSUnderlyingErrorKey] as? NSError
            }
        }
        return false
    }

    /// Adds a finished transfer to the history with its time and outcome.
    private func remember(_ record: TransferRecord, task: TransferTask, started: Date) {
        var record = record
        record.seconds = Date().timeIntervalSince(started)
        if case .failed(let message) = task.state { record.error = message }
        history.append(record)
        if history.count > Self.historyLimit { history.removeFirst(history.count - Self.historyLimit) }
    }

    private func finish(_ task: TransferTask) {
        if case .failed = task.state { return }
        task.state = .completed
    }

    /// Removes done and failed transfers; queued and running ones stay. An empty queue hides the panel.
    func clearFinished() {
        tasks.removeAll {
            switch $0.state {
            case .completed, .failed: return true
            case .queued, .running: return false
            }
        }
    }

    private func localFileSize(_ url: URL) -> Int64? {
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.path) else { return nil }
        return (attributes[.size] as? NSNumber)?.int64Value
    }

    private func enqueue(_ work: @escaping () async -> Void) {
        pendingWork.append(work)
        processNext()
    }

    private func processNext() {
        while runningCount < max(1, maxConcurrent), !pendingWork.isEmpty {
            runningCount += 1
            let work = pendingWork.removeFirst()
            Task {
                await work()
                runningCount -= 1
                processNext()
            }
        }
    }
}
