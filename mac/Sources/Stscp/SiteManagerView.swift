// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

struct SiteManagerView: View {
    @ObservedObject var store: SiteStore
    /// The password is passed only for password sites and is never stored in the profile.
    let onConnect: (SiteProfile, String?) -> Void
    let onClose: () -> Void

    @State private var selectedID: SiteProfile.ID?
    @State private var draft = SiteProfile()
    /// An untouched blank form shown when no site exists; it is not saved until edited.
    @State private var placeholder: SiteProfile?
    /// Kept outside `draft`, so the autosave below can never write it to `sites.json`.
    @State private var password = ""
    @State private var importHosts: ImportRequest?
    @State private var importError: String?

    var body: some View {
        VStack(spacing: 0) {
            Text("Site Manager")
                .font(.title3.bold())
                .padding(12)
            Divider()

            HStack(spacing: 0) {
                sidebar
                Divider()
                detail
            }

            Divider()
            HStack {
                Button("Close", action: onClose)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button("Connect") {
                    store.upsert(draft)
                    onConnect(draft, draft.authMethod == .password ? password : nil)
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!canConnect)
            }
            .padding(12)
        }
        .frame(width: 640, height: 440)
        .onAppear {
            if let first = store.sites.first {
                selectedID = first.id
                draft = first
            } else {
                placeholder = draft
            }
            loadPassword()
        }
        .onChange(of: draft.id) { _ in loadPassword() }
        .sheet(item: $importHosts) { request in
            SSHConfigImportView(hosts: request.hosts, saved: store.sites, onImport: { profiles in
                importHosts = nil
                for profile in profiles { store.upsert(profile) }
                if let first = profiles.first {
                    placeholder = nil
                    draft = first
                    selectedID = first.id
                }
            }, onClose: { importHosts = nil })
        }
        .alert("Nothing to import", isPresented: Binding(get: { importError != nil }, set: { if !$0 { importError = nil } })) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(importError ?? "")
        }
    }

    private var canConnect: Bool {
        draft.isValid && (draft.authMethod == .key || !password.isEmpty)
    }

    private func loadPassword() {
        password = SessionPasswords.shared.password(for: draft.id) ?? ""
    }

    private var sidebar: some View {
        VStack(spacing: 0) {
            List(store.sites, selection: $selectedID) { site in
                VStack(alignment: .leading, spacing: 2) {
                    Text(site.name)
                    Text(site.subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                .tag(site.id)
            }
            .listStyle(.sidebar)
            .onChange(of: selectedID) { id in
                if let id, let site = store.sites.first(where: { $0.id == id }) {
                    draft = site
                }
            }

            Divider()
            HStack(spacing: 4) {
                Button {
                    let new = SiteProfile()
                    store.upsert(new)
                    selectedID = new.id
                    draft = new
                } label: {
                    Image(systemName: "plus")
                }
                .buttonStyle(.borderless)
                .help("Add site")

                Button {
                    guard let id = selectedID, let site = store.sites.first(where: { $0.id == id }) else { return }
                    store.delete(site)
                    SessionPasswords.shared.remove(for: site.id)
                    selectedID = store.sites.first?.id
                    if let first = store.sites.first {
                        draft = first
                    } else {
                        // Without this the autosave below would immediately recreate a "New Site".
                        let blank = SiteProfile()
                        placeholder = blank
                        draft = blank
                    }
                } label: {
                    Image(systemName: "minus")
                }
                .buttonStyle(.borderless)
                .disabled(selectedID == nil)
                .help("Remove site")

                Button {
                    showImport()
                } label: {
                    Image(systemName: "square.and.arrow.down")
                }
                .buttonStyle(.borderless)
                .help("Import hosts from ~/.ssh/config")

                Spacer()
            }
            .padding(8)
        }
        .frame(width: 200)
    }

    private var detail: some View {
        Form {
            Section("Site") {
                TextField("Name", text: $draft.name)
                TextField("Host", text: $draft.host)
                TextField("Port", value: $draft.port, formatter: NumberFormatter())
                TextField("Username", text: $draft.username)
                TextField("Jump host", text: $draft.proxyJump, prompt: Text("Optional: user@bastion.example.com:22"))
                    .help("ProxyJump: connect through this server first. Several jump hosts are separated by commas.")
            }

            Section("Authentication") {
                Picker("Method", selection: $draft.authMethod) {
                    Text("SSH key / agent").tag(AuthMethod.key)
                    Text("Password").tag(AuthMethod.password)
                }
                .pickerStyle(.segmented)

                switch draft.authMethod {
                case .key:
                    Text("Uses SSH keys or ssh-agent. Leave the identity file empty to rely on your default keys / agent.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    HStack {
                        TextField("Identity file (optional)", text: $draft.identityFile)
                        Button("Choose...") { chooseIdentityFile() }
                    }
                case .password:
                    SecureField("Password", text: $password)
                    Text("Kept in memory only until Stscp quits. It is never saved to disk or the Keychain.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Section("Remote Path") {
                TextField("Initial directory (. for home)", text: $draft.remotePath)
            }
        }
        .formStyle(.grouped)
        .onChange(of: draft) { newValue in
            guard newValue != placeholder else { return }
            placeholder = nil
            store.upsert(newValue)
            if selectedID != newValue.id { selectedID = newValue.id }
        }
    }

    /// Lists the named hosts of `~/.ssh/config`; the checked ones become sites.
    private func showImport() {
        let url = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".ssh/config")
        do {
            let hosts = try SSHConfigImport.load(url)
            if hosts.isEmpty {
                importError = "~/.ssh/config names no hosts (only patterns such as Host *)."
            } else {
                importHosts = ImportRequest(hosts: hosts)
            }
        } catch {
            importError = error.localizedDescription
        }
    }

    private func chooseIdentityFile() {
        let panel = NSOpenPanel()
        panel.title = "Choose SSH Private Key"
        panel.allowsMultipleSelection = false
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".ssh")
        if panel.runModal() == .OK, let url = panel.url {
            draft.identityFile = url.path
        }
    }
}

private struct ImportRequest: Identifiable {
    let id = UUID()
    let hosts: [SSHConfigImport.Host]
}

/// The hosts found in `~/.ssh/config`, each with a checkbox; hosts that are already saved start
/// unchecked (port of the import window in `ui/site_manager.rs`).
struct SSHConfigImportView: View {
    let hosts: [SSHConfigImport.Host]
    let saved: [SiteProfile]
    let onImport: ([SiteProfile]) -> Void
    let onClose: () -> Void

    @State private var chosen: Set<String> = []

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Import hosts from ~/.ssh/config").font(.title3.bold())
            Text("Each checked host becomes a site with its host name, user, port, identity file and jump host "
                 + "(ProxyJump). Hosts that are already saved are unchecked.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            List(hosts) { host in
                let profile = host.profile()
                Toggle(isOn: Binding(
                    get: { chosen.contains(host.alias) },
                    set: { if $0 { chosen.insert(host.alias) } else { chosen.remove(host.alias) } }
                )) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(host.alias)
                        Text(subtitle(host, profile))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .disabled(!profile.isValid)
            }
            .listStyle(.bordered(alternatesRowBackgrounds: true))
            HStack {
                Spacer()
                Button("Cancel", action: onClose).keyboardShortcut(.cancelAction)
                Button("Import") {
                    onImport(hosts.filter { chosen.contains($0.alias) }.map { $0.profile() })
                }
                .keyboardShortcut(.defaultAction)
                .disabled(chosen.isEmpty)
            }
        }
        .padding(16)
        .frame(width: 560, height: 480)
        .onAppear {
            chosen = Set(hosts.filter { $0.profile().isValid && !$0.isSaved(in: saved) }.map(\.alias))
        }
    }

    private func subtitle(_ host: SSHConfigImport.Host, _ profile: SiteProfile) -> String {
        var text = profile.subtitle
        if let jump = profile.jump { text += " through \(jump)" }
        if host.isSaved(in: saved) { text += " · already saved" }
        for note in host.notes { text += " · \(note)" }
        return text
    }
}
