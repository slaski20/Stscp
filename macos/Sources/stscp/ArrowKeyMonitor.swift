// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// Hands ↑/↓ and ⇧↑/⇧↓ pressed in this window to `onArrow(delta, extend)` (delta -1 up, +1 down).
/// The panels are plain SwiftUI stacks without keyboard focus, so a local event monitor is the
/// reliable way to see the keys. Keys are left alone while a text field is being edited (the
/// path and filter fields), while a sheet is open, and in other windows.
struct ArrowKeyMonitor: NSViewRepresentable {
    /// Also while a text field is being edited (the All Commands search field).
    var whileTyping = false
    let onArrow: @MainActor (Int, Bool) -> Void

    func makeNSView(context: Context) -> MonitorView {
        let view = MonitorView()
        view.onArrow = onArrow
        view.whileTyping = whileTyping
        return view
    }

    func updateNSView(_ nsView: MonitorView, context: Context) {
        nsView.onArrow = onArrow
        nsView.whileTyping = whileTyping
    }

    final class MonitorView: NSView {
        var onArrow: (@MainActor (Int, Bool) -> Void)?
        var whileTyping = false
        private var monitor: Any?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            guard window != nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                // Local monitors run on the main thread; only Sendable values cross into it.
                let (key, flags, number) = (event.keyCode, event.modifierFlags, event.windowNumber)
                let handled = MainActor.assumeIsolated {
                    self?.handle(key: key, flags: flags, windowNumber: number) ?? false
                }
                return handled ? nil : event
            }
        }

        private func handle(key: UInt16, flags: NSEvent.ModifierFlags, windowNumber: Int) -> Bool {
            guard let window, windowNumber == window.windowNumber, window.attachedSheet == nil,
                  whileTyping || !(window.firstResponder is NSText) else { return false }
            let delta: Int
            switch key {
            case 126: delta = -1 // up arrow
            case 125: delta = 1 // down arrow
            default: return false
            }
            let modifiers = flags.intersection(.deviceIndependentFlagsMask)
                .subtracting([.numericPad, .function, .capsLock])
            guard modifiers.isEmpty || modifiers == .shift else { return false }
            onArrow?(delta, modifiers == .shift)
            return true
        }
    }
}
