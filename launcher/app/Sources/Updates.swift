// SPDX-License-Identifier: GPL-3.0-or-later
// Looks for a newer release among the project's releases on GitHub. It asks only when the player presses the button on the
// page Builds, sends nothing about the player or the Mac, and downloads nothing: links open in the browser.

import Foundation
import Observation

/// Parse a Git tag independently of the project’s release order. V1.05 parses as 1.0.5.
struct ReleaseNumber: Comparable, Hashable {
    let major: Int, minor: Int, patch: Int

    static let first = ReleaseNumber(0, 1, 6)

    /// V1.05 was published as v0.1.5. Older 1.0 tags predate the 0.1 series.
    /// The v1.0.6 development build and the v0.1.6 release represent the same update.
    var updateOrder: Self {
        if self == Self(1, 0, 6) { return .first }
        if major == 1 && minor == 0 && patch < 6 { return Self(0, 1, 5) }
        return self
    }

    init(_ major: Int, _ minor: Int, _ patch: Int) { (self.major, self.minor, self.patch) = (major, minor, patch) }

    init?(tag: String) {
        if let whole = tag.wholeMatch(of: #/[vV]?([0-9]{1,4})\.([0-9]{1,4})\.([0-9]{1,4})/#) {
            self.init(Int(whole.1)!, Int(whole.2)!, Int(whole.3)!)
        } else if let short = tag.wholeMatch(of: #/[vV]?([0-9]{1,4})\.([0-9])([0-9])/#) {
            self.init(Int(short.1)!, Int(short.2)!, Int(short.3)!)
        } else if let round = tag.wholeMatch(of: #/[vV]?([0-9]{1,4})\.([0-9])/#) {
            self.init(Int(round.1)!, Int(round.2)!, 0)
        } else {
            return nil
        }
    }

    static func < (a: Self, b: Self) -> Bool { (a.major, a.minor, a.patch) < (b.major, b.minor, b.patch) }
}

struct Release: Equatable {
    let tag: String
    let number: ReleaseNumber
    var published: Date?
    /// The launcher and source for this Mac. Nil: the release has no such file.
    var file: String?
    var bytes: Int64?

    // Built from the project's pinned address and checked names, never taken from the answer.
    var page: URL { ProjectLink.github.url.appending(path: "releases/tag/\(tag)") }
    var download: URL? { file.map { ProjectLink.github.url.appending(path: "releases/download/\(tag)/\($0)") } }

    /// GitHub's list of releases: the newest by number that is finished, public and later than `installed`.
    static func newest(in answer: Data, after installed: String) throws -> Release? {
        struct Entry: Decodable {
            struct Asset: Decodable { var name: String; var size: Int64? }
            var tag_name: String
            var draft: Bool?
            var prerelease: Bool?
            var published_at: String?
            var assets: [Asset]?
        }
        let own = ReleaseNumber(tag: installed)?.updateOrder ?? .first
        return try JSONDecoder().decode([Entry].self, from: answer).compactMap { entry -> Release? in
            guard entry.draft != true, entry.prerelease != true, let number = ReleaseNumber(tag: entry.tag_name),
                number.updateOrder >= .first, number.updateOrder > own
            else { return nil }
            let file = entry.assets?.first { $0.name == "VIctory-SebMac-\(entry.tag_name)-macOS-arm64.zip" }
            return Release(tag: entry.tag_name, number: number, published: entry.published_at.flatMap { try? Date($0, strategy: .iso8601) },
                           file: file?.name, bytes: file?.size)
        }
        .max { $0.number.updateOrder < $1.number.updateOrder }
    }
}

@MainActor @Observable
final class Updates {
    enum Problem: Equatable { case offline, busy, missing, unreadable }

    enum State: Equatable {
        case idle, checking
        /// Nothing later was released.
        case current
        case available(Release)
        case failed(Problem)
    }

    private(set) var state = State.idle

    /// An answer and its HTTP status. Tests put a stand-in here.
    typealias Fetch = @Sendable (URLRequest) async throws -> (Data, Int)
    @ObservationIgnored var fetch: Fetch = { try await Updates.ask($0) }

    /// The release the launcher came with. The builds on this Mac may be older; that is for the list to show.
    nonisolated static var installed: String { Builds.releases[0] }

    nonisolated static let request: URLRequest = {
        let path = ProjectLink.github.url.path()
        var request = URLRequest(url: URL(string: "https://api.github.com/repos\(path)/releases?per_page=50")!)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("2022-11-28", forHTTPHeaderField: "X-GitHub-Api-Version")
        // GitHub refuses a request without a name. This one says nothing about the Mac, unlike the system's own.
        request.setValue("VIctory-Launcher", forHTTPHeaderField: "User-Agent")
        return request
    }()

    func check() async {
        guard state != .checking else { return }
        state = .checking
        state = await look()
    }

    private func look() async -> State {
        guard let (answer, status) = try? await fetch(Self.request) else { return .failed(.offline) }
        switch status {
        case 200:
            do { return try Release.newest(in: answer, after: Self.installed).map(State.available) ?? .current }
            catch { return .failed(.unreadable) }
        case 403, 429: return .failed(.busy)
        case 404: return .failed(.missing)
        default: return .failed(.unreadable)
        }
    }

    /// One request, with no cookies, cache or saved credentials.
    private nonisolated static func ask(_ request: URLRequest) async throws -> (Data, Int) {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 15
        configuration.timeoutIntervalForResource = 30
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.urlCache = nil
        let session = URLSession(configuration: configuration, delegate: Fence(), delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }
        let (data, response) = try await session.data(for: request)
        return (data, (response as? HTTPURLResponse)?.statusCode ?? 0)
    }

    /// A renamed project answers with a redirect. It may lead to GitHub's own interface and nowhere else.
    private final class Fence: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                        newRequest request: URLRequest) async -> URLRequest? {
            request.url?.scheme == "https" && request.url?.host() == "api.github.com" ? request : nil
        }
    }
}
