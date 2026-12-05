// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// The connected remote panels of all tabs and windows, so Copy to Another Server can offer
/// servers that are already open. Weak references; each `CommanderView` registers its panel.
@MainActor
final class OpenConnections {
    static let shared = OpenConnections()

    private struct Entry {
        weak var model: RemotePanelModel?
    }

    private var entries: [UUID: Entry] = [:]

    func register(_ id: UUID, model: RemotePanelModel) {
        entries[id] = Entry(model: model)
    }

    func unregister(_ id: UUID) {
        entries[id] = nil
    }

    /// Connected servers other than `except`, labeled with the site.
    func others(except: RemotePanelModel) -> [(label: String, session: SSHSession)] {
        entries.values.compactMap { entry in
            guard let model = entry.model, model !== except, model.isConnected, let profile = model.profile else { return nil }
            return ("\(profile.name) — \(profile.subtitle)", model.session)
        }
    }
}

struct RelayRequest: Identifiable {
    let id = UUID()
    let source: SSHSession
    let sourceName: String
    let items: [RemoteFileItem]
    let targets: [Target]
    let folder: String

    enum Target: Identifiable {
        /// A connection open in another tab or window.
        case open(label: String, session: SSHSession)
        case site(SiteProfile)

        var id: String {
            switch self {
            case .open(let label, _): return "open:" + label
            case .site(let site): return "site:" + site.id.uuidString
            }
        }

        var label: String {
            switch self {
            case .open(let label, _): return "\(label) (open in a tab)"
            case .site(let site): return "\(site.name) — \(site.subtitle)"
            }
        }
    }
}

/// Copy to Another Server: picks the target server (a connection open in another tab, or a saved
/// site) and folder for the remote panel's selection. Port of `ui/relay.rs`.
struct RelayView: View {
    let request: RelayRequest
    /// The target, the password typed (password sites), and the folder as typed.
    let onCopy: (RelayRequest.Target, String?, String) -> Void
    let onClose: () -> Void

    @State private var targetID: String?
    @State private var folder = ""
    @State private var password = ""

    private var target: RelayRequest.Target? {
        request.targets.first { $0.id == targetID }
    }

    private var needsPassword: Bool {
        if case .site(let site)? = target { return MultiServer.needsPassword(site) }
        return false
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Copy \(Self.names(request.items.map(\.name))) from \(request.sourceName) to:")
                .font(.title3.bold())
                .fixedSize(horizontal: false, vertical: true)
            if request.targets.isEmpty {
                Text("Add another site in the Site Manager first (⌘⇧S).")
            } else {
                Picker("Server", selection: $targetID) {
                    ForEach(request.targets) { target in
                        Text(target.label).tag(Optional(target.id))
                    }
                }
            }
            TextField("Folder on the target server (~ is its home folder)", text: $folder)
            if needsPassword {
                SecureField("Password for the target server", text: $password)
            }
            Text("The data streams from one server to the other through this Mac without being stored on it. Items that "
                 + "already exist on the target are skipped, never replaced. Both servers need tar.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Cancel", action: onClose).keyboardShortcut(.cancelAction)
                Button("Copy") {
                    guard let target else { return }
                    onCopy(target, needsPassword && !password.isEmpty ? password : nil, folder)
                }
                .keyboardShortcut(.defaultAction)
                .disabled(target == nil)
            }
        }
        .padding(20)
        .frame(width: 520)
        .onAppear {
            folder = request.folder
            targetID = request.targets.first?.id
        }
    }

    static func names(_ names: [String]) -> String {
        names.count <= 3 ? names.joined(separator: ", ") : "\(names.prefix(3).joined(separator: ", ")) and \(names.count - 3) more"
    }
}
