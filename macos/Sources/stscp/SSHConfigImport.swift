// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// Reads hosts from `~/.ssh/config` for the Site Manager's import (port of `ssh_config.rs`).
/// Follows OpenSSH's rules where they matter for a site: every `Host` block whose patterns match
/// an alias contributes, the first value of a keyword wins (so `Host *` defaults apply last), and
/// `Include` pulls in other files. `Match` blocks are skipped. Only named hosts (no wildcards)
/// become sites.
enum SSHConfigImport {
    /// One importable host with the settings stscp uses.
    struct Host: Equatable, Identifiable {
        /// The `Host` alias; becomes the site name.
        var alias: String
        /// `HostName`, or the alias itself.
        var hostName: String
        var user: String?
        var port: Int?
        var identityFile: String?
        var proxyJump: String?
        /// Settings stscp cannot carry over (e.g. `ProxyCommand`).
        var notes: [String] = []

        var id: String { alias }

        /// A new site for this host; `localUser` fills a missing `User`.
        func profile(localUser: String = NSUserName()) -> SiteProfile {
            var site = SiteProfile()
            site.name = alias
            site.host = hostName
            site.port = port ?? 22
            site.username = user ?? localUser
            site.identityFile = identityFile ?? ""
            site.proxyJump = proxyJump ?? ""
            return site
        }

        /// Whether a saved site already points at the same account.
        func isSaved(in sites: [SiteProfile], localUser: String = NSUserName()) -> Bool {
            let wanted = profile(localUser: localUser)
            return sites.contains {
                $0.host.lowercased() == wanted.host.lowercased() && $0.username == wanted.username && $0.port == wanted.port
            }
        }
    }

    private struct Block {
        var patterns: [String]
        /// Lower-case keyword and arguments, in file order.
        var options: [(String, [String])] = []

        func matches(_ alias: String) -> Bool {
            var matched = false
            for pattern in patterns {
                if pattern.hasPrefix("!") {
                    if AIExclusions.glob(String(pattern.dropFirst()), alias) { return false }
                } else if AIExclusions.glob(pattern, alias) {
                    matched = true
                }
            }
            return matched
        }
    }

    private static let maxIncludeDepth = 8

    /// Reads `url` (normally `~/.ssh/config`) and the files it includes.
    static func load(_ url: URL, home: String = FileManager.default.homeDirectoryForCurrentUser.path) throws -> [Host] {
        let text: String
        do {
            text = try String(contentsOf: url, encoding: .utf8)
        } catch {
            throw SSHError.commandFailed("Cannot read \(url.path): \(error.localizedDescription)")
        }
        return parse(text, home: home)
    }

    /// Hosts named in `text`, resolved with every block that applies to them.
    static func parse(_ text: String, home: String) -> [Host] {
        var blocks = [Block(patterns: ["*"])]
        var aliases: [String] = []
        read(text, depth: 0, home: home, blocks: &blocks, aliases: &aliases)
        var seen = Set<String>()
        return aliases.filter { seen.insert($0.lowercased()).inserted }.map { resolve($0, blocks: blocks, home: home) }
    }

    /// Splits a line into its keyword and arguments (`Key value`, `Key=value`, `"quoted args"`).
    static func splitLine(_ line: String) -> (String, [String])? {
        let text = line.trimmingCharacters(in: .whitespaces)
        guard !text.isEmpty, !text.hasPrefix("#") else { return nil }
        let end = text.firstIndex { $0.isWhitespace || $0 == "=" } ?? text.endIndex
        let keyword = text[..<end].lowercased()
        var rest = text[end...].drop(while: { $0.isWhitespace })
        if rest.first == "=" { rest = rest.dropFirst().drop(while: { $0.isWhitespace }) }
        var args: [String] = []
        var current = ""
        var quoted = false
        var hasWord = false
        for character in rest {
            if character == "\"" {
                quoted.toggle()
                hasWord = true
            } else if character.isWhitespace, !quoted {
                if hasWord {
                    args.append(current)
                    current = ""
                    hasWord = false
                }
            } else if character == "#", !quoted, !hasWord {
                break
            } else {
                current.append(character)
                hasWord = true
            }
        }
        if hasWord { args.append(current) }
        return (keyword, args)
    }

    private static func read(_ text: String, depth: Int, home: String, blocks: inout [Block], aliases: inout [String]) {
        for line in text.components(separatedBy: .newlines) {
            guard let parsed = splitLine(line) else { continue }
            let (keyword, args) = parsed
            switch keyword {
            case "host":
                aliases += args.filter { !$0.hasPrefix("!") && !$0.contains("*") && !$0.contains("?") }
                blocks.append(Block(patterns: args))
            case "match":
                // Conditions on other things than the name: never applied to an import.
                blocks.append(Block(patterns: []))
            case "include" where depth < maxIncludeDepth:
                let enclosing = blocks.last?.patterns ?? []
                let before = blocks.count
                for pattern in args {
                    for file in includeFiles(pattern, home: home) {
                        if let included = try? String(contentsOfFile: file, encoding: .utf8) {
                            read(included, depth: depth + 1, home: home, blocks: &blocks, aliases: &aliases)
                        }
                    }
                }
                // Back in the including file, its block continues.
                if blocks.count != before { blocks.append(Block(patterns: enclosing)) }
            default:
                if !blocks.isEmpty { blocks[blocks.count - 1].options.append((keyword, args)) }
            }
        }
    }

    /// `Include` paths are relative to `~/.ssh`; a wildcard is allowed in the file name.
    private static func includeFiles(_ pattern: String, home: String) -> [String] {
        let path: String
        if pattern.hasPrefix("~/") {
            path = (home as NSString).appendingPathComponent(String(pattern.dropFirst(2)))
        } else if pattern.hasPrefix("/") {
            path = pattern
        } else {
            path = (home as NSString).appendingPathComponent(".ssh/\(pattern)")
        }
        let name = (path as NSString).lastPathComponent
        guard name.contains("*") || name.contains("?") else { return [path] }
        let folder = (path as NSString).deletingLastPathComponent
        let names = (try? FileManager.default.contentsOfDirectory(atPath: folder)) ?? []
        return names.filter { AIExclusions.glob(name, $0) }.sorted()
            .map { (folder as NSString).appendingPathComponent($0) }
            .filter { file in
                var isDirectory: ObjCBool = false
                return FileManager.default.fileExists(atPath: file, isDirectory: &isDirectory) && !isDirectory.boolValue
            }
    }

    private static func resolve(_ alias: String, blocks: [Block], home: String) -> Host {
        var values: [String: [String]] = [:]
        for block in blocks where block.matches(alias) {
            for (keyword, args) in block.options where values[keyword] == nil && !args.isEmpty {
                values[keyword] = args
            }
        }
        func first(_ key: String) -> String? { values[key]?.first }
        let hostName = first("hostname").map { expandTokens($0, host: alias, user: nil, home: home) } ?? alias
        let user = first("user")
        let identityFile = first("identityfile")
            .flatMap { $0.lowercased() == "none" ? nil : $0 }
            .map { expandTokens($0, host: hostName, user: user, home: home) }
        let proxyJump = values["proxyjump"].map { $0.joined(separator: ",") }.flatMap { $0.lowercased() == "none" ? nil : $0 }
        var notes: [String] = []
        if let command = first("proxycommand"), command.lowercased() != "none", proxyJump == nil {
            notes.append("ProxyCommand is not carried over; set a jump host instead if it uses one.")
        }
        let port = first("port").flatMap(Int.init).flatMap { (1...65535).contains($0) ? $0 : nil }
        return Host(alias: alias, hostName: hostName, user: user, port: port, identityFile: identityFile,
                    proxyJump: proxyJump, notes: notes)
    }

    /// `~`, `%h` (host), `%r` (remote user), `%d` (local home), `%u` (local user) and `%%`.
    private static func expandTokens(_ value: String, host: String, user: String?, home: String) -> String {
        let localUser = NSUserName()
        var value = value
        if value.hasPrefix("~/") {
            let base = home.hasSuffix("/") ? String(home.dropLast()) : home
            value = base + "/" + String(value.dropFirst(2))
        }
        var out = ""
        var iterator = value.makeIterator()
        while let character = iterator.next() {
            guard character == "%" else {
                out.append(character)
                continue
            }
            switch iterator.next() {
            case "h"?: out += host
            case "r"?: out += user ?? localUser
            case "d"?: out += home
            case "u"?: out += localUser
            case "%"?: out += "%"
            case let other?: out += "%\(other)"
            case nil: out += "%"
            }
        }
        return out
    }
}
