// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import SwiftUI
import AppKit

/// What the quick view panel should show.
enum QuickViewTarget: Equatable {
    case nothing
    case local(URL, isDirectory: Bool, stamp: String)
    case remote(SSHSession, path: String, isDirectory: Bool, size: Int64?, stamp: String)

    /// Changes when the shown item or its listing (size, time) changes.
    var key: String {
        switch self {
        case .nothing: return ""
        case .local(let url, _, let stamp): return "l:\(url.path):\(stamp)"
        case .remote(let session, let path, _, _, let stamp): return "r:\(ObjectIdentifier(session).hashValue):\(path):\(stamp)"
        }
    }

    var name: String {
        switch self {
        case .nothing: return ""
        case .local(let url, _, _): return url.lastPathComponent
        case .remote(_, let path, _, _, _): return (path as NSString).lastPathComponent
        }
    }

    static func == (lhs: QuickViewTarget, rhs: QuickViewTarget) -> Bool { lhs.key == rhs.key }
}

/// The quick view panel under the file panels (⌘Y; port of `ui/quick_view.rs`): it follows the
/// selection of the active panel and shows text and logs (logs from their end) or images, without
/// an external editor. Remote files are read with a bounded `head`/`tail`; remote images are
/// downloaded into a private temporary folder that is removed right after loading.
struct QuickViewPanel: View {
    let target: QuickViewTarget

    private enum Content {
        case text(String, note: String, atEnd: Bool)
        case image(NSImage, note: String)
        case message(String)
    }

    @State private var content = Content.message("Select a file to see it here.")

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text(target.name.isEmpty ? "Quick View" : target.name)
                    .font(.headline)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text(note).font(.caption).foregroundStyle(.secondary)
                Spacer()
            }
            switch content {
            case .text(let text, _, let atEnd):
                ReadOnlyTextView(text: text, scrollToEnd: atEnd)
            case .image(let image, _):
                Image(nsImage: image)
                    .resizable()
                    .scaledToFit()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .message(let message):
                Text(message)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .frame(minHeight: 140, idealHeight: 240)
        .task(id: target.key) {
            // A short pause keeps moving through a list quick.
            try? await Task.sleep(nanoseconds: 120_000_000)
            guard !Task.isCancelled else { return }
            let loaded = await Self.load(target)
            guard !Task.isCancelled else { return }
            content = loaded
        }
    }

    private var note: String {
        switch content {
        case .text(_, let note, _), .image(_, let note): return note
        case .message: return ""
        }
    }

    private static func load(_ target: QuickViewTarget) async -> Content {
        let name = target.name
        let fromEnd = QuickView.readsFromEnd(name)
        let format = { (bytes: Int64) in ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file) }
        switch target {
        case .nothing:
            return .message("Select a file to see it here.")
        case .local(_, true, _), .remote(_, _, true, _, _):
            return .message("A folder. Open it to see what is inside.")
        case .local(let url, _, _):
            if QuickView.kind(name) == .image {
                let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value ?? 0
                guard size <= QuickView.imageLimit else {
                    return .message("This image is too large for the quick view (\(format(size))).")
                }
                return image(at: url, note: format(size), temporary: false)
            }
            do {
                let (text, size) = try await Task.detached { try QuickView.readLocal(url, fromEnd: fromEnd) }.value
                let shown = try QuickView.text(text, size: size, fromEnd: fromEnd)
                return .text(shown, note: QuickView.note(size: size, shown: text.utf8.count, fromEnd: fromEnd), atEnd: fromEnd)
            } catch {
                return .message(error.localizedDescription)
            }
        case .remote(let session, let path, _, let size, _):
            do {
                if QuickView.kind(name) == .image {
                    if let size, size > QuickView.imageLimit {
                        return .message("This image is too large for the quick view (\(format(size))).")
                    }
                    let copy = try await session.downloadPreviewCopy(of: path)
                    return image(at: copy, note: size.map(format) ?? "", temporary: true)
                }
                let (text, total) = try await session.readSample(path, maxBytes: QuickView.textLimit, fromEnd: fromEnd)
                let shown = try QuickView.text(text, size: total, fromEnd: fromEnd)
                return .text(shown, note: QuickView.note(size: total, shown: text.utf8.count, fromEnd: fromEnd), atEnd: fromEnd)
            } catch {
                return .message(error.localizedDescription)
            }
        }
    }

    private static func image(at url: URL, note: String, temporary: Bool) -> Content {
        defer { if temporary { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) } }
        guard let data = try? Data(contentsOf: url), let image = NSImage(data: data) else {
            return .message("This image format cannot be shown.")
        }
        let size = image.representations.first.map { "\($0.pixelsWide) × \($0.pixelsHigh) px" } ?? ""
        return .image(image, note: [note, size].filter { !$0.isEmpty }.joined(separator: ", "))
    }
}

/// A read-only, selectable monospaced text view that handles large text quickly.
private struct ReadOnlyTextView: NSViewRepresentable {
    let text: String
    let scrollToEnd: Bool

    func makeNSView(context: Context) -> NSScrollView {
        let scrollView = NSTextView.scrollableTextView()
        if let textView = scrollView.documentView as? NSTextView {
            textView.isEditable = false
            textView.isSelectable = true
            textView.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
            textView.textContainerInset = NSSize(width: 4, height: 4)
        }
        return scrollView
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let textView = scrollView.documentView as? NSTextView, textView.string != text else { return }
        textView.string = text
        if scrollToEnd {
            textView.scrollToEndOfDocument(nil)
        } else {
            textView.scrollToBeginningOfDocument(nil)
        }
    }
}
