// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

/// Arrow-key selection in a file panel: ↑/↓ moves the cursor and selects that row alone,
/// ⇧↑/⇧↓ extends (or shrinks) the selection from the anchor to the cursor, like Finder.
enum KeyboardSelection {
    struct State<ID: Hashable>: Equatable {
        var selection: Set<ID>
        var anchor: ID?
        var cursor: ID?
    }

    /// The state after one arrow step; `delta` is -1 for up and +1 for down. With no cursor the
    /// first step lands on the first (down) or last (up) row.
    static func step<ID: Hashable>(ids: [ID], state: State<ID>, delta: Int, extend: Bool) -> State<ID> {
        guard !ids.isEmpty else { return state }
        let target: Int
        if let cursor = state.cursor, let index = ids.firstIndex(of: cursor) {
            target = min(max(index + delta, 0), ids.count - 1)
        } else {
            target = delta >= 0 ? 0 : ids.count - 1
        }
        let cursor = ids[target]
        guard extend else { return State(selection: [cursor], anchor: cursor, cursor: cursor) }

        let anchor = state.anchor.flatMap { ids.contains($0) ? $0 : nil } ?? state.cursor.flatMap { ids.contains($0) ? $0 : nil } ?? cursor
        let anchorIndex = ids.firstIndex(of: anchor)!
        let range = anchorIndex < target ? anchorIndex...target : target...anchorIndex
        return State(selection: Set(ids[range]), anchor: anchor, cursor: cursor)
    }
}
