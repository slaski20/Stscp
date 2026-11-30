// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// What the quick view panel shows for a file (port of `quick_view.rs`): text and logs as
/// read-only text (logs from their end), images as pictures; nothing leaves this Mac except the
/// bounded read from the server. No model is involved.
enum QuickView {
    /// How much text is read for the panel.
    static let textLimit = 256 * 1024
    /// Larger images are not downloaded for the panel.
    static let imageLimit: Int64 = 20 * 1024 * 1024

    enum Kind: Equatable {
        case text, image
    }

    private static let imageExtensions: Set<String> = ["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", "svg", "heic"]

    private static func fileExtension(_ name: String) -> String {
        guard let dot = name.lastIndex(of: "."), dot > name.startIndex else { return "" }
        return name[name.index(after: dot)...].lowercased()
    }

    static func kind(_ name: String) -> Kind {
        imageExtensions.contains(fileExtension(name)) ? .image : .text
    }

    /// Logs are read from their end, where the newest lines are: `*.log`, rotated `x.log.1`,
    /// and the usual names in `/var/log` (`syslog`, `messages`).
    static func readsFromEnd(_ name: String) -> Bool {
        let lower = name.lowercased()
        var base = Substring(lower)
        while let last = base.last, last.isASCII, last.isNumber || last == "." { base = base.dropLast() }
        return base.hasSuffix(".log") || lower.contains(".log.") || ["syslog", "messages", "kern", "auth", "dmesg"].contains(String(base))
    }

    /// The text to show, or why there is none. `text` is what was read (up to `textLimit`
    /// bytes), `size` the whole file; a cut-off first or last line is dropped.
    static func text(_ text: String, size: Int64, fromEnd: Bool) throws -> String {
        if text.contains("\0") { throw SSHError.commandFailed("Binary file: no preview.") }
        guard size > Int64(text.utf8.count) else { return text }
        if fromEnd {
            if let newline = text.firstIndex(of: "\n") { return String(text[text.index(after: newline)...]) }
        } else if let newline = text.lastIndex(of: "\n") {
            return String(text[...newline])
        }
        return text
    }

    /// The line under the panel's title, e.g. “last 256 KB of 3.1 MB”.
    static func note(size: Int64, shown: Int, fromEnd: Bool) -> String {
        let format = { (bytes: Int64) in ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file) }
        if size <= Int64(shown) { return format(size) }
        return "\(fromEnd ? "last" : "first") \(format(Int64(shown))) of \(format(size))"
    }

    /// Reads up to `textLimit` bytes of a local file, from its start or end.
    static func readLocal(_ url: URL, fromEnd: Bool) throws -> (String, Int64) {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let size = Int64(try handle.seekToEnd())
        let start = fromEnd && size > Int64(textLimit) ? UInt64(size - Int64(textLimit)) : 0
        try handle.seek(toOffset: start)
        let data = try handle.read(upToCount: textLimit) ?? Data()
        return (String(decoding: data, as: UTF8.self), size)
    }
}
