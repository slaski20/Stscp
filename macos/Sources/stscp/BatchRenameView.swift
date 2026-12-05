// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// The batch rename sheet (⇧F2; port of `ui/batch_rename.rs`): a template, an optional
/// find/replace and a case change, with every old and new name shown before anything changes.
struct BatchRenameView: View {
    /// “on this Mac” or “on the server”.
    let place: String
    /// The selected items in panel order.
    let paths: [String]
    /// Other names in the items' folders.
    let taken: [String: Set<String>]
    /// The home folder on the items' side, for the AI exclusion list.
    let home: String?
    let onRename: ([BatchRename.Row]) -> Void
    let onClose: () -> Void

    @State private var rule = BatchRename.Rule()
    @State private var describe = ""
    @State private var suggesting = false
    @State private var aiNote = ""
    @State private var aiNoteIsError = false
    @State private var languageModel: (any LanguageModel)? = try? AssistantSettings.currentModel()

    private var assistantNote: String {
        guard let languageModel else { return "Suggest Names uses the assistant; set it up in Settings." }
        return "Suggest Names sends only the names of the selected items and your description to "
            + "\(languageModel.destination); files on the AI exclusion list are left out. The suggestions replace the "
            + "template; every name is shown below before anything is renamed."
    }

    private func suggest() {
        guard let languageModel, !suggesting else { return }
        let exclusions = AIExclusions.current()
        let sent = Array(paths.filter { !exclusions.excludes($0, home: home) }.prefix(BatchRename.suggestLimit))
        guard !sent.isEmpty else {
            aiNote = "All selected items are on the AI exclusion list, so nothing was sent."
            return
        }
        let leftOut = paths.count - sent.count
        suggesting = true
        aiNoteIsError = false
        aiNote = "Asking \(languageModel.name)…"
        let request = describe
        Task {
            do {
                switch try await BatchRename.suggest(languageModel, request: request, paths: sent,
                                                     language: ClaudeAPI.userLanguage) {
                case .value(let names):
                    rule.suggested = names
                    let skipped = leftOut > 0 ? " \(leftOut) items were not sent (AI exclusion list)." : ""
                    aiNote = "\(languageModel.name) suggested \(names.count) new names; check them below.\(skipped)"
                case .message(let text):
                    aiNote = text
                }
            } catch {
                aiNote = error.localizedDescription
                aiNoteIsError = true
            }
            suggesting = false
        }
    }

    /// At most this many rows are listed; all of them are renamed.
    private static let shownRows = 500

    private var preview: Result<[BatchRename.Row], Error> {
        Result { try BatchRename.preview(paths, rule: rule, taken: taken) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Rename \(paths.count) items \(place)").font(.title3.bold())
            Form {
                TextField("New name", text: $rule.template)
                Text("[N] name, [E] extension with its dot, [P] folder name, [C] counter, [C:3] counter with 3 digits.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                HStack {
                    TextField("Counter from", value: $rule.counterStart, format: .number)
                    TextField("step", value: $rule.counterStep, format: .number)
                        .frame(width: 120)
                }
                TextField("Find", text: $rule.find, prompt: Text("Text or regular expression (optional)"))
                TextField("Replace with", text: $rule.replace,
                          prompt: Text("Replacement; $1 inserts the first group of a regular expression"))
                HStack(spacing: 16) {
                    Toggle("Regular expression", isOn: $rule.regex)
                    Toggle("Ignore case", isOn: $rule.ignoreCase)
                    Picker("Case", selection: $rule.caseChange) {
                        Text("Keep case").tag(BatchRename.CaseChange.keep)
                        Text("lowercase").tag(BatchRename.CaseChange.lower)
                        Text("UPPERCASE").tag(BatchRename.CaseChange.upper)
                    }
                    .frame(width: 200)
                }
            }
            HStack {
                TextField("Assistant", text: $describe,
                          prompt: Text("Describe the names, e.g. “date first, then the place” (optional)"))
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(suggest)
                Button("Suggest Names", action: suggest)
                    .disabled(languageModel == nil || suggesting)
                if !rule.suggested.isEmpty {
                    Button("Clear Suggestions") {
                        rule.suggested = [:]
                        aiNote = "Suggestions cleared; the template applies again."
                        aiNoteIsError = false
                    }
                }
                if suggesting { ProgressView().controlSize(.small) }
            }
            Text(aiNote.isEmpty ? assistantNote : aiNote)
                .font(.caption)
                .foregroundStyle(aiNoteIsError ? Color.red : Color.secondary)
                .fixedSize(horizontal: false, vertical: true)
            switch preview {
            case .success(let rows):
                List {
                    ForEach(rows.prefix(Self.shownRows)) { row in
                        HStack {
                            Text(row.oldName).lineLimit(1).truncationMode(.middle)
                                .frame(maxWidth: .infinity, alignment: .leading)
                            Text("→")
                            newName(row).frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    if rows.count > Self.shownRows {
                        Text("…and \(rows.count - Self.shownRows) more").foregroundStyle(.secondary)
                    }
                }
                .listStyle(.bordered(alternatesRowBackgrounds: true))
                Text(summary(rows))
                buttons(renamed: rows.filter(\.willRename).count, rows: rows)
            case .failure(let error):
                Spacer()
                Text(error.localizedDescription).foregroundStyle(.red)
                Spacer()
                buttons(renamed: 0, rows: [])
            }
        }
        .padding(16)
        .frame(width: 720, height: 600)
    }

    private func newName(_ row: BatchRename.Row) -> some View {
        Group {
            if let problem = row.problem {
                Text("\(row.newName)  (\(problem))").foregroundStyle(.red)
            } else if row.newName == row.oldName {
                Text("unchanged").foregroundStyle(.secondary)
            } else {
                Text(row.newName)
            }
        }
        .lineLimit(1)
        .truncationMode(.middle)
    }

    private func summary(_ rows: [BatchRename.Row]) -> String {
        let renamed = rows.filter(\.willRename).count
        let problems = rows.filter { $0.problem != nil }.count
        let unchanged = rows.count - renamed - problems
        var parts = ["\(renamed) of \(rows.count) will be renamed"]
        if unchanged > 0 { parts.append("\(unchanged) unchanged") }
        if problems > 0 { parts.append("\(problems) skipped because of a problem") }
        return parts.joined(separator: ", ") + "."
    }

    private func buttons(renamed: Int, rows: [BatchRename.Row]) -> some View {
        HStack {
            Spacer()
            Button("Cancel", action: onClose).keyboardShortcut(.cancelAction)
            Button(renamed == 1 ? "Rename 1 Item" : "Rename \(renamed) Items") { onRename(rows) }
                .keyboardShortcut(.defaultAction)
                .disabled(renamed == 0)
        }
    }
}
