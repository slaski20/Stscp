// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

struct SendToServersRequest: Identifiable {
    let id = UUID()
    let local: [(url: URL, isDirectory: Bool)]
    let sites: [SiteProfile]
    let folder: String
}

/// Send to Servers: local files and folders to the same folder on several saved sites. Preview
/// connects to each server and shows what would be new, replaced (with line changes for text files)
/// or skipped; nothing is sent before Send. Port of `ui/send_many.rs`.
struct SendToServersView: View {
    /// A checked server, connected, with what to send there.
    struct Ready {
        let session: SSHSession
        let items: [(url: URL, planned: MultiServer.Planned)]
    }

    let request: SendToServersRequest
    /// Gets the servers to send to, already connected; the caller disconnects them after their transfers.
    let onSend: ([Ready]) -> Void
    let onClose: () -> Void

    /// Text files up to this size get line counts in the preview.
    nonisolated private static let diffLimit: Int64 = 512 * 1024

    @State private var chosen: Set<SiteProfile.ID> = []
    @State private var passwords: [SiteProfile.ID: String] = [:]
    @State private var folder = ""
    @State private var preview = "Pick the servers and press Preview. stscp connects to each one and shows what would be new, "
        + "replaced or skipped; nothing is sent before you press Send. Replaced files keep their old version on each server "
        + "(right-click > Versions… there)."
    @State private var ready: [Ready] = []
    @State private var checking = false
    @State private var generation = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Send \(RelayView.names(request.local.map(\.url.lastPathComponent))) to several servers")
                .font(.title3.bold())
                .fixedSize(horizontal: false, vertical: true)
            if request.sites.isEmpty {
                Text("No saved sites yet: add them in the Site Manager (⌘⇧S).")
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(request.sites) { site in
                        HStack {
                            Toggle("\(site.name) — \(site.subtitle)", isOn: binding(for: site.id))
                            Spacer()
                            if MultiServer.needsPassword(site) {
                                SecureField("Password", text: Binding(get: { passwords[site.id] ?? "" },
                                                                      set: { passwords[site.id] = $0 }))
                                    .frame(width: 140)
                            }
                        }
                    }
                }
            }
            .frame(maxHeight: 180)
            TextField("Folder on every server (~ is the home folder)", text: $folder)
                .onChange(of: folder) { _ in invalidate() }
            ScrollView {
                Text(preview)
                    .font(.system(.callout, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(minHeight: 180)
            HStack {
                Spacer()
                Button("Cancel") {
                    disconnectAll()
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
                Button("Preview") { Task { await check() } }
                    .disabled(checking)
                Button("Send") {
                    let servers = ready
                    ready = []
                    onSend(servers)
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!ready.contains { $0.items.contains { $0.planned.sends } })
            }
        }
        .padding(20)
        .frame(width: 640, height: 560)
        .onAppear { folder = request.folder }
    }

    private func binding(for id: SiteProfile.ID) -> Binding<Bool> {
        Binding(get: { chosen.contains(id) }, set: { on in
            if on { chosen.insert(id) } else { chosen.remove(id) }
            invalidate()
        })
    }

    /// Any change to the choice makes the preview stale.
    private func invalidate() {
        generation += 1
        disconnectAll()
    }

    private func disconnectAll() {
        let sessions = ready.map(\.session)
        ready = []
        Task { for session in sessions { await session.disconnect() } }
    }

    private func check() async {
        let sites = request.sites.filter { chosen.contains($0.id) }
        guard !sites.isEmpty else {
            preview = "Pick at least one server."
            return
        }
        invalidate()
        let id = generation
        checking = true
        preview = "Checking \(sites.count) server\(sites.count == 1 ? "" : "s")…"
        let folder = self.folder
        let local = request.local
        let work = sites.map { ($0, MultiServer.password(for: $0, typed: passwords[$0.id] ?? "")) }
        let results = await withTaskGroup(of: (Int, SiteProfile, String?, Result<(SSHSession, String, [(url: URL, planned: MultiServer.Planned)]), Error>).self) { group in
            for (index, (site, password)) in work.enumerated() {
                group.addTask {
                    do {
                        let checked = try await Self.checkSite(site, password: password, folder: folder, local: local)
                        return (index, site, password, .success(checked))
                    } catch {
                        return (index, site, password, .failure(error))
                    }
                }
            }
            var all: [(Int, SiteProfile, String?, Result<(SSHSession, String, [(url: URL, planned: MultiServer.Planned)]), Error>)] = []
            for await result in group { all.append(result) }
            return all.sorted { $0.0 < $1.0 }
        }
        checking = false
        guard generation == id else {
            for case (_, _, _, .success(let checked)) in results { await checked.0.disconnect() }
            return
        }
        var text: [String] = []
        var connected: [Ready] = []
        for (_, site, password, result) in results {
            switch result {
            case .success(let (session, folder, items)):
                if let password, site.authMethod == .password { SessionPasswords.shared.set(password, for: site.id) }
                text.append("\(site.name) — \(folder)")
                text += MultiServer.describe(items.map(\.planned)).map { "    " + $0 }
                connected.append(Ready(session: session, items: items))
            case .failure(let error):
                text.append("\(error.localizedDescription)\n    nothing will be sent there")
            }
            text.append("")
        }
        preview = text.joined(separator: "\n")
        ready = connected
    }

    /// One server's preview.
    nonisolated private static func checkSite(_ site: SiteProfile, password: String?, folder: String,
                                  local: [(url: URL, isDirectory: Bool)]) async throws
        -> (SSHSession, String, [(url: URL, planned: MultiServer.Planned)]) {
        let (session, home) = try await MultiServer.connect(site, password: password)
        let folder = MultiServer.resolveFolder(folder, home: home)
        do {
            guard try await session.itemKinds([folder]).first == .directory else {
                throw SSHError.commandFailed("\(site.name): the folder \(folder) does not exist.")
            }
            let names = local.map { (name: $0.url.lastPathComponent, isDirectory: $0.isDirectory) }
            let kinds = try await session.itemKinds(names.map { RemotePath.join(folder, $0.name) })
            var planned = MultiServer.plan(names, folder: folder, kinds: kinds)
            for index in planned.indices where planned[index].action == .replace(nil) {
                let url = local[index].url
                let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value ?? .max
                guard size <= diffLimit, let data = try? Data(contentsOf: url),
                      let server = try? await session.readSample(planned[index].remotePath, maxBytes: Int(diffLimit), fromEnd: false),
                      server.size <= diffLimit else { continue }
                planned[index].action = .replace(MultiServer.changeCounts(server: server.text,
                                                                         local: String(decoding: data, as: UTF8.self)))
            }
            return (session, folder, Array(zip(local.map(\.url), planned)).map { (url: $0.0, planned: $0.1) })
        } catch {
            await session.disconnect()
            if case SSHError.commandFailed = error { throw error }
            throw SSHError.commandFailed("\(site.name): \(error.localizedDescription)")
        }
    }
}
