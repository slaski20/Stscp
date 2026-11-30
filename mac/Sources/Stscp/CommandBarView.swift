// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// The command bar's state (port of `ui/command_bar.rs`): a request in plain words, Claude's
/// progress while it looks around, then the plan with a checkbox per action.
@MainActor
final class CommandBarModel: ObservableObject {
    @Published var request = ""
    @Published private(set) var status = ""
    @Published private(set) var statusIsError = false
    @Published private(set) var isRunning = false
    @Published private(set) var summary = ""
    @Published private(set) var items: [CommandAgent.PlanItem] = []
    @Published var checked = Set<UUID>()
    @Published private(set) var hasPlan = false

    /// `nil` when the assistant is not set up; `setupHint` then says what is missing.
    let languageModel: (any LanguageModel)?
    let setupHint: String
    private var context: CommandAgent.Context
    private let workspace: CommandWorkspace
    private let session: SSHSession?
    private var task: Task<Void, Never>?
    private var resolvedHome = false

    init(context: CommandAgent.Context, session: SSHSession?) {
        do {
            languageModel = try AssistantSettings.currentModel()
            setupHint = ""
        } catch {
            languageModel = nil
            setupHint = error.localizedDescription
        }
        self.context = context
        self.session = session
        self.workspace = LiveCommandWorkspace(session: session)
    }

    var checkedItems: [CommandAgent.PlanItem] { items.filter { checked.contains($0.id) } }

    var runTitle: String {
        switch checkedItems.count {
        case 0: return "Run"
        case 1: return "Run 1 Action"
        case let count: return "Run \(count) Actions"
        }
    }

    var deletesSomething: Bool { checkedItems.contains { $0.kind.isDelete } }

    func start() {
        let request = request.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let languageModel, !request.isEmpty else { return }
        // A new request supersedes one still running.
        task?.cancel()
        items = []
        checked = []
        summary = ""
        hasPlan = false
        statusIsError = false
        isRunning = true
        task = Task {
            // The remote home lets Claude resolve "~"; the panel folder stands in if it is unknown.
            if !resolvedHome, let session, context.remote != nil {
                if let home = try? await session.remoteHomeDirectory() { context.remote?.home = home }
                resolvedHome = true
            }
            do {
                let outcome = try await CommandAgent.plan(model: languageModel, workspace: workspace, context: context,
                                                          request: request, progress: { [weak self] in self?.status = $0 })
                guard !Task.isCancelled else { return }
                switch outcome {
                case .plan(let plan):
                    show(plan)
                case .message(let text):
                    status = text
                }
            } catch {
                guard !Task.isCancelled, !(error is CancellationError) else { return }
                statusIsError = true
                status = error.localizedDescription
            }
            isRunning = false
        }
    }

    private func show(_ plan: CommandAgent.Plan) {
        summary = plan.summary
        items = plan.items
        checked = Set(plan.items.filter { $0.problem == nil }.map(\.id))
        hasPlan = true
        let problems = plan.items.filter { $0.problem != nil }.count
        status = problems == 0
            ? "Check the plan, then press Run."
            : "Check the plan, then press Run. \(problems) action(s) cannot run and are unchecked."
    }

    func cancel() {
        task?.cancel()
        task = nil
    }
}

struct CommandBarView: View {
    @StateObject private var model: CommandBarModel
    let onRun: ([CommandAgent.PlanItem]) -> Void
    let onClose: () -> Void

    init(context: CommandAgent.Context, session: SSHSession?,
         onRun: @escaping ([CommandAgent.PlanItem]) -> Void, onClose: @escaping () -> Void) {
        _model = StateObject(wrappedValue: CommandBarModel(context: context, session: session))
        self.onRun = onRun
        self.onClose = onClose
    }

    private static let examples = "For example: “download the nginx logs from the last 3 days from /var/log/nginx to "
        + "Downloads”, “delete .tmp files older than a week in this folder”, “upload this folder to the server without "
        + "node_modules and .git”."

    var body: some View {
        Group {
            if model.languageModel == nil {
                setup
            } else {
                commandBar
            }
        }
        .onDisappear { model.cancel() }
    }

    private var setup: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Set up the assistant first")
                .font(.title3.bold())
            Text("The command bar turns a request in your own words into a plan of transfers and deletions, using "
                + "Claude or a local Ollama model. \(model.setupHint)")
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Close", action: onClose)
                    .keyboardShortcut(.cancelAction)
                if #available(macOS 14, *) {
                    SettingsLink { Text("Open Settings…") }
                        .keyboardShortcut(.defaultAction)
                } else {
                    Button("Open Settings…") {
                        NSApp.sendAction(Selector(("showSettingsWindow:")), to: nil, from: nil)
                    }
                    .keyboardShortcut(.defaultAction)
                }
            }
        }
        .padding(20)
        .frame(width: 480)
    }

    private var commandBar: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                TextField("What should Stscp do?", text: $model.request)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { model.start() }
                Button("Plan") { model.start() }
                    .disabled(model.isRunning || model.request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            Text(Self.examples)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: 8) {
                if model.isRunning { ProgressView().controlSize(.small) }
                Text(model.status)
                    .foregroundStyle(model.statusIsError ? Color.red : Color.primary)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }

            if !model.summary.isEmpty {
                Text(model.summary)
                    .font(.headline)
                    .fixedSize(horizontal: false, vertical: true)
            }

            List {
                if model.hasPlan, model.items.isEmpty {
                    Text("The plan has no actions.")
                        .foregroundStyle(.secondary)
                }
                ForEach(model.items) { item in
                    PlanItemRow(item: item, isChecked: checkedBinding(item))
                }
            }
            .listStyle(.bordered(alternatesRowBackgrounds: false))
            .frame(minHeight: 220)

            Text("Until you press Run, \(model.languageModel?.name ?? "the model") only lists and searches folders. Your "
                + "request and the file names it looks at go to \(model.languageModel?.destination ?? "the model").")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            HStack {
                Spacer()
                Button("Cancel") {
                    model.cancel()
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
                Button(model.runTitle) {
                    let items = model.checkedItems
                    model.cancel()
                    onClose()
                    onRun(items)
                }
                .buttonStyle(.borderedProminent)
                .tint(model.deletesSomething ? .red : .accentColor)
                .disabled(model.checkedItems.isEmpty)
            }
        }
        .padding(16)
        .frame(width: 720, height: 520)
    }

    private func checkedBinding(_ item: CommandAgent.PlanItem) -> Binding<Bool> {
        Binding(
            get: { model.checked.contains(item.id) },
            set: { isOn in
                if isOn { model.checked.insert(item.id) } else { model.checked.remove(item.id) }
            }
        )
    }
}

private struct PlanItemRow: View {
    let item: CommandAgent.PlanItem
    @Binding var isChecked: Bool

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Toggle("", isOn: $isChecked)
                .toggleStyle(.checkbox)
                .labelsHidden()
                .disabled(item.problem != nil)
            Image(systemName: icon)
                .foregroundStyle(item.kind.isDelete ? Color.red : Color.accentColor)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 2) {
                Text(item.title)
                Text(item.detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                if let problem = item.problem {
                    Text(problem)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.vertical, 2)
    }

    private var icon: String {
        switch item.kind {
        case .download: return "arrow.down.circle"
        case .upload: return "arrow.up.circle"
        case .deleteRemote, .deleteLocal: return "trash"
        }
    }
}
