// SPDX-License-Identifier: GPL-3.0-or-later
// Where profiles and preferences are kept: one small JSON file each in the launcher's own folder. A file that cannot be read is
// set aside and the launcher goes on without it.

import Foundation

enum ProfileStore {
    /// What an import took and what it left out, in words for the player.
    struct Imported: Equatable {
        var profile: Profile
        var notes: [String]
    }

    static var folder: URL { Paths.support / "profiles" }
    static let fileExtension = "victoryprofile"
    /// A profile is a few hundred lines at most. Anything larger is something else.
    static let largestFile = 256 * 1024
    private static var files: FileManager { .default }
    private static var currentFile: URL { Paths.support / "current.json" }
    private static var preferencesFile: URL { Paths.support / "preferences.json" }

    // MARK: Profiles

    /// The presets, then the player's own by name.
    static func all() -> [Profile] {
        let names = ((try? files.contentsOfDirectory(atPath: folder.path)) ?? []).filter { $0.hasSuffix(".json") }.sorted()
        var ids = Set(Presets.every.map(\.id))
        let own = names.compactMap { name -> Profile? in
            guard var profile = read(folder / name, usual: Profile(name: ""), needs: ["id", "name", "values"]) else { return nil }
            // A file is named after its profile's identity. A copy made by hand is not one of ours: "Import…" takes it.
            guard UUID(uuidString: String(name.dropLast(".json".count))) == profile.id, ids.insert(profile.id).inserted else { return nil }
            profile.builtIn = false
            return profile
        }
        return Presets.all + own.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    static func save(_ profile: Profile) throws {
        guard !profile.builtIn, !Presets.every.contains(where: { $0.id == profile.id }) else {
            throw SaveError("A preset cannot be changed. Save it under a name of your own.")
        }
        var profile = profile
        profile.name = tidy(profile.name)
        guard !profile.name.isEmpty else { throw SaveError("A profile needs a name.") }
        // A new preset may share a name that was available in an older release.
        // The existing file belongs to the player. Keep it editable by identity.
        let profiles = all()
        let keepsName = profiles.contains { !$0.builtIn && $0.id == profile.id && $0.name == profile.name }
        guard !profiles.contains(where: {
            $0.id != profile.id && !(keepsName && $0.builtIn) && same($0.name, profile.name)
        }) else {
            throw SaveError("There is already a profile called “\(profile.name)”.")
        }
        try write(profile, folder / "\(profile.id.uuidString).json")
    }

    static func delete(_ profile: Profile) throws {
        guard !profile.builtIn else { throw SaveError("A preset cannot be deleted.") }
        try files.removeItem(at: folder / "\(profile.id.uuidString).json")
    }

    /// A name that no profile has yet: "Name", "Name 2", "Name 3" …
    static func freeName(_ wanted: String, among profiles: [Profile]) -> String {
        let base = tidy(wanted).isEmpty ? "My profile" : tidy(wanted)
        var name = base, number = 2
        while profiles.contains(where: { same($0.name, name) }) {
            name = "\(base) \(number)"
            number += 1
        }
        return name
    }

    private static func same(_ a: String, _ b: String) -> Bool { a.compare(b, options: [.caseInsensitive, .diacriticInsensitive]) == .orderedSame }
    private static func tidy(_ name: String) -> String {
        String(name.split(whereSeparator: { $0.isWhitespace || $0.isNewline }).joined(separator: " ").prefix(60))
    }

    // MARK: The next start

    /// The profile the next start uses, kept apart from the saved ones.
    static func current() -> Profile? {
        guard let saved = read(currentFile, usual: Profile(name: ""), needs: ["id", "name", "values"]) else { return nil }
        // Refresh only the preset identity and description. Even a built-in id can carry
        // edits, removed settings and switch overrides from a previous release.
        guard var preset = Presets.original(saved) else { return saved }
        preset.values = saved.values
        preset.extra = saved.extra
        return preset
    }
    static func saveCurrent(_ profile: Profile) { try? select(profile) }

    /// A switch replaces the whole active snapshot. Commit it before changing the selection.
    static func select(_ profile: Profile) throws {
        do { try write(profile, currentFile) }
        catch { throw SaveError("Couldn’t save your selection. The previous profile is still active. Check free space and folder permissions.") }
    }

    static func preferences() -> Preferences { read(preferencesFile, usual: Preferences(), needs: []) ?? Preferences() }
    static func save(_ preferences: Preferences) { try? write(preferences, preferencesFile) }

    // MARK: Files to give away

    static func export(_ profile: Profile, to file: URL) throws {
        var profile = profile
        profile.builtIn = false
        try encoder.encode(profile).write(to: file, options: .atomic)
    }

    /// Reads a profile somebody made. Nothing in it is trusted: settings this launcher does not have, values they cannot take and
    /// lines that are not allowed are left out and named. It is not saved yet, and gets a name of its own.
    static func read(import file: URL, among profiles: [Profile]) throws -> Imported {
        let size = ((try? files.attributesOfItem(atPath: file.resolvingSymlinksInPath().path))?[.size] as? NSNumber)?.intValue
        guard let size else { throw SaveError("The file cannot be read.") }
        guard size <= largestFile else { throw SaveError("The file is too large to be a profile.") }
        guard let data = try? Data(contentsOf: file) else { throw SaveError("The file cannot be read.") }
        guard let form = try? JSONSerialization.jsonObject(with: data) as? [String: Any], let given = form["values"] as? [String: Any],
              let name = form["name"] as? String else { throw SaveError("This is not a profile of this launcher.") }
        var notes: [String] = []
        var profile = Profile(name: freeName(name, among: profiles), about: String(tidy(form["about"] as? String ?? "")))
        if !same(profile.name, tidy(name)) { notes.append("You already have a profile called “\(tidy(name))”, so this one is called “\(profile.name)”.") }

        var unknown = 0
        for (id, value) in given.sorted(by: { $0.key < $1.key }) {
            guard let setting = Catalogue.byID[id] else { unknown += 1; continue }
            guard let value = value as? String, let good = accepted(value, by: setting) else {
                notes.append("“\(setting.title)” had a value it cannot take, so it keeps the standard.")
                continue
            }
            if good != setting.standard { profile.values[id] = good }
        }
        if unknown > 0 { notes.append(unknown == 1 ? "One setting is not known here and was left out." : "\(unknown) settings are not known here and were left out.") }

        let lines = (form["extra"] as? [Any] ?? []).prefix(200)
        for line in lines {
            guard let line = line as? String, line.count <= 4000, OwnLine.parse(line) != nil else {
                notes.append("A line of its own was left out: \(((line as? String).flatMap(OwnLine.problem)) ?? "it is not a line of text.")")
                continue
            }
            profile.extra.append(line.trimmingCharacters(in: .whitespaces))
        }
        return Imported(profile: profile, notes: notes)
    }

    /// The value as the setting writes it, or nil when it cannot take it.
    static func accepted(_ value: String, by setting: Setting) -> String? {
        switch setting.kind {
        case .toggle: return ["0", "1"].contains(value) ? value : nil
        case .choice(let options): return options.contains { $0.value == value } || value == setting.standard ? value : nil
        case .slider(let range, _, _):
            guard let number = Double(value), number.isFinite, range.contains(number), value.count <= 12 else { return value == setting.standard ? value : nil }
            return value
        }
    }

    // MARK: Reading and writing

    private static var encoder: JSONEncoder {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return encoder
    }

    private static func write(_ value: some Encodable, _ file: URL) throws {
        try files.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try encoder.encode(value).write(to: file, options: .atomic)
    }

    /// nil when the file is not there. What another version of the launcher left out or wrote differently gets its usual value;
    /// only without what it `needs`, or when it is no JSON at all, is a file damaged. It is then set aside, never deleted.
    private static func read<T: Codable>(_ file: URL, usual: T, needs: Set<String>) -> T? {
        guard let data = try? Data(contentsOf: file) else { return nil }
        func value(_ form: [String: Any]) -> T? {
            guard JSONSerialization.isValidJSONObject(form), let data = try? JSONSerialization.data(withJSONObject: form) else { return nil }
            return try? JSONDecoder().decode(T.self, from: data)
        }
        if let given = try? JSONSerialization.jsonObject(with: data) as? [String: Any], needs.isSubset(of: given.keys),
           let start = try? JSONEncoder().encode(usual), var form = try? JSONSerialization.jsonObject(with: start) as? [String: Any] {
            var isWhole = true
            for (key, part) in given {
                var next = form
                next[key] = part
                if value(next) != nil { form = next } else if needs.contains(key) { isWhole = false }
            }
            if isWhole, let value = value(form) { return value }
        }
        // Keep the first recovery file if a later version of the same profile is unreadable.
        let stem = file.deletingPathExtension()
        var aside = stem.appendingPathExtension("damaged")
        if files.fileExists(atPath: aside.path) || (try? files.destinationOfSymbolicLink(atPath: aside.path)) != nil {
            aside = stem.appendingPathExtension(UUID().uuidString).appendingPathExtension("damaged")
        }
        try? files.moveItem(at: file, to: aside)
        return nil
    }
}
