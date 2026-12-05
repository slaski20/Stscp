// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// Tabs: every tab is a full commander (its own panels, connection, queue and Undo history) in a
/// native window tab. New Tab (⌘T) opens a commander window and adds it as a tab of the window it
/// was asked from; ⌘W closes a tab, ⌃Tab / ⌃⇧Tab switch tabs (macOS). Port of `ui/tabs.rs`.
@MainActor
enum WindowTabs {
    static let windowID = "commander"

    /// The window the next commander window joins as a tab.
    private static weak var pendingParent: NSWindow?

    static func newTab(_ openWindow: OpenWindowAction) {
        pendingParent = NSApp.keyWindow
        openWindow(id: windowID)
    }

    /// Called by each commander window once it has its `NSWindow`.
    static func adopt(_ window: NSWindow) {
        window.tabbingMode = .preferred
        window.tabbingIdentifier = windowID
        guard let parent = pendingParent, parent !== window, parent.isVisible else { return }
        pendingParent = nil
        parent.addTabbedWindow(window, ordered: .above)
        window.makeKeyAndOrderFront(nil)
    }
}

/// Gives the hosting `NSWindow` to `onWindow` once the view is in one.
struct WindowAccessor: NSViewRepresentable {
    let onWindow: @MainActor (NSWindow) -> Void

    func makeNSView(context: Context) -> AccessorView {
        let view = AccessorView()
        view.onWindow = onWindow
        return view
    }

    func updateNSView(_ nsView: AccessorView, context: Context) {}

    final class AccessorView: NSView {
        var onWindow: (@MainActor (NSWindow) -> Void)?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let window { onWindow?(window) }
        }
    }
}

/// File > New Tab (⌘T); a view so it can use `openWindow`.
struct NewTabCommand: View {
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button("New Tab") { WindowTabs.newTab(openWindow) }
            .keyboardShortcut("t", modifiers: [.command])
    }
}
