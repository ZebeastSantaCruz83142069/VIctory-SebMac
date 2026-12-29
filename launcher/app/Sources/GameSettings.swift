// SPDX-License-Identifier: GPL-3.0-or-later
// The game's own settings.xml: single values are changed in place and everything else stays byte for byte as the game
// wrote it. What a value was before is remembered, so that it can be put back.

import Foundation

enum GameSettings {
    /// What the launcher changed in the file, by key.
    struct Memory: Codable, Equatable {
        struct Entry: Codable, Equatable {
            var original: String
            /// What we wrote last. When the file has something else, the game or the player changed it since.
            var wrote: String
        }
        var keys: [String: Entry] = [:]
    }

    struct Problem: LocalizedError {
        let text: String
        var errorDescription: String? { text }
    }

    /// Key to value as the file has it now. A name that occurs more than once has its section before it: "video/vSync"
    /// and "vSync" both name the one vSync, but only "graphics/versionMajor" names a versionMajor.
    static func read(_ file: URL) -> [String: String] {
        guard let bytes = try? Data(contentsOf: file), let found = try? values(in: [UInt8](bytes)) else { return [:] }
        return found.compactMapValues { $0.count == 1 ? $0[0].text : nil }
    }

    // performance.limit requests all three together. Changing only vSync or
    // desiredFPS when the game cannot accept the limit can affect pacing.
    private static let rateKeys = ["frameRateLimit", "desiredFPS", "vSync"]

    private static func rateProblem(_ wanted: [String: String], in found: [String: [Place]], before: Memory) -> String? {
        guard wanted["frameRateLimit"] != nil || wanted["desiredFPS"] != nil else { return nil }
        guard let rate = wanted["frameRateLimit"], ["30", "60"].contains(rate),
              wanted["desiredFPS"] == rate, wanted["vSync"] == "1" else {
            return "the three requested frame rate settings are incomplete or inconsistent"
        }
        for key in rateKeys {
            guard let places = found[key] else { return "the game’s settings have no \(key)" }
            guard places.count == 1 else { return "the game’s settings contain \(key) more than once" }
            let present = places[0].text
            guard let value = wanted[key], let new = formed(value, like: present),
                  (key == "vSync" && ["true", "false"].contains(present)) ||
                  Double(present).map({ $0.isFinite && $0 >= 0 }) == true else {
                return "the game’s \(key) has an unsupported value"
            }
            if let entry = before.keys[key], changedInGame(present, new: new, entry: entry) {
                return "\(key) changed in the game since the previous launch"
            }
        }
        return nil
    }

    private static func changedInGame(_ present: String, new: String, entry: Memory.Entry) -> Bool {
        !same(present, entry.wrote) && same(new, entry.wrote) && !same(present, entry.original)
    }

    /// Writes the wanted values and puts back those an earlier start changed and nobody wants any more. Returns what it
    /// did, a line each; a line that starts with NOTE is for the player. Only for a closed game: it writes this file too.
    static func apply(_ wanted: [String: String], to file: URL, memory: URL) throws -> [String] {
        let before = remembered(memory)
        if wanted.isEmpty && before.keys.isEmpty { return [] }
        guard let data = try? Data(contentsOf: file) else {
            return ["NOTE The game has no settings file yet. Its own settings can be changed after it has run once."]
        }
        let old = [UInt8](data)
        guard let found = try? values(in: old) else {
            return ["NOTE The game's settings file has a form the launcher does not know, so it was left as it is."]
        }

        var said: [String] = []
        var after = before
        var edits: [(range: Range<Int>, text: String)] = []

        // A skipped request keeps any remembered originals for a later restore.
        var skipped: [String] = []
        if let reason = rateProblem(wanted, in: found, before: before) {
            skipped = rateKeys
            said.append("NOTE The FPS limit request was skipped because \(reason). All three frame rate settings were left unchanged.")
        }

        for (key, entry) in before.keys.sorted(by: { $0.key < $1.key }) where wanted[key] == nil && !skipped.contains(key) {
            after.keys[key] = nil
            guard let place = found[key], place.count == 1 else { continue }
            if same(place[0].text, entry.wrote) {
                edits.append((place[0].range, entry.original))
                said.append("\(key): \(place[0].text) -> \(entry.original), as it was")
            } else if !same(place[0].text, entry.original) {
                said.append("NOTE \(key) is \(place[0].text) in the game's settings and not what the launcher wrote. It stays as it is.")
            }
        }

        for (key, value) in wanted.sorted(by: { $0.key < $1.key }) where !skipped.contains(key) {
            guard let place = found[key] else {
                said.append("NOTE The game's settings have no \(key), so it was left out.")
                continue
            }
            guard place.count == 1 else {
                said.append("NOTE The game's settings have \(key) \(place.count) times, so it was left out.")
                continue
            }
            let present = place[0].text
            guard let new = formed(value, like: present) else {
                said.append("NOTE \(key) cannot be \(value): the game has \(present) there. It was left out.")
                continue
            }
            if let entry = before.keys[key], changedInGame(present, new: new, entry: entry) {
                // Changed since our last start, while the launcher's own choice stayed the same: the newer choice counts.
                said.append("NOTE \(key) was changed to \(present) in the game since. It stays that way until you change it in the launcher.")
                continue
            }
            // "vSync" and "video/vSync" are the same place: it is written once.
            if same(present, new) || edits.contains(where: { $0.range == place[0].range }) { continue }
            edits.append((place[0].range, new))
            after.keys[key] = .init(original: before.keys[key]?.original ?? present, wrote: new)
            said.append("\(key): \(present) -> \(new)")
        }

        if edits.isEmpty {
            if after != before { try remember(after, memory) }
            return said
        }
        var new = old
        for edit in edits.sorted(by: { $0.range.lowerBound > $1.range.lowerBound }) { new.replaceSubrange(edit.range, with: Array(edit.text.utf8)) }
        // Read the result as strictly as the original: the same names in the same number, nothing lost.
        guard let check = try? values(in: new), check.mapValues(\.count) == found.mapValues(\.count) else {
            throw Problem(text: "The change of the game's settings did not come out right, so nothing was written.")
        }
        try keepCopy(of: file, beside: memory)
        // The memory first: with it a half-done change can be put back, without it the originals would be lost.
        try remember(after, memory)
        do { try replace(file, with: Data(new)) } catch {
            try? remember(before, memory)
            throw Problem(text: "The game's settings could not be written: \(error.localizedDescription)")
        }
        return said
    }

    // MARK: The file

    struct Place { var text: String; var range: Range<Int> }

    /// Every `<name value="…" />` with the place of its value, under its name and under "section/name".
    static func values(in bytes: [UInt8]) throws -> [String: [Place]] {
        let unknown = Problem(text: "unknown form")
        var found: [String: [Place]] = [:]
        var open: [String] = []
        var i = 0
        func starts(_ text: StaticString, at i: Int) -> Bool {
            let n = text.utf8CodeUnitCount
            return i + n <= bytes.count && (0..<n).allSatisfy { bytes[i + $0] == text.utf8Start[$0] }
        }
        func skip(past end: StaticString, from i: Int) throws -> Int {
            var j = i
            while j < bytes.count { if starts(end, at: j) { return j + end.utf8CodeUnitCount }; j += 1 }
            throw unknown
        }
        func isName(_ b: UInt8) -> Bool {
            switch b {
            case UInt8(ascii: "a")...UInt8(ascii: "z"), UInt8(ascii: "A")...UInt8(ascii: "Z"), UInt8(ascii: "0")...UInt8(ascii: "9"),
                UInt8(ascii: "_"), UInt8(ascii: "-"), UInt8(ascii: "."), UInt8(ascii: ":"): true
            default: false
            }
        }
        func isSpace(_ b: UInt8) -> Bool { b == 32 || b == 9 || b == 10 || b == 13 }
        func text(_ r: Range<Int>) -> String { String(decoding: bytes[r], as: UTF8.self) }

        while i < bytes.count {
            guard bytes[i] == UInt8(ascii: "<") else { i += 1; continue }
            if starts("<!--", at: i) { i = try skip(past: "-->", from: i + 4); continue }
            if starts("<?", at: i) { i = try skip(past: "?>", from: i + 2); continue }
            if starts("<!", at: i) { throw unknown }
            let closing = starts("</", at: i)
            i += closing ? 2 : 1
            let nameStart = i
            while i < bytes.count, isName(bytes[i]) { i += 1 }
            guard i > nameStart else { throw unknown }
            let name = text(nameStart..<i)
            var value: Range<Int>?
            var attributes = 0
            var selfClosing = false
            while true {
                while i < bytes.count, isSpace(bytes[i]) { i += 1 }
                guard i < bytes.count else { throw unknown }
                if bytes[i] == UInt8(ascii: ">") { i += 1; break }
                if starts("/>", at: i) { selfClosing = true; i += 2; break }
                let attribute = i
                while i < bytes.count, isName(bytes[i]) { i += 1 }
                guard i > attribute, starts("=\"", at: i) else { throw unknown }
                let isValue = text(attribute..<i) == "value"
                i += 2
                let from = i
                while i < bytes.count, bytes[i] != UInt8(ascii: "\"") { i += 1 }
                guard i < bytes.count else { throw unknown }
                if isValue { value = from..<i }
                attributes += 1
                i += 1
            }
            if closing {
                guard !selfClosing, attributes == 0, open.popLast() == name else { throw unknown }
            } else if selfClosing {
                guard let value, attributes == 1 else { continue }
                let place = Place(text: text(value), range: value)
                found[name, default: []].append(place)
                if let section = open.last { found["\(section)/\(name)", default: []].append(place) }
            } else {
                open.append(name)
            }
        }
        guard open.isEmpty else { throw unknown }
        return found
    }

    /// The value in the form the file has at that place: true or false, a whole number, or six decimals. nil: it does not fit.
    static func formed(_ value: String, like present: String) -> String? {
        if present == "true" || present == "false" {
            return ["true": "true", "false": "false", "1": "true", "0": "false"][value]
        }
        guard value.wholeMatch(of: #/-?[0-9]+(\.[0-9]+)?/#) != nil, let number = Double(value) else {
            // A word, such as the name of a mode: only where the file has a word too.
            return Double(present) == nil && value.wholeMatch(of: #/[A-Za-z][A-Za-z0-9_]*/#) != nil ? value : nil
        }
        if let point = present.firstIndex(of: "."), Double(present) != nil {
            return String(format: "%.\(present.distance(from: point, to: present.endIndex) - 1)f", number)
        }
        guard Int(present) != nil, number == number.rounded(), abs(number) < 1e9 else { return nil }
        return String(Int(number))
    }

    private static func same(_ a: String, _ b: String) -> Bool {
        if a == b { return true }
        guard let x = Double(a), let y = Double(b) else { return false }
        return abs(x - y) < 1e-6
    }

    // MARK: On the disk

    private static func remembered(_ memory: URL) -> Memory {
        (try? Data(contentsOf: memory)).flatMap { try? JSONDecoder().decode(Memory.self, from: $0) } ?? Memory()
    }

    private static func remember(_ m: Memory, _ memory: URL) throws {
        try FileManager.default.createDirectory(at: memory.deletingLastPathComponent(), withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try encoder.encode(m).write(to: memory, options: .atomic)
    }

    /// The file as it is now, into a folder beside the memory. The last five are kept.
    private static func keepCopy(of file: URL, beside memory: URL) throws {
        let files = FileManager.default
        let folder = memory.deletingLastPathComponent() / "game-settings-before"
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyyMMdd-HHmmss-SSS"
        try files.copyItem(at: file, to: folder / "settings-\(format.string(from: Date())).xml")
        let copies = try files.contentsOfDirectory(atPath: folder.path).filter { $0.wholeMatch(of: #/settings-[0-9-]+\.xml/#) != nil }.sorted()
        for name in copies.dropLast(5) { try files.removeItem(at: folder / name) }
    }

    /// In one step, with the file's own permissions: the game finds the old file or the new one, never half of it.
    private static func replace(_ file: URL, with data: Data) throws {
        var about = stat()
        guard lstat(file.path, &about) == 0, about.st_mode & S_IFMT == S_IFREG else { throw Problem(text: "it is not a plain file") }
        let new = file.deletingLastPathComponent() / ".settings-\(getpid()).new"
        do {
            try data.write(to: new)
            guard chmod(new.path, about.st_mode & 0o7777) == 0, rename(new.path, file.path) == 0 else {
                throw Problem(text: String(cString: strerror(errno)))
            }
        } catch {
            unlink(new.path)
            throw error
        }
    }
}
