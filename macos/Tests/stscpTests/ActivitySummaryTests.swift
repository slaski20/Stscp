// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Testing
@testable import stscp

private func record(_ direction: TransferRecord.Direction, _ local: String, _ remote: String) -> TransferRecord {
    TransferRecord(direction: direction, local: local, remote: remote, isDirectory: false, bytes: 1000, seconds: 0.5,
                   compressed: false, isMove: false)
}

private func context(_ patterns: [String] = []) -> ActivitySummary.Context {
    ActivitySummary.Context(parallel: 3, compress: false, host: "example.org", exclusions: AIExclusions(patterns),
                            localHome: "/Users/me", remoteHome: "/home/deploy")
}

private func titles(_ summary: ActivitySummary.Summary) -> [String] {
    summary.tips.map(\.title)
}

@Test func activityEmptyHistorySaysSoWithoutTips() {
    let summary = ActivitySummary.summarize([], journal: [], context: context())
    #expect(summary.lines.first?.hasPrefix("Nothing yet") == true)
    #expect(summary.tips.isEmpty)
}

@Test func activityCountsTransfersAndBytes() {
    var failed = record(.download, "/Users/me/b", "/srv/b")
    failed.error = "scp: /srv/b: No such file or directory"
    let summary = ActivitySummary.summarize([record(.upload, "/Users/me/a", "/srv/a"), failed], journal: [],
                                            context: context())
    #expect(summary.lines[0] == "Transfers: 1 upload, 1 download; 1 failed.")
    #expect(summary.lines[1].hasPrefix("Files of known size: 1.0 KB sent, 0 bytes received"))
    #expect(titles(summary)[0].hasPrefix("1 transfer failed: scp: /srv/b: No such file"))
    #expect(summary.tips[0].detail.contains("Refresh the panel"))
}

@Test func activitySuggestsFolderTransferForFilesSentOneByOne() {
    let records = (0..<ActivitySummary.oneByOneFiles).map {
        record(.upload, "/Users/me/site/\($0).html", "/srv/www/\($0).html")
    }
    let summary = ActivitySummary.summarize(records, journal: [], context: context())
    #expect(titles(summary).contains("10 files from /Users/me/site were copied one by one"))
    #expect(summary.lines.contains("Busiest server folder: /srv/www (10 transfers)."))
}

@Test func activitySuggestsEditForRepeatedUploadsAndSyncForRepeatedFolders() {
    var records = Array(repeating: record(.upload, "/Users/me/app.conf", "/etc/app.conf"),
                        count: ActivitySummary.repeatedUploads)
    let folder = TransferRecord(direction: .upload, local: "/Users/me/site", remote: "/srv/site", isDirectory: true,
                                bytes: nil, seconds: 20, compressed: false, isMove: false)
    records += [folder, folder]
    let found = titles(ActivitySummary.summarize(records, journal: [], context: context()))
    #expect(found.contains("app.conf was uploaded 3 times"))
    #expect(found.contains("The folder site was uploaded 2 times"))
    #expect(found.contains("Folder transfers took 40 s"))
}

@Test func activityDroppedConnectionsSuggestFewerParallelTransfersOnlyAboveTwo() {
    var failed = record(.upload, "/Users/me/a", "/srv/a")
    failed.error = "Connection closed by remote host"
    var ctx = context()
    #expect(titles(ActivitySummary.summarize([failed], journal: [], context: ctx)).contains { $0.contains("dropped connections") })
    ctx.parallel = 2
    #expect(!titles(ActivitySummary.summarize([failed], journal: [], context: ctx)).contains { $0.contains("dropped connections") })
}

@Test func activityJunkAndServerTrashGetTips() {
    let records = [record(.upload, "/Users/me/app/node_modules", "/srv/app/node_modules")]
    let journal = [OperationJournal.Entry(id: 1, title: "Delete 2 items", date: Date(), operations: [
        .trash([.init(original: "/srv/x", trashed: "/t/1"), .init(original: "/srv/y", trashed: "/t/2")]),
    ])]
    let summary = ActivitySummary.summarize(records, journal: journal, context: context())
    #expect(summary.lines.contains("Server changes: 2 items moved to the server trash."))
    #expect(titles(summary).contains("Transfers included node_modules"))
    #expect(titles(summary).contains("2 deleted items are still in the server trash"))
}

@Test func activityExcludedPathsNeverReachTheSummaryOrPrompt() {
    let ctx = context(["~/secret", "*.pem"])
    var records = (0..<ActivitySummary.oneByOneFiles).map {
        record(.upload, "/Users/me/secret/\($0).txt", "/srv/in/\($0).txt")
    }
    var failed = record(.download, "/Users/me/k.pem", "/home/deploy/k.pem")
    failed.error = "scp: /home/deploy/k.pem: Permission denied"
    records.append(failed)
    let summary = ActivitySummary.summarize(records, journal: [], context: ctx)
    let prompt = ActivitySummary.prompt(summary, records: records, journal: [], context: ctx, language: "pl_PL")
    for text in ["\(summary)", prompt] {
        #expect(!text.contains("/Users/me/secret"))
        #expect(!text.contains("k.pem"))
    }
    #expect(prompt.contains(AIExclusions.placeholder))
    #expect(prompt.contains("locale pl_PL"))
}

@Test func activityPromptListsOnlyTheMostRecentTransfers() {
    let ctx = context()
    let records = (0..<(ActivitySummary.promptTransfers + 5)).map { record(.download, "/Users/me/\($0)", "/srv/f\($0)") }
    let summary = ActivitySummary.summarize(records, journal: [], context: ctx)
    let prompt = ActivitySummary.prompt(summary, records: records, journal: [], context: ctx, language: "en_US")
    #expect(!prompt.contains("/srv/f4 "))
    #expect(prompt.contains("/srv/f5 -> /Users/me/5"))
    #expect(prompt.contains("last \(ActivitySummary.promptTransfers)"))
}
