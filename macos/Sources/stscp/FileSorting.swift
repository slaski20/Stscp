// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

/// Column sorting shared by both panels (the Linux port mirrors this in `sorting.rs`).
/// Folders always stay above files; the chosen column orders each group, with the name
/// breaking ties.
enum FileSortKey: Equatable {
    case name
    case size
    case modified
    /// The fourth column: the kind locally, the permissions remotely.
    case kind
}

struct FileSortOrder: Equatable {
    var key: FileSortKey = .name
    var ascending = true

    /// Clicking the current column flips its direction; another column starts ascending.
    func toggled(_ key: FileSortKey) -> FileSortOrder {
        key == self.key ? FileSortOrder(key: key, ascending: !ascending) : FileSortOrder(key: key, ascending: true)
    }
}

protocol FileSortable {
    var sortName: String { get }
    var sortIsDirectory: Bool { get }
    var sortSize: Int64? { get }
    /// Any value that orders chronologically; `nil` sorts before every date.
    func sortModified(today: FileSorting.Day) -> Int64?
    var sortKind: String { get }
}

extension Array where Element: FileSortable {
    func sorted(by order: FileSortOrder) -> [Element] {
        let today = FileSorting.today
        return sorted { FileSorting.precedes($0, $1, order, today: today) }
    }
}

enum FileSorting {
    typealias Day = (year: Int, month: Int, day: Int)

    static func precedes<T: FileSortable>(_ lhs: T, _ rhs: T, _ order: FileSortOrder, today: Day) -> Bool {
        if lhs.sortIsDirectory != rhs.sortIsDirectory { return lhs.sortIsDirectory }
        var result = primary(lhs, rhs, order.key, today)
        if result == .orderedSame { result = lhs.sortName.localizedStandardCompare(rhs.sortName) }
        return order.ascending ? result == .orderedAscending : result == .orderedDescending
    }

    private static func primary<T: FileSortable>(_ lhs: T, _ rhs: T, _ key: FileSortKey, _ today: Day) -> ComparisonResult {
        switch key {
        case .name: return lhs.sortName.localizedStandardCompare(rhs.sortName)
        case .size: return compare(lhs.sortSize, rhs.sortSize)
        case .modified: return compare(lhs.sortModified(today: today), rhs.sortModified(today: today))
        case .kind: return lhs.sortKind.localizedStandardCompare(rhs.sortKind)
        }
    }

    private static func compare(_ lhs: Int64?, _ rhs: Int64?) -> ComparisonResult {
        let (a, b) = (lhs ?? .min, rhs ?? .min)
        return a == b ? .orderedSame : (a < b ? .orderedAscending : .orderedDescending)
    }

    private static let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]

    /// Turns an `ls -l` date ("Nov 13 10:15" or "Nov 13 2025") into a sortable number.
    /// Times without a year are within the last six months, so a date after `today`
    /// belongs to the previous year.
    static func lsDateKey(_ raw: String, today: Day) -> Int64? {
        let parts = raw.split(whereSeparator: \.isWhitespace)
        guard parts.count == 3,
              let monthIndex = months.firstIndex(of: parts[0].lowercased()),
              let day = Int(parts[1]) else { return nil }
        let month = monthIndex + 1
        let year: Int
        var minutes = 0
        let time = parts[2].split(separator: ":")
        if time.count == 2 {
            guard let hours = Int(time[0]), let mins = Int(time[1]) else { return nil }
            minutes = hours * 60 + mins
            // A day of slack absorbs time-zone differences between client and server.
            let ahead = month > today.month || (month == today.month && day > today.day + 1)
            year = ahead ? today.year - 1 : today.year
        } else {
            guard let explicit = Int(parts[2]) else { return nil }
            year = explicit
        }
        return Int64(((year * 100 + month) * 100 + day) * 10_000 + minutes)
    }

    static var today: Day {
        let parts = Calendar.current.dateComponents([.year, .month, .day], from: Date())
        return (parts.year ?? 1970, parts.month ?? 1, parts.day ?? 1)
    }
}

/// A clickable column title that shows the current sort direction.
struct SortableColumnTitle: View {
    let title: String
    let key: FileSortKey
    @Binding var order: FileSortOrder
    var alignment: Alignment = .leading

    var body: some View {
        Button {
            order = order.toggled(key)
        } label: {
            HStack(spacing: 3) {
                if alignment == .trailing { Spacer(minLength: 0) }
                Text(title)
                if order.key == key {
                    Image(systemName: order.ascending ? "chevron.up" : "chevron.down")
                        .font(.caption2.weight(.semibold))
                }
                if alignment != .trailing { Spacer(minLength: 0) }
            }
            .foregroundStyle(order.key == key ? Color.primary : Color.secondary)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("Sort by \(title)")
    }
}
