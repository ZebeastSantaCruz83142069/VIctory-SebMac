// SPDX-License-Identifier: GPL-3.0-or-later
// Every switch the layer reads, for the page "All switches". The list is Resources/switches.json, made from the source by
// tests/make-switches.py.

import Foundation

struct Switch: Codable, Identifiable, Hashable {
    enum State: String, Codable, CaseIterable {
        /// This build's profile sets it, or a script it starts.
        case used
        /// The source reads it; nobody has said that it helps or harms.
        case open
        /// For the log, for measuring and for tests.
        case tests
        /// Tried and found slower, broken or without effect.
        case refuted

        var title: String {
            switch self {
            case .used: "In use"
            case .open: "Can be tried"
            case .tests: "For tests"
            case .refuted: "Did not help"
            }
        }

        var symbol: String {
            switch self {
            case .used: "checkmark"
            case .open: "questionmark"
            case .tests: "ruler"
            case .refuted: "xmark"
            }
        }
    }

    var name: String
    /// What it does; empty when the source has no words for it.
    var what: String
    var state: State
    /// The values it takes, as they are written.
    var values: [String]?
    /// Its few fixed values, for a menu.
    var choices: [String]?
    /// The value the installed build gives the game; nil when it is not set.
    var installed: String?
    var note: String?
    /// The launcher or the package sets it for its own use: it cannot be changed here.
    var kept: Bool?
    /// The text is the programmer's note in the source, word for word.
    var quoted: Bool?
    /// Where the source reads it.
    var place: String

    var id: String { name }
    var isKept: Bool { kept == true || OwnLine.kept.contains(name) }

    enum CodingKeys: String, CodingKey { case name, what, state, values, choices, installed, note, kept, quoted, place = "where" }
}

enum Switches {
    static let all: [Switch] = (try? load(file)) ?? []

    static var file: URL {
        #if CHECKS
        // The checks run without an app: the source's own list.
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent() / "Resources/switches.json"
        #else
        Bundle.main.bundleURL / "Contents/Resources/switches.json"
        #endif
    }

    static func load(_ file: URL) throws -> [Switch] { try JSONDecoder().decode([Switch].self, from: Data(contentsOf: file)) }

    /// The player's own lines after one switch was set by hand; `change` nil takes its line away. A line goes before the other
    /// pages, and none is written for what the next start gets without it.
    static func lines(of profile: Profile, setting item: Switch, to change: Change?) -> [String] {
        func isIts(_ change: Change?) -> Bool {
            switch change { case .env(item.name, _), .unset(item.name): true; default: false }
        }
        var rest = profile
        rest.extra.removeAll { isIts(OwnLine.parse($0)) }
        guard let change, isIts(change) else { return rest.extra }
        let without = Compose.run(rest).changes.last(where: isIts) ?? item.installed.map { .env(item.name, $0) } ?? .unset(item.name)
        guard change != without else { return rest.extra }
        switch change {
        case .env(let name, let value): return rest.extra + ["\(name)=\(value)"]
        case .unset(let name): return rest.extra + ["-\(name)"]
        case .xml: return rest.extra
        }
    }

    /// Every word has to be in the name or in one of the texts. The best matches come first: those in the name.
    static func find(_ text: String, _ state: Switch.State?, among switches: [Switch]) -> [Switch] {
        let words = text.uppercased().split(whereSeparator: { $0.isWhitespace || $0 == "=" }).map(String.init)
        let some = switches.filter { item in
            (state == nil || item.state == state) && words.allSatisfy { word in
                item.name.contains(word.replacingOccurrences(of: "-", with: "_")) || item.what.uppercased().contains(word) || (item.note ?? "").uppercased().contains(word)
            }
        }
        guard let first = words.first else { return some }
        return some.filter { $0.name.contains(first) } + some.filter { !$0.name.contains(first) }
    }
}
