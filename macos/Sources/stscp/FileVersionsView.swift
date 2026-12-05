// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

struct FileVersionsRequest: Identifiable {
    let id = UUID()
    let session: SSHSession
    let path: String
}

/// Versions of a server file: the saved versions, newest first, each compared with the current
/// file, and Restore. Read-only until Restore is confirmed. Port of `ui/versions.rs`.
struct FileVersionsView: View {
    let request: FileVersionsRequest
    let onRestore: (String) -> Void
    let onClose: () -> Void

    /// How much of each side is compared.
    private static let sample = 512 * 1024

    @State private var versions: [FileVersions.Version] = []
    @State private var status = "Loading versions…"
    @State private var selected: FileVersions.Version.ID?
    @State private var lines: [FileVersions.DiffLine] = []
    @State private var note = ""
    @State private var confirmRestore = false

    private var name: String { RemotePath.name(request.path) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Versions of \(name)").font(.title3.bold())
            Text("\(request.path)\nstscp keeps the old content whenever it replaces this file on the server (the newest "
                 + "\(FileVersions.kept) versions, in ~/\(SSHSession.trashFolder)/versions). Pick a version to see how it "
                 + "differs from the current file.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HSplitView {
                List(versions, selection: $selected) { version in
                    VStack(alignment: .leading) {
                        Text(version.saved)
                        Text(ByteCountFormatter.string(fromByteCount: version.size, countStyle: .file))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    .tag(version.id)
                }
                .frame(minWidth: 220, idealWidth: 240)
                ScrollView {
                    VStack(alignment: .leading, spacing: 0) {
                        if !note.isEmpty {
                            Text(note).italic().foregroundStyle(.secondary).padding(.bottom, 8)
                        }
                        ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                            row(line)
                        }
                    }
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(8)
                }
                .frame(minWidth: 420)
            }
            .frame(minHeight: 380)
            HStack {
                Text(status).foregroundStyle(.secondary)
                Spacer()
                Button("Close", action: onClose).keyboardShortcut(.cancelAction)
                Button("Restore This Version…") { confirmRestore = true }
                    .keyboardShortcut(.defaultAction)
                    .disabled(selectedVersion == nil)
            }
        }
        .padding(18)
        .frame(width: 900, height: 600)
        .task { await load() }
        .onChange(of: selected) { _ in Task { await compare() } }
        .alert("Restore \(name) from \(selectedVersion?.saved ?? "")?", isPresented: $confirmRestore) {
            Button("Cancel", role: .cancel) {}
            Button("Restore") {
                if let version = selectedVersion { onRestore(version.path) }
            }
        } message: {
            Text("The file on the server gets this version's content. Its current content is kept as a version too, so "
                 + "Undo (⌥⌘Z) or this window can bring it back.")
        }
    }

    private var selectedVersion: FileVersions.Version? {
        versions.first { $0.id == selected }
    }

    @ViewBuilder
    private func row(_ line: FileVersions.DiffLine) -> some View {
        switch line {
        case .same(let text): Text("  " + text)
        case .removed(let text): Text("- " + text).foregroundStyle(.red)
        case .added(let text): Text("+ " + text).foregroundStyle(.green)
        case .skipped(let count):
            Text("  ⋯ \(count) unchanged line\(count == 1 ? "" : "s")").italic().foregroundStyle(.secondary)
        }
    }

    private func load() async {
        do {
            let found = try await request.session.listVersions(of: request.path)
            versions = found
            status = found.isEmpty ? "No saved versions yet." : "\(found.count) saved version\(found.count == 1 ? "" : "s")"
            if found.isEmpty {
                note = "No versions of this file have been kept yet: stscp saves one whenever it replaces the file on the server."
            }
            selected = found.first?.id
        } catch {
            status = error.localizedDescription
        }
    }

    private func compare() async {
        guard let version = selectedVersion else { return }
        lines = []
        note = "Comparing…"
        let session = request.session
        let old: (text: String, size: Int64)
        do {
            old = try await session.readSample(version.path, maxBytes: Self.sample, fromEnd: false)
        } catch {
            note = "Cannot read this version: \(error.localizedDescription)"
            return
        }
        var current: (text: String, size: Int64) = ("", 0)
        var header = ""
        do {
            current = try await session.readSample(request.path, maxBytes: Self.sample, fromEnd: false)
        } catch {
            header = "The file is not on the server now; everything in the version is shown as removed."
        }
        guard version.id == selected else { return }
        if FileVersions.isBinary(old.text) || FileVersions.isBinary(current.text) {
            let same = old.text == current.text && old.size == current.size
            note = "Binary file: \(ByteCountFormatter.string(fromByteCount: old.size, countStyle: .file)) (version) and "
                + "\(ByteCountFormatter.string(fromByteCount: current.size, countStyle: .file)) (current), "
                + (same ? "same content." : "the content differs.")
            return
        }
        if old.size > Int64(Self.sample) || current.size > Int64(Self.sample) {
            header = "Only the first 512 KB of each are compared."
        }
        guard let diff = FileVersions.diff(old.text, current.text, context: 3) else {
            note = "The files are too long to compare line by line."
            return
        }
        let counts = FileVersions.stats(diff)
        if counts.added == 0, counts.removed == 0 {
            note = "This version has the same content as the current file."
            return
        }
        lines = diff
        note = (header.isEmpty ? "" : header + "\n") + "Since this version: +\(counts.added) −\(counts.removed) lines "
            + "(− only in the version, + only in the current file)."
    }
}
