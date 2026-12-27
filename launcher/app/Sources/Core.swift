// SPDX-License-Identifier: GPL-3.0-or-later
// What all parts of the launcher share: places, settings, profiles and the app's state.

import Foundation
import Observation
import SwiftUI

func / (folder: URL, name: String) -> URL { folder.appendingPathComponent(name) }

/// Every place the launcher reads or writes.
enum Paths {
    /// Tests set VICTORY_LAUNCHER_HOME to a folder of copies. Nothing outside it is then read or written.
    static let home = URL(
        fileURLWithPath: ProcessInfo.processInfo.environment["VICTORY_LAUNCHER_HOME"] ?? NSHomeDirectory(),
        isDirectory: true)
    static var skydive: URL { home / "Skydive" }
    static var base: URL { home / "Library/Application Support/VIctory-SebMac/1.0.0-R7" }
    static var prefix: URL { base / "wineprefix-play" }
    /// The title's own folder inside the play prefix: saves, storage, temp, crashes.log.
    static var data: URL { prefix / "drive_c/vmdata-zver-launcher/7952987A" }
    static var saves: URL { data / "saves" }
    static var gameSettings: URL { data / "storage/settings/settings.xml" }
    static var lock: URL { home / "Library/Caches/victory-macos/harness/wine.lock" }
    static var translated: URL { home / "Library/Caches/VIctory-SebMac/translated-1.0.0-highway" }
    /// The launcher's own files: profiles, preferences, save backups, the last start.
    static var support: URL { home / "Library/Application Support/VIctory-SebMac/Launcher" }
    static var defaultGame: URL {
        home / "Games/VIctory/game-view"
    }
}

enum Page: String, CaseIterable, Identifiable, Codable {
    case play
    case display, frames, graphics, effects, light, controls, sound, performance, stability, start
    case profiles, saves, builds, sessions, advanced
    var id: String { rawValue }
    static let library: [Page] = [.play, .profiles, .saves, .sessions]
    static let settings: [Page] = [.display, .frames, .graphics, .effects, .light, .controls, .sound, .performance, .stability, .start]
    static let tools: [Page] = [.builds, .advanced]

    var title: String {
        switch self {
        case .play: "Play"
        case .display: "Display"
        case .frames: "Frame generation"
        case .graphics: "Graphics"
        case .effects: "Effects"
        case .light: "Light and colour"
        case .controls: "Controls"
        case .sound: "Sound"
        case .performance: "Performance"
        case .stability: "Stability"
        case .start: "Launch options"
        case .profiles: "Profiles"
        case .saves: "Saves"
        case .builds: "Builds"
        case .sessions: "Sessions"
        case .advanced: "All switches"
        }
    }

    var symbol: String {
        switch self {
        case .play: "play.fill"
        case .display: "display"
        case .frames: "square.stack.3d.forward.dottedline"
        case .graphics: "mountain.2"
        case .effects: "camera.filters"
        case .light: "sun.horizon"
        case .controls: "gamecontroller"
        case .sound: "speaker.wave.2"
        case .performance: "gauge.with.needle"
        case .stability: "waveform.path.ecg"
        case .start: "power"
        case .profiles: "person.crop.rectangle.stack"
        case .saves: "externaldrive"
        case .builds: "shippingbox"
        case .sessions: "chart.xyaxis.line"
        case .advanced: "switch.2"
        }
    }
}

// MARK: Settings

/// Setting id to value. An id that is missing has its standard value.
typealias Values = [String: String]

struct Option: Hashable {
    var value: String
    var label: String
    var note = ""
}

enum Kind {
    /// The values are "1" and "0".
    case toggle
    case choice([Option])
    case slider(ClosedRange<Double>, step: Double, unit: String)
}

/// One thing a setting changes for the next start.
enum Change: Hashable {
    /// A switch of the layer: NAME=value.
    case env(String, String)
    /// A switch the profile sets, taken away.
    case unset(String)
    /// A key of the game's own settings.xml.
    case xml(String, String)
}

struct Setting: Identifiable {
    /// "page.name", for example "display.output".
    let id: String
    let page: Page
    /// The heading inside the page.
    let group: String
    let title: String
    /// What the player sees change, in one or two plain sentences.
    let help: String
    let kind: Kind
    /// The value the installed build was tested with. Nothing is passed on while a setting has it.
    let standard: String
    /// The other values that were tried in the game on this build.
    var tried: Set<String> = []
    /// One more line: what it costs or needs. Empty: none.
    var note = ""
    /// Both requirements must hold when a setting has two independent parents.
    var needs: (id: String, values: Set<String>)?
    var alsoNeeds: (id: String, values: Set<String>)?
    /// What a value changes. Called only for a value that is not the standard one.
    let emit: (_ value: String, _ all: Values) -> [Change]

    func isTried(_ value: String) -> Bool { value == standard || tried.contains(value) }
}

// MARK: Profiles

struct Profile: Codable, Identifiable, Equatable {
    var id = UUID()
    var name: String
    /// What it is for, in one line.
    var about = ""
    var values: Values = [:]
    /// The player's own lines NAME=value from the page "All switches".
    var extra: [String] = []
    /// A preset that comes with the launcher: it cannot be changed or deleted.
    var builtIn = false
}

struct Preferences: Codable, Equatable {
    var hideWhilePlaying = true
    var backupBeforePlay = true
    var keepBackups = 10
    /// The folder that holds game_scarlett_master.exe. Empty: the usual place.
    var gameFolder = ""
    /// Local BCPack input. Empty lets start.sh check the support folder and older builds.
    var tablesFile = ""
    /// The folder name of the chosen build. Empty: the installed one.
    var build = ""
    var lastPage = Page.play
}

/// The Mac the launcher runs on, as macOS names it.
enum ThisMac {
    /// Whole GB only, so a partial GB cannot bump a suggestion up to the next tier.
    static let memory = Int(ProcessInfo.processInfo.physicalMemory >> 30)
    /// "Apple M1 Max".
    static let chip: String = {
        var size = 0
        guard sysctlbyname("machdep.cpu.brand_string", nil, &size, nil, 0) == 0, size > 1 else { return "" }
        var bytes = [UInt8](repeating: 0, count: size)
        guard sysctlbyname("machdep.cpu.brand_string", &bytes, &size, nil, 0) == 0 else { return "" }
        return String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
    }()
}

// MARK: State

@MainActor @Observable
final class AppModel {
    static let shared = AppModel()

    var page = Page.play
    var search = ""
    /// What the next start uses.
    var profile = Presets.looks[0]
    var profiles: [Profile] = []
    var preferences = Preferences()
    var builds: [Build] = []
    var sessions: [Session] = []
    let runner = Runner()
    let updates = Updates()

    var build: Build? {
        builds.first { $0.name == preferences.build } ?? builds.first { $0.installed }
            ?? builds.first { !$0.requiresSelection }
    }

    // Tags do not sort by age: v0.1.4 follows v1.0.2. Keep an explicit choice or Installed
    // and make a staged update visible without switching behind the player's back.
    var otherReleaseAvailable: Bool {
        build?.currentRelease == false && builds.contains { $0.currentRelease }
    }

    var nextLaunch: Compose.Result { Compose.run(profile, for: build) }
    var modMenuAvailable: Bool { ModMenu.available(in: build) }

    func value(_ setting: Setting) -> String { profile.values[setting.id] ?? setting.standard }
    func isChanged(_ setting: Setting) -> Bool { value(setting) != setting.standard }

    func set(_ setting: Setting, _ value: String) {
        if value == setting.standard { profile.values[setting.id] = nil } else { profile.values[setting.id] = value }
        ProfileStore.saveCurrent(profile)
    }

    func reset(_ page: Page) {
        for setting in Catalogue.all where setting.page == page { profile.values[setting.id] = nil }
        ProfileStore.saveCurrent(profile)
    }

    func unavailable(_ setting: Setting) -> Bool {
        switch setting.id {
        case ModMenu.id: return !modMenuAvailable
        case "display.qhd", "graphics.contactRays": return build?.supportsMaxVisuals != true
        default: return false
        }
    }

    /// Whether the selected runtime or another setting keeps this one from acting.
    func isIdle(_ setting: Setting) -> Bool {
        unavailable(setting) || !Catalogue.acts(setting, profile.values)
    }

    /// Whether the game of this session still runs: its log is there from the first second on.
    func isRunning(_ session: Session) -> Bool {
        switch runner.state {
        case .running, .stopping: runner.log?.lastPathComponent == session.log.lastPathComponent
        // Another launcher's game: the newest log, and the layer writes to it every few seconds.
        case .elsewhere: session.id == sessions.first?.id && session.isBeingWritten
        case .idle, .starting, .preparing, .failed: false
        }
    }

    /// The newest session that is over.
    var lastSession: Session? { sessions.first { !isRunning($0) } }

    /// Settings that differ from the standard, in the catalogue's order.
    var changed: [Setting] { Catalogue.all.filter(isChanged) }

    /// Play and Profiles must agree about unsaved edits and both halves of a selection.
    var profileOrigin: Profile? {
        profiles.first { $0.id == profile.id } ?? Presets.original(profile)
    }

    var profileIsEdited: Bool {
        guard let saved = profileOrigin else { return !profile.values.isEmpty || !profile.extra.isEmpty }
        return saved.values != profile.values || saved.extra != profile.extra
    }

    func uses(_ choice: Profile) -> Bool {
        guard let saved = profileOrigin, !profileIsEdited else { return false }
        let parts = Presets.parts(saved.id)
        return choice.id == saved.id || choice.id == parts.chip?.id || choice.id == parts.memory?.id
    }

    /// Resolve the full target before asking about discarded edits. Only a confirmed
    /// selection changes the current profile or its file.
    func activateProfile(_ target: Profile) throws {
        try ProfileStore.select(target)
        profile = target
    }

    func selection(_ choice: Profile) -> Profile {
        let current = profileOrigin ?? profile
        if Presets.isPart(choice), uses(choice) { return Presets.dropping(choice, from: current) }
        return Presets.using(choice, after: current)
    }

    /// Reads everything from the disk. Called at the start and when the window comes back.
    func load() {
        // A restore that the Mac stopped in the middle must not leave the game without saves.
        Saves.finishInterrupted()
        preferences = ProfileStore.preferences()
        profiles = ProfileStore.all()
        if let current = ProfileStore.current() { profile = current }
        builds = Builds.find()
        runner.refresh()
        Task { sessions = await Sessions.recent(40) }
    }

    func savePreferences() { ProfileStore.save(preferences) }
}

// MARK: Shared rules

/// The player's own lines: NAME=value, or -NAME to take a switch of the profile away. start.sh refuses the same.
enum OwnLine {
    /// Where saves, game and caches are is not the player's to change here: a wrong value could write into another copy.
    static let kept: Set<String> = [
        "VICTORY_DATA_DIR", "VICTORY_GAME_DIR", "VICTORY_PLAYER_OPTIONS", "VICTORY_SET", "VICTORY_METAL_DLL", "VICTORY_MSC_LIB",
        "VICTORY_CACHE_DIR", "VICTORY_METAL_CACHE", "VICTORY_BCPACK_TABLES", "VICTORY_PILOT",
    ]

    static func parse(_ line: String) -> Change? {
        let line = line.trimmingCharacters(in: .whitespaces)
        if line.hasPrefix("-") {
            let name = String(line.dropFirst())
            return isName(name) ? .unset(name) : nil
        }
        guard let equals = line.firstIndex(of: "=") else { return nil }
        let name = String(line[..<equals]), value = String(line[line.index(after: equals)...])
        return isName(name) && isValue(value) ? .env(name, value) : nil
    }

    static func isName(_ name: String) -> Bool {
        name.wholeMatch(of: #/VICTORY_[A-Z0-9_]+/#) != nil && !kept.contains(name)
    }

    static func isValue(_ value: String) -> Bool { value.wholeMatch(of: #/[-A-Za-z0-9 ._,:;=+/@%()*]*/#) != nil }

    /// Why a line cannot be used, for the player; nil when it can.
    static func problem(_ line: String) -> String? {
        if parse(line) != nil { return nil }
        let name = line.trimmingCharacters(in: .whitespaces).drop { $0 == "-" }.prefix { $0 != "=" }
        if kept.contains(String(name)) { return "\(name) is set by the launcher and cannot be changed here." }
        if name.wholeMatch(of: #/VICTORY_[A-Z0-9_]+/#) == nil { return "A line starts with a name like VICTORY_LOD_SCALE." }
        return line.contains("=") ? "The value has a character that is not allowed." : "Write NAME=value, or -NAME to take a switch away."
    }
}

/// What the launcher started, so that a session's log can be shown with its profile. The newest is last.
struct StartRecord: Codable {
    var date: Date
    var profile: String
    var build: String
    /// The options and game settings it was given, a line each.
    var options: [String]

    static var file: URL { Paths.support / "starts.json" }

    static func all() -> [StartRecord] {
        (try? Data(contentsOf: file)).flatMap { try? JSONDecoder().decode([StartRecord].self, from: $0) } ?? []
    }

    func add() throws {
        try FileManager.default.createDirectory(at: Paths.support, withIntermediateDirectories: true)
        try JSONEncoder().encode((StartRecord.all() + [self]).suffix(200)).write(to: StartRecord.file, options: .atomic)
    }
}
