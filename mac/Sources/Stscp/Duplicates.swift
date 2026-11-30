// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Duplicates and junk in a server folder (port of `duplicates.rs`): fixed, read-only commands
/// list the files, empty folders and temporary files; files of equal size are then hashed with
/// SHA-256 on the server, and equal hashes form groups. The model only arranges the plan from
/// these lists (see `Cleanup`); one copy of each group always stays.
enum Duplicates {
    /// Smaller files are not compared (many tiny files are identical by nature).
    static let minSize: Int64 = 1024
    /// Files listed at most.
    static let fileLimit = 20_000
    /// Files hashed at most.
    static let hashLimit = 5_000
    /// Candidates shown to the model at most.
    static let candidateLines = 1_000

    /// `$1` is the folder. Prints `#files` (files over 1 KB), `#empty` (empty folders) and
    /// `#temp` (temporary and editor backup files), records `<size> <mtime> <path>` relative to
    /// the folder. Version-control folders and Stscp's trash are skipped.
    static let scanScript = #"""
    cd -- "$1" || exit 2
    if find . -maxdepth 0 -printf '' >/dev/null 2>&1; then g=1; else g=; fi
    list() {
      if [ "$g" ]; then find . -xdev \( -name .git -o -name .svn -o -name .hg -o -name .stscp-trash \) -prune -o "$@" -printf '%s %T@ %P\n'
      else find . -xdev \( -name .git -o -name .svn -o -name .hg -o -name .stscp-trash \) -prune -o "$@" -exec stat -f '%z %m %N' {} +; fi 2>/dev/null
    }
    echo '#files'; list -type f -size +1023c | head -n 20001
    echo '#empty'; list -type d -empty | head -n 2000
    echo '#temp'; list -type f \( -name '*~' -o -name '*.tmp' -o -name '*.temp' -o -name '*.swp' -o -name '*.swo' \
      -o -name .DS_Store -o -name Thumbs.db -o -name '*.orig' -o -name '*.rej' -o -name '.#*' -o -name '#*#' \) | head -n 2000
    exit 0
    """#

    /// `$1` is the folder, the rest are paths relative to it. Prints one SHA-256 (or `-`) per path.
    static let hashScript = #"""
    cd -- "$1" || exit 2; shift
    if command -v sha256sum >/dev/null 2>&1; then h=sha256sum
    elif command -v shasum >/dev/null 2>&1; then h='shasum -a 256'
    elif command -v sha256 >/dev/null 2>&1; then h='sha256 -q'
    else echo 'The server has no sha256sum, shasum or sha256.' >&2; exit 3; fi
    for f do
      if r=$($h "./$f" 2>/dev/null) && [ -n "$r" ]; then r=${r#\\}; printf '%.64s\n' "$r"; else echo -; fi
    done
    """#

    struct FileRecord: Equatable, Sendable {
        /// Relative to the scanned folder (absolute after `build`).
        let path: String
        let size: Int64
        let modified: Int64
    }

    /// The listing before hashing.
    struct Listing: Equatable, Sendable {
        var files: [FileRecord] = []
        var emptyFolders: [FileRecord] = []
        var temporary: [FileRecord] = []
        /// More than `fileLimit` files: only part was compared.
        var truncated = false
    }

    static func parseListing(_ output: String) -> Listing {
        let parts = Cleanup.sections(output)
        func read(_ name: String) -> [FileRecord] {
            (parts[name] ?? []).compactMap(Cleanup.record).map { FileRecord(path: $0.path, size: $0.size, modified: $0.modified) }
        }
        var files = read("files")
        let truncated = files.count > fileLimit
        if truncated { files = Array(files.prefix(fileLimit)) }
        return Listing(files: files, emptyFolders: read("empty"), temporary: read("temp"), truncated: truncated)
    }

    /// Files that share their size with another one (only those can be identical), largest
    /// first, at most `hashLimit`.
    static func toHash(_ listing: Listing) -> [FileRecord] {
        var bySize: [Int64: [FileRecord]] = [:]
        for file in listing.files where file.size >= minSize { bySize[file.size, default: []].append(file) }
        var result = bySize.values.filter { $0.count > 1 }.flatMap { $0 }
        result.sort { $0.size != $1.size ? $0.size > $1.size : $0.path < $1.path }
        // Cut at a size boundary, so no group is half hashed.
        if result.count > hashLimit {
            let cut = result[hashLimit].size
            result.removeAll { $0.size <= cut }
        }
        return result
    }

    /// One line per path; `-` or anything that is not a hash means unknown.
    static func parseHashes(_ output: String) -> [String?] {
        output.components(separatedBy: "\n").filter { !$0.isEmpty }.map { line in
            line.utf8.count == 64 && line.allSatisfy(\.isHexDigit) ? line.lowercased() : nil
        }
    }

    /// The finished scan.
    struct Scan: Equatable, Sendable {
        let folder: String
        /// Identical files (absolute paths), the group with the most wasted space first; oldest first inside.
        let groups: [[FileRecord]]
        let emptyFolders: [FileRecord]
        let temporary: [FileRecord]
        let truncated: Bool
        /// Files hashed.
        let compared: Int

        /// Space taken by the extra copies.
        var wasted: Int64 { groups.reduce(0) { $0 + $1[0].size * Int64($1.count - 1) } }
    }

    /// Groups hashed files; `hashes` answers `hashed` in order.
    static func build(folder: String, listing: Listing, hashed: [FileRecord], hashes: [String?]) -> Scan {
        func absolute(_ file: FileRecord) -> FileRecord {
            FileRecord(path: RemotePath.join(folder, file.path), size: file.size, modified: file.modified)
        }
        var byHash: [String: [FileRecord]] = [:]
        for (file, hash) in zip(hashed, hashes) {
            if let hash { byHash["\(file.size) \(hash)", default: []].append(absolute(file)) }
        }
        var groups = byHash.values.filter { $0.count > 1 }.map { group in
            group.sorted { $0.modified != $1.modified ? $0.modified < $1.modified : $0.path < $1.path }
        }
        func waste(_ group: [FileRecord]) -> Int64 { group[0].size * Int64(group.count - 1) }
        groups.sort { waste($0) != waste($1) ? waste($0) > waste($1) : $0[0].path < $1[0].path }
        return Scan(folder: folder, groups: groups, emptyFolders: listing.emptyFolders.map(absolute),
                    temporary: listing.temporary.map(absolute), truncated: listing.truncated,
                    compared: hashes.compactMap { $0 }.count)
    }

    /// What the model sees, and the candidates it may propose; items on the AI exclusion list
    /// are left out. A group with fewer than two visible copies is left out entirely.
    static func report(_ scan: Scan, exclusions: AIExclusions, home: String?, utcOffsetMinutes: Int) -> Cleanup.Report {
        var hidden = 0
        func visible(_ path: String) -> Bool {
            if exclusions.excludes(path, home: home) {
                hidden += 1
                return false
            }
            return true
        }
        var candidates: [Cleanup.Candidate] = []
        var groupIndex = 0
        for group in scan.groups {
            let shown = group.filter { visible($0.path) }
            if shown.count < 2 || candidates.count + shown.count > candidateLines { continue }
            for file in shown {
                candidates.append(Cleanup.Candidate(path: file.path, isDirectory: false, size: file.size,
                                                    modified: file.modified, category: .duplicate, group: groupIndex))
            }
            groupIndex += 1
        }
        for (list, category, isDirectory) in [(scan.emptyFolders, Cleanup.Category.emptyFolder, true),
                                              (scan.temporary, .temporary, false)] {
            for item in list.filter({ visible($0.path) }).prefix(candidateLines / 4) {
                candidates.append(Cleanup.Candidate(path: item.path, isDirectory: isDirectory,
                                                    size: isDirectory ? 0 : item.size, modified: item.modified,
                                                    category: category, group: nil))
            }
        }
        var lines = [
            "Folder on the server: \(scan.folder)",
            "\(scan.groups.count) groups of identical files (\(Cleanup.human(scan.wasted)) wasted by the extra copies), "
                + "\(scan.emptyFolders.count) empty folders, \(scan.temporary.count) temporary files.",
        ]
        if scan.truncated {
            lines.append("The folder has more than \(fileLimit) files; only the first \(fileLimit) were compared.")
        }
        if candidates.isEmpty {
            lines.append("Candidates: none.")
        } else {
            lines.append("Candidates (path, size, modified, kind, group of identical files):")
            lines.append(Cleanup.describe(candidates, utcOffsetMinutes: utcOffsetMinutes))
        }
        if hidden > 0 {
            lines.append("\(hidden) items are hidden by the user's AI exclusion list and cannot be proposed.")
        }
        return Cleanup.Report(text: lines.joined(separator: "\n"), candidates: candidates, hidden: hidden)
    }
}
