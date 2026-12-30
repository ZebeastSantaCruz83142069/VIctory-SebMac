// SPDX-License-Identifier: GPL-3.0-or-later
// Saves, profiles and the list of switches, in a home made up for this run.

import Darwin
import Foundation

// Static comm and full argv strings only. Exercise the actual POSIX EREs without running pgrep.
@MainActor private func processLineChecks(_ t: Checks) {
    func matches(_ pattern: String, _ text: String) -> Bool {
        var re = regex_t()
        guard regcomp(&re, pattern, REG_EXTENDED | REG_ICASE | REG_NOSUB) == 0 else {
            t.expect(false, "invalid session pattern")
            return true
        }
        defer { regfree(&re) }
        let result = regexec(&re, text, 0, nil, 0)
        if result != 0 && result != REG_NOMATCH { t.expect(false, "session pattern evaluation failed") }
        return result != REG_NOMATCH
    }

    let cases: [(String, String, String, Bool)] = [
        ("quoted game", "loader", #""Z:\Game Files\GAME_SCARLETT_MASTER.EXE" --test"#, true),
        ("quoted layer", "loader", #""Z:\Release One\Victory.exe" run --execute"#, true),
        ("unquoted layer", "loader", "/Release One/victory.exe run --execute", true),
        ("Wine in bundle", "loader", #""/Applications/Old Build.app/Contents/Resources/wine-cx/bin/wine" tool.exe"#, true),
        ("unquoted bundle", "loader", "/Applications/Old Build.app/Contents/Resources/wine-cx/bin/wine tool.exe", true),
        ("old server", "wineserver64", "/opt/wine/bin/wineserver64 -p", true),
        ("old preloader", "wine64-preloader", "/opt/wine/bin/wine64-preloader tool.exe", true),
        ("old wrapper", "sh", #"/bin/sh ./tools/macos/forjavi-play.sh recomendado "Z:\Game Files\game_scarlett_master.exe" series-x"#, true),
        ("old play helper", "sh", #"/bin/sh ./tools/macos/play-main-mac.sh Z:\Games\game_scarlett_master.exe"#, true),
        ("settings helper", "VIctoryLauncher", "/Applications/VIctory Launcher.app/Contents/MacOS/VIctoryLauncher --game-settings input.xml output.xml", false),
        ("own bundle", "sh", "/bin/sh /Applications/VIctory Launcher.app/Contents/Resources/start.sh --launcher-v1 --dry-run", false),
        ("search command", "pgrep", "/usr/bin/pgrep -if victory.exe run", false),
        ("search by path", "pgrep", "/usr/bin/pgrep -f /build/target/wine-cx/bin/wineserver", false),
        ("path argument", "stat", "/usr/bin/stat /build/target/wine-cx/bin/wine", false),
        ("substring", "other", "/bin/notvictory.exe runner", false),
        ("similar helper", "winecheck", "/opt/wine/bin/winecheck game_scarlett_master.exe.bak", false)
    ]
    for (label, name, line, busy) in cases {
        let found = matches("^(\(Saves.sessionNamePattern))$", name)
            || (matches(Saves.sessionLinePattern, line) && !Saves.isInspector("/usr/bin/" + name))
        t.equal(found, busy, "session detection \(label)")
    }
    t.expect(!Saves.isInspector("/tmp/stat") && !Saves.isInspector("pgrep") && !Saves.isInspector(""),
             "a similar executable or ambiguous process cannot clear the session gate")
    let here = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
    let script = try? String(contentsOf: here / "Resources/start.sh", encoding: .utf8)
    t.expect(script?.contains("require_absent -ix '\(Saves.sessionNamePattern)'") == true, "shell checks the same executable names")
    t.expect(script?.contains("require_absent -if '\(Saves.sessionLinePattern)'") == true, "shell checks the same arguments")
    t.expect(!Saves.probeBlocks(.exit, 1), "only a normal no-match allows admission")
    t.expect(Saves.probeBlocks(.uncaughtSignal, 1), "signal one is not a no-match")
    t.expect(Saves.probeBlocks(.exit, 2), "a probe error blocks admission")
    t.expect(Saves.probeBlocks(.exit, 0), "a matched process blocks admission")
}

@MainActor
func saveChecks(_ t: Checks) async throws {
    processLineChecks(t)
    let files = FileManager.default
    let game = "0009000000000001/00000000-0000-0000-0000-00007952987a"
    let running = Saves.isGameRunning
    // The checks must not hang on a game or a test that really runs on this Mac.
    Saves.isGameRunning = { false }
    defer { Saves.isGameRunning = running }

    func put(_ text: String, _ file: URL) throws {
        try files.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(text.utf8).write(to: file)
    }
    /// Every file under a folder with its content, and the empty folders.
    func content(_ root: URL) -> [String: Data] {
        var found: [String: Data] = [:]
        for case let name as String in files.enumerator(atPath: root.path) ?? .init() {
            var folder: ObjCBool = false
            guard files.fileExists(atPath: (root / name).path, isDirectory: &folder) else { continue }
            found[name] = folder.boolValue ? Data("folder".utf8) : files.contents(atPath: (root / name).path)
        }
        return found
    }
    func reason(_ body: () throws -> Void) -> String? { do { try body(); return nil } catch { return error.localizedDescription } }
    /// Nothing but the title's own folders beside the saves.
    func isTidy() -> Bool { (try? files.contentsOfDirectory(atPath: Paths.data.path))?.contains { $0.hasPrefix(".saves-") } == false && !files.fileExists(atPath: Paths.lock.path) }

    // Without any saves.
    t.equal(Saves.present(), Saves.Present(), "no saves: nothing is there")
    t.expect(try Saves.backUp(note: "", automatic: true, keep: 3) == nil, "no saves: the automatic backup is left out")
    t.throwing("no saves: a backup by hand says so") { try Saves.backUp(note: "", automatic: false, keep: 3) }

    // Saves as the title keeps them.
    let slot = Paths.saves / "\(game)/SARC0015~f3ad35e1a05a7da0"
    try put("manifest one", slot / "v356/manifest")
    try put(String(repeating: "world", count: 60000), slot / "v356/0")
    try put("small", slot / "v356/1")
    try put("manifest two", Paths.saves / "\(game)/SARC0000~f3a9b4e1a0576c96/v1/manifest")
    try put("me", Paths.saves / "\(game)/Player~333dc56ddffd8ea0/v708/0")
    try put("<gamma value=\"25\" />", Paths.gameSettings)
    try files.createDirectory(at: Paths.data / "storage/cloudpers", withIntermediateDirectories: true)
    let present = Saves.present()
    t.equal(present.games, 2, "two saved games")
    t.equal(present.files, 5, "five files")

    // Back up, change everything, go back.
    let first = content(Paths.saves)
    let mine = try Saves.backUp(note: "  before   the bridge ", automatic: false, keep: 1)
    t.expect(mine != nil && mine?.automatic == false, "a backup by hand")
    t.equal(mine?.note, "before the bridge", "the note is tidied")
    t.equal(mine?.files, 5, "the backup counts the files of the saves")
    t.equal(content((mine?.url ?? t.folder) / "saves"), first, "the backup holds the saves byte for byte")
    t.expect(files.fileExists(atPath: ((mine?.url ?? t.folder) / "storage/settings/settings.xml").path), "the storage folder is copied as well")
    t.expect(try Saves.backUp(note: "", automatic: true, keep: 5) == nil, "nothing changed: the automatic backup is left out")

    try files.removeItem(at: slot / "v356")
    try put("manifest three", slot / "v357/manifest")
    try put("<gamma value=\"15\" />", Paths.gameSettings)
    let second = content(Paths.saves)
    if let mine { try Saves.restore(mine) }
    t.equal(content(Paths.saves), first, "restored byte for byte, with nothing left of the newer state")
    t.equal(try String(contentsOf: Paths.gameSettings, encoding: .utf8), "<gamma value=\"15\" />", "a restore leaves the graphics settings alone")
    t.expect(isTidy(), "no leftovers and no lock after a restore")
    let safety = Saves.backups().first
    t.expect(safety?.automatic == true && content((safety?.url ?? t.folder) / "saves") == second, "the state before the restore was backed up")
    if let safety { try Saves.restore(safety) }
    t.equal(content(Paths.saves), second, "and can be brought back")

    // A restore that fails half way.
    struct Stop: Error {}
    Saves.beforeSwap = { throw Stop() }
    if let mine { t.throwing("a restore that is stopped says so") { try Saves.restore(mine) } }
    Saves.beforeSwap = nil
    t.equal(content(Paths.saves), second, "a restore that fails leaves the old state")
    t.expect(isTidy(), "no leftovers and no lock after a failed restore")

    // The Mac stopped between the two renames: the old saves come back with the next look.
    try files.moveItem(at: Paths.saves, to: Paths.data / ".saves-old-99999999")
    try put("half", Paths.data / ".saves-new-99999999/half")
    t.equal(Saves.present().files, 3, "an interrupted restore is undone")
    t.equal(content(Paths.saves), second, "with every file")
    t.expect(isTidy(), "and its leftovers are gone")
    // After the Mac was off its number can belong to another program: number 1 always does.
    try files.moveItem(at: Paths.saves, to: Paths.data / ".saves-old-1")
    t.equal(Saves.present().files, 3, "an interrupted restore is undone although its number is in use again")
    if !files.fileExists(atPath: Paths.saves.path) { try files.moveItem(at: Paths.data / ".saves-old-1", to: Paths.saves) }
    // While somebody holds the lock nothing is touched: a restore that goes on right now, or a game.
    for text in ["\(getpid()) launcher-restore\n", "99999999 game\n"] {
        try put(text, Paths.lock / "owner")
        try put("half", Paths.data / ".saves-new-1/half")
        _ = Saves.present()
        t.expect(files.fileExists(atPath: (Paths.data / ".saves-new-1/half").path), "nothing is tidied up under the lock “\(text.dropLast())”")
        try files.removeItem(at: Paths.lock)
    }
    _ = Saves.present()
    t.expect(isTidy(), "and it is afterwards")

    // A launcher that was ended in the middle of a restore leaves its lock: it must not stop every later start. Only that one.
    for (text, goes) in [("restore-v1 99999999\n", true), ("restore-v1 \(getpid())\n", false), ("99999999 launcher-restore\n", true), ("1 launcher-restore\n", true), ("\(getpid()) launcher-restore\n", false), ("99999999 game\n", false), ("99999999 launcher-restore 2\n", false), ("", false)] {
        try put(text, Paths.lock / "owner")
        _ = Saves.present()
        t.equal(!files.fileExists(atPath: Paths.lock.path), goes, "the lock “\(text.dropLast())” \(goes ? "is taken away" : "stays")")
        try? files.removeItem(at: Paths.lock)
    }

    // A dead restore owner stays in place until the idle gate succeeds.
    // No repair, release or recursive admission on an uncertain probe.
    let marker = Paths.lock / "owner"
    let dead = "restore-v1 99999998\n" // a second crash during recovery of the earlier PID
    let interrupted = Paths.data / ".saves-old-99999999"
    try files.moveItem(at: Paths.saves, to: interrupted)
    try put(dead, marker)
    Saves.isGameRunning = { true }
    Saves.finishInterrupted()
    t.equal(try String(contentsOf: marker, encoding: .utf8), dead, "busy recovery preserves the owner")
    t.equal(content(interrupted), second, "busy recovery preserves the last complete copy")
    Saves.isGameRunning = { false }
    let held = open(marker.path, O_RDONLY | O_CLOEXEC)
    guard held >= 0 else { throw CocoaError(.fileReadUnknown) }
    do {
        defer { close(held) }
        guard flock(held, LOCK_EX | LOCK_NB) == 0 else { throw CocoaError(.fileReadUnknown) }
        Saves.finishInterrupted()
        t.equal(content(interrupted), second, "a competing recovery cannot enter")
        t.equal(try String(contentsOf: marker, encoding: .utf8), dead, "a losing recovery cannot unlock")
    }
    // The same text on a replacement inode is a different claim.
    Saves.isGameRunning = {
        do { try Data(dead.utf8).write(to: marker, options: .atomic); return false }
        catch { return true }
    }
    Saves.finishInterrupted()
    Saves.isGameRunning = { false }
    t.equal(content(interrupted), second, "changed identity blocks recovery")
    t.equal(try String(contentsOf: marker, encoding: .utf8), dead, "replacement owner stays")
    AppModel().load()
    t.equal(content(Paths.saves), second, "startup recovers under its own claim")
    t.expect(isTidy(), "successful recovery releases the original claim")

    let foreign = t.folder / "foreign-owner"
    try put(dead, foreign)
    try files.createDirectory(at: Paths.lock, withIntermediateDirectories: true)
    try files.createSymbolicLink(at: marker, withDestinationURL: foreign)
    Saves.finishInterrupted()
    t.equal(try files.destinationOfSymbolicLink(atPath: marker.path), foreign.path, "linked owner stays")
    try files.removeItem(at: Paths.lock)
    try put("untouched", Paths.data / ".saves-new-unrelated/one")
    Saves.finishInterrupted()
    t.equal(try String(contentsOf: Paths.data / ".saves-new-unrelated/one", encoding: .utf8), "untouched", "unknown staging folder preserved")
    try files.removeItem(at: Paths.data / ".saves-new-unrelated")

    // A surviving old folder can be the last good copy. Do not remove
    // it on the strength of a directory name or an empty replacement.
    let lastOld = Paths.data / ".saves-old-99999990"
    try files.moveItem(at: Paths.saves, to: lastOld)
    try files.createDirectory(at: Paths.saves, withIntermediateDirectories: false)
    Saves.finishInterrupted()
    t.equal(content(lastOld), second, "an empty replacement does not consume the old saves")
    try put("incomplete", Paths.saves / "unexpected")
    Saves.finishInterrupted()
    t.equal(content(lastOld), second, "an unknown replacement leaves the last complete copy")
    try files.removeItem(at: Paths.saves)
    try files.copyItem(at: lastOld, to: Paths.saves)
    try put("missing from every backup", lastOld / "additional")
    Saves.finishInterrupted()
    t.expect(files.fileExists(atPath: (lastOld / "additional").path), "a known replacement does not erase an unverified original")
    try files.removeItem(at: lastOld / "additional")
    Saves.finishInterrupted()
    t.expect(isTidy(), "a completed and independently backed-up swap can recover")
    t.equal(content(Paths.saves), second, "recovering a completed swap preserves the installed saves")

    // Damaged, incomplete and foreign backups.
    if let mine {
        let file = mine.url / "saves/\(game)/SARC0015~f3ad35e1a05a7da0/v356/1"
        try Data("smalL".utf8).write(to: file)
        t.expect(reason { try Saves.restore(mine) }?.contains("damaged") == true, "a changed file is found")
        try Data("small".utf8).write(to: file)
        try put("extra", mine.url / "saves/extra")
        t.expect(reason { try Saves.restore(mine) }?.contains("damaged") == true, "a file that is not in the manifest is found")
        try files.removeItem(at: mine.url / "saves/extra")
        try files.moveItem(at: file, to: t.folder / "away")
        t.expect(reason { try Saves.restore(mine) }?.contains("damaged") == true, "a missing file is found")
        try files.createSymbolicLink(at: file, withDestinationURL: t.folder / "away")
        t.expect(reason { try Saves.restore(mine) } != nil, "a link in a backup is refused")
        try files.removeItem(at: file)
        try files.moveItem(at: t.folder / "away", to: file)
        t.equal(content(Paths.saves), second, "none of them changed the saves")
        let manifest = mine.url / "backup.json", good = try Data(contentsOf: manifest)
        try Data(String(decoding: good, as: UTF8.self).replacingOccurrences(of: "\"path\" : \"saves/", with: "\"path\" : \"saves/../").utf8).write(to: manifest)
        t.expect(!Saves.backups().contains(mine), "a manifest with a path that leads out is no backup")
        try good.write(to: manifest)
        t.expect(Saves.backups().contains { $0.id == mine.id }, "and is one again with the right manifest")
    }

    // The game, and somebody else's lock.
    if let mine {
        Saves.isGameRunning = { true }
        t.expect(reason { try Saves.restore(mine) }?.contains("running") == true, "no restore while the game runs")
        t.expect(!files.fileExists(atPath: Paths.lock.path), "and the lock is given back")
        Saves.isGameRunning = { false }
        try put("4711 game\n", Paths.lock / "owner")
        t.expect(reason { try Saves.restore(mine) }?.contains("running") == true, "no restore while somebody holds the lock")
        t.equal(try String(contentsOf: Paths.lock / "owner", encoding: .utf8), "4711 game\n", "another owner's lock stays")
        try files.removeItem(at: Paths.lock)
        t.equal(content(Paths.saves), second, "the saves did not change")
    }

    // A newest backup that looks like the present saves but is damaged does not count: a whole one is made before a restore.
    if let mine, let last = try Saves.backUp(note: "", automatic: false, keep: 3) {
        try Data("rotten".utf8).write(to: last.url / "saves/\(game)/SARC0015~f3ad35e1a05a7da0/v357/manifest")
        try Saves.restore(mine)
        let whole = Saves.backups().first
        t.expect(whole?.id != last.id && content((whole?.url ?? t.folder) / "saves") == second, "a damaged newest backup is not relied on")
        if let whole { try Saves.restore(whole) }
        t.equal(content(Paths.saves), second, "the present saves are back")
    }

    // A link among the saves is not followed, neither for a backup nor for a restore.
    try files.createSymbolicLink(at: Paths.saves / "way-out", withDestinationURL: t.folder)
    t.expect(reason { try Saves.backUp(note: "", automatic: false, keep: 3) }?.contains("link") == true, "a link among the saves is refused")
    try files.removeItem(at: Paths.saves / "way-out")

    // Only automatic backups are cleaned up, the oldest first.
    let before = Saves.backups().filter { !$0.automatic }.count
    for number in 0..<5 {
        try put("round \(number)", slot / "v357/0")
        t.expect(try Saves.backUp(note: "Before playing", automatic: true, keep: 3) != nil, "a changed save is backed up")
    }
    let left = Saves.backups()
    t.equal(left.filter(\.automatic).count, 3, "three automatic backups are kept")
    t.equal(left.filter { !$0.automatic }.count, before, "the player's own all stay")
    t.expect(left.first.map { content($0.url / "saves/\(game)/SARC0015~f3ad35e1a05a7da0/v357")["0"] } == Data("round 4".utf8), "the newest is among them")
    // The oldest automatic backup can be restored although a new one is made on the way.
    if let oldest = left.last(where: \.automatic) {
        try put("round 6", slot / "v357/0")
        try Saves.restore(oldest)
        t.equal(content(Paths.saves / "\(game)/SARC0015~f3ad35e1a05a7da0/v357")["0"], Data("round 2".utf8), "the oldest automatic backup comes back")
    }
    t.throwing("a folder that is no backup is not thrown away") {
        try Saves.discard(SaveBackup(url: Paths.saves, date: .now, files: 0, bytes: 0, note: ""))
    }

    try profileChecks(t, put: put, reason: reason)
    try switchChecks(t)
}

@MainActor
private func profileChecks(_ t: Checks, put: @escaping (String, URL) throws -> Void, reason: (() throws -> Void) -> String?) throws {
    let files = FileManager.default
    let setting = Catalogue.all.first { if case .toggle = $0.kind { true } else { false } }
    guard let setting else { return t.expect(false, "the catalogue has a toggle") }
    let other = setting.standard == "1" ? "0" : "1"

    var mine = Profile(name: "  Night   drive ", about: "For the bridge", values: [setting.id: other], extra: ["VICTORY_LOD_SCALE=1.2", "-VICTORY_METAL_PRESENT_ASPECT"])
    try ProfileStore.save(mine)
    mine.name = "Night drive"
    t.equal(ProfileStore.all().filter { !$0.builtIn }, [mine], "a profile comes back as it was saved")
    t.expect(ProfileStore.all().prefix(Presets.all.count).allSatisfy(\.builtIn), "the presets come first")
    t.expect(reason { try ProfileStore.save(Profile(name: "night DRIVE")) }?.contains("already") == true, "two profiles cannot share a name")
    t.throwing("a name of blanks is refused") { try ProfileStore.save(Profile(name: "  \n ")) }
    if let preset = Presets.all.first {
        t.throwing("a preset cannot be changed") { try ProfileStore.save(preset) }
        t.throwing("a preset cannot be deleted") { try ProfileStore.delete(preset) }
    }
    t.throwing("a pair of presets cannot be changed") { try ProfileStore.save({ var pair = Presets.pairs[0]; pair.builtIn = false; return pair }()) }
    t.equal(ProfileStore.freeName("Night drive", among: ProfileStore.all()), "Night drive 2", "a free name")
    for name in ["M1 Pro", "m2 pró", "M1 MAX", "M2 Max", "M3 Max", "M4 Max", "M5 Max", "M1", "M2"] {
        var previous = Profile(name: name)
        let file = ProfileStore.folder / "\(previous.id.uuidString).json"
        try JSONEncoder().encode(previous).write(to: file)
        previous.values[setting.id] = other
        try ProfileStore.save(previous)
        t.equal(ProfileStore.all().first { $0.id == previous.id }, previous, "edit the older custom \(name) in place")
        try ProfileStore.select(previous)
        t.equal(ProfileStore.current(), previous, "a custom \(name) stays custom after reopening")
        t.throwing("cannot create a second \(name)") { try ProfileStore.save(Profile(name: name)) }
        try ProfileStore.delete(previous)
        var renamed = mine
        renamed.name = name
        t.throwing("cannot rename a different profile to \(name)") { try ProfileStore.save(renamed) }
    }

    for preset in Presets.chips + Presets.memories + Presets.pairs {
        ProfileStore.saveCurrent(preset)
        t.equal(ProfileStore.current(), preset, "\(preset.name) reopens with its identity and settings")
    }
    // Decode fixed identities independently of the pair builder, including the last old and first new chips.
    for (number, label) in [(7, "Pro chip"), (8, "Max chip"), (9, "16 GB memory"), (10, "32 GB memory"), (11, "64 GB memory"),
                            (101, "Pro · 16 GB"), (102, "Pro · 32 GB"), (103, "Pro · 64 GB"),
                            (111, "Max · 16 GB"), (112, "Max · 32 GB"), (113, "Max · 64 GB"),
                            (12, "M1 Pro"), (13, "M2 Pro"), (131, "M2 Pro · 16 GB"), (18, "M5 Max"), (183, "M5 Max · 64 GB"),
                            (19, "M1"), (20, "M2"), (191, "M1 · 16 GB"), (192, "M1 · 32 GB"), (193, "M1 · 64 GB"),
                            (201, "M2 · 16 GB"), (202, "M2 · 32 GB"), (203, "M2 · 64 GB")] {
        let uuid = UUID(uuidString: String(format: "5EB3AC00-0000-4000-8000-%012d", number))!
        var old = Profile(name: "Earlier name")
        old.id = uuid
        old.builtIn = true
        old.values = ["graphics.lod": "0.92"]
        old.extra = ["VICTORY_KEPT_MIPS_MB=2048"]
        ProfileStore.saveCurrent(old)
        let bytes = try Data(contentsOf: Paths.support / "current.json")
        let restored = ProfileStore.current()
        t.equal(restored?.id, uuid, "preserves saved identity \(number)")
        t.equal(restored?.name, label, "restores \(label) without applying the detected chip")
        t.equal(restored?.values, old.values, "keeps the edited values for \(label)")
        t.equal(restored?.extra, old.extra, "keeps overrides for \(label)")
        let after = try Data(contentsOf: Paths.support / "current.json")
        t.equal(after, bytes, "reading \(label) writes nothing")
    }
    var legacy = Presets.pairs[0]
    legacy.id = UUID()
    legacy.about = "Previous release"
    ProfileStore.saveCurrent(legacy)
    t.equal(ProfileStore.current(), Presets.pairs[0], "a legacy built-in pair resolves by name")
    legacy.builtIn = false
    ProfileStore.saveCurrent(legacy)
    t.equal(ProfileStore.current(), legacy, "a custom namesake keeps its identity")
    let legacyPicker = AppModel()
    legacyPicker.profiles = Presets.all + [legacy]
    legacyPicker.profile = legacy
    t.expect(legacyPicker.uses(legacy) && !legacyPicker.uses(Presets.chips[0]), "a custom copy never checks the hardware controls")
    t.equal(legacyPicker.selection(Presets.memories[1]), Presets.memories[1], "a custom copy contributes no hidden chip")

    var edited = Presets.pairs[0]
    edited.name = "Old pair name"
    edited.about = "Old description"
    edited.values["performance.compact"] = nil
    edited.values["performance.textures"] = "1024"
    edited.extra = ["VICTORY_KEPT_MIPS_MB=2048", "-VICTORY_SPILL_SHADERS"]
    ProfileStore.saveCurrent(edited)
    let before = try Data(contentsOf: Paths.support / "current.json")
    let reopened = ProfileStore.current()
    t.equal(reopened?.name, Presets.pairs[0].name, "a stable id takes precedence over an old name")
    t.equal(reopened?.values, edited.values, "upgrading never fills in a removed value")
    t.equal(reopened?.extra, edited.extra, "upgrading keeps explicit switch overrides")
    t.equal(try Data(contentsOf: Paths.support / "current.json"), before, "reading a legacy selection never rewrites it")

    ProfileStore.saveCurrent(mine)
    t.equal(ProfileStore.current(), mine, "the profile of the next start comes back")
    var preferences = Preferences()
    preferences.keepBackups = 5
    preferences.gameFolder = "/somewhere else"
    preferences.tablesFile = "/local inputs/tables.bin"
    ProfileStore.save(preferences)
    t.equal(ProfileStore.preferences(), preferences, "the preferences come back")

    // There and back through a file.
    let file = t.folder / "Night drive.victoryprofile"
    try ProfileStore.export(mine, to: file)
    let back = try ProfileStore.read(import: file, among: [])
    t.expect(back.profile.values == mine.values && back.profile.extra == mine.extra && back.profile.name == mine.name && back.notes.isEmpty, "a profile survives export and import")
    let twin = try ProfileStore.read(import: file, among: ProfileStore.all())
    t.expect(twin.profile.name == "Night drive 2" && twin.profile.id != mine.id && twin.notes.count == 1, "the same name: the import gets its own")
    try ProfileStore.save(twin.profile)
    t.equal(ProfileStore.all().filter { !$0.builtIn }.count, 2, "and the first one stays")
    try ProfileStore.delete(twin.profile)

    // Files that are not to be trusted.
    func read(_ text: String) throws -> ProfileStore.Imported {
        let file = t.folder / "strange.victoryprofile"
        try put(text, file)
        return try ProfileStore.read(import: file, among: [])
    }
    let menuOff = try read(#"{"name":"No overlay","values":{"controls.modMenu":"0","controls.rumble":"1"}}"#)
    t.equal(menuOff.profile.values, ["controls.modMenu": "0", "controls.rumble": "1"], "an imported toggle preserves other controller choices")
    t.expect(menuOff.notes.isEmpty, "the off switch is a valid profile setting")
    let menuOn = try read(#"{"name":"Default overlay","values":{"controls.modMenu":"1"}}"#)
    t.expect(menuOn.profile.values.isEmpty && menuOn.notes.isEmpty, "explicit on imports as the R7 default")
    for (text, what) in [("", "an empty file"), ("hello", "a text"), ("[1,2]", "a list"), ("{\"name\":\"x\"}", "a file without values"), ("{\"name\":5,\"values\":{}}", "a name that is no text")] {
        t.expect(reason { _ = try read(text) }?.contains("not a profile") == true, "\(what) is refused")
    }
    t.expect(reason { _ = try read(String(repeating: "x", count: ProfileStore.largestFile + 1)) }?.contains("too large") == true, "a large file is refused")
    t.throwing("a missing file is refused") { _ = try ProfileStore.read(import: t.folder / "none", among: []) }
    let odd = try read("""
        {"name": "Odd", "builtIn": true, "values": {"\(setting.id)": "maybe", "no.such": "1", "neither": 3},
         "extra": ["VICTORY_LOD_SCALE=1.1", "VICTORY_DATA_DIR=C:\\\\other", "PATH=/tmp", "VICTORY_X=$(rm)", 7, "-VICTORY_FOG_FIX"]}
        """)
    t.expect(odd.profile.values.isEmpty && !odd.profile.builtIn, "values that do not fit and unknown settings are left out")
    t.equal(odd.profile.extra, ["VICTORY_LOD_SCALE=1.1", "-VICTORY_FOG_FIX"], "only allowed lines are taken")
    t.equal(odd.notes.count, 6, "and the player is told about each kind")

    // A damaged file is set aside, not deleted, and stops nothing.
    let damaged = ProfileStore.folder / "\(UUID().uuidString).json"
    try put("{\"name\": ", damaged)
    try put("not json", Paths.support / "current.json")
    try put("[]", Paths.support / "preferences.json")
    t.equal(ProfileStore.all().filter { !$0.builtIn }, [mine], "a damaged profile is passed over")
    t.expect(files.fileExists(atPath: damaged.deletingPathExtension().appendingPathExtension("damaged").path), "and set aside")
    t.expect(ProfileStore.current() == nil, "a damaged present profile is none")
    t.equal(ProfileStore.preferences(), Preferences(), "damaged preferences are the usual ones")
    let firstRecovery = Paths.support / "current.damaged"
    t.equal(try String(contentsOf: firstRecovery, encoding: .utf8), "not json", "initial recovery snapshot")
    try put("second damaged snapshot", Paths.support / "current.json")
    t.expect(ProfileStore.current() == nil, "a second unreadable selection is set aside")
    t.equal(try String(contentsOf: firstRecovery, encoding: .utf8), "not json", "keep the first recovery bytes")
    let recovered = try files.contentsOfDirectory(at: Paths.support, includingPropertiesForKeys: nil)
        .filter { $0.lastPathComponent.hasPrefix("current.") && $0.pathExtension == "damaged" }
    t.equal(recovered.count, 2, "independent recovery copies")
    t.expect(try recovered.contains { try String(contentsOf: $0, encoding: .utf8) == "second damaged snapshot" }, "keep later recovery bytes")

    // A nonempty directory prevents an atomic current.json write, even when tests run as root.
    let obstructed = Paths.support / "current.json"
    try files.createDirectory(at: obstructed, withIntermediateDirectories: false)
    try put("untouched", obstructed / "marker")
    let picker = AppModel()
    let original = picker.profile, target = Presets.pairs[0]
    t.throwing("a failed switch reports the problem") { try picker.activateProfile(target) }
    t.equal(picker.profile, original, "a failed write cannot change the active profile")
    t.equal(try String(contentsOf: obstructed / "marker", encoding: .utf8), "untouched", "the unexpected directory is intact")
    try files.removeItem(at: obstructed)
    try picker.activateProfile(target)
    t.equal(ProfileStore.current(), target, "retry persists the exact pair")
    t.equal(picker.profile, target, "the visible and reopened profiles agree")
    // Files of another version: what is missing or unknown gets its usual value, the rest stays.
    try put("{\"keepBackups\": 7, \"lastPage\": \"no such page\", \"later\": [1]}", Paths.support / "preferences.json")
    preferences = Preferences()
    preferences.keepBackups = 7
    t.equal(ProfileStore.preferences(), preferences, "preferences of another version keep what can be read")
    let older = UUID()
    try put("{\"id\": \"\(older)\", \"name\": \"Older\", \"values\": {}, \"later\": true}", ProfileStore.folder / "\(older).json")
    t.expect(ProfileStore.all().contains { $0.id == older && $0.name == "Older" }, "a profile of another version is read")
    try put("{\"id\": \"\(older)\", \"name\": \"Older\", \"values\": {}}", ProfileStore.folder / "copy.json")
    t.equal(ProfileStore.all().filter { $0.id == older }.count, 1, "a copy made by hand is not shown twice")
    for profile in ProfileStore.all() where !profile.builtIn { try ProfileStore.delete(profile) }
    t.expect(ProfileStore.all().allSatisfy(\.builtIn), "deleted profiles are gone")
}

@MainActor
private func switchChecks(_ t: Checks) throws {
    let all = try Switches.load(Switches.file)
    t.expect(all.count > 500, "the list of switches is whole: \(all.count)")
    t.equal(Set(all.map(\.name)).count, all.count, "each switch is there once")
    for item in all {
        t.expect(OwnLine.isName(item.name) != item.isKept, "\(item.name) can be set, or is marked as kept")
        t.expect(!item.place.isEmpty, "\(item.name) says where it is read")
        if item.state == .used { t.expect(item.installed != nil && !item.what.isEmpty, "\(item.name) is in use: it has a value and a text") }
        for choice in item.choices ?? [] { t.expect(OwnLine.parse("\(item.name)=\(choice)") != nil || item.isKept, "\(item.name)=\(choice) can be set") }
        t.expect(!(item.installed ?? "").contains("/Users/"), "\(item.name) holds no path of this Mac")
    }
    t.expect(OwnLine.kept.allSatisfy { name in all.first { $0.name == name }?.isKept ?? true }, "what the launcher keeps is marked")
    let names = Set(all.map(\.name))
    // These switches can be used without a dedicated settings page.
    // An outdated generated file otherwise looks complete to the UI checks.
    for name in ["VICTORY_METAL_PULL_ONE_ENC", "VICTORY_SPATIAL_QUEUE", "VICTORY_AUDIO_PACING", "VICTORY_XMA_FAST",
                 "VICTORY_DEPTH_TWIN_GROUPS", "VICTORY_METAL_NIGHT_CONTACT"] {
        t.expect(all.contains { $0.name == name && $0.state == .used && $0.installed == "1" }, "\(name) is on in Standard")
    }
    // Check the dry-run values, including switches explicitly disabled by R7.
    let profile = [
        "VICTORY_MOD_MENU": "1", "VICTORY_FRAMEGEN_HAND": "1", "VICTORY_FRAMEGEN_ORDER": "0",
        "VICTORY_FRAMEGEN_CABIN": "1", "VICTORY_FRAMEGEN_TRAFFIC": "2", "VICTORY_FRAMEGEN_SHADE": "2",
        "VICTORY_FRAMEGEN_LAMP": "2", "VICTORY_METAL_PREPARE_R7": "1",
        "VICTORY_FRAMEGEN_TRAIL": "1", "VICTORY_FRAMEGEN_WIRES": "1", "VICTORY_METALFX_EDGE_BOUNDS": "0",
        "VICTORY_METAL_COPY_OVERLAP": "1",
        "VICTORY_FRAMEGEN_TRACK": "1", "VICTORY_FRAMEGEN_UNCOVER": "1", "VICTORY_FRAMEGEN_ROAD": "1",
        "VICTORY_FRAMEGEN_STABLE": "1", "VICTORY_METALFX_WIRES": "1", "VICTORY_METALFX_DITHER": "1",
        "VICTORY_METAL_CULL_CUT": "0", "VICTORY_METALFX_REACTIVE": "1",
        "VICTORY_METAL_PRESENT_STRENGTH": "1.0", "VICTORY_METAL_UPSCALER_SHARPEN": "0.6",
        "VICTORY_HIDE_CURSOR": "1", "VICTORY_SKIP_INTRO": "1", "VICTORY_DSTORAGE_CHECK": "1", "VICTORY_VM_REGION_SHORT": "1",
        "VICTORY_METAL_PULL_IN_TITLE": "1", "VICTORY_METAL_PULL_ONCE": "1", "VICTORY_METAL_R8_ATOMICS": "1",
        "VICTORY_ARGS_PLAN": "1", "VICTORY_SLOT_NULLS": "1", "VICTORY_TYPED_VIEW_SWEEP": "1200",
        "VICTORY_HAIR_TABLES": "1", "VICTORY_FAULT_PRIORITY": "1", "VICTORY_EXPOSURE_REALTIME": "1",
        "VICTORY_THREAD_PRIORITY": "record_fixed", "VICTORY_SHADER_CLEAN": "0",
        "VICTORY_ROAD_NORMAL_BIAS": "0", "VICTORY_NO_DEPTH_WRITE": "",
        "VICTORY_FRAMEGEN": "mvfg", "VICTORY_FRAMEGEN_PACE": "seen", "VICTORY_FRAMEGEN_HITCH": "1",
        "VICTORY_D16S8_BIAS": "1", "VICTORY_AMBIENT_POINTS": "1", "VICTORY_AMBIENT_LAYERS": "1",
        "VICTORY_AMBIENT_POSTS": "1", "VICTORY_AMBIENT_COVERAGE": "1",
        "VICTORY_METALFX_REPAIR": "1", "VICTORY_METAL_SMALL_LOOKS": "shared",
        "VICTORY_METALFX_FOLIAGE": "1", "VICTORY_METAL_SHARPEN_LINEAR": "1",
        "VICTORY_METAL_LOD_HISTORY": "1", "VICTORY_MIP_REUSE_TAIL": "1",
        "VICTORY_MIP_EARLY_VIEW": "1", "VICTORY_AMBIENT_GRID": "1",
        "VICTORY_AMBIENT_BULBS": "1",
        "VICTORY_WIRE_OVERLAY": "1", "VICTORY_METAL_UPSCALE_WAIT": "1", "VICTORY_METAL_SHADOW_PAIRS": "1",
        "VICTORY_METAL_TILE_KINDS": "1", "VICTORY_METAL_SMALL_PASSES": "1", "VICTORY_METAL_UNORM_CLEARS": "1",
        "VICTORY_SAMPLER_SECOND_BIAS": "1", "VICTORY_METAL_MSC_FLAGS": "0x48f", "VICTORY_MSC_COMPUTE_UNORM": "1",
        "VICTORY_MSC_STAGE_FLAGS": "1", "VICTORY_ONE_TIME_DRAWS": "1", "VICTORY_SHORT_FIRST": "1",
        "VICTORY_METAL_PULL_LEAN": "reads", "VICTORY_METAL_PULL_SHARE": "1", "VICTORY_METAL_INDIRECT_ZEROS": "1",
        "VICTORY_METAL_HASH_MIX": "1", "VICTORY_METAL_GROUP_SIZE": "1", "VICTORY_METAL_NO_APP_NAP": "1",
        "VICTORY_METAL_BUF_HEAP_MB": "64", "VICTORY_HEAP_SYNC_CALLER": "1", "VICTORY_HEAP_TABLES_LAZY": "1",
        "VICTORY_FAST_KEYS": "1", "VICTORY_MARKS_CHECKED": "1", "VICTORY_MIP_GAP_REPAIR": "1",
        "VICTORY_MIP_NO_VIEW": "1", "VICTORY_MIP_POOL_OWED": "1", "VICTORY_XMEM_RESERVATIONS": "1",
        "VICTORY_XMEM_BATCH": "1", "VICTORY_ROW_BOUNDS": "1", "VICTORY_BCPACK_FAST": "wide",
        "VICTORY_DSTORAGE_BATCH": "oldest", "VICTORY_DSTORAGE_REREAD": "1", "VICTORY_NULL_QUEUE_PORT": "1",
        "VICTORY_SOUND_SSE": "1", "VICTORY_XMA_LEAN": "1",
    ]
    for (name, value) in profile {
        t.expect(all.contains { $0.name == name && $0.state == .used && $0.installed == value && !$0.isKept },
                 "\(name) matches the packaged Standard profile")
    }
    for name in ["VICTORY_FRAMEGEN_TRAIL", "VICTORY_FRAMEGEN_WIRES", "VICTORY_METALFX_EDGE_BOUNDS", "VICTORY_METAL_COPY_OVERLAP",
                 "VICTORY_METALFX_REPAIR", "VICTORY_METALFX_FOLIAGE", "VICTORY_METAL_SHARPEN_LINEAR", "VICTORY_METAL_LOD_HISTORY",
                 "VICTORY_MIP_REUSE_TAIL", "VICTORY_MIP_EARLY_VIEW", "VICTORY_AMBIENT_GRID",
                 "VICTORY_AMBIENT_BULBS"] {
        let item = all.first { $0.name == name }
        let alternate = item?.installed == "0" ? (name == "VICTORY_METALFX_EDGE_BOUNDS" ? "4" : "1") : "0"
        t.expect(item?.choices?.contains(alternate) == true, "\(name) has an independent alternate value")
        if let item, let installed = item.installed {
            let other = ["VICTORY_FRAMEGEN_DETAIL=1"]
            let off = Switches.lines(of: Profile(name: "trial", extra: other), setting: item, to: .env(name, alternate))
            t.equal(off, other + ["\(name)=\(alternate)"], "\(name) can be changed independently")
            t.equal(Switches.lines(of: Profile(name: "trial", extra: off), setting: item, to: .env(name, installed)), other,
                    "\(name) resets to Standard without clearing other choices")
        }
    }
    for name in ["VICTORY_IMPOSTER_MIP_BIAS", "VICTORY_METAL_ANISOTROPY", "VICTORY_NO_ALPHA_IS_ONE", "VICTORY_MIPS_BURST_AHEAD", "VICTORY_METAL_PRESENT_ONE_PASS"] {
        t.expect(all.contains { $0.name == name && $0.state == .open && $0.installed == nil && !$0.isKept },
                 "\(name) stays opt-in")
    }
    let wireKeys = Set(all.filter { $0.name.hasPrefix("VICTORY_WIRE_OVERLAY") }.map(\.name))
    t.equal(wireKeys.count, 11, "wire coverage includes the main switch and ten suffixes")
    let skipped = all.first { $0.name == "VICTORY_METAL_SKIP_DISPATCH" }?.installed?.split(separator: ",") ?? []
    t.expect(skipped.count == 32 && Set(skipped).count == 32, "Standard replaces only the 32 selected lighting programs")
    t.expect(!all.contains { $0.what.hasPrefix("0.6;") || $0.what.hasPrefix("0.6 (") }, "version numbers stay intact in switch descriptions")
    for setting in Catalogue.all {
        for change in setting.emit(setting.standard, [:]) {
            if case .env(let name, _) = change { t.expect(names.contains(name), "\(name) of “\(setting.title)” is in the list") }
        }
    }
    // One switch set by hand: a line only where one is needed, and it goes before the other pages.
    if let item = all.first(where: { $0.name == "VICTORY_LOD_SCALE" }), let installed = item.installed {
        let own = Profile(name: "x", extra: ["VICTORY_FOG_FIX=1", "VICTORY_LOD_SCALE=1.3", "-VICTORY_LOD_SCALE"])
        t.equal(Switches.lines(of: own, setting: item, to: .env(item.name, "1.2")), ["VICTORY_FOG_FIX=1", "VICTORY_LOD_SCALE=1.2"], "a new value replaces the old lines")
        t.equal(Switches.lines(of: own, setting: item, to: .env(item.name, installed)), ["VICTORY_FOG_FIX=1"], "the build's own value needs no line")
        t.equal(Switches.lines(of: own, setting: item, to: .unset(item.name)), ["VICTORY_FOG_FIX=1", "-VICTORY_LOD_SCALE"], "a switch can be left out")
        t.equal(Switches.lines(of: own, setting: item, to: nil), ["VICTORY_FOG_FIX=1"], "a line can be taken away")
    }
    for setting in Catalogue.all {
        guard case .toggle = setting.kind, setting.needs == nil else { continue }
        let other = setting.standard == "1" ? "0" : "1"
        guard case .env(let name, let value)? = setting.emit(other, [setting.id: other]).first, let item = all.first(where: { $0.name == name }),
              let installed = item.installed, installed != value, !item.isKept else { continue }
        let page = Profile(name: "x", values: [setting.id: other])
        t.equal(Switches.lines(of: page, setting: item, to: .env(name, installed)), ["\(name)=\(installed)"], "\(name): the build's value needs a line when “\(setting.title)” says otherwise")
        t.equal(Switches.lines(of: page, setting: item, to: .env(name, value)), [], "\(name): and none for what the page says already")
        break
    }
    t.equal(Switches.find("lod scale", nil, among: all).first?.name, "VICTORY_LOD_SCALE", "a search by the words of a name")
    t.expect(Switches.find("shadow", .used, among: all).allSatisfy { $0.state == .used }, "a search within one state")
    t.expect(Switches.find("no such thing at all", nil, among: all).isEmpty, "a search without a match")
}
