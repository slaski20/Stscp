// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Darwin

enum SSHError: LocalizedError {
    case connectionFailed(String)
    case commandFailed(String)
    case notConnected

    var errorDescription: String? {
        switch self {
        case .connectionFailed(let message): return "Connection failed: \(message)"
        case .commandFailed(let message): return message
        case .notConnected: return "Not connected to a remote site."
        }
    }
}

struct RemoteEntry: Sendable {
    let name: String
    let isDirectory: Bool
    let isSymlink: Bool
    let size: Int64
    let modifiedRaw: String
    let permissions: String
}

/// Size and modification time (seconds since 1970) of a remote item.
struct RemoteStamp: Sendable, Equatable {
    let size: Int64
    let modified: Int64
}

/// A file or folder found by `listTree`, its path relative to the listed folder.
struct TreeEntry: Sendable, Equatable {
    let path: String
    let isDirectory: Bool
    let size: Int64
    /// Seconds since 1970.
    let modified: Int64
}

enum RemoteItemKind: Sendable, Equatable {
    case missing
    case file
    case directory
}

/// What happened to one item sent to the server trash.
enum TrashOutcome: Sendable, Equatable {
    /// Moved into the trash; the item now lives at this path.
    case trashed(String)
    /// The item was already inside the trash, so it was deleted for good.
    case removed
    case failed(String)
}

enum RestoreOutcome: Sendable, Equatable {
    case restored
    /// Something new already uses the original path; the trashed item stays where it is.
    case targetExists
    /// The item is no longer in the trash (the trash was emptied).
    case missing
    case failed(String)
}

struct ProcessResult: Sendable {
    let exitCode: Int32
    let stdout: String
    let stderr: String
}

/// Serialize pipe reads and drain the bytes available at child exit. Do not wait for EOF:
/// a background SSH master can inherit the pipe after its launching process exits.
private final class ProcessOutput: @unchecked Sendable {
    private let handle: FileHandle
    private let lock = NSLock()
    private var data = Data()

    init(_ handle: FileHandle) {
        self.handle = handle
        let flags = fcntl(handle.fileDescriptor, F_GETFL)
        _ = fcntl(handle.fileDescriptor, F_SETFL, flags | O_NONBLOCK)
    }

    func drain() {
        lock.lock()
        defer { lock.unlock() }
        var bytes = [UInt8](repeating: 0, count: 65_536)
        while true {
            let count = Darwin.read(handle.fileDescriptor, &bytes, bytes.count)
            if count > 0 {
                data.append(contentsOf: bytes.prefix(count))
            } else if count < 0 && errno == EINTR {
                continue
            } else {
                return
            }
        }
    }

    var text: String {
        lock.lock()
        defer { lock.unlock() }
        return String(decoding: data, as: UTF8.self)
    }
}

/// One side of a two-process pipeline (`producer | consumer`).
struct PipelineStage: Sendable, Equatable {
    let executable: String
    let arguments: [String]
}

/// Resumes once both pipeline processes have exited, whatever order they finish in.
private final class PipelineCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var results: [ProcessResult?] = [nil, nil]
    private var continuation: CheckedContinuation<(ProcessResult, ProcessResult), Error>?

    init(_ continuation: CheckedContinuation<(ProcessResult, ProcessResult), Error>) {
        self.continuation = continuation
    }

    func finish(_ index: Int, _ result: ProcessResult) {
        lock.lock()
        results[index] = result
        guard let first = results[0], let second = results[1], let continuation else {
            lock.unlock()
            return
        }
        self.continuation = nil
        lock.unlock()
        continuation.resume(returning: (first, second))
    }
}

enum ProcessRunner {
    /// Runs `producer | consumer` without a shell, so no argument is ever re-parsed, and reports
    /// both exit statuses (a shell pipeline would hide the producer's failure).
    /// `consumerEnvironment` replaces `environment` for the consumer: a server-to-server copy runs
    /// two ssh clients, and one server's password must never reach the other one.
    static func runPipeline(_ producer: PipelineStage, into consumer: PipelineStage,
                            environment: [String: String] = [:],
                            consumerEnvironment: [String: String]? = nil) async throws -> (ProcessResult, ProcessResult) {
        try await withCheckedThrowingContinuation { continuation in
            let collector = PipelineCollector(continuation)
            let first = Process()
            let second = Process()
            let environments = [environment, consumerEnvironment ?? environment]
            for (index, (process, stage)) in [(first, producer), (second, consumer)].enumerated() {
                process.executableURL = URL(fileURLWithPath: stage.executable)
                process.arguments = stage.arguments
                let extra = environments[index]
                if !extra.isEmpty {
                    process.environment = ProcessInfo.processInfo.environment.merging(extra) { $1 }
                }
            }
            let link = Pipe()
            let firstErr = Pipe()
            let secondOut = Pipe()
            let secondErr = Pipe()
            first.standardInput = FileHandle.nullDevice
            first.standardOutput = link
            first.standardError = firstErr
            second.standardInput = link
            second.standardOutput = secondOut
            second.standardError = secondErr

            let outputs = [ProcessOutput(firstErr.fileHandleForReading),
                           ProcessOutput(secondOut.fileHandleForReading),
                           ProcessOutput(secondErr.fileHandleForReading)]
            let handles = [firstErr, secondOut, secondErr].map(\.fileHandleForReading)
            for (handle, output) in zip(handles, outputs) {
                handle.readabilityHandler = { _ in output.drain() }
            }
            first.terminationHandler = { finished in
                firstErr.fileHandleForReading.readabilityHandler = nil
                outputs[0].drain()
                collector.finish(0, ProcessResult(exitCode: finished.terminationStatus, stdout: "", stderr: outputs[0].text))
            }
            second.terminationHandler = { finished in
                secondOut.fileHandleForReading.readabilityHandler = nil
                secondErr.fileHandleForReading.readabilityHandler = nil
                outputs[1].drain()
                outputs[2].drain()
                collector.finish(1, ProcessResult(exitCode: finished.terminationStatus,
                                                  stdout: outputs[1].text, stderr: outputs[2].text))
            }

            do {
                try second.run()
            } catch {
                handles.forEach { $0.readabilityHandler = nil }
                continuation.resume(throwing: error)
                return
            }
            do {
                try first.run()
            } catch {
                // The consumer is already waiting for input: end it instead of leaving it blocked.
                firstErr.fileHandleForReading.readabilityHandler = nil
                try? link.fileHandleForWriting.close()
                second.terminate()
                collector.finish(0, ProcessResult(exitCode: 127, stdout: "", stderr: error.localizedDescription))
            }
        }
    }

    static func run(executable: String, arguments: [String], environment: [String: String] = [:]) async throws -> ProcessResult {
        try await withCheckedThrowingContinuation { continuation in
            let process = Process()
            process.executableURL = URL(fileURLWithPath: executable)
            process.arguments = arguments
            if !environment.isEmpty {
                process.environment = ProcessInfo.processInfo.environment.merging(environment) { $1 }
            }
            let stdoutPipe = Pipe()
            let stderrPipe = Pipe()
            process.standardOutput = stdoutPipe
            process.standardError = stderrPipe
            process.standardInput = FileHandle.nullDevice

            let stdout = ProcessOutput(stdoutPipe.fileHandleForReading)
            let stderr = ProcessOutput(stderrPipe.fileHandleForReading)
            stdoutPipe.fileHandleForReading.readabilityHandler = { _ in stdout.drain() }
            stderrPipe.fileHandleForReading.readabilityHandler = { _ in stderr.drain() }

            process.terminationHandler = { finished in
                stdoutPipe.fileHandleForReading.readabilityHandler = nil
                stderrPipe.fileHandleForReading.readabilityHandler = nil
                stdout.drain()
                stderr.drain()
                continuation.resume(returning: ProcessResult(
                    exitCode: finished.terminationStatus,
                    stdout: stdout.text,
                    stderr: stderr.text
                ))
            }

            do {
                try process.run()
            } catch {
                stdoutPipe.fileHandleForReading.readabilityHandler = nil
                stderrPipe.fileHandleForReading.readabilityHandler = nil
                continuation.resume(throwing: error)
            }
        }
    }
}

/// Talks SFTP by shelling out to the system OpenSSH client (ssh/scp), reusing a single
/// authenticated connection via ControlMaster so every subsequent call avoids re-authenticating.
actor SSHSession {
    private(set) var profile: SiteProfile?
    private var controlPath: String?
    private var connectionAttempt: UUID?
    /// Held only in memory for this connection; never written to disk or passed as an argument.
    private var password: String?
    private let run: @Sendable (String, [String], [String: String]) async throws -> ProcessResult
    /// (producer, its environment, consumer, its environment)
    private let runPipeline: @Sendable (PipelineStage, [String: String], PipelineStage, [String: String]) async throws
        -> (ProcessResult, ProcessResult)

    init() {
        self.run = { try await ProcessRunner.run(executable: $0, arguments: $1, environment: $2) }
        self.runPipeline = { try await ProcessRunner.runPipeline($0, into: $2, environment: $1, consumerEnvironment: $3) }
    }

    /// Test seam that ignores the process environment. Pipelines run their two stages
    /// through `run` one after the other, so tests see (and can answer) both commands.
    init(run: @escaping @Sendable (String, [String]) async throws -> ProcessResult) {
        self.init(runWithEnvironment: { executable, arguments, _ in try await run(executable, arguments) })
    }

    /// Test seam that also receives the extra environment (used for password authentication).
    init(runWithEnvironment: @escaping @Sendable (String, [String], [String: String]) async throws -> ProcessResult) {
        self.run = runWithEnvironment
        self.runPipeline = { producer, producerEnvironment, consumer, consumerEnvironment in
            (try await runWithEnvironment(producer.executable, producer.arguments, producerEnvironment),
             try await runWithEnvironment(consumer.executable, consumer.arguments, consumerEnvironment))
        }
    }

    var isConnected: Bool { profile != nil }

    /// `password` is used only when the profile selects password authentication.
    func connect(_ profile: SiteProfile, password: String? = nil) async throws {
        guard profile.isValid else {
            throw SSHError.connectionFailed("Enter a valid host, username, and port (1–65535).")
        }
        let password = profile.authMethod == .password ? password : nil
        if profile.authMethod == .password, password?.isEmpty ?? true {
            throw SSHError.connectionFailed("Enter the password for \(profile.subtitle).")
        }
        let attempt = UUID()
        connectionAttempt = attempt
        // A fresh, short socket path prevents edited sites and separate windows from
        // reusing another connection's credentials or terminating each other's master.
        let path = "/tmp/stscp-\(UUID().uuidString).sock"

        let args = commonControlArgs(for: profile, controlPath: path, password: password)
            + ["-p", String(profile.port), "-f", "-N", "-M", "-o", "ConnectTimeout=15", destination(for: profile)]

        let result = try await run("/usr/bin/ssh", args, try Self.authEnvironment(password: password))
        guard result.exitCode == 0 else {
            let message = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
            throw SSHError.connectionFailed(message.isEmpty ? "Unable to establish SSH connection." : message)
        }

        guard connectionAttempt == attempt else {
            let exitArgs = sshOptionArgs(for: profile, controlPath: path, password: password)
                + ["-O", "exit", destination(for: profile)]
            _ = try? await run("/usr/bin/ssh", exitArgs, [:])
            throw CancellationError()
        }
        self.profile = profile
        self.controlPath = path
        self.password = password
    }

    func disconnect() async {
        connectionAttempt = nil
        let profile = self.profile
        let controlPath = self.controlPath
        let password = self.password
        self.profile = nil
        self.controlPath = nil
        self.password = nil
        guard let profile, let controlPath else { return }
        let args = sshOptionArgs(for: profile, controlPath: controlPath, password: password)
            + ["-O", "exit", destination(for: profile)]
        _ = try? await run("/usr/bin/ssh", args, [:])
    }

    func remoteHomeDirectory() async throws -> String {
        let result = try await runRemoteRaw("printf '%s\\n' \"$HOME\"")
        let home = result.stdout.trimmingCharacters(in: .newlines)
        guard result.exitCode == 0, home.hasPrefix("/") else {
            throw SSHError.commandFailed("Cannot determine the remote home directory.")
        }
        return home
    }

    func listDirectory(_ path: String) async throws -> [RemoteEntry] {
        let result = try await runRemote(["/usr/bin/env", "LC_ALL=C", "TIME_STYLE=locale", "/bin/ls", "-lan", "--", path])
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Cannot list \(path)." : result.stderr)
        }
        return Self.parseListing(result.stdout)
    }

    func makeDirectory(_ path: String) async throws {
        try await runChecked(["/bin/mkdir", "-p", "--", path], failureMessage: "Cannot create folder.")
    }

    func remove(_ path: String, isDirectory: Bool) async throws {
        let args = isDirectory ? ["/bin/rm", "-rf", "--", path] : ["/bin/rm", "-f", "--", path]
        try await runChecked(args, failureMessage: "Cannot delete \(path).")
    }

    /// Moves items into the server trash (`~/.stscp-trash/<batch>/<n>/<name>`) with `mv`, so a
    /// delete can be undone. Items already inside the trash are removed for good. Paths travel as
    /// positional arguments to `/bin/sh`, never as shell text; one outcome per path, in order.
    func moveToTrash(_ paths: [String]) async throws -> [TrashOutcome] {
        guard !paths.isEmpty else { return [] }
        let result = try await runRemote(["/bin/sh", "-c", Self.trashScript, "sh", Self.trashBatchName()] + paths)
        let lines = result.stdout.split(separator: "\n").map(String.init)
        guard result.exitCode == 0, lines.count == paths.count else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Cannot move the items to the server trash." : result.stderr)
        }
        let reason = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
        return zip(lines, paths).map { line, path -> TrashOutcome in
            if line.hasPrefix("t/") {
                return .trashed(RemotePath.join(String(line.dropFirst()), (path as NSString).lastPathComponent))
            }
            if line == "r" { return .removed }
            return .failed(reason.isEmpty ? "Cannot move \(path) to the server trash."
                                          : "Cannot move \(path) to the server trash: \(reason)")
        }
    }

    /// Moves trashed items back (`trashed → original`), never over an item that exists again,
    /// and removes the emptied batch folders. One outcome per pair, in order.
    func restoreFromTrash(_ items: [(trashed: String, original: String)]) async throws -> [RestoreOutcome] {
        guard !items.isEmpty else { return [] }
        let result = try await runRemote(["/bin/sh", "-c", Self.restoreScript, "sh"]
            + items.flatMap { [$0.trashed, $0.original] })
        let lines = result.stdout.split(separator: "\n")
        guard result.exitCode == 0, lines.count == items.count else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Cannot restore the items from the server trash." : result.stderr)
        }
        let reason = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
        return lines.map { line -> RestoreOutcome in
            switch line {
            case "o": return .restored
            case "e": return .targetExists
            case "m": return .missing
            default: return .failed(reason)
            }
        }
    }

    /// Permanently deletes everything in the server trash.
    func emptyTrash() async throws {
        let script = "case $HOME in /?*) ;; *) echo 'The remote home folder is unknown.' >&2; exit 3;; esac; "
            + "rm -rf -- \"$HOME/.stscp-trash\""
        try await runChecked(["/bin/sh", "-c", script, "sh"], failureMessage: "Cannot empty the server trash.")
    }

    /// Removes a folder only when it is empty (undo of New Folder).
    func removeEmptyDirectory(_ path: String) async throws {
        try await runChecked(["/bin/rmdir", "--", path], failureMessage: "Cannot remove \(path); it is no longer empty.")
    }

    /// The server trash, relative to the remote home folder.
    static let trashFolder = ".stscp-trash"

    /// `$1` is the batch folder name, the rest are the paths. Prints `t<folder>` (moved into that
    /// folder), `r` (was inside the trash, deleted) or `f` (failed) per path.
    static let trashScript = #"""
        h=${HOME%/}; case $h in /?*) ;; *) echo 'The remote home folder is unknown.' >&2; exit 3;; esac
        t="$h/.stscp-trash"; b="$t/$1"; shift; umask 077; i=0
        for p do
          i=$((i+1))
          case $p in "$t"|"$t"/*) if rm -rf -- "$p"; then echo r; else echo f; fi; continue;; esac
          if [ ! -e "$p" ] && [ ! -L "$p" ]; then printf 'No such item: %s\n' "$p" >&2; echo f; continue; fi
          if mkdir -p -- "$b/$i" && mv -- "$p" "$b/$i/"; then printf 't%s\n' "$b/$i"; else echo f; fi
        done
        """#

    /// Pairs of `trashed original`. Prints `o` (restored), `e` (original exists), `m` (gone from the
    /// trash) or `f` (failed) per pair; emptied batch folders are removed.
    static let restoreScript = #"""
        while [ $# -gt 1 ]; do
          s=$1; d=$2; shift 2
          if [ -e "$d" ] || [ -L "$d" ]; then echo e
          elif [ ! -e "$s" ] && [ ! -L "$s" ]; then echo m
          elif mv -- "$s" "$d"; then echo o; rmdir -- "${s%/*}" "${s%/*/*}" 2>/dev/null
          else echo f; fi
        done
        exit 0
        """#

    /// A sortable, unique folder name per delete, e.g. `20261124-153012-1a2b3c4d`.
    static func trashBatchName(now: Date = Date()) -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "yyyyMMdd-HHmmss"
        let random = UUID().uuidString.replacingOccurrences(of: "-", with: "").prefix(8).lowercased()
        return "\(formatter.string(from: now))-\(random)"
    }

    /// `mv` would silently overwrite an existing file or move the item *into* an existing folder,
    /// so refuse when the target already exists (except case-only renames on case-insensitive hosts).
    func rename(from: String, to: String) async throws {
        if from.lowercased() != to.lowercased(), try await itemKinds([to]).first != .missing {
            throw SSHError.commandFailed("An item named \((to as NSString).lastPathComponent) already exists.")
        }
        try await runChecked(["/bin/mv", "--", from, to], failureMessage: "Cannot rename \(from).")
    }

    /// Renames many items (`from → to` pairs) in as few round trips as possible, in order.
    /// Never replaces an existing item; a case-only rename on a case-insensitive server is
    /// allowed, since the target is the item itself. One result per pair: `nil` when renamed,
    /// otherwise the reason.
    func renameMany(_ pairs: [(from: String, to: String)]) async throws -> [String?] {
        var results: [String?] = []
        var start = 0
        while start < pairs.count {
            let chunk = pairs[start..<min(start + 200, pairs.count)]
            start += chunk.count
            let result = try await runRemote(["/bin/sh", "-c", Self.renameScript, "sh"] + chunk.flatMap { [$0.from, $0.to] })
            let lines = result.stdout.split(separator: "\n")
            guard result.exitCode == 0, lines.count == chunk.count else {
                throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    ? "Cannot rename the items." : result.stderr)
            }
            let reason = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
            results += lines.map { line -> String? in
                switch line {
                case "o": return nil
                case "e": return "An item with the new name already exists."
                case "m": return "The item no longer exists."
                default: return reason.isEmpty ? "Cannot rename the item." : reason
                }
            }
        }
        return results
    }

    /// Sets permissions with `chmod` (`path → mode` pairs, see `FilePermissions.chmodScript`),
    /// in as few round trips as possible. One result per pair: `nil` when changed, otherwise the reason.
    func changeModes(_ changes: [(path: String, mode: Int)]) async throws -> [String?] {
        var results: [String?] = []
        var start = 0
        while start < changes.count {
            let chunk = changes[start..<min(start + 200, changes.count)]
            start += chunk.count
            let arguments = chunk.flatMap { [FilePermissions.chmodArgument($0.mode), $0.path] }
            let result = try await runRemote(["/bin/sh", "-c", FilePermissions.chmodScript, "sh"] + arguments)
            let lines = result.stdout.split(separator: "\n")
            guard result.exitCode == 0, lines.count == chunk.count else {
                throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    ? "Cannot change the permissions." : result.stderr)
            }
            let reason = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
            results += lines.map { line -> String? in
                switch line {
                case "o": return nil
                case "m": return "The item no longer exists."
                default: return reason.isEmpty ? "Cannot change the permissions." : reason
                }
            }
        }
        return results
    }

    /// Size and modification time (seconds since 1970) of a remote item, GNU or BSD `stat`.
    func fileStamp(at path: String) async -> RemoteStamp? {
        let script = "stat -c '%s %Y' -- \"$1\" 2>/dev/null || stat -f '%z %m' -- \"$1\""
        guard let result = try? await runRemote(["/bin/sh", "-c", script, "sh", path]), result.exitCode == 0 else {
            return nil
        }
        let words = result.stdout.split(whereSeparator: \.isWhitespace)
        guard words.count >= 2, let size = Int64(words[0]), let modified = Int64(words[1]) else { return nil }
        return RemoteStamp(size: size, modified: modified)
    }

    private func failure(_ result: ProcessResult, _ fallback: String) -> SSHError {
        let detail = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
        return SSHError.commandFailed(detail.isEmpty ? fallback : detail)
    }

    /// Measures `path` for "What takes space?" (see `DiskUsage.script`). Read-only.
    func diskUsage(_ path: String) async throws -> DiskUsage.Usage {
        let result = try await runRemote(["/bin/sh", "-c", DiskUsage.script, "sh", path])
        guard result.exitCode == 0 else { throw failure(result, "Cannot measure \(path).") }
        return DiskUsage.parse(result.stdout, folder: path)
    }

    /// Lists files, empty folders and temporary files below `path`, then hashes the files that
    /// share a size (see `Duplicates`). Read-only.
    func scanDuplicates(_ path: String) async throws -> Duplicates.Scan {
        let result = try await runRemote(["/bin/sh", "-c", Duplicates.scanScript, "sh", path])
        guard result.exitCode == 0 else { throw failure(result, "Cannot list \(path).") }
        let listing = Duplicates.parseListing(result.stdout)
        let hashed = Duplicates.toHash(listing)
        var hashes: [String?] = []
        for start in stride(from: 0, to: hashed.count, by: 200) {
            let chunk = hashed[start..<min(start + 200, hashed.count)]
            let result = try await runRemote(["/bin/sh", "-c", Duplicates.hashScript, "sh", path] + chunk.map(\.path))
            let answers = Duplicates.parseHashes(result.stdout)
            guard result.exitCode == 0, answers.count == chunk.count else {
                throw failure(result, "Cannot compute SHA-256 sums on the server.")
            }
            hashes += answers
        }
        return Duplicates.build(folder: path, listing: listing, hashed: hashed, hashes: hashes)
    }

    /// Lines of `files` containing one of `prefixes` (fixed strings, `grep -F`), at most
    /// `perFile` bytes each. Read-only; every value travels as a positional argument.
    func logLines(_ files: [String], prefixes: [String], perFile: Int) async throws -> [LogWindow.Fragment] {
        let result = try await runRemote(["/bin/sh", "-c", LogWindow.script, "sh", prefixes.joined(separator: "\n"),
                                          String(perFile)] + files)
        guard result.exitCode == 0 else { throw failure(result, "Cannot read the log files.") }
        return LogWindow.parseFragments(result.stdout, limit: perFile)
    }

    /// Every file and folder below `path` (links and special files are left out), with sizes and
    /// modification times, for comparing folders. `exclude` names (globs) are skipped with
    /// everything inside them. Read-only: `find` with GNU `-printf`, or BSD `stat` where that is
    /// missing; arguments travel as positional parameters. Returns at most `limit` entries and
    /// whether there were more.
    func listTree(_ path: String, exclude: [String], limit: Int) async throws -> ([TreeEntry], Bool) {
        var prune: [String] = []
        if !exclude.isEmpty {
            prune.append("(")
            for (index, name) in exclude.enumerated() {
                if index > 0 { prune.append("-o") }
                prune += ["-name", name]
            }
            prune += [")", "-prune", "-o"]
        }
        let result = try await runRemote(["/bin/sh", "-c", Self.treeScript, "sh", path] + prune)
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Cannot list \(path)." : result.stderr)
        }
        return Self.parseTree(result.stdout, limit: limit)
    }

    /// Pairs of `from to`. Prints `o` (renamed), `e` (the new name is taken by another item), `m`
    /// (the item is gone) or `f` (failed) per pair. `-ef` lets a case-only rename through on
    /// case-insensitive disks, where the "existing" target is the item itself.
    static let renameScript = #"""
        while [ $# -gt 1 ]; do
          s=$1; d=$2; shift 2
          if { [ -e "$d" ] || [ -L "$d" ]; } && ! { [ ! -L "$d" ] && [ "$s" -ef "$d" ]; }; then echo e
          elif [ ! -e "$s" ] && [ ! -L "$s" ]; then echo m
          elif mv -- "$s" "$d"; then echo o
          else echo f; fi
        done
        exit 0
        """#

    /// `$1` is the folder, the rest a `find` prune expression. Prints `<type> <size> <mtime> <path>`
    /// records separated by NUL bytes, paths relative to the folder; `d` marks folders.
    static let treeScript = #"""
        cd -- "$1" || exit 2; shift
        if find . -maxdepth 0 -printf '' >/dev/null 2>&1; then
          find . -mindepth 1 "$@" \( -type f -o -type d \) -printf '%y %s %T@ %P\0' 2>/dev/null
        else
          find . -mindepth 1 "$@" \( -type f -o -type d \) -exec stat -f '%Sp %z %m %N' {} + 2>/dev/null | tr '\n' '\0'
        fi
        exit 0
        """#

    /// Reads `listTree` output: GNU (`d 4096 1700000000.5 dir/file`) and BSD
    /// (`drwxr-xr-x 4096 1700000000 ./dir/file`) records alike.
    static func parseTree(_ output: String, limit: Int) -> ([TreeEntry], Bool) {
        var entries: [TreeEntry] = []
        for record in output.split(separator: "\0", omittingEmptySubsequences: true) {
            let parts = record.split(separator: " ", maxSplits: 3, omittingEmptySubsequences: false)
            guard parts.count == 4, let size = Int64(parts[1]),
                  let modified = Int64(parts[2].split(separator: ".", omittingEmptySubsequences: false).first ?? "") else { continue }
            var path = String(parts[3])
            if path.hasPrefix("./") { path.removeFirst(2) }
            guard !path.isEmpty else { continue }
            if entries.count == limit { return (entries, true) }
            entries.append(TreeEntry(path: path, isDirectory: parts[0].hasPrefix("d"), size: size, modified: modified))
        }
        return (entries, false)
    }

    /// Checks many paths in one round trip. Paths travel as positional arguments to `/bin/sh`,
    /// so the check also works when the login shell is not POSIX (csh, fish). Links to folders
    /// report `.directory`; dangling links report `.file`.
    func itemKinds(_ paths: [String]) async throws -> [RemoteItemKind] {
        guard !paths.isEmpty else { return [] }
        let script = #"for p do if [ -d "$p" ]; then echo d; elif [ -e "$p" ] || [ -L "$p" ]; then echo f; else echo n; fi; done"#
        let result = try await runRemote(["/bin/sh", "-c", script, "sh"] + paths)
        let lines = result.stdout.split(separator: "\n")
        guard result.exitCode == 0, lines.count == paths.count else {
            throw SSHError.commandFailed("Cannot check whether the target items already exist.")
        }
        return lines.map { line in
            switch line {
            case "d": return .directory
            case "f": return .file
            default: return .missing
            }
        }
    }

    /// A read-only search for the command bar. The expression travels as positional arguments
    /// to `/bin/sh` (so nothing in it is ever parsed by a shell) and matches are printed with
    /// `ls -ldn`, so `parseListing` reads them; names come back as full paths. Returns at most
    /// `limit` entries and whether more matched.
    func find(_ query: FindQuery, limit: Int) async throws -> ([RemoteEntry], Bool) {
        let script = "[ -d \"$1\" ] || { printf 'No such folder: %s\\n' \"$1\" >&2; exit 2; }; "
            + "LC_ALL=C TIME_STYLE=locale; export LC_ALL TIME_STYLE; find \"$@\" 2>/dev/null | head -n \(limit + 1)"
        let result = try await runRemote(["/bin/sh", "-c", script, "sh"] + query.expression)
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Cannot search \(query.path)." : result.stderr)
        }
        let entries = Self.parseListing(result.stdout)
        return (Array(entries.prefix(limit)), entries.count > limit)
    }

    /// Reads at most `maxBytes` of a regular file, from its start or (`fromEnd`) its end, and
    /// returns them with the file's full size. Read-only (`wc`, `head`, `tail`); the path and
    /// the count travel as positional arguments, never as shell text.
    func readSample(_ path: String, maxBytes: Int, fromEnd: Bool) async throws -> (text: String, size: Int64) {
        let script = "[ -f \"$1\" ] || { printf 'Not a regular file: %s\\n' \"$1\" >&2; exit 2; }; "
            + "wc -c < \"$1\" || exit 2; "
            + "if [ \"$2\" = end ]; then tail -c \"$3\" -- \"$1\"; else head -c \"$3\" -- \"$1\"; fi"
        let result = try await runRemote(["/bin/sh", "-c", script, "sh", path, fromEnd ? "end" : "start", String(maxBytes)])
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Cannot read \(path)." : result.stderr)
        }
        let output = result.stdout
        let newline = output.firstIndex(of: "\n") ?? output.endIndex
        guard let size = Int64(output[..<newline].trimmingCharacters(in: .whitespaces)) else {
            throw SSHError.commandFailed("Cannot read the size of \(path).")
        }
        let text = newline < output.endIndex ? String(output[output.index(after: newline)...]) : ""
        return (text, size)
    }

    /// Tries GNU coreutils `stat` syntax first, then falls back to BSD `stat` (macOS remote hosts).
    func fileSize(at path: String) async -> Int64? {
        if let result = try? await runRemote(["/usr/bin/stat", "-c", "%s", "--", path]),
           result.exitCode == 0,
           let size = Int64(result.stdout.trimmingCharacters(in: .whitespacesAndNewlines)) {
            return size
        }
        if let result = try? await runRemote(["/usr/bin/stat", "-f", "%z", "--", path]),
           result.exitCode == 0,
           let size = Int64(result.stdout.trimmingCharacters(in: .whitespacesAndNewlines)) {
            return size
        }
        return nil
    }

    // MARK: - Versions and checksums

    /// Copies the file at `path` into its versions folder in the server trash before it is
    /// replaced (see `FileVersions`), keeping the newest `FileVersions.kept`. Returns the saved
    /// version, or `nil` when there was no regular file to keep (a new upload).
    func saveVersion(of path: String) async throws -> String? {
        let result = try await runRemote(["/bin/sh", "-c", FileVersions.saveScript, "sh", path,
                                          Self.trashBatchName(), String(FileVersions.kept)])
        guard result.exitCode == 0 else { throw failure(result, "Cannot keep the previous version of \(path).") }
        return FileVersions.parseSaved(result.stdout)
    }

    /// The saved versions of `path`, newest first. Read-only.
    func listVersions(of path: String) async throws -> [FileVersions.Version] {
        let result = try await runRemote(["/bin/sh", "-c", FileVersions.listScript, "sh", path])
        guard result.exitCode == 0 else { throw failure(result, "Cannot list the versions of \(path).") }
        return FileVersions.parseList(result.stdout)
    }

    /// Puts a saved version back at `path`. The current content is saved as a version first;
    /// that one is returned, so the restore can be undone.
    @discardableResult
    func restoreVersion(_ version: String, to path: String) async throws -> String? {
        let result = try await runRemote(["/bin/sh", "-c", FileVersions.restoreScript, "sh", version, path,
                                          Self.trashBatchName(), String(FileVersions.kept)])
        guard result.exitCode == 0 else {
            throw failure(result, "Cannot restore \((path as NSString).lastPathComponent).")
        }
        return FileVersions.parseSaved(result.stdout)
    }

    /// SHA-256 of a remote file (`sha256sum`, `shasum` or `sha256`), lowercase hex; `nil` when
    /// the server has none of them. Read-only.
    func sha256(of path: String) async throws -> String? {
        let script = #"""
            if command -v sha256sum >/dev/null 2>&1; then r=$(sha256sum -- "$1")
            elif command -v shasum >/dev/null 2>&1; then r=$(shasum -a 256 -- "$1")
            elif command -v sha256 >/dev/null 2>&1; then r=$(sha256 -q -- "$1")
            else exit 9; fi || exit 1
            r=${r#\\}; printf '%.64s\n' "$r"
            """#
        let result = try await runRemote(["/bin/sh", "-c", script, "sh", path])
        switch result.exitCode {
        case 0:
            let hash = result.stdout.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard hash.count == 64, hash.allSatisfy(\.isHexDigit) else {
                throw SSHError.commandFailed("Cannot read the SHA-256 sum of \(path).")
            }
            return hash
        case 9:
            return nil
        default:
            throw failure(result, "Cannot compute the SHA-256 sum of \(path).")
        }
    }

    /// An `ssh` running `remoteArgs` on this server, with the environment it needs. Used by
    /// `relay` for the target side, so each ssh gets only its own server's credentials.
    func remoteStage(_ remoteArgs: [String]) throws -> (stage: PipelineStage, environment: [String: String]) {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        let stage = PipelineStage(executable: "/usr/bin/ssh",
                                  arguments: sshOptionArgs(for: profile, controlPath: controlPath, password: password)
                                      + [destination(for: profile)] + remoteArgs.map(Self.shellEscape))
        return (stage, try Self.authEnvironment(password: password))
    }

    /// Copies a file or folder from this server into `targetFolder` on another connected server,
    /// as one `tar` stream from one ssh client into the other: nothing is stored on this Mac, and
    /// each ssh gets only its own server's credentials. Ownership is not restored. Both servers
    /// need `tar`. The caller makes sure the target name is free.
    func relay(_ sourcePath: String, to target: SSHSession, folder targetFolder: String, compress: Bool) async throws {
        let gzip = compress ? ["-z"] : []
        let source = try remoteStage(["tar", "-c"] + gzip
            + ["-f", "-", "-C", RemotePath.parent(of: sourcePath), "./" + (sourcePath as NSString).lastPathComponent])
        let destination = try await target.remoteStage(["tar", "-x", "-o"] + gzip + ["-f", "-", "-C", targetFolder])
        let (produced, consumed) = try await runPipeline(source.stage, source.environment,
                                                         destination.stage, destination.environment)
        if produced.exitCode == 127 || consumed.exitCode == 127 {
            throw SSHError.commandFailed("Copying between servers needs tar on both servers, and one of them has none.")
        }
        if produced.exitCode != 0 {
            throw failure(produced, "Cannot read \(sourcePath) on \(profile?.host ?? "the server").")
        }
        if consumed.exitCode != 0 {
            let host = await target.profile?.host ?? "the other server"
            throw failure(consumed, "Cannot write into \(targetFolder) on \(host).")
        }
    }

    /// For folders the parent is the scp target: `scp -r dir host:/x/dir` nests into `/x/dir/dir`
    /// when `/x/dir` already exists, whereas `scp -r dir host:/x` creates or merges `/x/dir`.
    ///
    /// Folders go as one `tar` stream instead (see `transferFolderWithTar`), unless the server has no `tar`.
    /// `exclude` (folders only) lists names or glob patterns skipped anywhere inside the folder; it
    /// needs the `tar` stream, so a server without `tar` fails instead of copying everything.
    func upload(localPath: String, remotePath: String, isDirectory: Bool = false, compress: Bool = false,
                exclude: [String] = []) async throws {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        if isDirectory, try await transferFolderWithTar(.upload, localPath: localPath, remotePath: remotePath,
                                                        compress: compress, exclude: exclude) {
            return
        }
        if isDirectory, !exclude.isEmpty { throw Self.noTarForExclusions }
        let target = isDirectory ? RemotePath.parent(of: remotePath) : remotePath
        let args = scpOptionArgs(for: profile, controlPath: controlPath, password: password)
            + [localPath, "\(scpHost(for: profile)):\(target)"]
        let result = try await run("/usr/bin/scp", args, try Self.authEnvironment(password: password))
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Upload failed." : result.stderr)
        }
    }

    /// See `upload` for `exclude`.
    func download(remotePath: String, localPath: String, isDirectory: Bool = false, compress: Bool = false,
                  exclude: [String] = []) async throws {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        if isDirectory, try await transferFolderWithTar(.download, localPath: localPath, remotePath: remotePath,
                                                        compress: compress, exclude: exclude) {
            return
        }
        if isDirectory, !exclude.isEmpty { throw Self.noTarForExclusions }
        let target = isDirectory ? (localPath as NSString).deletingLastPathComponent : localPath
        let args = scpOptionArgs(for: profile, controlPath: controlPath, password: password)
            + ["\(scpHost(for: profile)):\(remotePath)", target]
        let result = try await run("/usr/bin/scp", args, try Self.authEnvironment(password: password))
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "Download failed." : result.stderr)
        }
    }

    /// Downloads a remote file into its own temporary folder for viewing and makes the copy
    /// read-only, since edits to it are never uploaded back. Links to folders are refused.
    func downloadPreviewCopy(of remotePath: String) async throws -> URL {
        try await downloadPrivateCopy(of: remotePath, prefix: "stscp-view", permissions: 0o400)
    }

    /// Like `downloadPreviewCopy`, but the copy stays writable for editing (F4). It keeps the
    /// server file's permissions (plus owner read/write), because uploading it back with `scp -p`
    /// sets them on the server again; its private folder keeps others out.
    func downloadEditCopy(of remotePath: String) async throws -> URL {
        try await downloadPrivateCopy(of: remotePath, prefix: "stscp-edit", permissions: nil)
    }

    private func downloadPrivateCopy(of remotePath: String, prefix: String, permissions: Int?) async throws -> URL {
        guard try await itemKinds([remotePath]).first == .file else {
            throw SSHError.commandFailed("Only files can be opened.")
        }
        let fileManager = FileManager.default
        let folder = fileManager.temporaryDirectory
            .appendingPathComponent("\(prefix)-\(UUID().uuidString)", isDirectory: true)
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: false,
                                        attributes: [.posixPermissions: 0o700])
        let name = (remotePath as NSString).lastPathComponent
        let local = folder.appendingPathComponent(name.isEmpty ? "file" : name)
        do {
            try await download(remotePath: remotePath, localPath: local.path)
            let current = (try fileManager.attributesOfItem(atPath: local.path)[.posixPermissions] as? Int) ?? 0o600
            let mode = permissions ?? (current & 0o7777 | 0o600)
            try fileManager.setAttributes([.posixPermissions: mode], ofItemAtPath: local.path)
        } catch {
            try? fileManager.removeItem(at: folder)
            throw error
        }
        return local
    }

    /// `ssh` arguments for an interactive shell in Terminal that starts in `path`. It rides this
    /// connection's master socket, so no credentials are needed or passed; `ControlMaster=no`
    /// keeps the terminal from becoming a master. If the master is gone, ssh connects on its own
    /// and may prompt in the terminal, hence no `BatchMode`.
    func interactiveShellArguments(startingIn path: String) throws -> [String] {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        var args = [
            "-t",
            "-o", "StrictHostKeyChecking=accept-new",
            "-o", "ControlMaster=no",
            "-o", "ControlPath=\(controlPath)",
            "-p", String(profile.port)
        ]
        let identity = profile.identityFile.trimmingCharacters(in: .whitespaces)
        if profile.authMethod == .key, !identity.isEmpty {
            args += ["-i", identity]
        }
        if let jump = profile.jump {
            args += ["-o", "ProxyJump=\(jump)"]
        }
        // `;` rather than `&&`: a missing folder should still leave the user in a shell.
        let remoteCommand = "cd \(Self.shellEscape(path)); exec \"$SHELL\" -l"
        return args + [destination(for: profile), remoteCommand]
    }

    /// `scp -r` opens and acknowledges every file separately, which dominates when a folder holds
    /// many small files; a single `tar` stream avoids that. Both sides extract into the parent
    /// folder, merging like `scp -r`, with ownership not restored (`-o`). `compress` adds gzip.
    /// `exclude` patterns go to the creating side as `--exclude=…` (bsdtar and GNU tar both match
    /// them against every path component).
    /// Returns `false` when the server has no `tar` (exit 127), so the caller can fall back to scp.
    private func transferFolderWithTar(_ direction: TransferDirection, localPath: String, remotePath: String,
                                       compress: Bool, exclude: [String] = []) async throws -> Bool {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        let gzip = compress ? ["-z"] : []
        let excludes = exclude.map { "--exclude=\($0)" }
        let localParent = (localPath as NSString).deletingLastPathComponent
        let remoteParent = RemotePath.parent(of: remotePath)
        let ssh = { (remoteArgs: [String]) in
            PipelineStage(executable: "/usr/bin/ssh",
                          arguments: self.sshOptionArgs(for: profile, controlPath: controlPath, password: self.password)
                              + [self.destination(for: profile)] + remoteArgs.map(Self.shellEscape))
        }
        // `./name` keeps names that start with "-" from being read as options.
        let producer: PipelineStage
        let consumer: PipelineStage
        switch direction {
        case .upload:
            // No AppleDouble `._` files or macOS metadata in archives meant for other systems.
            producer = PipelineStage(executable: "/usr/bin/tar", arguments: ["-c", "--no-mac-metadata", "--no-xattrs"]
                + excludes + gzip + ["-f", "-", "-C", localParent, "./" + (localPath as NSString).lastPathComponent])
            consumer = ssh(["tar", "-x", "-o"] + gzip + ["-f", "-", "-C", remoteParent])
        case .download:
            producer = ssh(["tar", "-c"] + excludes + gzip
                + ["-f", "-", "-C", remoteParent, "./" + (remotePath as NSString).lastPathComponent])
            consumer = PipelineStage(executable: "/usr/bin/tar", arguments: ["-x", "-o"] + gzip + ["-f", "-", "-C", localParent])
        }
        let environment = try Self.authEnvironment(password: password).merging(["COPYFILE_DISABLE": "1"]) { $1 }
        let (produced, consumed) = try await runPipeline(producer, environment, consumer, environment)

        let remoteResult = direction == .upload ? consumed : produced
        if remoteResult.exitCode == 127 { return false }
        for result in [produced, consumed] where result.exitCode != 0 {
            let message = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
            throw SSHError.commandFailed(message.isEmpty
                ? (direction == .upload ? "Upload failed." : "Download failed.") : message)
        }
        return true
    }

    // MARK: - Command plumbing

    private func runChecked(_ commandArgs: [String], failureMessage: String) async throws {
        let result = try await runRemote(commandArgs)
        guard result.exitCode == 0 else {
            throw SSHError.commandFailed(result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? failureMessage : result.stderr)
        }
    }

    private func runRemote(_ commandArgs: [String]) async throws -> ProcessResult {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        let args = sshOptionArgs(for: profile, controlPath: controlPath, password: password)
            + [destination(for: profile)]
            + commandArgs.map(Self.shellEscape)
        return try await run("/usr/bin/ssh", args, try Self.authEnvironment(password: password))
    }

    /// For commands that rely on remote shell expansion (e.g. `~`) and must not be quoted.
    private func runRemoteRaw(_ command: String) async throws -> ProcessResult {
        guard let profile, let controlPath else { throw SSHError.notConnected }
        let args = sshOptionArgs(for: profile, controlPath: controlPath, password: password)
            + [destination(for: profile), command]
        return try await run("/usr/bin/ssh", args, try Self.authEnvironment(password: password))
    }

    private func destination(for profile: SiteProfile) -> String {
        "\(profile.username)@\(profile.host)"
    }

    /// scp splits `host:path` at the first colon, so IPv6 literals must be bracketed.
    private func scpHost(for profile: SiteProfile) -> String {
        let host = profile.host.contains(":") && !profile.host.hasPrefix("[") ? "[\(profile.host)]" : profile.host
        return "\(profile.username)@\(host)"
    }

    /// Key/agent sites keep `BatchMode=yes` so ssh never prompts. Password sites must allow
    /// prompts, which `SSH_ASKPASS` answers (see `authEnvironment`); one attempt avoids
    /// repeating a wrong password and tripping server-side lockouts.
    private func commonControlArgs(for profile: SiteProfile, controlPath: String, password: String?) -> [String] {
        let authArgs = password == nil
            ? ["-o", "BatchMode=yes"]
            : ["-o", "BatchMode=no", "-o", "NumberOfPasswordPrompts=1",
               "-o", "PreferredAuthentications=keyboard-interactive,password"]
        var args = authArgs + [
            "-o", "StrictHostKeyChecking=accept-new",
            // AES-GCM is hardware-accelerated on Apple Silicon and most servers, so it is usually
            // much faster than the default ChaCha20; `^` only moves it to the front, keeping the
            // default list as a fallback. It matters for the master, whose cipher all calls share.
            "-o", "Ciphers=^aes128-gcm@openssh.com,aes256-gcm@openssh.com",
            "-o", "ControlMaster=auto",
            "-o", "ControlPersist=600",
            "-o", "ControlPath=\(controlPath)"
        ]
        let identity = profile.identityFile.trimmingCharacters(in: .whitespaces)
        if profile.authMethod == .key, !identity.isEmpty {
            args += ["-i", identity]
        }
        // As an option rather than `-J`, so scp gets it too. Only the master connects through the
        // jump host; later commands ride its socket.
        if let jump = profile.jump {
            args += ["-o", "ProxyJump=\(jump)"]
        }
        return args
    }

    private func sshOptionArgs(for profile: SiteProfile, controlPath: String, password: String?) -> [String] {
        commonControlArgs(for: profile, controlPath: controlPath, password: password) + ["-p", String(profile.port)]
    }

    /// scp speaks SFTP and by default keeps only 64 × 32 KiB requests in flight, which caps
    /// throughput at about 2 MiB per round trip; more and larger requests keep the link busy.
    /// The buffer must stay below the 256 KiB SFTP message limit together with the write header:
    /// `buffer=262144` makes every file above 256 KiB fail as "Outbound message too long" and leaves
    /// an empty file on the server. 255 KiB is what OpenSSH servers themselves advertise.
    static let scpPipelineArgs = ["-X", "nrequests=256", "-X", "buffer=261120"]

    private func scpOptionArgs(for profile: SiteProfile, controlPath: String, password: String?) -> [String] {
        commonControlArgs(for: profile, controlPath: controlPath, password: password)
            + ["-P", String(profile.port), "-p", "-r"] + Self.scpPipelineArgs
    }

    // MARK: - Password authentication

    static let passwordEnvironmentKey = "STSCP_SSH_PASSWORD"

    /// ssh asks the `SSH_ASKPASS` program for the password; the helper only echoes an
    /// environment variable, so the password never touches disk or the argument list
    /// (visible to every user via `ps`). The environment is readable only by this user.
    static func authEnvironment(password: String?) throws -> [String: String] {
        guard let password else { return [:] }
        guard let helper = askpassHelperPath else {
            throw SSHError.connectionFailed("Cannot prepare password authentication helper.")
        }
        return [
            "SSH_ASKPASS": helper,
            "SSH_ASKPASS_REQUIRE": "force",
            passwordEnvironmentKey: password
        ]
    }

    /// Written once per launch into the per-user temporary directory with owner-only
    /// permissions. It contains no secret.
    private static let askpassHelperPath: String? = {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("stscp-askpass-\(UUID().uuidString).sh")
        let script = "#!/bin/sh\nprintf '%s\\n' \"$\(passwordEnvironmentKey)\"\n"
        do {
            try Data(script.utf8).write(to: url, options: .withoutOverwriting)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
            return url.path
        } catch {
            return nil
        }
    }()

    static func shellEscape(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    static let noTarForExclusions = SSHError.commandFailed(
        "Cannot skip excluded items: the server has no tar. Nothing was transferred.")

    // MARK: - `ls -la` parsing

    private static let listingRegex = try! NSRegularExpression(
        pattern: #"^([-dlbcps])([-rwxsStT]{9})[.+@]?\s+(\d+)\s+(\S+)\s+(\S+)\s+(\d+)\s+(\w{3}\s+\d{1,2}\s+(?:\d{1,2}:\d{2}|\d{4}))\s+(.*)$"#
    )

    static func parseListing(_ output: String) -> [RemoteEntry] {
        var entries: [RemoteEntry] = []

        for rawLine in output.split(separator: "\n", omittingEmptySubsequences: true) {
            let line = String(rawLine)
            if line.hasPrefix("total ") { continue }

            let fullRange = NSRange(line.startIndex..<line.endIndex, in: line)
            guard let match = listingRegex.firstMatch(in: line, range: fullRange) else { continue }

            func group(_ index: Int) -> String {
                guard let range = Range(match.range(at: index), in: line) else { return "" }
                return String(line[range])
            }

            let typeChar = group(1)
            let permissions = typeChar + group(2)
            let size = Int64(group(6)) ?? 0
            let modifiedRaw = group(7)
            var name = group(8)
            let isSymlink = typeChar == "l"

            if isSymlink, let arrowRange = name.range(of: " -> ") {
                name = String(name[name.startIndex..<arrowRange.lowerBound])
            }

            if name == "." || name == ".." { continue }

            entries.append(RemoteEntry(
                name: name,
                isDirectory: typeChar == "d",
                isSymlink: isSymlink,
                size: size,
                modifiedRaw: modifiedRaw,
                permissions: permissions
            ))
        }

        return entries
    }
}

enum FindKind: Sendable, Equatable {
    case any
    case file
    case directory
}

/// A read-only search (see `SSHSession.find`); local searches use the same fields.
struct FindQuery: Sendable, Equatable {
    /// Absolute folder to search in; it is not reported itself.
    var path: String
    /// Glob patterns matched against names; any one may match. Empty matches everything.
    var namePatterns: [String] = []
    /// Names (globs) of files or folders skipped entirely, e.g. `.git`, `node_modules`.
    var excludeNames: [String] = []
    var kind: FindKind = .any
    var modifiedWithinMinutes: Int?
    var modifiedOlderThanMinutes: Int?
    /// 1 searches only the folder itself.
    var maxDepth = 5
    /// Only files larger than this many bytes. A size filter limits the search to files.
    var largerThanBytes: Int64?
    /// Only files smaller than this many bytes.
    var smallerThanBytes: Int64?

    init(path: String) {
        self.path = path
    }

    var hasSizeFilter: Bool { largerThanBytes != nil || smallerThanBytes != nil }

    /// `find` arguments; the path must be absolute so it cannot be read as an option.
    var expression: [String] {
        criteria + ["-exec", "/bin/ls", "-ldn", "--", "{}", "+"]
    }

    /// The search criteria as a `find` command line to show the user; arguments are quoted
    /// only where a shell would need it. The app runs `expression` itself, never this text.
    var displayCommand: String {
        (["find"] + criteria.map(Self.displayQuote)).joined(separator: " ")
    }

    /// Everything of `expression` but the final listing of each match.
    private var criteria: [String] {
        var args = [path, "-mindepth", "1", "-maxdepth", String(max(1, maxDepth))]
        func either(_ names: [String]) {
            args.append("(")
            for (index, name) in names.enumerated() {
                if index > 0 { args.append("-o") }
                args += ["-name", name]
            }
            args.append(")")
        }
        if !excludeNames.isEmpty {
            either(excludeNames)
            args += ["-prune", "-o"]
        }
        // Folder sizes say nothing about their contents, so a size filter means files.
        if kind == .file || hasSizeFilter {
            args += ["-type", "f"]
        } else if kind == .directory {
            args += ["-type", "d"]
        }
        if !namePatterns.isEmpty { either(namePatterns) }
        // `c` counts bytes in GNU and BSD find alike: +N is more than N, -N less than N.
        if let bytes = largerThanBytes { args += ["-size", "+\(bytes)c"] }
        if let bytes = smallerThanBytes { args += ["-size", "-\(bytes)c"] }
        if let minutes = modifiedWithinMinutes { args += ["-mmin", "-\(minutes)"] }
        if let minutes = modifiedOlderThanMinutes { args += ["-mmin", "+\(minutes)"] }
        return args
    }

    /// Quotes a word for display only when a shell would otherwise change it.
    static func displayQuote(_ word: String) -> String {
        let plain = !word.isEmpty && word.unicodeScalars.allSatisfy { scalar in
            (scalar.isASCII && CharacterSet.alphanumerics.contains(scalar)) || "-_./+=:,@%".unicodeScalars.contains(scalar)
        }
        return plain ? word : SSHSession.shellEscape(word)
    }
}
