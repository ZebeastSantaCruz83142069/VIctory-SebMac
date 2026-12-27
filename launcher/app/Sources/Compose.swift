// SPDX-License-Identifier: GPL-3.0-or-later
// From a profile to what a start is given: only what differs from the tested standard, each name once.

import Foundation

enum Compose {
    struct Result {
        /// In the catalogue's order, then the player's own lines.
        var changes: [Change] = []
        /// Plain sentences for the player: what was left out or adjusted, and why.
        var notes: [String] = []
        /// Settings with at least one switch changed by a final custom line.
        var overridden: Set<String> = []

        /// The in-game overlay for the next launch, including custom switch overrides.
        var modMenu = ModMenu.enabled
        var hasModMenuOverride = false
    }

    /// Apply runtime capabilities after resolving custom lines, without changing the
    /// saved profile. A profile on its own still describes the packaged R7 defaults.
    static func run(_ profile: Profile, for build: Build?) -> Result {
        var result = run(profile)
        if build?.supportsMaxVisuals != true {
            let before = result.changes.count
            result.changes.removeAll { change in
                switch change {
                case .env(let key, _), .unset(let key):
                    return key == "VICTORY_METAL_UPSCALE_QHD" || key == "VICTORY_METAL_CONTACT_RAYS"
                case .xml: return false
                }
            }
            if before != result.changes.count {
                result.overridden.subtract(["display.qhd", "graphics.contactRays"])
                result.notes.append("This build skips 1440p presentation and contact rays. Select a compatible R7 v0.1.7 build to use them.")
            }
        }
        if !ModMenu.available(in: build) {
            result.modMenu = .unavailable
            result.hasModMenuOverride = false
            if result.changes.contains(where: ModMenu.matches) {
                result.changes.removeAll(where: ModMenu.matches)
                result.overridden.remove(ModMenu.id)
                result.notes.append(ModMenu.requirement)
            }
        }
        return result
    }

    static func run(_ profile: Profile) -> Result {
        var result = Result()
        var values = Values()
        for id in profile.values.keys.sorted() where Catalogue.byID[id] == nil {
            result.notes.append("This launcher has no setting “\(id)”, so it was left out.")
        }
        for setting in Catalogue.all {
            guard let value = profile.values[setting.id] else { continue }
            guard let clean = Catalogue.clean(setting, value) else {
                result.notes.append("“\(setting.title)” does not take the value “\(value.prefix(40))”. The standard value is used.")
                continue
            }
            if clean != setting.standard { values[setting.id] = clean }
        }

        let output = Catalogue.value(Catalogue.outputID, values), size = Catalogue.value(Catalogue.renderID, values)
        let fitted = Catalogue.fitted(size, to: output)
        if fitted != size {
            values[Catalogue.renderID] = fitted == Catalogue.standardRender ? nil : fitted
            result.notes.append("A 3D picture of \(shown(size)) does not fit the output size \(shown(output)). \(shown(fitted)) is used, the nearest one that does.")
        }

        var list = Changes()
        var sources: [Change: Set<String>] = [:]
        // What cannot act (generated frames' repairs with generated frames off) is not passed on: a start stays as near
        // to the tested one as the player's choices allow.
        for setting in Catalogue.all {
            guard let value = values[setting.id], Catalogue.acts(setting, values) else { continue }
            for change in setting.emit(value, values) {
                list.add(change)
                if !profile.extra.isEmpty { sources[change, default: []].insert(setting.id) }
            }
        }
        let beforeOverrides = list.all
        for line in profile.extra {
            let line = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if line.isEmpty || line.hasPrefix("#") { continue }
            if let change = OwnLine.parse(line) {
                list.add(change)
                if ModMenu.matches(change) { result.hasModMenuOverride = true }
            } else {
                result.notes.append("Your line “\(line.prefix(60))” was left out. \(OwnLine.problem(line) ?? "")")
            }
        }
        result.changes = list.all
        if let change = result.changes.last(where: ModMenu.matches) { result.modMenu = ModMenu.state(for: change) }
        if !sources.isEmpty {
            for replaced in Set(beforeOverrides).subtracting(result.changes) {
                result.overridden.formUnion(sources[replaced] ?? [])
            }
        }
        return result
    }

    /// The options file for start.sh: a line NAME=value or -NAME for each switch.
    static func optionsFile(_ result: Result) -> String {
        result.changes.compactMap { change -> String? in
            switch change {
            case .env(let name, let value): "\(name)=\(value)\n"
            case .unset(let name): "-\(name)\n"
            case .xml: nil
            }
        }.joined()
    }

    /// The game's own settings for `GameSettings.apply`: a line key=value for each.
    static func gameFile(_ result: Result) -> String {
        result.changes.compactMap { change -> String? in
            if case .xml(let key, let value) = change { "\(key)=\(value)\n" } else { nil }
        }.joined()
    }

    private static func shown(_ size: String) -> String { size.replacingOccurrences(of: "x", with: " × ") }

    /// Changes in the order they came, each name once: the later one wins and stands at its own place.
    private struct Changes {
        private(set) var all: [Change] = []

        mutating func add(_ change: Change) {
            all.removeAll { Self.name($0) == Self.name(change) }
            all.append(change)
        }

        private static func name(_ change: Change) -> String {
            switch change {
            case .env(let name, _), .unset(let name): name
            case .xml(let key, _): "xml:\(key)"
            }
        }
    }
}
