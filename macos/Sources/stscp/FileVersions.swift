// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// File versions on the server. Before stscp replaces a file on the server (upload, edit with
/// upload on save, restore), the old content is copied to
/// `~/.stscp-trash/versions/<full path>/<stamp>`, so an overwrite can be undone and older versions
/// compared and restored. The newest `kept` versions of each file stay. Also the line diff used to
/// compare a version with the current file. Port of `versions.rs`.
enum FileVersions {
    /// How many versions of one file are kept; older ones are removed when a new one is saved.
    static let kept = 20

    /// Shared by the scripts: `save <path> <name>` copies a regular file into its versions folder
    /// (owner-only) and prints where; nothing when there is no such file. `prune <path> <count>`
    /// removes all but the newest versions. Paths travel as positional arguments.
    private static let prelude = #"""
        h=${HOME%/}; case $h in /?*) ;; *) echo 'The remote home folder is unknown.' >&2; exit 3;; esac
        vdir() { case $1 in /*) printf '%s' "$h/.stscp-trash/versions$1";; *) printf '%s' "$h/.stscp-trash/versions/$1";; esac; }
        save() (
          [ -f "$1" ] || exit 0
          umask 077; d=$(vdir "$1")
          mkdir -p -- "$d" && cp -p -- "$1" "$d/$2" || exit 1
          printf '%s\n' "$d/$2"
        )
        prune() {
          d=$(vdir "$1"); [ -d "$d" ] || return 0
          ls -1 -- "$d" | sort -r | tail -n "+$(($2+1))" | while IFS= read -r v; do rm -f -- "$d/$v"; done
        }

        """#

    /// `$1` path, `$2` version name, `$3` how many to keep. Prints the saved version, or nothing
    /// when the file did not exist (a new upload).
    static let saveScript = prelude + #"""
        s=$(save "$1" "$2") || { printf 'Cannot keep the previous version of %s.\n' "$1" >&2; exit 1; }
        prune "$1" "$3"; printf '%s\n' "$s"
        """#

    /// `$1` the file. Prints `<size> <version path>` per version.
    static let listScript = prelude + #"""
        d=$(vdir "$1"); [ -d "$d" ] || exit 0
        for v in "$d"/*; do [ -f "$v" ] || continue; printf '%s %s\n' "$(wc -c < "$v" | tr -d ' ')" "$v"; done
        """#

    /// `$1` version, `$2` file, `$3` name for saving the current content, `$4` how many to keep.
    /// Saves the current content as a version first, so a restore can itself be undone, then copies
    /// the version over the file (the file keeps its owner and permissions). Prints the saved version.
    static let restoreScript = prelude + #"""
        [ -f "$1" ] || { echo 'This version is no longer on the server (the server trash was emptied).' >&2; exit 2; }
        if [ -d "$2" ]; then printf '%s is a folder now.\n' "$2" >&2; exit 2; fi
        s=$(save "$2" "$3") || { printf 'Cannot keep the current version of %s.\n' "$2" >&2; exit 1; }
        cp -- "$1" "$2" || exit 1
        prune "$2" "$4"; printf '%s\n' "$s"
        """#

    /// One saved version of a file.
    struct Version: Identifiable, Equatable, Sendable {
        /// Where the version lives in the server trash.
        let path: String
        let size: Int64
        /// When it was saved, e.g. “2026-12-04 14:05:09”, read from the name.
        let saved: String
        var id: String { path }
    }

    /// Reads `listScript` output, newest first.
    static func parseList(_ output: String) -> [Version] {
        output.split(separator: "\n").compactMap { line -> Version? in
            guard let space = line.firstIndex(of: " "),
                  let size = Int64(line[..<space].trimmingCharacters(in: .whitespaces)) else { return nil }
            let path = String(line[line.index(after: space)...])
            return Version(path: path, size: size, saved: savedTime((path as NSString).lastPathComponent))
        }
        .sorted { ($0.path as NSString).lastPathComponent > ($1.path as NSString).lastPathComponent }
    }

    /// `20261204-140509-ab12cd34` → `2026-12-04 14:05:09`; other names stay as they are.
    static func savedTime(_ name: String) -> String {
        let chars = Array(name)
        guard chars.count >= 15, chars[8] == "-",
              (chars[0..<8] + chars[9..<15]).allSatisfy({ $0.isASCII && $0.isNumber }) else { return name }
        let s = { (from: Int, to: Int) in String(chars[from..<to]) }
        return "\(s(0, 4))-\(s(4, 6))-\(s(6, 8)) \(s(9, 11)):\(s(11, 13)):\(s(13, 15))"
    }

    /// Reads the single line `saveScript`/`restoreScript` print: the saved version, if any.
    static func parseSaved(_ output: String) -> String? {
        output.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }.first { $0.hasPrefix("/") }
    }

    // MARK: - Diff

    enum DiffLine: Equatable, Sendable {
        case same(String)
        case removed(String)
        case added(String)
        /// Unchanged lines left out between changes.
        case skipped(Int)

        var isChange: Bool {
            switch self {
            case .removed, .added: return true
            default: return false
            }
        }
    }

    /// Most lines on one side that are compared; larger files are only summarized.
    static let maxDiffLines = 6000

    /// A line diff (longest common subsequence) with `context` unchanged lines around each
    /// change; `nil` when a side has more than `maxDiffLines` lines.
    static func diff(_ old: String, _ new: String, context: Int) -> [DiffLine]? {
        let a = lines(old)
        let b = lines(new)
        guard a.count <= maxDiffLines, b.count <= maxDiffLines else { return nil }
        // Common prefix and suffix first: usually most of a file, and they keep the table small.
        var prefix = 0
        while prefix < a.count, prefix < b.count, a[prefix] == b[prefix] { prefix += 1 }
        var suffix = 0
        while suffix < a.count - prefix, suffix < b.count - prefix,
              a[a.count - 1 - suffix] == b[b.count - 1 - suffix] { suffix += 1 }
        let ma = Array(a[prefix..<(a.count - suffix)])
        let mb = Array(b[prefix..<(b.count - suffix)])
        let n = ma.count, m = mb.count
        var table = [Int32](repeating: 0, count: (n + 1) * (m + 1))
        if n > 0, m > 0 {
            for i in stride(from: n - 1, through: 0, by: -1) {
                for j in stride(from: m - 1, through: 0, by: -1) {
                    table[i * (m + 1) + j] = ma[i] == mb[j]
                        ? table[(i + 1) * (m + 1) + j + 1] + 1
                        : max(table[(i + 1) * (m + 1) + j], table[i * (m + 1) + j + 1])
                }
            }
        }
        var full = a[..<prefix].map { DiffLine.same($0) }
        var i = 0, j = 0
        while i < n || j < m {
            if i < n, j < m, ma[i] == mb[j] {
                full.append(.same(ma[i]))
                i += 1
                j += 1
            } else if i < n, j == m || table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1] {
                full.append(.removed(ma[i]))
                i += 1
            } else {
                full.append(.added(mb[j]))
                j += 1
            }
        }
        full += a[(a.count - suffix)...].map { DiffLine.same($0) }
        return withContext(full, context: context)
    }

    /// Lines like Rust's `str::lines`: no empty last line for a trailing newline.
    private static func lines(_ text: String) -> [String] {
        var parts = text.components(separatedBy: "\n")
        if parts.last == "" { parts.removeLast() }
        return parts.map { $0.hasSuffix("\r") ? String($0.dropLast()) : $0 }
    }

    /// Keeps `context` unchanged lines around changes and folds the rest into `.skipped`.
    private static func withContext(_ lines: [DiffLine], context: Int) -> [DiffLine] {
        let changed = lines.indices.filter { lines[$0].isChange }
        let keep = { (index: Int) in changed.contains { index + context >= $0 && index <= $0 + context } }
        var out: [DiffLine] = []
        var skipped = 0
        for (index, line) in lines.enumerated() {
            if case .same = line, !keep(index) {
                skipped += 1
                continue
            }
            if skipped > 0 {
                out.append(.skipped(skipped))
                skipped = 0
            }
            out.append(line)
        }
        if skipped > 0 { out.append(.skipped(skipped)) }
        return out
    }

    /// Lines added and removed, e.g. for “+3 −1”.
    static func stats(_ lines: [DiffLine]) -> (added: Int, removed: Int) {
        var added = 0, removed = 0
        for line in lines {
            switch line {
            case .added: added += 1
            case .removed: removed += 1
            default: break
            }
        }
        return (added, removed)
    }

    /// Text that is not shown as a diff: NUL bytes mean a binary file.
    static func isBinary(_ text: String) -> Bool {
        text.contains("\0")
    }
}
