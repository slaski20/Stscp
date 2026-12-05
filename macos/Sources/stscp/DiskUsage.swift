// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// "What takes space on the server?" (port of `disk_usage.rs`): one fixed, read-only script
/// (`df`, `du`, `find`) measures a folder and lists cleanup candidates (old logs, dumps,
/// caches, temporary files, very large files). The model explains the result and proposes a
/// plan from those candidates only (see `Cleanup`).
enum DiskUsage {
    /// Folders shown to the model at most.
    static let folderLines = 40
    /// Candidates shown to the model at most (largest first).
    static let candidateLines = 200
    /// Folder names whose whole contents are a cache.
    static let cacheFolders: Set<String> = [".cache", "cache", "caches", "tmp", "temp", ".tmp", "__pycache__", ".npm",
                                            ".thumbnails"]

    /// `$1` is the folder. Prints `#df` (the disk), `#du` (KB per folder, two levels deep),
    /// `#junk` (files over 1 MB named like logs, dumps, caches or temporary files) and `#big`
    /// (files over 100 MB), each record `<size> <mtime> <path>` relative to the folder. Stays on
    /// one file system and skips stscp's own trash.
    static let script = #"""
    cd -- "$1" || exit 2
    if find . -maxdepth 0 -printf '' >/dev/null 2>&1; then g=1; else g=; fi
    list() {
      if [ "$g" ]; then find . -xdev -name .stscp-trash -prune -o "$@" -printf '%s %T@ %P\n'
      else find . -xdev -name .stscp-trash -prune -o "$@" -exec stat -f '%z %m %N' {} +; fi 2>/dev/null | head -n 3000
    }
    echo '#df'; df -Pk . 2>/dev/null | tail -n 1
    echo '#du'; du -kx -d 2 . 2>/dev/null
    echo '#junk'; list -type f -size +1048576c \( -name '*.log' -o -name '*.log.*' -o -name '*.[0-9].gz' -o -name core \
      -o -name 'core.[0-9]*' -o -name '*.core' -o -name '*.hprof' -o -name '*.dmp' -o -name '*.tmp' -o -name '*.temp' \
      -o -name '*.bak' -o -name '*.old' -o -name '*.swp' -o -path '*/.cache/*' -o -path '*/cache/*' -o -path '*/tmp/*' \)
    echo '#big'; list -type f -size +104857600c
    exit 0
    """#

    struct Filesystem: Equatable, Sendable {
        let device: String
        let mount: String
        let size: Int64
        let used: Int64
        let available: Int64
    }

    /// A measured folder.
    struct Usage: Equatable, Sendable {
        let folder: String
        let filesystem: Filesystem?
        /// The whole folder, in bytes.
        let total: Int64?
        /// Subfolders (two levels), largest first, absolute paths.
        let folders: [(path: String, size: Int64)]
        /// Largest first.
        let candidates: [Cleanup.Candidate]

        static func == (a: Usage, b: Usage) -> Bool {
            a.folder == b.folder && a.filesystem == b.filesystem && a.total == b.total
                && a.folders.map(\.path) == b.folders.map(\.path) && a.folders.map(\.size) == b.folders.map(\.size)
                && a.candidates == b.candidates
        }
    }

    static func category(_ relative: String) -> Cleanup.Category {
        let name = RemotePath.name(relative)
        let inside = "/" + relative
        var gzNumber = false
        if name.hasSuffix(".gz") {
            let stem = name.dropLast(3)
            if let last = stem.split(separator: ".", omittingEmptySubsequences: false).last {
                gzNumber = last.allSatisfy { $0.isASCII && $0.isNumber }
            }
        }
        if name.hasSuffix(".log") || name.contains(".log.") || gzNumber { return .log }
        if name == "core" || name.hasPrefix("core.") || [".core", ".hprof", ".dmp"].contains(where: { name.hasSuffix($0) }) {
            return .dump
        }
        if [".tmp", ".temp", ".bak", ".old", ".swp"].contains(where: { name.hasSuffix($0) }) { return .temporary }
        if ["/.cache/", "/cache/", "/tmp/"].contains(where: { inside.contains($0) }) { return .cache }
        return .large
    }

    /// Reads the script's output for `folder`.
    static func parse(_ output: String, folder: String) -> Usage {
        let parts = Cleanup.sections(output)
        var filesystem: Filesystem?
        if let line = parts["df"]?.first {
            let words = line.split(whereSeparator: \.isWhitespace).map(String.init)
            if words.count >= 6, let size = Int64(words[1]), let used = Int64(words[2]), let available = Int64(words[3]) {
                filesystem = Filesystem(device: words[0], mount: words[5...].joined(separator: " "), size: size * 1024,
                                        used: used * 1024, available: available * 1024)
            }
        }
        var total: Int64?
        var folders: [(path: String, size: Int64)] = []
        for line in parts["du"] ?? [] {
            guard let tab = line.firstIndex(of: "\t"),
                  let kb = Int64(line[..<tab].trimmingCharacters(in: .whitespaces)) else { continue }
            var relative = String(line[line.index(after: tab)...])
            if relative.hasPrefix("./") { relative.removeFirst(2) }
            if relative == "." || relative.isEmpty {
                total = kb * 1024
            } else {
                folders.append((RemotePath.join(folder, relative), kb * 1024))
            }
        }
        folders.sort { $0.size != $1.size ? $0.size > $1.size : $0.path < $1.path }

        var candidates: [Cleanup.Candidate] = []
        var seen = Set<String>()
        for section in ["junk", "big"] {
            for record in (parts[section] ?? []).compactMap(Cleanup.record) {
                let path = RemotePath.join(folder, record.path)
                if seen.insert(path).inserted {
                    candidates.append(Cleanup.Candidate(path: path, isDirectory: false, size: record.size,
                                                        modified: record.modified, category: category(record.path),
                                                        group: nil))
                }
            }
        }
        for (path, size) in folders where cacheFolders.contains(RemotePath.name(path)) && size >= 1024 * 1024 {
            candidates.append(Cleanup.Candidate(path: path, isDirectory: true, size: size, modified: 0, category: .cache,
                                                group: nil))
        }
        candidates.sort { $0.size != $1.size ? $0.size > $1.size : $0.path < $1.path }
        return Usage(folder: folder, filesystem: filesystem, total: total, folders: folders, candidates: candidates)
    }

    /// What the model sees, and the candidates it may propose; items on the AI exclusion list
    /// are left out (counted only). `home` is the server's home folder.
    static func report(_ usage: Usage, exclusions: AIExclusions, home: String?, utcOffsetMinutes: Int) -> Cleanup.Report {
        var hidden = 0
        var lines = ["Folder on the server: \(usage.folder)"]
        if let fs = usage.filesystem {
            let percent = fs.size > 0 ? fs.used * 100 / fs.size : 0
            lines.append("Disk \(fs.device) mounted on \(fs.mount): \(Cleanup.human(fs.used)) of "
                + "\(Cleanup.human(fs.size)) used (\(percent)%), \(Cleanup.human(fs.available)) free.")
        }
        if let total = usage.total { lines.append("The folder takes \(Cleanup.human(total)) in all.") }
        lines.append("Largest subfolders (two levels deep):")
        var shown = 0
        for (path, size) in usage.folders {
            if exclusions.excludes(path, home: home) {
                hidden += 1
                continue
            }
            if shown == folderLines { break }
            let note = RemotePath.name(path) == ".stscp-trash" ? " (stscp's server trash; Empty Server Trash frees it)" : ""
            lines.append("  \(Cleanup.human(size))\t\(path)\(note)")
            shown += 1
        }
        var visible: [Cleanup.Candidate] = []
        for candidate in usage.candidates {
            if exclusions.excludes(candidate.path, home: home) {
                hidden += 1
            } else if visible.count < candidateLines {
                visible.append(candidate)
            }
        }
        if visible.isEmpty {
            lines.append("Cleanup candidates: none found.")
        } else {
            lines.append("Cleanup candidates (path, size, modified, kind); only these may be proposed:")
            lines.append(Cleanup.describe(visible, utcOffsetMinutes: utcOffsetMinutes))
        }
        if hidden > 0 {
            lines.append("\(hidden) items are hidden by the user's AI exclusion list and cannot be proposed.")
        }
        return Cleanup.Report(text: lines.joined(separator: "\n"), candidates: visible, hidden: hidden)
    }
}
