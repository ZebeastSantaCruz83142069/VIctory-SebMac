// SPDX-License-Identifier: GPL-3.0-or-later
// The update check: which releases count, what each answer from GitHub leads to, and that nothing is asked unasked.
// GitHub itself is never called from here.

import Foundation

/// Stands in for GitHub and counts what it is asked.
final class GitHub: @unchecked Sendable {
    private let lock = NSLock()
    private var asked: [URLRequest] = []
    private var answer: Result<(Data, Int), Error>

    init(_ body: String = "[]", status: Int = 200) { answer = .success((Data(body.utf8), status)) }

    var requests: [URLRequest] { lock.withLock { asked } }
    func say(_ body: String, status: Int = 200) { lock.withLock { answer = .success((Data(body.utf8), status)) } }
    func fail() { lock.withLock { answer = .failure(URLError(.notConnectedToInternet)) } }

    func fetch(_ request: URLRequest) async throws -> (Data, Int) {
        try lock.withLock {
            asked.append(request)
            return try answer.get()
        }
    }

    static func entry(_ tag: String, _ more: String = "", assets: String = "") -> String {
        #"{"tag_name": "\#(tag)", "draft": false, "prerelease": false, "published_at": "2027-01-03T18:00:52Z"\#(more), "assets": [\#(assets)]}"#
    }

    static func zip(_ tag: String) -> String {
        // Addresses in the answer are not used, so what stands in them must not matter.
        #"{"name": "VIctory-SebMac-\#(tag)-macOS-arm64.zip.sha256", "size": 103}, {"name": "VIctory-SebMac-\#(tag)-macOS-arm64.zip", "size": 9228528, "browser_download_url": "https://example.com/other.zip"}"#
    }
}

@MainActor func updateChecks(_ t: Checks) async throws {
    // Numbers: point by point, not as text, and the short tags of before.
    let numbers: [(String, ReleaseNumber?)] = [
        ("v1.0.6", .init(1, 0, 6)), ("V1.0.6", .init(1, 0, 6)), ("1.0.6", .init(1, 0, 6)), ("v1.0.10", .init(1, 0, 10)),
        ("V1.05", .init(1, 0, 5)), ("v1.00", .init(1, 0, 0)), ("V1.10", .init(1, 1, 0)), ("v2.0", .init(2, 0, 0)), ("v0.1.4", .init(0, 1, 4)),
        ("", nil), ("v1", nil), ("nightly", nil), ("v1.0.7-beta", nil), ("v1.0.7 ", nil), ("v1.0.7/../..", nil), ("v1.0.99999", nil), ("v1.0.6.1", nil), ("v1.005", nil),
    ]
    for (tag, number) in numbers { t.equal(ReleaseNumber(tag: tag), number, "the number of “\(tag)”") }
    t.expect(ReleaseNumber(1, 0, 10) > ReleaseNumber(1, 0, 9) && ReleaseNumber(1, 1, 0) > ReleaseNumber(1, 0, 99) && ReleaseNumber(2, 0, 0) > ReleaseNumber(1, 9, 9), "later numbers are larger")
    t.expect(ReleaseNumber(tag: Builds.releases[0]) != nil, "the launcher's own release has a number")

    func newest(_ entries: [String], after installed: String) throws -> Release? {
        try Release.newest(in: Data("[\(entries.joined(separator: ", "))]".utf8), after: installed)
    }
    let before = ["v0.1.4", "V1.05", "v1.0.2", "v1.0.1", "v1.00"].map { GitHub.entry($0) }
    let last = before + [GitHub.entry("v0.1.6", assets: GitHub.zip("v0.1.6"))]
    let preview = GitHub.entry("v0.1.7", assets: GitHub.zip("v0.1.7"))
        .replacingOccurrences(of: #""prerelease": false"#, with: #""prerelease": true"#)
    let priorFeed = last + [preview]
    let through019 = priorFeed + ["v0.1.8", "v0.1.9"].map { GitHub.entry($0, assets: GitHub.zip($0)) }
    let stableFeed = through019 + ["v0.2.0", "v0.2.2"].map { GitHub.entry($0, assets: GitHub.zip($0)) }
    let publicFeed = stableFeed + [GitHub.entry("v0.2.3", assets: GitHub.zip("v0.2.3"))]
    t.equal(Updates.installed, "v0.2.3", "the launcher names the released package")
    for previous in ["v0.2.2", "v0.2.0", "v0.1.9", "v0.1.8", "v0.1.7", "v0.1.6", "v1.0.6", "V1.05", "v0.1.5", "v0.1.4", "v1.0.2"] {
        let row = try newest(publicFeed, after: previous)
        t.equal(row?.tag, "v0.2.3", "a stable v0.2.3 follows \(previous)")
        t.equal(row?.download?.lastPathComponent, "VIctory-SebMac-v0.2.3-macOS-arm64.zip", "download matches the Git tag")
    }
    t.equal(try newest(priorFeed, after: "v0.1.6"), nil, "the v0.1.7 preview stays off the stable channel")
    for hidden in [GitHub.entry("v0.2.3", assets: GitHub.zip("v0.2.3")).replacingOccurrences(of: #""draft": false"#, with: #""draft": true"#),
                   GitHub.entry("v0.2.3", assets: GitHub.zip("v0.2.3")).replacingOccurrences(of: #""prerelease": false"#, with: #""prerelease": true"#),
                   GitHub.entry("v0.2.3-rc1", assets: GitHub.zip("v0.2.3-rc1"))] {
        let feed = stableFeed + [hidden]
        t.equal(try newest(feed, after: "v0.2.2"), nil, "v0.2.2 ignores unfinished updates")
        for previous in ["v0.1.6", "v0.1.7", "v0.1.8", "v0.1.9", "v0.2.0"] {
            t.equal(try newest(feed, after: previous)?.tag, "v0.2.2", "v0.2.2 remains available to \(previous)")
        }
    }
    t.equal(try newest(publicFeed, after: Updates.installed), nil, "earlier 1.0 tags cannot trigger a downgrade")
    t.equal(try newest(last, after: "v1.0.6"), nil, "the development label and the release are equivalent")
    t.equal(try newest(last + [GitHub.entry("v1.0.6")], after: "v0.1.6"), nil, "the development label cannot prompt an update")
    t.equal(try newest(publicFeed + [GitHub.entry("v0.2.4")], after: Updates.installed)?.tag, "v0.2.4", "next stable tag")
    t.equal(try newest([GitHub.entry("v0.1.10")] + through019, after: "v0.1.8")?.tag, "v0.1.10", "ten comes after nine regardless of feed order")
    t.equal(try newest([GitHub.entry("v0.1.10")] + publicFeed, after: "v0.1.9")?.tag, "v0.2.3", "the new minor version outranks a later patch of the old series")
    t.equal(try newest([GitHub.entry("v0.1.10")], after: Updates.installed), nil, "a patch to the old series cannot prompt a downgrade")
    t.equal(try newest(publicFeed + [GitHub.entry("v1.0.7")], after: Updates.installed)?.tag, "v1.0.7", "later 1.x releases remain eligible")
    t.equal(try newest(before, after: "v1.0.6"), nil, "nothing from before v1.0.6 is an update")
    t.equal(try newest(before, after: "V1.05"), nil, "not for an earlier launcher either")
    t.equal(try newest(before + [GitHub.entry("v1.0.6")], after: "V1.05")?.tag, "v1.0.6", "the first development tag is also recognized")
    t.equal(try newest(before + [GitHub.entry("v1.0.6")], after: "v1.0.6"), nil, "the release that is there is no update")
    t.equal(try newest(["v1.0.9", "v1.0.10", "v1.0.7"].map { GitHub.entry($0) }, after: "v1.0.6")?.tag, "v1.0.10", "the latest one, whatever the order")
    t.equal(try newest([GitHub.entry("v1.0.7")], after: "a name without a number")?.tag, "v1.0.7", "an own release without a number does not hide one")
    t.equal(try newest([GitHub.entry("v1.0.8", #", "draft": true"#).replacingOccurrences(of: #""draft": false, "#, with: ""),
                        GitHub.entry("v1.0.9", #", "prerelease": true"#).replacingOccurrences(of: #""prerelease": false, "#, with: ""),
                        GitHub.entry("v1.0.10-rc1"), GitHub.entry("nightly"), GitHub.entry("v1.0.7")], after: "v1.0.6")?.tag,
            "v1.0.7", "drafts, previews and other tags are left out")
    t.equal(try newest([#"{"tag_name": "v1.0.7"}"#], after: "v1.0.6")?.download, nil, "a release without files has no download")
    t.throwing("an answer that is no list") { _ = try Release.newest(in: Data(#"{"message": "Moved"}"#.utf8), after: "v1.0.6") }

    let project = "https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac"
    let release = try newest([GitHub.entry("v1.0.7", assets: GitHub.zip("v1.0.7"))], after: "v1.0.6")
    t.equal(release?.page.absoluteString, "\(project)/releases/tag/v1.0.7", "the notes are the project's own page")
    t.equal(release?.download?.absoluteString, "\(project)/releases/download/v1.0.7/VIctory-SebMac-v1.0.7-macOS-arm64.zip", "the download is the project's own file")
    t.equal(release?.bytes, 9_228_528, "its size")
    t.equal(release?.published, Date(timeIntervalSince1970: 1_798_999_252), "its day")
    let odd = try newest([GitHub.entry("v1.0.7", assets: #"{"name": "VIctory-SebMac-x/../../y-macOS-arm64.zip", "size": 1}"#)], after: "v1.0.6")
    t.expect(odd != nil && odd?.download == nil, "a file with a path in its name is not offered")

    let mixed = try newest([GitHub.entry("v1.0.7", assets: GitHub.zip("v1.0.6"))], after: "v1.0.6")
    t.expect(mixed != nil && mixed?.download == nil, "a mismatched ZIP cannot be offered as the newer build")

    // What is sent.
    let request = Updates.request
    t.equal(request.url?.absoluteString, "https://api.github.com/repos/ZebeastSantaCruz83142069/VIctory-SebMac/releases?per_page=50", "the project's releases are asked for")
    t.equal(request.httpMethod, "GET", "nothing is written")
    t.equal(request.allHTTPHeaderFields, ["Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28", "User-Agent": "VIctory-Launcher"], "and nothing about the player goes with it")

    // Each answer has its state, and each state its words.
    let github = GitHub(), updates = Updates()
    updates.fetch = { try await github.fetch($0) }
    t.equal(updates.state, .idle, "nothing is looked up by itself")
    var said: [Updates.State] = [.idle, .checking]
    func ask(_ expected: Updates.State, _ what: String) async {
        await updates.check()
        t.equal(updates.state, expected, what)
        said.append(updates.state)
    }
    github.say("[\(before.joined(separator: ", "))]")
    await ask(.current, "only earlier releases: up to date")
    github.say("[]")
    await ask(.current, "no release at all: up to date")
    github.say("[\(GitHub.entry("v9.0.0", assets: GitHub.zip("v9.0.0")))]")
    await updates.check()
    if case .available(let found) = updates.state {
        t.equal(found.tag, "v9.0.0", "a later release is found")
        t.expect(LookWords.facts(found).hasSuffix("MB"), "with its day and size: \(LookWords.facts(found))")
    } else { t.expect(false, "a later release is found: \(updates.state)") }
    said.append(updates.state)
    github.say(#"{"message": "API rate limit exceeded"}"#, status: 403)
    await ask(.failed(.busy), "too many requests")
    github.say("", status: 429)
    await ask(.failed(.busy), "too many requests, said otherwise")
    github.say(#"{"message": "Not Found"}"#, status: 404)
    await ask(.failed(.missing), "no such project")
    github.say("<html>", status: 200)
    await ask(.failed(.unreadable), "an answer that is no list")
    github.say("", status: 502)
    await ask(.failed(.unreadable), "GitHub has trouble")
    github.fail()
    await ask(.failed(.offline), "no connection")
    t.equal(github.requests.count, 9, "one request for each press")
    for state in said {
        let words = LookWords.update(state)
        t.expect(!words.title.isEmpty && words.detail.hasSuffix(".") || state == .checking, "words for \(state)")
    }
    t.expect(LookWords.update(.current).detail.contains(Builds.releases[0]), "it says what is installed")

    // A second press while the first is on its way asks nothing more.
    let slow = GitHub(), both = Updates()
    both.fetch = { request in
        try? await Task.sleep(for: .milliseconds(80))
        return try await slow.fetch(request)
    }
    async let one: Void = both.check()
    try await Task.sleep(for: .milliseconds(20))
    t.equal(both.state, .checking, "the first is on its way")
    await both.check()
    await one
    t.equal(slow.requests.count, 1, "the second press is left out")
    t.equal(both.state, .current, "and the first ends as it should")
}
