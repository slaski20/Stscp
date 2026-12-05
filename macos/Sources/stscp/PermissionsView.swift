// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// The Permissions dialog (chmod): read, write and execute for owner, group and others, plus
/// the octal form, kept in sync. Port of `ui/permissions.rs`.
struct PermissionsView: View {
    let message: String
    let initialMode: Int
    let onApply: (Int) -> Void
    let onClose: () -> Void

    @State private var mode: Int
    @State private var octalText: String

    init(message: String, initialMode: Int, onApply: @escaping (Int) -> Void, onClose: @escaping () -> Void) {
        self.message = message
        self.initialMode = initialMode
        self.onApply = onApply
        self.onClose = onClose
        _mode = State(initialValue: initialMode & FilePermissions.mask)
        _octalText = State(initialValue: FilePermissions.octal(initialMode))
    }

    private static let classes = [("Owner", 6), ("Group", 3), ("Others", 0)]
    private static let rights = [("Read", 4), ("Write", 2), ("Execute", 1)]

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Permissions")
                .font(.title3.bold())

            Text(message)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 8) {
                GridRow {
                    Text("")
                    ForEach(Self.rights, id: \.0) { right in
                        Text(right.0).foregroundStyle(.secondary)
                    }
                }
                ForEach(Self.classes, id: \.0) { owner in
                    GridRow {
                        Text(owner.0)
                        ForEach(Self.rights, id: \.0) { right in
                            Toggle("", isOn: bit(right.1 << owner.1))
                                .labelsHidden()
                                .toggleStyle(.checkbox)
                                .gridColumnAlignment(.center)
                        }
                    }
                }
            }

            HStack(spacing: 10) {
                Text("Octal")
                TextField("755", text: $octalText)
                    .textFieldStyle(.roundedBorder)
                    .monospaced()
                    .frame(width: 70)
                    .onChange(of: octalText) { text in
                        if let parsed = FilePermissions.parse(octal: text) { mode = parsed }
                    }
                    .onSubmit(apply)
                Text(FilePermissions.symbolic(mode))
                    .monospaced()
                    .foregroundStyle(.secondary)
            }

            if FilePermissions.parse(octal: octalText) == nil {
                Text("Enter up to four octal digits (0–7), e.g. 644 or 755.")
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            HStack {
                Spacer()
                Button("Cancel", action: onClose)
                    .keyboardShortcut(.cancelAction)
                Button("Apply", action: apply)
                    .keyboardShortcut(.defaultAction)
                    .disabled(FilePermissions.parse(octal: octalText) == nil)
            }
        }
        .padding(20)
        .frame(width: 420)
    }

    private func bit(_ value: Int) -> Binding<Bool> {
        Binding(
            get: { mode & value != 0 },
            set: { isOn in
                mode = isOn ? mode | value : mode & ~value
                octalText = FilePermissions.octal(mode)
            }
        )
    }

    private func apply() {
        guard let parsed = FilePermissions.parse(octal: octalText) else { return }
        onApply(parsed)
    }
}
