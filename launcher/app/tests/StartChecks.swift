// SPDX-License-Identifier: GPL-3.0-or-later
// The game's settings file and the runner, on files of our own: a made-up settings.xml and a stand-in for a build whose
// "game" only waits. start-script.sh checks the shell entry point in a separate fixture.

import CryptoKit
import Foundation

@MainActor func startChecks(_ t: Checks) async throws {
    try admissionChecks(t)
    try gameSettingsChecks(t)
    try frameRateSettingsChecks(t)
    try await endChecks(t)
    try await runnerChecks(t)
}

@MainActor private func admissionChecks(_ t: Checks) throws {
    let pipe = Pipe()
    let reader = pipe.fileHandleForReading, writer = pipe.fileHandleForWriting
    try writer.write(contentsOf: Data("REA".utf8))
    DispatchQueue.global().asyncAfter(deadline: .now() + .milliseconds(20)) {
        try? writer.write(contentsOf: Data("DY session\n".utf8))
    }
    t.equal(try Runner.admissionLine(reader, milliseconds: 2_000), "READY session\n", "split replies do not need EOF")
    t.throwing("an inherited writer cannot block the launcher") {
        _ = try Runner.admissionLine(reader, milliseconds: 10)
    }
    try writer.close()
    for invalid in ["", "READY", "READY\0\n", "READY\nGO\n", String(repeating: "a", count: 512) + "\n"] {
        let other = Pipe()
        try other.fileHandleForWriting.write(contentsOf: Data(invalid.utf8))
        try other.fileHandleForWriting.close()
        t.throwing("malformed or truncated admission is rejected") {
            _ = try Runner.admissionLine(other.fileHandleForReading, milliseconds: 500)
        }
    }
}

// MARK: The game's settings

/// The form the game writes: Windows line ends, no line end after the last line, names that occur in several sections.
private let sample = """
    <?xml version="1.0" encoding="UTF-8"?>

    <rage__fwSystemSettingsCollection>
      <versionMajor value="6" />
      <graphics>
        <versionMajor value="6" />
        <gamma value="25" />
        <graphicsQualityPreset value="0.000000" />
      </graphics>
      <!-- <grassLod value="9.000000" /> -->
      <advancedGraphics>
        <versionMajor value="6" />
        <grassLod value="0.800000" />
        <motionBlur value="true" />
        <waterReflectionResX value="512" />
        <manualMipBias value="-1.500000" />
      </advancedGraphics>
      <video>
        <uiResolution>
          <width value="3840" />
        </uiResolution>
        <resolutionFullscreen>
          <width value="1920" />
        </resolutionFullscreen>
        <vSync value="2" />
      </video>
      <videoCardDescription>Xbox Series S</videoCardDescription>
    </rage__fwSystemSettingsCollection>
    """.replacingOccurrences(of: "\n", with: "\r\n")

@MainActor private func frameRateSettingsChecks(_ t: Checks) throws {
    let standard = Compose.run(Profile(name: "Standard"))
    let thirty = Compose.run(Profile(name: "30", values: ["performance.limit": "30"]))
    let sixty = Compose.run(Profile(name: "60", values: ["performance.limit": "60"]))
    t.expect(standard.changes.isEmpty && thirty.changes.isEmpty, "Standard and 30 leave the game’s own frame limit alone")
    t.equal(Compose.optionsFile(sixty), "", "60 requests no clock or presentation override")
    t.equal(Compose.gameFile(sixty), "frameRateLimit=60\ndesiredFPS=60\nvSync=1\n", "60 requests the three settings together")

    let folder = t.folder / "frame-rate"
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let file = folder / "settings.xml", memory = folder / "launcher/memory.json"
    let request = ["frameRateLimit": "60", "desiredFPS": "60", "vSync": "1"]
    let cap = #"<frameRateLimit value="30" />"#
    let target = #"<desiredFPS value="30.000000" />"#
    let sync = #"<vSync value="2" />"#
    let original = sample.replacingOccurrences(of: sync, with: cap + target + sync)
    func write(_ text: String) throws { try Data(text.utf8).write(to: file) }
    func set(_ wanted: [String: String]) throws -> [String] { try GameSettings.apply(wanted, to: file, memory: memory) }
    func skipped(_ wanted: [String: String], _ text: String, _ why: String) throws {
        try write(text)
        let notes = try set(wanted)
        t.expect(notes.count == 1 && notes[0].hasPrefix("NOTE ") && notes[0].contains(why), "one FPS skip note names \(why)")
        t.equal(try Data(contentsOf: file), Data(text.utf8), "no partial frame settings for \(why)")
    }
    try skipped(request, original.replacingOccurrences(of: cap, with: ""), "frameRateLimit")
    try skipped(request, original.replacingOccurrences(of: target, with: target + target), "desiredFPS")
    try skipped(request, original.replacingOccurrences(of: sync, with: #"<vSync value="unknown" />"#), "vSync")
    try skipped(request, original.replacingOccurrences(of: cap, with: #"<frameRateLimit value="-1" />"#), "frameRateLimit")
    try skipped(["frameRateLimit": "60", "vSync": "1"], original, "incomplete")
    t.expect(!FileManager.default.fileExists(atPath: memory.path), "skipped requests own no settings")

    try write(original)
    _ = try set(request)
    let applied = try String(contentsOf: file, encoding: .utf8)
    let expected = original.replacingOccurrences(of: cap, with: #"<frameRateLimit value="60" />"#)
        .replacingOccurrences(of: target, with: #"<desiredFPS value="60.000000" />"#)
        .replacingOccurrences(of: sync, with: #"<vSync value="1" />"#)
    t.equal(applied, expected, "only the three frame settings change, each in its original format")
    let remembered = try Data(contentsOf: memory)
    let edited = original.replacingOccurrences(of: target, with: #"<desiredFPS value="40.000000" />"#)
    try skipped(request, edited, "desiredFPS")
    t.equal(try Data(contentsOf: memory), remembered, "an in-game change keeps the original frame settings for later")
    try write(applied)
    _ = try set([:])
    t.equal(try Data(contentsOf: file), Data(original.utf8), "returning to Standard restores the three original values")

    try write(sample)
    var mixed = request
    mixed["motionBlur"] = "0"
    _ = try set(mixed)
    let blurOnly = sample.replacingOccurrences(of: #"<motionBlur value="true""#, with: #"<motionBlur value="false""#)
    t.equal(try Data(contentsOf: file), Data(blurOnly.utf8), "skipping the frame request leaves other settings available")
}

@MainActor private func gameSettingsChecks(_ t: Checks) throws {
    let folder = t.folder / "game-settings"
    try FileManager.default.createDirectory(at: folder / "launcher", withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let file = folder / "settings.xml", memory = folder / "launcher/memory.json"
    let original = Data(sample.utf8)
    try original.write(to: file)
    chmod(file.path, 0o644)
    func now(_ key: String) -> String? { GameSettings.read(file)[key] }
    func set(_ wanted: [String: String]) throws -> [String] { try GameSettings.apply(wanted, to: file, memory: memory) }
    func edit(_ a: String, _ b: String) throws {
        let text = String(decoding: try Data(contentsOf: file), as: UTF8.self)
        precondition(text.contains(a))
        try Data(text.replacingOccurrences(of: a, with: b).utf8).write(to: file)
    }

    t.equal(now("grassLod"), "0.800000", "reads a value, not the one in the comment")
    t.equal(now("versionMajor"), nil, "a name in several sections is not read without its section")
    t.equal(now("resolutionFullscreen/width"), "1920", "reads a value by its section")
    t.equal(GameSettings.read(folder / "none.xml"), [:], "no file: no values")

    // Nothing wanted, nothing remembered: nothing written.
    t.equal(try set([:]), [], "nothing to do")
    t.expect(!FileManager.default.fileExists(atPath: memory.path), "no memory file without a change")

    var said = try set(["grassLod": "0.4", "motionBlur": "0", "waterReflectionResX": "256", "manualMipBias": "-1"])
    t.equal(said.count, 4, "four changes said")
    t.equal(now("grassLod"), "0.400000", "six decimals")
    t.equal(now("motionBlur"), "false", "a switch in the file's words")
    t.equal(now("waterReflectionResX"), "256", "a whole number")
    t.equal(now("manualMipBias"), "-1.000000", "a negative value")
    let changed = String(decoding: try Data(contentsOf: file), as: UTF8.self)
    t.equal(changed, sample.replacingOccurrences(of: "<grassLod value=\"0.800000\"", with: "<grassLod value=\"0.400000\"")
        .replacingOccurrences(of: "<motionBlur value=\"true\"", with: "<motionBlur value=\"false\"")
        .replacingOccurrences(of: "\"512\"", with: "\"256\"").replacingOccurrences(of: "-1.500000", with: "-1.000000"), "nothing else changed")
    t.equal((try FileManager.default.attributesOfItem(atPath: file.path))[.posixPermissions] as? Int, 0o644, "the file keeps its permissions")
    t.equal(try set(["grassLod": "0.4", "motionBlur": "0", "waterReflectionResX": "256", "manualMipBias": "-1"]), [], "the same again does nothing")

    // Changed again: the original stays the first one.
    _ = try set(["grassLod": "0.6", "motionBlur": "false"])
    t.equal(now("grassLod"), "0.600000", "changed again")
    t.equal(now("waterReflectionResX"), "512", "no longer wanted: put back")
    _ = try set([:])
    t.equal(try Data(contentsOf: file), original, "all put back: byte for byte the original")
    t.equal(try set([:]), [], "put back once, then nothing to do")

    // Not in the file, more than once, or of another kind: left out and said, the rest is done.
    said = try set(["noSuchKey": "1", "width": "800", "gamma": "15.5", "grassLod": "0.5", "vSync": "\" /><x value=\"1"])
    t.equal(said.filter { $0.hasPrefix("NOTE ") }.count, 4, "four left out: \(said)")
    t.equal(now("grassLod"), "0.500000", "the one that fits is done")
    t.equal(now("gamma"), "25", "a whole number does not become a fraction")
    t.equal(now("resolutionFullscreen/width"), "1920", "a name that occurs twice is not touched")
    _ = try set(["resolutionFullscreen/width": "1280"])
    t.equal(now("resolutionFullscreen/width"), "1280", "with its section it is")
    t.equal(now("uiResolution/width"), "3840", "and only that one")
    _ = try set(["vSync": "1", "video/vSync": "10"])
    t.equal(now("uiResolution/width"), "3840", "one place under two names does not break the file")
    _ = try set([:])
    t.equal(try Data(contentsOf: file), original, "the original again")

    // The player changes a value in the game after our start.
    _ = try set(["grassLod": "0.4", "motionBlur": "0"])
    try edit("<grassLod value=\"0.400000\"", "<grassLod value=\"0.700000\"")
    said = try set(["grassLod": "0.4", "motionBlur": "0"])
    t.equal(now("grassLod"), "0.700000", "the newer choice in the game stays")
    t.expect(said.contains { $0.hasPrefix("NOTE grassLod") }, "and it is said")
    _ = try set(["grassLod": "0.3", "motionBlur": "0"])
    t.equal(now("grassLod"), "0.300000", "a newer choice in the launcher counts again")
    try edit("<grassLod value=\"0.300000\"", "<grassLod value=\"0.900000\"")
    _ = try set([:])
    t.equal(now("grassLod"), "0.900000", "no longer wanted, but changed in the game: it stays")
    t.equal(now("motionBlur"), "true", "the other one is put back")
    t.equal(try set([:]), [], "and it is forgotten")
    // Already as wanted, by the player's own hand: ours to leave alone, also later.
    _ = try set(["grassLod": "0.9"])
    _ = try set([:])
    t.equal(now("grassLod"), "0.900000", "what was so already is not ours to put back")

    // A file that is not there, or not what we know.
    t.expect(try GameSettings.apply(["grassLod": "1"], to: folder / "none.xml", memory: memory).first?.hasPrefix("NOTE ") ?? false, "no file: said")
    for broken in ["<a><b value=\"1\" /></c>", "<a><b value=\"1\"", "<a><b value='1' /></a>", "<a>"] {
        let other = folder / "broken.xml"
        try Data(broken.utf8).write(to: other)
        t.expect(try GameSettings.apply(["b": "2"], to: other, memory: folder / "launcher/other.json").first?.hasPrefix("NOTE ") ?? false, "unknown form: \(broken)")
        t.equal(try Data(contentsOf: other), Data(broken.utf8), "and it stays as it is: \(broken)")
    }
    // Read only folder: nothing is lost, neither the file nor what is remembered.
    let kept = try Data(contentsOf: file)
    let locked = folder / "locked"
    try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
    try kept.write(to: locked / "settings.xml")
    chmod(locked.path, 0o500)
    t.throwing("a folder that cannot be written") { _ = try GameSettings.apply(["grassLod": "0.1"], to: locked / "settings.xml", memory: folder / "launcher/locked.json") }
    chmod(locked.path, 0o700)
    t.equal(try Data(contentsOf: locked / "settings.xml"), kept, "the file is as before")
    t.equal(try GameSettings.apply([:], to: locked / "settings.xml", memory: folder / "launcher/locked.json"), [], "and nothing is remembered as changed")

    let copies = try FileManager.default.contentsOfDirectory(atPath: (folder / "launcher/game-settings-before").path)
    t.expect(copies.count == 5, "the last five copies are kept: \(copies.count)")
}

// MARK: How a start ends

/// Exercise the production admission/EOF protocol even for a script which only prints a result.
func admittedFixture(_ body: String) throws -> Data {
    let source = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent() / "Resources/start.sh"
    let template = try String(contentsOf: source, encoding: .utf8)
    guard let split = template.range(of: "# The build: a real folder") else { throw CocoaError(.fileReadCorruptFile) }
    return Data((String(template[..<split.lowerBound]) + body).utf8)
}

/// What the player is told when the game has ended, with a synthetic script.
@MainActor func endChecks(_ t: Checks) async throws {
    let files = FileManager.default
    let folder = t.folder / "ends"
    try files.createDirectory(at: folder, withIntermediateDirectories: true)
    defer { for url in [folder, Paths.support] { try? files.removeItem(at: url) } }
    let script = folder / "say.sh", log = folder / "20261223_051506_recomendado_r7.log"
    var preferences = Preferences()
    preferences.backupBeforePlay = false
    func run(_ profile: Profile, _ says: [String], code: Int, log lines: [String]) async throws -> Runner {
        try Data((lines.joined(separator: "\n") + "\n").utf8).write(to: log)
        try admittedFixture("#!/bin/sh\ncat \"$2\" \"$3\" > '\(folder.path)/given.txt'\n" + says.map { "echo '\($0)'\n" }.joined() + "exit \(code)\n").write(to: script)
        let r = Runner()
        r.script = script
        r.program = script
        r.gameFailed = true
        r.play(profile, build: Build(url: folder), preferences: preferences)
        t.expect(!r.gameFailed, "a new start forgets the last one")
        t.expect(await wait { !r.isBusy }, "a start ends: \(r.state)")
        return r
    }

    // Two changes that count: one of the settings, and a line of the player's own.
    var one = Profile(name: "One change"), two = Profile(name: "Two changes")
    one.values["graphics.lod"] = "0.80"
    two.values["graphics.lod"] = "0.80"
    two.extra = ["VICTORY_FRAMEGEN_QUEUE=0"]
    two.values["graphics.small"] = Catalogue.byID["graphics.small"]?.standard
    t.equal([one.changes, two.changes, Profile.testedOnce.changes], [1, 2, 0], "how many settings are changed; the tested value is no change")

    // Lines as they stand in real logs: the graphics chip has next to nothing to do in menus, and at least 30 ms in the world.
    func frames(_ gpu: String) -> String { "2026-12-23T13:18:06.966359Z  INFO victory_gpu::metal: metal frame summary frame=1609 fps=15.22 frame_ms=65.7 gpu_ms=\(gpu) gpu_errors=0 worst_ms=98" }
    let menus = frames("1.4"), world = frames("62.9"), crash = "VIctory: unhandled exception 0x80000003 at victory-image-b99f876b74d4a77f.dll+0x2219650"
    let crashed = "The game crashed. Check the session log for details. A crash record is available only if you enabled it."
    struct End {
        let name: String, profile: Profile
        var code = 0
        let log: [String], says: [String]
        var not: [String] = []
    }
    let tested = Profile.testedOnce
    let ends = [
        End(name: "a crash while loading, two changes", profile: two, log: [menus, crash, "one more line"], says: ["The game stopped while it was loading. 2 settings are changed, and one of them may be", PlayControls.once, "your profile stays"], not: ["95", "crashed"]),
        End(name: "a crash while loading, one change", profile: one, code: 5, log: [menus, crash], says: ["stopped while it was loading. 1 setting is changed, and that may be", PlayControls.once], not: ["settings are", "95"]),
        End(name: "a crash before the first frame", profile: one, log: [crash], says: ["stopped while it was loading. 1 setting is changed"]),
        End(name: "a crash while loading, as tested", profile: tested, log: [menus, crash], says: ["The game stopped while it was loading. Start it again.", "verify the files in Builds"], not: ["changed", "tested", "95"]),
        End(name: "an error while loading, two changes", profile: two, code: 3, log: [menus], says: ["closed with an error while it was loading (code 3). 2 settings are changed", PlayControls.once]),
        End(name: "an error while loading, as tested", profile: tested, code: 3, log: [menus], says: ["closed with an error while it was loading (code 3). Start it again."], not: ["changed", "tested", "95"]),
        End(name: "Rosetta while loading", profile: one, code: 70, log: [menus], says: ["Rosetta reported an error while the game was loading. 1 setting is changed"]),
        End(name: "a crash in the world", profile: two, log: [menus, world, world, crash], says: [crashed], not: ["loading", "changed"]),
        End(name: "a crash in the world, as tested", profile: tested, log: [menus, world, crash], says: [crashed], not: ["95"]),
        End(name: "an error in the world", profile: two, code: 3, log: [menus, world], says: ["The game closed with an error (code 3). The session's log has the details."], not: ["loading", "changed"]),
        End(name: "Rosetta in the world", profile: two, code: 70, log: [menus, world], says: ["Rosetta reported an error. The session's log has the details."], not: ["loading", "changed"]),
    ]
    for end in ends {
        let r = try await run(end.profile, ["STATE start Starting the game", "STATE playing \(log.path)", "STATE ended \(end.code)"], code: end.code, log: end.log)
        guard case .failed(let text) = r.state else { t.expect(false, "\(end.name): \(r.state)"); continue }
        let why = text.replacingOccurrences(of: "\u{A0}", with: " ")
        for words in end.says { t.expect(why.contains(words), "\(end.name) says “\(words)”: \(why)") }
        for words in end.not { t.expect(!why.contains(words), "\(end.name) does not say “\(words)”: \(why)") }
        t.expect(r.gameFailed, "\(end.name): other settings may help")
    }
    // The game never came up, and the script does not say why.
    var r = try await run(two, ["STATE start Starting the game", "sh: something is missing"], code: 5, log: [])
    if case .failed(let why) = r.state {
        t.expect(why.hasPrefix("The game did not start (code 5). 2\u{A0}settings are changed") && why.hasSuffix("something is missing"), "no game, two changes: \(why)")
    } else { t.expect(false, "no game: \(r.state)") }
    t.expect(r.gameFailed, "no game: other settings may help")
    r = try await run(tested, ["sh: something is missing"], code: 5, log: [])
    t.equal(r.state, .failed("The game did not start (code 5). sh: something is missing"), "no game, as tested")
    // Where settings cannot help: the script's own reason, a session that ended well, a start that was called off.
    r = try await run(two, ["PROBLEM The disk is full."], code: 1, log: [])
    t.equal(r.state, .failed("The disk is full."), "a reason of the script stays as it is")
    t.expect(!r.gameFailed, "and other settings do not help there")
    r = try await run(two, ["STATE playing \(log.path)", "STATE ended 0"], code: 0, log: [menus])
    t.expect(r.state == .idle && !r.gameFailed, "left from the menu: \(r.state)")
    r = try await run(two, ["STATE cancelled"], code: 130, log: [])
    t.expect(r.state == .idle && !r.gameFailed, "called off: \(r.state)")

    // What the starts were given, and how they are noted.
    let given = folder / "given.txt"
    _ = try await run(one, ["STATE playing \(log.path)", "STATE ended 0"], code: 0, log: [world])
    t.equal(try String(contentsOf: given, encoding: .utf8), "VICTORY_LOD_SCALE=0.80\n", "a start with the changed setting")
    t.equal(StartRecord.all().last?.profile, "One change", "noted with its profile")
    _ = try await run(.testedOnce, ["STATE playing \(log.path)", "STATE ended 0"], code: 0, log: [world])
    t.equal(try String(contentsOf: given, encoding: .utf8), "", "once with the tested settings: nothing is passed on")
    t.equal(StartRecord.all().last?.profile, "Tested settings, once", "noted as such")
    t.equal(StartRecord.all().last?.options, [], "with nothing changed")
    let shown = Sessions.named([Session(log: log, start: Date(), duration: 60)], builds: [], starts: StartRecord.all())
    t.equal(shown.first?.profile, "Tested settings, once", "and shown so in the list of sessions")

    try files.createDirectory(at: Paths.support / "run", withIntermediateDirectories: true)
    // A note of an older launcher has no number of changes; a game that it started is still found and followed to its end.
    try Data("STATE playing \(log.path)\nSTATE ended 0\n".utf8).write(to: Paths.support / "run/output.txt")
    try Data((menus + "\n" + crash + "\n").utf8).write(to: log)
    for (changed, words) in [("", "verify the files in Builds"), (",\"changed\":3", "3\u{A0}settings are changed")] {
        let game = Process()
        game.executableURL = URL(fileURLWithPath: "/bin/sleep")
        game.arguments = ["1"]
        try game.run()
        let note = "{\"pid\":\(game.processIdentifier),\"date\":\(Date().timeIntervalSinceReferenceDate),\"build\":\"\(folder.path)\",\"hide\":false\(changed)}"
        try Data(note.utf8).write(to: Paths.support / "run/start.json")
        try files.createDirectory(at: Paths.lock, withIntermediateDirectories: true)
        try Data("\(game.processIdentifier) game\n".utf8).write(to: Paths.lock / "owner")
        let later = Runner()
        later.refresh()
        t.expect(later.isBusy, "a launcher opened later finds the game\(changed)")
        // The next launch publishes before the old observer handles its exit.
        let replacement = Data("replacement".utf8)
        try files.removeItem(at: Paths.lock)
        try replacement.write(to: Paths.support / "run/start.json", options: .atomic)
        try Data("PROBLEM Unrelated session\n".utf8).write(to: Paths.support / "run/output.txt", options: .atomic)
        t.expect(await wait { !later.isBusy }, "and its end")
        t.equal(try Data(contentsOf: Paths.support / "run/start.json"), replacement, "late observer preserves a newer start")
        try Data("STATE playing \(log.path)\nSTATE ended 0\n".utf8).write(to: Paths.support / "run/output.txt")
        if case .failed(let why) = later.state { t.expect(why.contains(words) && later.gameFailed, "with “\(words)”: \(why)") } else { t.expect(false, "a later launcher: \(later.state)") }
    }
}

// MARK: The runner, with a stand-in for a build

/// A build whose "game" waits until its wineserver is asked to stop it, or until `seconds` are over.
/// With `shaders` it also has a translator, which gets as far as half of them and then waits to be stopped the same way.
private func standIn(_ name: String, seconds: Int = 20, code: Int = 0, logText: String = "all well",
                     shaders: Bool = false, tablePath: String? = "target/fixture-tables") throws -> Build {
    let files = FileManager.default
    let build = Paths.skydive / name
    try files.createDirectory(at: build / "tools/macos", withIntermediateDirectories: true)
    try files.createDirectory(at: build / "target/wine-cx/bin", withIntermediateDirectories: true)
    func write(_ path: String, _ text: String) throws {
        try Data(text.utf8).write(to: build / path)
        chmod((build / path).path, 0o755)
    }
    let disk = URL(fileURLWithPath: #filePath).deletingLastPathComponent() / "stand-in-disk.sh"
    let tableLine = tablePath.map { "export VICTORY_BCPACK_TABLES=\"$PWD/\($0)\"" } ?? ""
    try write("tools/macos/zver-r7.sh", """
        export VICTORY_LOD_SCALE=1.12
        export VICTORY_METAL_PRESENT_ASPECT=fit
        export VICTORY_METAL_UPSCALER=metalfx
        export VICTORY_KEPT_MIPS_MB=4096
        export VICTORY_DSTORAGE_INFLATE_CACHE=512
        export VICTORY_METAL_MESH_PULL_AHEAD=1
        export VICTORY_METAL_TEX_MIP_DROP=0
        export VICTORY_OUTPUT=1920x1080
        export VICTORY_METAL_CONSERVATIVE_GRID=40x23
        export VICTORY_GAME_DIR="$HOME/game"
        \(tableLine)
        \(shaders ? "export VICTORY_CACHE_DIR=\"Z:$HOME/Library/Caches/shaders\"" : "")
        \(try String(contentsOf: disk, encoding: .utf8))

        """)
    try write("tools/macos/forjavi-play.sh", """
        #!/bin/sh
        R=$(cd "$(dirname "$0")/../.." && pwd)
        if [ "$FORJAVI_DRY_RUN" = 1 ]; then echo "# environment"; env | grep VICTORY_ | sort; echo "$3"; exit 0; fi
        log="$R/runs/$(date +%Y%m%d_%H%M%S)_recomendado_r7.log"
        env > "$R/runs/environment.txt"; echo "$1 $2 $3" > "$R/runs/arguments.txt"
        echo '\(logText)' > "$log"; ln -sfn "$log" "$R/runs/recomendado.log"
        n=0; while [ ! -e "$WINEPREFIX/stop" ] && [ $n -lt \(seconds * 5) ]; do sleep 0.2; n=$((n+1)); done
        [ ! -e "$WINEPREFIX/stop" ] || { rm "$WINEPREFIX/stop"; exit 0; }
        exit \(code)

        """)
    try write("target/wine-cx/bin/wineserver", """
        #!/bin/sh
        [ "$1" != -k ] || touch "$WINEPREFIX/stop"
        exit 0

        """)
    for file in Builds.required where !files.fileExists(atPath: (build / file).path) {
        try files.createDirectory(at: (build / file).deletingLastPathComponent(), withIntermediateDirectories: true)
        try write(file, "#!/bin/sh\nexit 0\n")
    }
    if shaders {
        try write("target/wine-cx/bin/wine", """
            #!/bin/sh
            trap '' TERM
            echo 'shaders.rpf: 1200 of 2400 containers (50%), 1 s; all files so far: 0 cached, 1200 translated, 0 refused'
            n=0; while [ ! -e "$WINEPREFIX/stop" ] && [ $n -lt 100 ]; do
                [ ! -e "$HOME/translated" ] || { rm "$HOME/translated"; echo 'shaders.rpf: 300 of 4100 pipelines to make (7%), 1 s; 300 ready'; }
                sleep 0.2; n=$((n+1))
            done
            rm -f "$WINEPREFIX/stop"
            exit 1

            """)
    }
    if let tablePath {
        let file = build / tablePath
        try files.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("synthetic".utf8).write(to: file)
    }
    let list = Process()
    list.executableURL = URL(fileURLWithPath: "/bin/sh")
    list.currentDirectoryURL = build
    let inputs = files.fileExists(atPath: (build / "launcher").path) ? "tools target launcher" : "tools target"
    list.arguments = ["-c", "find \(inputs) -type f -exec shasum -a 256 {} + > RELEASE.sha256"]
    try list.run()
    list.waitUntilExit()
    return Build(url: build)
}

/// Waits until something is so, but not for ever.
@MainActor private func wait(_ seconds: Double = 15, until ok: () -> Bool) async -> Bool {
    let end = Date().addingTimeInterval(seconds)
    while !ok() {
        if Date() > end { return false }
        try? await Task.sleep(for: .milliseconds(50))
    }
    return true
}

/// The active profile can still carry the identity of Standard after someone edits it.
/// An upgrade must preserve those values, even if the first preflight fails.
@MainActor private func upgradeChecks(_ t: Checks, runner: Runner) async throws {
    let files = FileManager.default
    let oldName = Builds.installedName, newName = oldName + "-v0.2.0"
    let current = Paths.support / "current.json", preferences = Paths.support / "preferences.json"
    let saved = t.folder / "saved-runtime"
    defer {
        for url in [Paths.skydive / oldName, Paths.skydive / newName, saved, current, preferences] {
            try? files.removeItem(at: url)
        }
    }
    let table = "launcher/app/Resources/bcpack-tables.bin"
    let old = try standIn(oldName, tablePath: table)
    var edited = Presets.all[0]
    edited.values = [
        "display.sharpen": "0.40", "performance.textures": "8192",
        "performance.files": "2048", "performance.apps": "1",
    ]
    ProfileStore.saveCurrent(edited)
    let original = try Data(contentsOf: current)
    // Preferences written before the file chooser existed.
    try Data(#"{"build":"","keepBackups":20,"backupBeforePlay":false}"#.utf8).write(to: preferences)
    let app = AppModel()
    app.load()
    t.equal(app.build?.name, oldName, "the previous runtime is selected")
    t.equal(app.profile, edited, "the edited Standard profile loads")
    let new = try standIn(newName, tablePath: nil)
    app.builds = Builds.find()
    t.equal(app.build?.name, oldName, "staging another runtime keeps the selection")
    app.preferences.build = new.name
    app.savePreferences()

    let reopened = AppModel()
    reopened.load()
    guard let selected = reopened.build, let previous = reopened.builds.first(where: { $0.name == oldName }) else {
        return t.expect(false, "both builds remain available after reopening")
    }
    t.equal(selected.name, newName, "the selected runtime survives reopening")
    t.expect(previous.manifest != selected.manifest, "the runtime manifest changed")
    t.equal(reopened.preferences.keepBackups, 20, "the previous backup limit survives")
    t.expect(!reopened.preferences.backupBeforePlay && reopened.preferences.tablesFile.isEmpty, "legacy preferences use automatic lookup")
    t.equal(reopened.profile, edited, "a build switch keeps all four edits")
    let expected = [
        "VICTORY_METAL_UPSCALER_SHARPEN=0.40", "VICTORY_KEPT_MIPS_MB=8192",
        "VICTORY_DSTORAGE_INFLATE_CACHE=2048", "VICTORY_QOS=1",
    ]
    t.equal(Compose.optionsFile(Compose.run(reopened.profile)), expected.joined(separator: "\n") + "\n", "exact options after upgrade")

    // Temporarily take the sole old copy out of automatic lookup.
    try files.moveItem(at: old.url, to: saved)
    let missing = await runner.dryRun(reopened.profile, build: selected, preferences: reopened.preferences)
    t.expect(!missing.ok && missing.text.contains("Missing or incompatible BCPack tables"), "a clean runtime needs a local table")
    try files.moveItem(at: saved, to: old.url)
    t.expect(await Builds.verify(previous), "the older runtime and its local table verify")
    let recovered = await runner.dryRun(reopened.profile, build: selected, preferences: reopened.preferences)
    let lines = Set(recovered.text.components(separatedBy: .newlines))
    t.expect(recovered.ok && lines.contains("VICTORY_BCPACK_TABLES=\((old.url / table).path)"), "automatic lookup finds the existing local table")
    t.expect(Set(expected).isSubset(of: lines), "the saved edits override the new runtime defaults")
    t.equal(try Data(contentsOf: current), original, "selection and preflight leave the active profile unchanged")
    var pair = Presets.pairs[0]
    pair.values["performance.textures"] = "1024"
    pair.extra = ["VICTORY_KEPT_MIPS_MB=2048", "-VICTORY_SPILL_SHADERS"]
    ProfileStore.saveCurrent(pair)
    let savedPair = try Data(contentsOf: current)
    let upgraded = AppModel()
    upgraded.load()
    t.equal(upgraded.profile, pair, "the new build honours the edited pair")
    let plan = await runner.dryRun(upgraded.profile, build: selected, preferences: upgraded.preferences)
    let actual = Set(plan.text.components(separatedBy: .newlines))
    let wanted: Set<String> = ["VICTORY_RENDER_SIZE=1024x576", "VICTORY_METAL_CONSERVATIVE_GRID=32x18",
                               "VICTORY_KEPT_MIPS_MB=2048", "VICTORY_DSTORAGE_INFLATE_CACHE=0",
                               "VICTORY_METAL_MESH_PULL_AHEAD=0", "VICTORY_METAL_KEEP_HEAPS=0,0,0"]
    t.expect(plan.ok && wanted.isSubset(of: actual), "the chip, compact buffers and explicit cache override reach the new build")
    t.expect(!actual.contains { $0.hasPrefix("VICTORY_SPILL_SHADERS=") }, "an explicit unset wins over the memory preset")
    t.equal(try Data(contentsOf: current), savedPair, "checking the new build leaves the edited pair untouched")

    // Confirm a switch from the edited Pro · 16 GB above. Keep the tier and drop its old overrides.
    guard let chip = Presets.chips.first(where: { $0.name == "M2 Pro" }) else { return t.expect(false, "M2 Pro is available") }
    try upgraded.activateProfile(upgraded.selection(chip))
    let snapshot = try Data(contentsOf: current)
    let mac = AppModel()
    mac.load()
    guard let build = mac.build, build.name == newName else { return t.expect(false, "the runtime selection survives the chip switch") }
    t.equal(mac.profile.id.uuidString, "5EB3AC00-0000-4000-8000-000000000131", "M2 Pro · 16 GB reopens")
    t.expect(mac.uses(chip) && mac.uses(Presets.memories[0]) && mac.profile.extra.isEmpty, "both parts active without old lines")
    t.equal(Compose.gameFile(mac.nextLaunch), "shadowParticleShadows=false\nwaterReflectionResX=256\nwaterReflectionResY=128\n",
            "M2 Pro requests only smoke and water changes")
    let preview = await runner.dryRun(mac.profile, build: build, preferences: mac.preferences)
    t.expect(preview.ok, "M2 Pro · 16 GB preflight succeeds")
    let env = Set(preview.text.components(separatedBy: .newlines))
    t.expect(!env.contains { $0.hasPrefix("VICTORY_METAL_BUDGET_GB=") }, "the launcher leaves the budget to play-main-mac.sh")
    for line in ["VICTORY_RENDER_SIZE=1152x648", "VICTORY_METAL_CONSERVATIVE_GRID=36x21",
                 "VICTORY_KEPT_MIPS_MB=512", "VICTORY_DSTORAGE_INFLATE_CACHE=0", "VICTORY_SPILL_SHADERS=1",
                 "VICTORY_METAL_MESH_PULL_AHEAD=0", "VICTORY_METAL_KEEP_HEAPS=0,0,0", "VICTORY_METAL_TEX_MIP_DROP=0"] {
        t.expect(env.contains(line), "M2 Pro · 16 GB reaches the stand-in with \(line)")
    }
    t.equal(try Data(contentsOf: current), snapshot, "preflight preserves the M2 Pro selection")

    t.expect(!files.fileExists(atPath: (new.url / table).path), "the launcher does not copy the old table into the new runtime")
    t.expect(!files.fileExists(atPath: Paths.lock.path), "preflight releases the Wine lock")
}

/// The two choices that the failed starts of 25 December did not have: what the window sets, what the file holds, what a
/// reopened launcher shows and what the game would get, each read on its own.
@MainActor private func persistenceChecks(_ t: Checks, runner: Runner) async throws {
    let files = FileManager.default
    let current = Paths.support / "current.json", name = Builds.installedName + "-persistence"
    defer {
        for url in [Paths.skydive / name, current, ProfileStore.folder] { try? files.removeItem(at: url) }
    }
    let build = try standIn(name)
    guard let render = Catalogue.byID[Catalogue.renderID], let textures = Catalogue.byID["performance.textures"] else {
        return t.expect(false, "the picture size and the texture cache are settings")
    }
    func stored() throws -> Values {
        (try JSONSerialization.jsonObject(with: Data(contentsOf: current)) as? [String: Any])?["values"] as? Values ?? ["": "none"]
    }
    func reopened() -> AppModel {
        let app = AppModel()
        app.load()
        return app
    }
    /// The size, its grid and the cache as the game would get them. "-": the build's own.
    func game(_ app: AppModel) async -> [String] {
        let plan = await runner.dryRun(app.profile, build: build, preferences: Preferences())
        t.expect(plan.ok, "a dry run: \(plan.text)")
        let lines = plan.text.components(separatedBy: .newlines)
        return ["VICTORY_RENDER_SIZE=", "VICTORY_METAL_CONSERVATIVE_GRID=", "VICTORY_KEPT_MIPS_MB="].map { name in
            lines.last { $0.hasPrefix(name) }.map { String($0.dropFirst(name.count)) } ?? "-"
        }
    }

    // All four starts of the comparison, each after closing and opening the launcher.
    for (size, cache, values, expected) in [
        ("1152x648", "8192", [render.id: "1152x648", textures.id: "8192"], ["1152x648", "36x21", "8192"]),
        ("1280x720", "4096", [:], ["-", "40x23", "4096"]),
        ("1152x648", "4096", [render.id: "1152x648"], ["1152x648", "36x21", "4096"]),
        ("1280x720", "8192", [textures.id: "8192"], ["-", "40x23", "8192"]),
    ] as [(String, String, Values, [String])] {
        let app = reopened()
        app.set(render, size)
        app.set(textures, cache)
        t.equal(try stored(), values, "\(size) and \(cache) MB: the file")
        let next = reopened()
        t.equal(next.profile.values, values, "\(size) and \(cache) MB: a reopened launcher")
        t.equal(await game(next), expected, "\(size) and \(cache) MB: what the game gets")
        t.equal(try stored(), values, "\(size) and \(cache) MB: neither changes the file")
    }

    // Edits kept under a name survive a visit to a preset; those of a preset last only until another profile is chosen.
    let app = reopened()
    app.set(render, "1152x648")
    app.set(textures, "8192")
    let mine = Profile(name: "Persistence", values: app.profile.values)
    try ProfileStore.save(mine)
    for profile in [Presets.all[1], Presets.all[0]] {
        app.profile = profile
        ProfileStore.saveCurrent(profile)
        t.equal(reopened().profile, profile, "“\(profile.name)” is in use after reopening")
    }
    t.equal(await game(reopened()), ["-", "40x23", "4096"], "Standard brings none of the edits back")
    guard let kept = reopened().profiles.first(where: { $0.id == mine.id }) else { return t.expect(false, "the named profile is kept") }
    ProfileStore.saveCurrent(kept)
    t.equal(await game(reopened()), ["1152x648", "36x21", "8192"], "the named profile has them")
}

@MainActor private func runnerChecks(_ t: Checks) async throws {
    let files = FileManager.default
    let game = Paths.home / "game"
    try files.createDirectory(at: game, withIntermediateDirectories: true)
    try Data("synthetic".utf8).write(to: game / "game_scarlett_master.exe")
    try files.createDirectory(at: Paths.data / "saves", withIntermediateDirectories: true)
    try Data("a save".utf8).write(to: Paths.data / "saves/one")
    try files.createDirectory(at: Paths.gameSettings.deletingLastPathComponent(), withIntermediateDirectories: true)
    try files.createDirectory(at: Paths.prefix / "dosdevices", withIntermediateDirectories: true)
    try files.createSymbolicLink(atPath: (Paths.prefix / "dosdevices/c:").path, withDestinationPath: "../drive_c")
    try files.createSymbolicLink(atPath: (Paths.prefix / "dosdevices/z:").path, withDestinationPath: "/")
    try Data("1.0.0-R7\n".utf8).write(to: Paths.prefix / ".victory-r7-100-seeded")
    let program = t.folder / "program.sh"
    try Data("#!/bin/sh\nprintf '%s\\n' \"$@\" > '\(t.folder.path)/called.txt'\necho 'NOTE A note from the settings.'\n".utf8).write(to: program)
    chmod(program.path, 0o755)
    let names = (0..<4).map { "VIctory-SebMac-1.0.0-R7-check\($0)" }
    defer {
        for name in names { try? files.removeItem(at: Paths.skydive / name) }
        for url in [game, Paths.base, Paths.support, program, t.folder / "called.txt"] { try? files.removeItem(at: url) }
    }
    // Only the temporary copy knows the hash of our synthetic tables.
    let template = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent() / "Resources/start.sh"
    let script = t.folder / "fixture-start.sh"
    try files.copyItem(at: template.deletingLastPathComponent() / "first-pipelines.txt", to: t.folder / "first-pipelines.txt")
    let digest = SHA256.hash(data: Data("synthetic".utf8)).map { String(format: "%02x", $0) }.joined()
    let content = try String(contentsOf: template, encoding: .utf8).replacingOccurrences(
        of: #"(?m)^tables_sha256=[a-f0-9]{64}$"#, with: "tables_sha256=\(digest)", options: .regularExpression)
    try Data(content.utf8).write(to: script)
    func runner() -> Runner {
        let r = Runner()
        r.script = script
        r.program = program
        return r
    }
    try await upgradeChecks(t, runner: runner())
    try await persistenceChecks(t, runner: runner())
    var preferences = Preferences()
    preferences.backupBeforePlay = false
    var profile = Profile(name: "Checks")
    // This older stand-in must receive exactly one compatible change.
    profile.values["controls.rumble"] = "1"
    let build = try standIn(names[0])

    let legacy = Paths.support / "run"
    try files.createDirectory(at: legacy, withIntermediateDirectories: true)
    for file in ["start.json", "output.txt"] { try Data("legacy".utf8).write(to: legacy / file) }
    // A dry run.
    let r = runner()
    let dry = await r.dryRun(profile, build: build, preferences: preferences)
    t.expect(dry.ok && dry.text.contains("VICTORY_PLAYER_OPTIONS=0") && dry.text.contains("series-s"), "dry run: \(dry.text)")
    t.equal(r.state, .idle, "a dry run leaves the state alone")
    t.expect(!files.fileExists(atPath: Paths.lock.path), "and leaves no lock")
    // The fixture has no overlay default. Check the explicit option reaching the
    // script, independently of the packer's default checked in SaveChecks.
    let noMenu = Profile(name: "No overlay", values: [ModMenu.id: "0", "controls.rumble": "1"])
    var withMenu = build
    withMenu.currentRelease = true
    withMenu.supportsModMenu = true
    let currentPlan = await r.dryRun(noMenu, build: withMenu, preferences: preferences)
    let olderPlan = await r.dryRun(noMenu, build: build, preferences: preferences)
    let currentLines = Set(currentPlan.text.components(separatedBy: .newlines))
    let olderLines = Set(olderPlan.text.components(separatedBy: .newlines))
    t.expect(currentPlan.ok && currentLines.contains("VICTORY_MOD_MENU=0"), "v0.2.0 receives the player's off switch")
    t.expect(olderPlan.ok && !olderLines.contains { $0.hasPrefix("VICTORY_MOD_MENU=") }, "older runtimes receive no overlay option")
    t.expect(currentLines.contains("VICTORY_PAD_RUMBLE=1") && olderLines.contains("VICTORY_PAD_RUMBLE=1"), "both runtimes keep ordinary controller switches")
    preferences.tablesFile = (t.folder / "user tables.bin").path
    let missing = await r.dryRun(profile, build: build, preferences: preferences)
    t.expect(!missing.ok && missing.text.contains("selected BCPack file"), "a missing explicit selection is reported")
    try Data("synthetic".utf8).write(to: URL(fileURLWithPath: preferences.tablesFile))
    let configured = await r.dryRun(profile, build: build, preferences: preferences)
    t.expect(configured.ok && configured.text.contains("VICTORY_BCPACK_TABLES=\(preferences.tablesFile)"), "the chosen file wins")
    preferences.tablesFile = ""

    // The owner can be between mkdir and publication, unreadable, abandoned or active.
    // Exercise independent child processes, with a backup requested and an interrupted
    // restore sentinel. A loser must not even open the profile or prepare a preview.
    let runFolder = Paths.support / "run-v017"
    try files.createDirectory(at: runFolder, withIntermediateDirectories: true)
    let sentinels = ["options.txt", "game-settings.txt", "output.txt", "start.json"]
    for name in sentinels { try Data("unchanged".utf8).write(to: runFolder / name) }
    let beforeHistory = StartRecord.all().count
    let beforeBackups = Saves.backups().count
    let pending = Paths.data / ".saves-new-exclusion"
    try files.createDirectory(at: pending, withIntermediateDirectories: false)
    try files.createDirectory(at: Paths.lock, withIntermediateDirectories: true)
    var competing = preferences
    competing.backupBeforePlay = true
    for mark in ["", "incomplete", "99999999 game\n", "\(getpid()) game \(UUID().uuidString)\n"] {
        if !mark.isEmpty { try Data(mark.utf8).write(to: Paths.lock / "owner") }
        let rival = runner()
        rival.play(profile, build: build, preferences: competing)
        t.expect(await wait { !rival.isBusy }, "contender refused")
        if case .failed = rival.state { t.passed += 1 } else { t.expect(false, "play admitted a contender") }
        let preview = await runner().dryRun(profile, build: build, preferences: competing)
        t.expect(!preview.ok, "preview cannot bypass the claim")
        t.equal((try? String(contentsOf: Paths.lock / "owner", encoding: .utf8)) ?? "", mark, "foreign owner preserved")
        t.expect(files.fileExists(atPath: pending.path), "no restore cleanup")
        t.equal(StartRecord.all().count, beforeHistory, "no competing history")
        t.equal(Saves.backups().count, beforeBackups, "no competing backup")
        for name in sentinels {
            t.equal(try String(contentsOf: runFolder / name, encoding: .utf8), "unchanged", "loser preserves \(name)")
        }
    }
    try files.removeItem(at: pending)
    try files.removeItem(at: Paths.lock / "owner")
    try files.removeItem(at: Paths.lock)

    // Start, find it again from a second launcher, stop.
    var over = 0
    r.whenEnded = { over += 1 }
    // This once with the backup of the saves before it.
    preferences.backupBeforePlay = true
    r.play(profile, build: build, preferences: preferences)
    preferences.backupBeforePlay = false
    t.expect(r.isBusy, "busy at once")
    guard await wait(until: { if case .running = r.state { true } else { false } }) else {
        let said = (try? String(contentsOf: runFolder / "output.txt", encoding: .utf8)) ?? ""
        return t.expect(false, "the stand-in runs: \(r.state) \(said)")
    }
    t.expect(files.fileExists(atPath: (Paths.lock / "owner").path), "the lock is held")
    t.expect(r.log?.lastPathComponent.hasSuffix("_recomendado_r7.log") ?? false, "the log is known: \(String(describing: r.log))")
    t.equal(r.notes, ["A note from the settings."], "notes come through")
    let given = (try? String(contentsOf: build.url / "runs/environment.txt", encoding: .utf8)) ?? ""
    t.expect(given.contains("WINEPREFIX=\(Paths.prefix.path)\n") && !given.contains("VL_") && !given.contains("VICTORY_LAUNCHER_HOME"), "the game's surroundings")
    t.expect((try? String(contentsOf: t.folder / "called.txt", encoding: .utf8))?.contains("--game-settings\n") ?? false, "the settings were asked for")
    t.equal(StartRecord.all().last?.profile, "Checks", "the start is recorded")
    let second = runner()
    second.refresh()
    if case .running = second.state { t.passed += 1 } else { t.expect(false, "a launcher opened later finds the game: \(second.state)") }
    t.equal(second.log, r.log, "and its log")
    for file in ["start.json", "output.txt"] {
        t.equal(try Data(contentsOf: legacy / file), Data("legacy".utf8), "legacy \(file) preserved")
    }
    // An owner cannot append to a substituted request file, even if
    // the session PID, ticket, owner and directory still match.
    let controls = try files.contentsOfDirectory(atPath: Paths.lock.path).filter { $0.hasPrefix("request-") }
    if controls.count == 1, let name = controls.first {
        let request = Paths.lock / name, saved = t.folder / "original-request"
        second.stop()
        t.equal(try Data(contentsOf: request), Data(), "an observer cannot interrupt a live owner")
        try files.moveItem(at: request, to: saved)
        try Data().write(to: request)
        r.stop()
        t.equal(try Data(contentsOf: request), Data(), "substituted request file stays empty")
        try files.removeItem(at: request)
        try files.moveItem(at: saved, to: request)
    } else { t.expect(false, "one request file for the admitted start") }
    let captured = try sentinels.map { try Data(contentsOf: runFolder / $0) }
    let contender = runner()
    contender.play(.testedOnce, build: build, preferences: competing)
    t.expect(await wait { !contender.isBusy }, "a second process fails while the game runs")
    contender.stop()
    let blocked = await runner().dryRun(.testedOnce, build: build, preferences: preferences)
    t.expect(!blocked.ok, "an active launch excludes a preview")
    t.equal(try sentinels.map { try Data(contentsOf: runFolder / $0) }, captured, "the active files are untouched")
    t.expect(r.isBusy, "the rejected process cannot stop the winner")
    r.play(profile, build: build, preferences: preferences)
    if case .running = r.state { t.passed += 1 } else { t.expect(false, "a second Play does nothing: \(r.state)") }
    r.stop()
    t.equal(r.state, .stopping, "stopping")
    t.expect(await wait { r.state == .idle }, "stopped: \(r.state)")
    t.equal(over, 1, "told once that it is over")
    t.expect(await wait { !second.isBusy }, "the second launcher sees it too: \(second.state)")
    t.expect(!files.fileExists(atPath: Paths.lock.path), "the lock is gone")

    // Ends by itself: well, with an error, with a crash.
    for (i, (code, text, good)) in [(0, "all well", true), (3, "all well", false), (0, "VIctory: unhandled exception 0xc0000005", false)].enumerated() {
        try? files.removeItem(at: Paths.skydive / names[1])
        let r = runner()
        r.play(profile, build: try standIn(names[1], seconds: 1, code: code, logText: text), preferences: preferences)
        t.expect(await wait { !r.isBusy }, "case \(i) ends")
        if case .failed(let why) = r.state { t.expect(!good && why.contains(code == 3 ? "code 3" : "stopped while it was loading") && why.contains("1\u{A0}setting is changed"), "case \(i): \(why)") } else { t.expect(good && r.state == .idle, "case \(i): \(r.state)") }
    }

    // Stop while it still gets ready: the game never starts.
    let starts = StartRecord.all().count
    try Data("#!/bin/sh\nsleep 1\n".utf8).write(to: program)
    try? files.removeItem(at: build.url / "runs/arguments.txt")
    let q = runner()
    q.play(profile, build: build, preferences: preferences)
    t.expect(await wait { StartRecord.all().count == starts + 1 }, "admitted before stop")
    q.stop()
    t.expect(await wait { !q.isBusy }, "a stop while getting ready: \(q.state)")
    t.equal(q.state, .idle, "no complaint after a stop")
    t.expect(!files.fileExists(atPath: (build.url / "runs/arguments.txt").path) && !files.fileExists(atPath: Paths.lock.path), "nothing started, no lock left")
    t.equal(StartRecord.all().count, starts + 1, "the start is still in the list")

    // The shaders before the game: how far they are, seen by a second launcher too. Then the rest is left out, or the start called off.
    let translating = try standIn(names[3], shaders: true)
    for skips in [true, false] {
        let p = runner()
        p.skipShaders()
        t.equal(p.state, .idle, "nothing to skip without a start")
        p.play(profile, build: translating, preferences: preferences)
        t.expect(await wait { p.state == .preparing(.shaders, done: 1200, total: 2400) }, "half of the shaders: \(p.state)")
        t.expect(p.isBusy, "no second start meanwhile")
        let later = runner()
        later.refresh()
        t.equal(later.state, .preparing(.shaders, done: 1200, total: 2400), "a launcher opened later knows how far they are")
        later.skipShaders()
        t.equal(later.state, p.state, "a second launcher cannot skip preparation")
        try Data().write(to: Paths.home / "translated")
        t.expect(await wait { p.state == .preparing(.pipelines, done: 300, total: 4100) && later.state == p.state }, "then Metal builds them: \(p.state), \(later.state)")
        if skips {
            p.skipShaders()
            t.equal(p.state, .starting("Starting without the rest of the shaders"), "skipped")
            t.expect(await wait { if case .running = p.state { true } else { false } }, "the game starts without the rest: \(p.state)")
            t.expect(p.notes.contains { $0.contains("skipped preparing the shaders") }, "and the player is told: \(p.notes)")
        }
        p.stop()
        t.equal(p.state, .stopping, "stopping")
        t.expect(await wait { !p.isBusy && !later.isBusy }, "a stop ends it: \(p.state), \(later.state)")
        t.equal(p.state, .idle, "without a complaint")
        t.equal((try? files.contentsOfDirectory(atPath: (translating.url / "runs").path).count { $0.hasSuffix("_recomendado_r7.log") }) ?? 0, 1, "one game was started, and none after a stop")
        t.expect(!files.fileExists(atPath: Paths.lock.path) && !files.fileExists(atPath: (Paths.prefix / "stop").path), "the lock is given back and the translator is gone")
        t.expect(!files.fileExists(atPath: (Paths.home / "Library/Caches/shaders/prepared.txt").path), "what is not finished is not noted as finished")
    }

    // Even a matching PID and time cannot establish that every child has exited.
    let k = runner()
    k.play(profile, build: build, preferences: preferences)
    t.expect(await wait { if case .running = k.state { true } else { false } }, "runs before the cut: \(k.state)")
    let owner = Paths.lock / "owner"
    let torn = pid_t((try? String(contentsOf: owner, encoding: .utf8))?.split(separator: " ").first ?? "") ?? 0
    t.expect(torn > 1 && kill(torn, SIGKILL) == 0, "the script is torn away")
    t.expect(await wait { !k.isBusy }, "seen: \(k.state)")
    t.expect(files.fileExists(atPath: owner.path), "the lock is left")
    try Data().write(to: Paths.prefix / "stop")
    t.expect(await wait { !files.fileExists(atPath: (Paths.prefix / "stop").path) }, "the stand-in's game ends")
    let made = try files.attributesOfItem(atPath: owner.path)[.modificationDate] as? Date ?? Date()
    try files.setAttributes([.modificationDate: made.addingTimeInterval(3600)], ofItemAtPath: owner.path)
    k.play(profile, build: build, preferences: preferences)
    t.expect(await wait { !k.isBusy }, "the same number an hour later is somebody else")
    if case .failed(let why) = k.state { t.expect(why.contains("left its lock behind"), why) } else { t.expect(false, "somebody else's lock: \(k.state)") }
    t.expect(files.fileExists(atPath: owner.path), "and it stays")
    try files.setAttributes([.modificationDate: made], ofItemAtPath: owner.path)
    try Data("{\"pid\":\(torn),\"date\":\(made.timeIntervalSinceReferenceDate),\"build\":\"\(build.url.path)\",\"hide\":false}".utf8).write(to: Paths.support / "run/start.json")
    k.play(profile, build: build, preferences: preferences)
    t.expect(await wait { !k.isBusy }, "matching stale claim still refuses play")
    if case .failed = k.state { t.passed += 1 } else { t.expect(false, "stale claim was reused") }
    t.expect(files.fileExists(atPath: owner.path), "a crash leaves a quarantined claim")
    try files.removeItem(at: Paths.lock) // only the synthetic fixture owns this abandoned directory

    // A damaged build, and a lock of somebody else.
    let damaged = try standIn(names[2])
    try Data("other".utf8).write(to: damaged.url / "target/wine-cx/bin/wineserver")
    chmod((damaged.url / "target/wine-cx/bin/wineserver").path, 0o755)
    let d = runner()
    d.play(profile, build: damaged, preferences: preferences)
    t.expect(await wait { !d.isBusy }, "a damaged build ends")
    if case .failed(let why) = d.state { t.expect(why.contains("not as it was released"), why) } else { t.expect(false, "a damaged build: \(d.state)") }
    try files.createDirectory(at: Paths.lock, withIntermediateDirectories: true)
    let somebody = Process()
    somebody.executableURL = URL(fileURLWithPath: "/bin/sleep")
    somebody.arguments = ["60"]
    try somebody.run()
    defer { somebody.terminate() }
    try Data("\(somebody.processIdentifier) somebody else\n".utf8).write(to: Paths.lock / "owner")
    let e = runner()
    e.refresh()
    t.equal(e.state, .elsewhere, "another's game is seen")
    e.play(profile, build: build, preferences: preferences)
    e.stop()
    t.equal(e.state, .elsewhere, "and neither started over nor stopped")
    // This launcher holds the lock itself while it puts saves back: that is no game, and it is over in a moment.
    try Data("\(getpid()) launcher-restore\n".utf8).write(to: Paths.lock / "owner")
    let s = runner()
    s.refresh()
    t.equal(s.state, .idle, "a restore of our own is not another's game")
    s.play(profile, build: build, preferences: preferences)
    t.expect(await wait { !s.isBusy }, "a start during a restore ends")
    if case .failed(let why) = s.state { t.expect(why.contains("saves"), why) } else { t.expect(false, "a start during a restore: \(s.state)") }
    t.expect(files.fileExists(atPath: (Paths.lock / "owner").path), "the restore keeps its lock")
    try files.removeItem(at: Paths.lock)
    // A preview refuses to repair. Real Play must still recover with backup disabled.
    try files.moveItem(at: Paths.saves, to: Paths.data / ".saves-old-99999999")
    let during = await runner().dryRun(profile, build: build, preferences: preferences)
    t.expect(!during.ok && during.text.contains("interrupted restore"), "preview preserves pending restore")
    t.expect(!files.fileExists(atPath: Paths.lock.path), "refused preview releases its own claim before returning to Play")
    t.expect(files.fileExists(atPath: (Paths.data / ".saves-old-99999999/one").path), "pending restore left intact")
    s.play(profile, build: build, preferences: preferences)
    t.expect(await wait { if case .running = s.state { true } else { false } }, "a start after recovery: \(s.state)")
    t.expect(files.fileExists(atPath: (Paths.saves / "one").path), "the game does not start without its saves")
    s.stop()
    t.expect(await wait { !s.isBusy }, "and stops: \(s.state)")
    if !files.fileExists(atPath: Paths.saves.path) { try files.moveItem(at: Paths.data / ".saves-old-99999999", to: Paths.saves) }
    try files.createDirectory(at: Paths.lock, withIntermediateDirectories: true)
    // Its end is noticed without another look.
    let other = Process()
    other.executableURL = URL(fileURLWithPath: "/bin/sleep")
    other.arguments = ["1"]
    try other.run()
    try Data("\(other.processIdentifier) game\n".utf8).write(to: Paths.lock / "owner")
    let f = runner()
    f.refresh()
    t.equal(f.state, .elsewhere, "a session of another launcher")
    t.expect(await wait(5) { f.state == .idle }, "and its end")
    // A dead owner that is not ours: the lock stays, and the player is told.
    try Data("99999999 game\n".utf8).write(to: Paths.lock / "owner")
    e.refresh()
    t.equal(e.state, .idle, "nobody runs")
    e.play(profile, build: build, preferences: preferences)
    t.expect(await wait { !e.isBusy }, "a dead lock ends the start")
    if case .failed(let why) = e.state { t.expect(why.contains("left its lock behind"), why) } else { t.expect(false, "a dead lock: \(e.state)") }
    t.expect(files.fileExists(atPath: (Paths.lock / "owner").path), "another owner's lock is never removed")
    try files.removeItem(at: Paths.lock)
}
