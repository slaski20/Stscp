// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// The cleanup sheet's state (port of `ui/cleanup.rs`).
@MainActor
final class CleanupModel: ObservableObject {
    struct Row: Identifiable {
        let item: Cleanup.PlanItem
        var chosen = true
        var id: String { item.id }
    }

    @Published var folder: String
    @Published var question = ""
    @Published private(set) var overview = ""
    @Published private(set) var overviewIsError = false
    @Published private(set) var summary = ""
    @Published private(set) var summaryIsError = false
    @Published private(set) var isRunning = false
    @Published private(set) var hasReport = false
    @Published var rows: [Row] = []
    @Published private(set) var sentNote = ""

    let mode: Cleanup.Mode
    let languageModel: (any LanguageModel)?
    let setupHint: String
    private let session: SSHSession
    private var home: String?
    private let utcOffsetMinutes: Int
    private var report: Cleanup.Report?
    private var task: Task<Void, Never>?

    init(mode: Cleanup.Mode, session: SSHSession, folder: String, home: String?, utcOffsetMinutes: Int) {
        do {
            languageModel = try AssistantSettings.currentModel()
            setupHint = ""
        } catch {
            languageModel = nil
            setupHint = error.localizedDescription
        }
        self.mode = mode
        self.session = session
        self.folder = folder
        self.home = home
        self.utcOffsetMinutes = utcOffsetMinutes
    }

    var chosen: [Cleanup.PlanItem] { rows.filter(\.chosen).map(\.item) }

    func scan() {
        let rawPath = folder.trimmingCharacters(in: .whitespaces)
        task?.cancel()
        rows = []
        summary = ""
        report = nil
        hasReport = false
        overviewIsError = false
        isRunning = true
        overview = "Scanning… (large folders take a while)"
        let (mode, session, offset) = (self.mode, self.session, utcOffsetMinutes)
        task = Task {
            var path = rawPath
            if self.home == nil { self.home = try? await session.remoteHomeDirectory() }
            let knownHome = self.home
            if path == "~" { path = knownHome ?? "/" }
            if path.hasPrefix("~/") { path = RemotePath.join(knownHome ?? "/", String(path.dropFirst(2))) }
            guard path.hasPrefix("/") else {
                overview = "Enter an absolute folder on the server."
                overviewIsError = true
                isRunning = false
                return
            }
            let exclusions = AIExclusions.current()
            do {
                let text: String
                let scanned: Cleanup.Report
                switch mode {
                case .space:
                    let usage = try await session.diskUsage(path)
                    text = Self.overview(usage)
                    scanned = DiskUsage.report(usage, exclusions: exclusions, home: knownHome, utcOffsetMinutes: offset)
                case .duplicates:
                    let found = try await session.scanDuplicates(path)
                    text = Self.overview(found)
                    scanned = Duplicates.report(found, exclusions: exclusions, home: knownHome, utcOffsetMinutes: offset)
                }
                guard !Task.isCancelled else { return }
                overview = scanned.candidates.isEmpty ? text + "\nNothing to propose." : text
                report = scanned
                hasReport = !scanned.candidates.isEmpty
            } catch {
                guard !Task.isCancelled else { return }
                overview = error.localizedDescription
                overviewIsError = true
            }
            isRunning = false
        }
    }

    func ask() {
        guard let languageModel, let report else { return }
        task?.cancel()
        rows = []
        summaryIsError = false
        summary = "Asking \(languageModel.name)…"
        isRunning = true
        let (mode, question) = (self.mode, self.question)
        task = Task {
            do {
                let answer = try await Cleanup.propose(languageModel, mode: mode, report: report, question: question,
                                                       language: ClaudeAPI.userLanguage)
                guard !Task.isCancelled else { return }
                sentNote = "Sent the scan result to \(languageModel.destination). Check every item before you move it."
                switch answer {
                case .value(let plan):
                    summary = plan.items.isEmpty && plan.summary.isEmpty ? "Nothing to clean up." : plan.summary
                    rows = plan.items.map { Row(item: $0) }
                case .message(let text):
                    summary = text
                }
            } catch {
                guard !Task.isCancelled, !(error is CancellationError) else { return }
                summary = error.localizedDescription
                summaryIsError = true
            }
            isRunning = false
        }
    }

    func cancel() {
        task?.cancel()
        task = nil
    }

    static func overview(_ usage: DiskUsage.Usage) -> String {
        var lines: [String] = []
        if let fs = usage.filesystem {
            lines.append("Disk \(fs.mount) (\(fs.device)): \(Cleanup.human(fs.used)) of \(Cleanup.human(fs.size)) used, "
                + "\(Cleanup.human(fs.available)) free.")
        }
        if let total = usage.total { lines.append("\(usage.folder) takes \(Cleanup.human(total)).") }
        for (path, size) in usage.folders.prefix(10) { lines.append("  \(Cleanup.human(size))   \(path)") }
        let inFiles = usage.candidates.filter { !$0.isDirectory }.reduce(Int64(0)) { $0 + $1.size }
        lines.append("Found \(usage.candidates.count) cleanup candidates (old logs, dumps, caches, temporary and very "
            + "large files), \(Cleanup.human(inFiles)) in files.")
        return lines.joined(separator: "\n")
    }

    static func overview(_ scan: Duplicates.Scan) -> String {
        var lines = ["\(scan.groups.count) groups of identical files (\(Cleanup.human(scan.wasted)) in extra copies), "
            + "\(scan.emptyFolders.count) empty folders, \(scan.temporary.count) temporary files."]
        for group in scan.groups.prefix(5) {
            let names = group.prefix(3).map(\.path).joined(separator: ", ")
            let more = group.count > 3 ? " and \(group.count - 3) more" : ""
            lines.append("  \(group.count) × \(Cleanup.human(group[0].size)): \(names)\(more)")
        }
        if scan.truncated { lines.append("Only the first \(Duplicates.fileLimit) files were compared.") }
        return lines.joined(separator: "\n")
    }
}

/// "What Takes Space?" and "Duplicates and Junk" (port of `ui/cleanup.rs`). Scan runs fixed,
/// read-only commands and shows the result without the model; Ask for a Plan sends it (minus
/// the AI exclusion list); only Move to Server Trash changes anything, after a question.
struct CleanupView: View {
    @StateObject private var model: CleanupModel
    @State private var confirming = false
    let onTrash: ([String], String) -> Void
    let onClose: () -> Void

    init(mode: Cleanup.Mode, session: SSHSession, folder: String, home: String?, utcOffsetMinutes: Int,
         onTrash: @escaping ([String], String) -> Void, onClose: @escaping () -> Void) {
        _model = StateObject(wrappedValue: CleanupModel(mode: mode, session: session, folder: folder, home: home,
                                                        utcOffsetMinutes: utcOffsetMinutes))
        self.onTrash = onTrash
        self.onClose = onClose
    }

    private var title: String { model.mode == .space ? "What Takes Space?" : "Duplicates and Junk" }

    private var intro: String {
        switch model.mode {
        case .space:
            return "Scan measures the folder and its subfolders on the server (du, df) and looks for old logs, crash "
                + "dumps, caches, temporary files and files over 100 MB (find). It reads names and sizes only."
        case .duplicates:
            return "Scan lists the files in the folder (find) and compares files of the same size by their SHA-256 "
                + "sums, computed on the server; it also finds empty folders and temporary files. Files under 1 KB "
                + "and .git folders are left out."
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title).font(.title3.bold())
            Text(intro).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                TextField("Folder on the server", text: $model.folder)
                    .textFieldStyle(.roundedBorder)
                Button("Scan") { model.scan() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.isRunning)
                if model.isRunning { ProgressView().controlSize(.small) }
            }
            if !model.overview.isEmpty {
                Text(model.overview)
                    .foregroundStyle(model.overviewIsError ? Color.red : Color.primary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                TextField(model.mode == .space ? "Optional, e.g. “what can I safely delete?” or “keep the backups”"
                                               : "Optional, e.g. “keep the copies in Photos”", text: $model.question)
                    .textFieldStyle(.roundedBorder)
                Button("Ask for a Plan") { model.ask() }
                    .disabled(model.languageModel == nil || !model.hasReport || model.isRunning)
            }
            Text(model.sentNote.isEmpty ? privacyNote : model.sentNote)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if !model.summary.isEmpty {
                Text(model.summary)
                    .foregroundStyle(model.summaryIsError ? Color.red : Color.primary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            List($model.rows) { $row in
                Toggle(isOn: $row.chosen) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(row.item.candidate.path).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                        Text(detail(row.item)).font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            .frame(minHeight: 200)
            HStack {
                if !model.rows.isEmpty {
                    let bytes = model.chosen.reduce(Int64(0)) { $0 + $1.candidate.size }
                    Text("\(model.chosen.count) of \(model.rows.count) items chosen, \(Cleanup.human(bytes))")
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Close") {
                    model.cancel()
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
                Button("Move to Server Trash…", role: .destructive) { confirming = true }
                    .disabled(model.chosen.isEmpty)
            }
        }
        .padding(16)
        .frame(width: 760, height: 640)
        .onDisappear { model.cancel() }
        .alert("Move the chosen items to the server trash?", isPresented: $confirming) {
            Button("Move to Server Trash", role: .destructive) {
                let paths = model.chosen.map(\.candidate.path)
                let title = model.mode == .space ? "Clean up \(paths.count) items"
                    : "Remove \(paths.count) duplicates and junk items"
                model.cancel()
                onTrash(paths, title)
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            let bytes = model.chosen.reduce(Int64(0)) { $0 + $1.candidate.size }
            Text("\(model.chosen.count) items (\(Cleanup.human(bytes))) go to the server trash (~/.stscp-trash); Undo "
                + "brings them back. The disk space is freed only after Empty Server Trash.")
        }
    }

    private var privacyNote: String {
        if let languageModel = model.languageModel {
            return "Ask for a Plan sends the scan result (paths, sizes, dates; items on the AI exclusion list are left "
                + "out) to \(languageModel.destination). Nothing is deleted without your approval; approved items go "
                + "to the server trash, and Undo restores them."
        }
        return "The scan works without the assistant. For a plan: \(model.setupHint)"
    }

    private func detail(_ item: Cleanup.PlanItem) -> String {
        let size = item.candidate.category == .emptyFolder ? "empty" : Cleanup.human(item.candidate.size)
        return "\(size) · \(item.candidate.category.label) · \(item.reason)"
    }
}
