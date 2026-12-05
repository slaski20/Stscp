// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Unix permission bits for the Permissions dialog (chmod) on both panels: parsing the `ls -l`
/// column, the octal and symbolic forms, and the script that changes them on the server.
/// Port of `permissions.rs`.
enum FilePermissions {
    /// The 12 bits `chmod` sets: setuid, setgid, sticky and rwx for owner, group and others.
    static let mask = 0o7777

    /// One item the dialog changes, with the mode it has now (kept for Undo).
    struct Target: Equatable, Sendable {
        let path: String
        let mode: Int
        let isDirectory: Bool
    }

    /// Parses an `ls -l` mode such as `drwxr-sr-t` or `-rw-r--r--@`; `nil` if malformed.
    static func parse(symbolic text: String) -> Int? {
        let chars = Array(text)
        guard chars.count >= 10 else { return nil }
        var mode = 0
        let specials = [0o4000, 0o2000, 0o1000]
        for triple in 0..<3 {
            let base = 1 + triple * 3
            let shift = (2 - triple) * 3
            switch chars[base] {
            case "r": mode |= 4 << shift
            case "-": break
            default: return nil
            }
            switch chars[base + 1] {
            case "w": mode |= 2 << shift
            case "-": break
            default: return nil
            }
            let special: Character = triple == 2 ? "t" : "s"
            switch chars[base + 2] {
            case "x": mode |= 1 << shift
            case "-": break
            case special: mode |= (1 << shift) | specials[triple]
            case Character(special.uppercased()): mode |= specials[triple]
            default: return nil
            }
        }
        return mode
    }

    /// Parses 1–4 octal digits (e.g. `755`, `0644`, `2775`); `nil` otherwise.
    static func parse(octal text: String) -> Int? {
        let trimmed = text.trimmingCharacters(in: .whitespaces)
        guard (1...4).contains(trimmed.count), trimmed.allSatisfy({ ("0"..."7").contains($0) }),
              let mode = Int(trimmed, radix: 8) else { return nil }
        return mode
    }

    /// `755`, or four digits when setuid, setgid or sticky is set (`2775`).
    static func octal(_ mode: Int) -> String {
        let value = mode & mask
        let digits = String(value, radix: 8)
        let width = value > 0o777 ? 4 : 3
        return String(repeating: "0", count: max(0, width - digits.count)) + digits
    }

    /// `rwxr-xr-x`, with `s`/`S` and `t`/`T` for the special bits, like `ls -l`.
    static func symbolic(_ mode: Int) -> String {
        var text = ""
        let specials = [0o4000, 0o2000, 0o1000]
        for triple in 0..<3 {
            let shift = (2 - triple) * 3
            text += mode & (4 << shift) != 0 ? "r" : "-"
            text += mode & (2 << shift) != 0 ? "w" : "-"
            let execute = mode & (1 << shift) != 0
            if mode & specials[triple] != 0 {
                let letter = triple == 2 ? "t" : "s"
                text += execute ? letter : letter.uppercased()
            } else {
                text += execute ? "x" : "-"
            }
        }
        return text
    }

    /// Five octal digits for `chmod`: GNU chmod keeps setgid on folders for shorter numbers,
    /// so a leading `0` is what clears it.
    static func chmodArgument(_ mode: Int) -> String {
        let digits = String(mode & mask, radix: 8)
        return String(repeating: "0", count: max(0, 5 - digits.count)) + digits
    }

    /// Takes `mode path` pairs and prints one line per pair: `o` changed, `m` the item is
    /// gone, `f` failed (the reason goes to stderr). `chmod --` ends the options before the
    /// mode, so paths starting with `-` are safe with GNU and BSD chmod alike.
    static let chmodScript = #"""
        while [ "$#" -ge 2 ]; do
          if err=$(chmod -- "$1" "$2" 2>&1); then echo o
          elif [ ! -e "$2" ] && [ ! -L "$2" ]; then echo m
          else echo f; printf '%s\n' "$err" >&2
          fi
          shift 2
        done
        exit 0
        """#

    /// The dialog's text about the items, e.g. “Permissions of notes.txt.”
    static func message(names: [String], skippedLinks: Int) -> String {
        var text = names.count == 1
            ? "Permissions of \(names[0])."
            : "The \(names.count) selected items all get the same permissions (shown: \(names[0]))."
        if skippedLinks > 0 {
            text += skippedLinks == 1
                ? " One symbolic link is left out: chmod would change its target."
                : " \(skippedLinks) symbolic links are left out: chmod would change their targets."
        }
        return text
    }
}
