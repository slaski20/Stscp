// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// The AI exclusion list from Settings (port of `ai_exclusions.rs`). Matching files and folders
/// never reach a model: they are left out of command-bar listings and searches (and of the
/// panel context), AI preview refuses them, and Explain hides their paths.
///
/// One pattern per line, `*` and `?` as wildcards, case-insensitive:
/// - `~/.ssh` or `/etc/ssl/private`: that path and everything inside it (`~` is the home folder
///   on the side the file is on: this Mac or the server);
/// - `config/secrets`: those consecutive folder names anywhere in a path;
/// - `*.pem`, `.env`, `backup*`: any file or folder with a matching name, and everything inside it.
struct AIExclusions: Equatable, Sendable {
    static let defaultPatterns = ["~/.ssh", "~/.gnupg", "*.pem", "*.key", ".env", ".env.*", "backup*"]

    /// What replaces an excluded path in text sent to a model.
    static let placeholder = "[excluded by Stscp]"

    private let patterns: [String]

    init(_ patterns: [String]) {
        self.patterns = patterns
            .map { pattern in
                var trimmed = pattern.trimmingCharacters(in: .whitespaces)
                while trimmed.hasSuffix("/") { trimmed.removeLast() }
                return trimmed
            }
            .filter { !$0.isEmpty && !$0.contains("\0") }
    }

    /// The list saved in Settings (the defaults until the user edits it).
    static func current(defaults: UserDefaults = .standard) -> AIExclusions {
        AIExclusions(defaults.string(forKey: AssistantSettings.exclusionsKey).map(parseLines) ?? defaultPatterns)
    }

    var isEmpty: Bool { patterns.isEmpty }

    /// Patterns from the Settings text: one per line, blank lines and `#` comments ignored.
    static func parseLines(_ text: String) -> [String] {
        text.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("#") }
    }

    /// Whether `path` (absolute, or a bare name) is excluded. `home` is the home folder on the
    /// side the path belongs to; `~` patterns are skipped while it is unknown.
    func excludes(_ path: String, home: String?) -> Bool {
        let parts = Self.components(path)
        guard !parts.isEmpty else { return false }
        return patterns.contains { pattern in
            var anchored: String?
            if pattern == "~" || pattern.hasPrefix("~/") {
                guard let home else { return false }
                var base = home
                while base.hasSuffix("/") { base.removeLast() }
                anchored = base + "/" + String(pattern.dropFirst())
            } else if pattern.hasPrefix("/") {
                anchored = pattern
            }
            if let anchored {
                // An absolute path is only compared with absolute paths.
                let wanted = Self.components(anchored)
                return path.hasPrefix("/") && !wanted.isEmpty && Self.matches(wanted, parts, at: 0)
            }
            let wanted = Self.components(pattern)
            guard !wanted.isEmpty, parts.count >= wanted.count else { return false }
            return (0...(parts.count - wanted.count)).contains { Self.matches(wanted, parts, at: $0) }
        }
    }

    /// Replaces excluded paths and names in free text (an error message) with `placeholder`.
    /// Words are checked against every given home folder.
    func redact(_ text: String, homes: [String]) -> String {
        guard !isEmpty else { return text }
        var out = ""
        var word = ""
        for character in text {
            if character.isWhitespace {
                out += redactWord(word, homes: homes)
                word = ""
                out.append(character)
            } else {
                word.append(character)
            }
        }
        return out + redactWord(word, homes: homes)
    }

    private func redactWord(_ word: String, homes: [String]) -> String {
        let leading = Set("'\"`([{<")
        let trailing = Set("'\"`)]}>,;:.!?")
        var core = Substring(word)
        while let first = core.first, leading.contains(first) { core = core.dropFirst() }
        while let last = core.last, trailing.contains(last) { core = core.dropLast() }
        guard !core.isEmpty else { return word }
        // `user@host:/path` (scp) carries the path after the first colon.
        let path = core.range(of: ":/").map { String(core[core.index(after: $0.lowerBound)...]) } ?? String(core)
        let hit = excludes(path, home: nil) || homes.contains { excludes(path, home: $0) }
        guard hit, let range = word.range(of: path) else { return word }
        return word.replacingCharacters(in: range, with: Self.placeholder)
    }

    private static func components(_ path: String) -> [Substring] {
        path.split(separator: "/").filter { $0 != "." }
    }

    private static func matches(_ wanted: [Substring], _ parts: [Substring], at start: Int) -> Bool {
        guard parts.count >= start + wanted.count else { return false }
        return zip(wanted, parts[start...]).allSatisfy { glob(String($0), String($1)) }
    }

    /// `*` (any run) and `?` (one character), ignoring case.
    static func glob(_ pattern: String, _ text: String) -> Bool {
        let p = Array(pattern.lowercased())
        let t = Array(text.lowercased())
        var pi = 0, ti = 0
        var star: (Int, Int)?
        while ti < t.count {
            if pi < p.count, p[pi] == "?" || p[pi] == t[ti] {
                pi += 1
                ti += 1
            } else if pi < p.count, p[pi] == "*" {
                star = (pi, ti)
                pi += 1
            } else if case let (sp, st)? = star {
                pi = sp + 1
                ti = st + 1
                star = (sp, st + 1)
            } else {
                return false
            }
        }
        return p[pi...].allSatisfy { $0 == "*" }
    }
}
