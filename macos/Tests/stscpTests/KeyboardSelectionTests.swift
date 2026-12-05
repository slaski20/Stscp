// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Testing
@testable import stscp

private let ids = ["a", "b", "c", "d", "e"]
private typealias State = KeyboardSelection.State<String>

private func press(_ state: State, _ delta: Int, shift: Bool = false) -> State {
    KeyboardSelection.step(ids: ids, state: state, delta: delta, extend: shift)
}

@Test func arrowWithoutCursorStartsAtTheEdge() {
    let empty = State(selection: [], anchor: nil, cursor: nil)
    #expect(press(empty, 1).selection == ["a"])
    #expect(press(empty, -1).selection == ["e"])
}

@Test func plainArrowMovesASingleSelectionAndStopsAtTheEnds() {
    var state = State(selection: ["b"], anchor: "b", cursor: "b")
    state = press(state, 1)
    #expect(state == State(selection: ["c"], anchor: "c", cursor: "c"))
    state = press(press(press(state, 1), 1), 1)
    #expect(state.selection == ["e"])
    state = press(State(selection: ["a"], anchor: "a", cursor: "a"), -1)
    #expect(state.selection == ["a"])
}

@Test func shiftArrowExtendsDownAndUpFromTheAnchor() {
    var state = State(selection: ["b"], anchor: "b", cursor: "b")
    state = press(press(state, 1, shift: true), 1, shift: true)
    #expect(state == State(selection: ["b", "c", "d"], anchor: "b", cursor: "d"))
    // Going back up shrinks the range, then grows it above the anchor.
    state = press(press(press(state, -1, shift: true), -1, shift: true), -1, shift: true)
    #expect(state == State(selection: ["a", "b"], anchor: "b", cursor: "a"))
}

@Test func shiftArrowAfterAClickUsesTheClickedRowAsAnchor() {
    let clicked = State(selection: ["c"], anchor: "c", cursor: "c")
    #expect(press(clicked, -1, shift: true).selection == ["b", "c"])
}

@Test func staleCursorAndAnchorAreIgnoredAfterTheListChanges() {
    let stale = State(selection: [], anchor: "gone", cursor: "gone")
    let next = press(stale, 1, shift: true)
    #expect(next == State(selection: ["a"], anchor: "a", cursor: "a"))
}
