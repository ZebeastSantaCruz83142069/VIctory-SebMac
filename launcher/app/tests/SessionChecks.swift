// SPDX-License-Identifier: GPL-3.0-or-later
// Sessions and builds, on logs and folders invented here.

import CryptoKit
import Foundation

/// A log as the layer writes it, from invented numbers.
private struct InventedLog {
    var text: String
    let start: Date
    let coloured: Bool

    init(_ started: String = "2026-12-22 19:50:13 -0800", coloured: Bool = true, manifest: String = String(repeating: "ab", count: 32)) {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd HH:mm:ss Z"
        start = format.date(from: started)!
        self.coloured = coloured
        text = "forjavi-play: started \(started) profile=recomendado tag=r7 log=/somewhere/x.log\nforjavi-play: VIctory-SebMac R7 dev verified SHA-256 \(manifest)\n"
    }

    private func stamp(_ second: Double) -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.timeZone = TimeZone(secondsFromGMT: 0)
        format.dateFormat = "yyyy-MM-dd'T'HH:mm:ss.SSS'000Z'"
        return format.string(from: start.addingTimeInterval(second))
    }

    mutating func summary(_ second: Double, fps: Double, gpu: Double, errors: Int = 0, shown: Double? = nil) {
        if let shown { text += String(format: "victory_metal: delivery 5.045 s: real 72 generated 72 unshown 0 gaps90 0 visible_fps %.2f\n", shown) }
        let fields = [("frame", "99"), ("fps", String(format: "%.2f", fps)), ("frame_ms", String(format: "%.1f", 1000 / fps)), ("gpu_ms", String(format: "%.1f", gpu)), ("gpu_errors", "\(errors)"), ("worst_ms", "79")]
        if coloured {
            text += "\u{1B}[2m\(stamp(second))\u{1B}[0m \u{1B}[32m INFO\u{1B}[0m \u{1B}[2mvictory_gpu::metal\u{1B}[0m\u{1B}[2m:\u{1B}[0m metal frame summary "
            text += fields.map { "\u{1B}[3m\($0.0)\u{1B}[0m\u{1B}[2m=\u{1B}[0m\($0.1)" }.joined(separator: " ") + "\n"
        } else {
            text += "\(stamp(second))  INFO victory_gpu::metal: metal frame summary " + fields.map { "\($0.0)=\($0.1)" }.joined(separator: " ") + "\n"
        }
    }

    mutating func line(_ second: Double, _ words: String) { text += "\(stamp(second))  INFO victory_hle: \(words)\n" }

    func parsed(_ name: String = "20261222_195013_recomendado_r7.log", changed: Date? = nil) -> Session? {
        Array(text.utf8).withUnsafeBytes { Sessions.parse($0, log: URL(fileURLWithPath: "/nowhere/\(name)"), changed: changed) }
    }
}

@MainActor func sessionChecks(_ t: Checks) async throws {
    // The same numbers with and without colour codes: menus, then the world with one slow stretch and one short stop.
    var seen: [Session] = []
    for coloured in [true, false] {
        var log = InventedLog(coloured: coloured)
        log.summary(20, fps: 33.8, gpu: 1.8, shown: 33.9)
        log.summary(25, fps: 30, gpu: 1.2, shown: 30)
        // 20 values of 15 FPS, 6 of 12 (100 s to 125 s), 10 of 15; one single value of 5 far from the slow stretch.
        for i in 0..<36 {
            let fps = i == 32 ? 13.5 : (14..<20).contains(i) ? 12.0 : 15.0
            log.summary(30 + Double(i) * 5, fps: fps, gpu: 62, errors: i == 30 ? 2 : 0, shown: fps * 2)
        }
        log.line(212, "the last line with a time")
        log.text += "victory_metal: a line without a time\n"
        guard let session = log.parsed() else { t.expect(false, "an invented log is read"); continue }
        let how = coloured ? "with colours" : "without colours"
        t.equal(session.points.count, 36, "only the world counts, \(how)")
        t.equal(session.typical, 15, "typical, \(how)")
        t.equal(session.slowest, 12, "slowest half minute, \(how)")
        t.equal(session.slowStretch, 100...125, "where it is, \(how)")
        t.equal(session.shown, 30, "shown with generated frames, \(how)")
        t.equal(session.gpuErrors, 2, "graphics errors, \(how)")
        t.equal(session.duration, 212, "length, \(how)")
        t.equal(session.manifest, "abababababab", "the build's number, \(how)")
        t.expect(!session.crashed, "no crash, \(how)")
        t.equal(session.start, log.start, "start, \(how)")
        seen.append(session)
    }
    if seen.count == 2 { t.equal(seen[0].points, seen[1].points, "colours change nothing") }

    // The two clocks drift. Count the last delivery before each world sample, once.
    var cadence = InventedLog()
    func delivery(_ gaps: String, _ missing: Int, _ shown: Int, _ longest: String = "") -> String {
        "victory_metal: delivery 5.000 s: real 75 generated 75 unshown \(missing) gaps90 \(gaps) visible_fps \(shown)\(longest)\n"
    }
    cadence.text += delivery("8", 3, 30, " longest_ms 905")
    cadence.summary(20, fps: 30, gpu: 2) // menu
    cadence.summary(25, fps: 15, gpu: 60) // no new report
    cadence.text += delivery("7", 2, 27, " longest_ms 630")
    cadence.text += delivery("1", 1, 29, " longest_ms 120.5")
    cadence.summary(30, fps: 15, gpu: 60)
    cadence.text += delivery("2", 0, 30) // older build
    cadence.summary(35, fps: 15, gpu: 60)
    cadence.text += delivery("0", 4, 0, " longest_ms 0")
    cadence.summary(40, fps: 15, gpu: 60)
    cadence.text += delivery("1.5", 0, 31)
    cadence.summary(45, fps: 15, gpu: 60)
    cadence.text += delivery("100000000000000000000000", 0, 31)
    cadence.summary(50, fps: 15, gpu: 60)
    cadence.text += delivery("4", 2, 25, " longest_ms 520")
    if let session = cadence.parsed() {
        t.equal(session.points.map(\.delivery?.gaps), [nil, 1, 2, 0, nil, nil], "gaps matched to complete world summaries")
        t.equal(session.points.compactMap(\.delivery?.longest), [120.5], "a zero gap or missing maximum has no time")
        let report = SessionText.pacing(session) ?? ""
        t.expect(report.contains("3 gaps ≥90 ms in 3 samples") && report.contains("near 00:30"), "gap count and peak location")
        t.expect(report.contains("1 sample without displayed frames") && report.contains("5 missing timestamps"), "missing display data stays separate")
        t.expect(SessionText.report(session).contains(report) && SessionText.spoken(session).contains(report), "shared and accessible pacing summary")
    } else { t.expect(false, "pacing log parses") }

    var hidden = InventedLog()
    hidden.text += delivery("0", 3, 0, " longest_ms 0.00")
    hidden.summary(25, fps: 16, gpu: 60)
    t.equal(hidden.parsed().flatMap(SessionText.pacing), "1 sample without displayed frames · 3 missing timestamps", "no smoothness claim with no displayed frames")
    var older = InventedLog()
    older.text += "victory_metal: delivery 5.000 s: visible_fps 31.20\n"
    older.summary(25, fps: 16, gpu: 60)
    t.equal(older.parsed()?.shown, 31.2, "old displayed rate survives")
    t.equal(older.parsed().flatMap(SessionText.pacing), nil, "no gap data stays unknown")

    var damaged = InventedLog(coloured: false)
    damaged.line(20, "metal frame summary fps=1e100 gpu_ms=60 gpu_errors=0")
    damaged.text += delivery("1", 0, 30, " longest_ms 1e100")
    damaged.summary(25, fps: 15, gpu: 60)
    t.equal(damaged.parsed()?.points.map(\.fps), [15], "a finite exponent cannot overflow chart tick labels")
    t.equal(damaged.parsed()?.points.first?.delivery?.longest, nil, "an invalid maximum stays unknown")

    var rewound = InventedLog()
    for i in 0..<5 { rewound.summary(40 - Double(i) * 5, fps: 15, gpu: 60) }
    t.equal(rewound.parsed()?.points.map(\.second), [40], "a backwards clock cannot reverse a chart range")
    t.equal(rewound.parsed()?.duration, 40, "duration includes the last accepted sample")
    t.expect(SessionChart.minutes(100_000).count <= 8, "a large clock jump cannot flood the axis")

    // One stop of five seconds is not the slowest half minute by itself.
    var stop = InventedLog()
    for i in 0..<20 { stop.summary(30 + Double(i) * 5, fps: i == 10 ? 3 : 15, gpu: 60) }
    t.equal(stop.parsed()?.slowest, 13, "a short stop counts for its own time only")
    t.equal(stop.parsed()?.shown, nil, "no generated frames: nothing is claimed")

    // A loading screen between two parts: neither the line nor the slowest half minute goes across it.
    var parts = InventedLog()
    for i in 0..<4 { parts.summary(30 + Double(i) * 5, fps: 10, gpu: 60) }
    for i in 0..<8 { parts.summary(80 + Double(i) * 5, fps: 16, gpu: 60) }
    t.equal(parts.parsed()?.slowest, 16, "no half minute across a gap")
    t.equal(Sessions.stretches(parts.parsed()?.points ?? []).map(\.count), [4, 8], "two parts of the line")

    // How sessions end.
    var handled = InventedLog()
    handled.summary(30, fps: 15, gpu: 60)
    handled.text += "VIctory: first-chance exception 0xc0000005 at image.dll+0x10 (read 0x4: nothing mapped there)\n"
    t.equal(handled.parsed()?.crashed, false, "a first-chance exception is not a crash")
    handled.text += "VIctory: unhandled exception 0xc0000005 at image.dll+0x10 (read 0x4: nothing mapped there)\n"
    t.equal(handled.parsed()?.crashed, true, "an unhandled one is")

    // Only menus, a log that is cut off inside a number, an empty and a strange one.
    var menus = InventedLog()
    for i in 0..<5 { menus.summary(20 + Double(i) * 5, fps: 34, gpu: 1.5) }
    t.equal(menus.parsed()?.typical, nil, "menus only")
    if let menu = menus.parsed() {
        t.expect(SessionText.short(menu).contains("No gameplay samples"), "no gameplay inference from missing samples")
    }
    t.equal(menus.parsed()?.points.count, 0, "menus have no line")
    t.equal(menus.parsed()?.duration, 40, "menus have a length")
    var cut = InventedLog(coloured: false)
    cut.summary(30, fps: 15, gpu: 60)
    cut.summary(35, fps: 14, gpu: 60)
    if let field = cut.text.range(of: "gpu_ms=", options: .backwards) { cut.text = String(cut.text[..<cut.text.index(after: field.upperBound)]) }
    t.equal(cut.parsed()?.points.count, 1, "a cut-off line is left out")
    t.equal(cut.parsed()?.duration, 35, "and still tells the time")
    t.expect([UInt8]().withUnsafeBytes { Sessions.parse($0, log: URL(fileURLWithPath: "/nowhere/20261222_195013_x_r7.log"), changed: nil) } == nil, "an empty log")
    let strange = Array("nothing of ours\n".utf8).withUnsafeBytes { Sessions.parse($0, log: URL(fileURLWithPath: "/nowhere/20261222_195013_x_r7.log"), changed: nil) }
    t.expect(strange != nil && strange?.points.isEmpty == true, "a strange log has a date from its name and no speed")

    t.equal(Sessions.median([3, 1, 2]), 2, "median of three")
    t.equal(Sessions.median([4, 1, 2, 3]), 2.5, "median of four")
    t.equal(Sessions.median([]), nil, "median of nothing")

    // Texts and what the chart draws.
    if let session = seen.first {
        t.equal(SessionTable.rows(session.points).map(\.0), ["0 to 1", "1 to 2", "2 to 3", "3 to 4"], "the table's rows")
        t.equal(SessionChart.thinned(session.points, most: 9).flatMap { $0 }.count, 9, "a long session is averaged down")
        var named = session
        named.options = ["Output: 2560 x 1440", "\(Paths.home.path)/somewhere"]
        let report = SessionText.report(named)
        t.expect(report.contains("typical 15") && report.contains("slowest half minute 12"), "the report has the figures: \(report)")
        t.expect(!report.contains(Paths.home.path) && !report.contains(NSUserName()), "the report has no path with the user's name")
    }
    t.equal([30, 90, 3600, 9000].map { SessionText.length($0) }, ["30 s", "2 min", "1 h 0 min", "2 h 30 min"], "lengths in words")
    t.equal(SessionChart.minutes(2.9), [0, 1, 2], "a short axis in whole minutes")
    t.equal(SessionChart.minutes(147), [0, 30, 60, 90, 120], "a long axis")
    t.equal([0, 5, 60, 90].map { SessionText.minute($0) }, ["0", "5 min", "1 h", "90 min"], "names on the axis")
    t.equal(SessionChart.hasHoles(seen.first?.points ?? []), false, "a session without a hole")
    t.equal([75, 3675].map { SessionText.clock($0) }, ["01:15", "1:01:15"], "clock times")

    let series = [10.0, 15.0, 45.0, 50.0].map { Session.Point(second: $0, fps: 20, gpu: 40) }
    t.expect(SessionChart.hasHoles(series), "the gap explanation agrees with the chart")
    t.equal(SessionChart.sample(at: 12.9, in: series), series[1], "nearby reading")
    t.equal(SessionChart.sample(at: 30, in: series), nil, "no phantom FPS during loading")
    t.equal(SessionChart.sample(at: 0, in: series), nil, "no reading before play")
    t.equal(SessionChart.sample(at: 50, in: series), series.last, "last reading")
    t.equal(SessionChart.sample(at: 60, in: series), nil, "no reading after play")
    t.equal(SessionChart.sample(at: 1, in: []), nil, "empty chart")
    try await buildChecks(t)
}

@MainActor private func buildChecks(_ t: Checks) async throws {
    let files = FileManager.default
    func make(_ name: String, _ provenance: String, day: Int) throws -> URL {
        let folder = Paths.skydive / name
        try files.createDirectory(at: folder / "tools/macos", withIntermediateDirectories: true)
        try files.createDirectory(at: folder / "runs", withIntermediateDirectories: true)
        try Data(provenance.utf8).write(to: folder / "PROVENANCE.txt")
        try Data("profile of \(name)\n".utf8).write(to: folder / "tools/macos/zver-r7.sh")
        var inputs = Builds.required
        if ["v0.1.7", "v0.1.8", "v0.1.9", "v0.2.0", "v0.2.2", "v0.2.3"].contains(where: { provenance.contains("Runtime release \($0)\n") }) {
            inputs.insert(Builds.wineBus)
        }
        for path in inputs where path != "tools/macos/zver-r7.sh" {
            let file = folder / path
            try files.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("synthetic".utf8).write(to: file)
            if Builds.executables.contains(path) { chmod(file.path, 0o755) }
        }
        let list = try (["PROVENANCE.txt"] + inputs.sorted()).map { path -> String in
            SHA256.hash(data: try Data(contentsOf: folder / path)).map { String(format: "%02x", $0) }.joined() + "  \(path)\n"
        }.joined()
        try Data(list.utf8).write(to: folder / "RELEASE.sha256")
        try files.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1_797_000_000 + Double(day) * 86400)], ofItemAtPath: (folder / "RELEASE.sha256").path)
        return folder
    }
    t.equal(Builds.find().count, 0, "no builds in an empty home")
    let upgraded = ["next"] + Builds.releases
    t.expect(Builds.usesFeatureMarkers("v0.1.7", in: upgraded) && Builds.usesFeatureMarkers("next", in: upgraded),
             "adding a release retains the rollback driver and feature markers")
    t.expect(!Builds.usesFeatureMarkers("v0.1.6", in: upgraded) && !Builds.usesFeatureMarkers("unknown", in: upgraded),
             "older and unknown releases do not gain features")
    let installed = try make("VIctory-SebMac-1.0.0-R7", "Local candidate\nBase commit 0123456789abcdef0123456789abcdef01234567; more\n", day: 1)
    let older = try make("VIctory-SebMac-1.0.0-R7-before-a", "Checkout at staging fedcba9876543210fedcba9876543210fedcba98 clean\n", day: 2)
    _ = try make("VIctory-SebMac-1.0.0-R7-before-b", "no commit in here\n", day: 3)
    try files.createDirectory(at: Paths.skydive / "VIctory-SebMac-1.0.0-R7-Review", withIntermediateDirectories: true)
    try files.createSymbolicLink(at: Paths.skydive / "VIctory-SebMac-1.0.0-R7-link", withDestinationURL: older)
    defer { try? files.removeItem(at: Paths.skydive) }

    let builds = Builds.find()
    t.equal(builds.map(\.name), ["VIctory-SebMac-1.0.0-R7", "VIctory-SebMac-1.0.0-R7-before-b", "VIctory-SebMac-1.0.0-R7-before-a"], "the installed one first, then the newest; no folder without a list and no link")
    t.equal(builds.map(\.installed), [true, false, false], "one is installed")
    t.equal(builds.map(\.commit), ["0123456789ab", "", "fedcba987654"], "source commits")
    t.expect(builds.allSatisfy { $0.manifest.count == 12 && !$0.title.isEmpty && !$0.about.isEmpty }, "every build has a number, a name and a text")
    guard builds.count == 3 else { return }
    let testBuild = try make(Builds.installedName + "-Polish-20261223-010101", "Local test build", day: 3)
    t.equal(Builds.read(testBuild)?.title, "Polish-20261223-010101", "a named candidate can be identified in the list")
    t.expect(builds[1].title != builds[2].title, "older builds have distinct IDs")
    try files.removeItem(at: testBuild)

    // v0.2.3 follows v0.2.2, v0.2.0, v0.1.9, v0.1.8, v0.1.7, v0.1.6, V1.05 and v0.1.4. A refresh respects the saved folder even when a newer package appears.
    let previous = try make(Builds.installedName + "-v1.0.2", "Previous release\n", day: 3)
    let selection = AppModel()
    selection.builds = Builds.find()
    selection.preferences.build = previous.lastPathComponent
    t.expect(!selection.otherReleaseAvailable, "no release notice without a staged update")
    let release = try make(Builds.installedName + "-v0.2.3", "Runtime release v0.2.3\nRuntime feature mod-menu-v1\nRuntime feature max-visuals-v1\n", day: 4)
    selection.builds = Builds.find()
    t.equal(selection.build?.name, previous.lastPathComponent, "staging v0.2.3 keeps the selected v1.0.2")
    t.expect(selection.otherReleaseAvailable, "show the staged update when the older build stays selected")
    selection.preferences.build = release.lastPathComponent
    t.expect(!selection.otherReleaseAvailable, "hide the notice after switching")
    t.equal(selection.build?.name, release.lastPathComponent, "select v0.2.3 alongside v1.0.2")
    selection.preferences.build = previous.lastPathComponent
    t.equal(selection.build?.name, previous.lastPathComponent, "switch back to v1.0.2")
    selection.preferences.build = Builds.installedName + "-missing"
    t.equal(selection.build?.name, Builds.installedName, "a missing selection prefers Installed")
    selection.builds.removeAll { $0.installed }
    t.equal(selection.build?.name, release.lastPathComponent, "a missing selection falls back by package date")
    selection.preferences.build = ""
    t.equal(selection.build?.name, release.lastPathComponent, "without Installed or a choice, v0.2.3 is newer than v1.0.2")

    // Review copies are discoverable, but a missing choice must never opt into them.
    if let candidate = Builds.read(try make(Builds.installedName + "-v0.2.3-Review",
                                              "Runtime release v0.2.3\n", day: 9)) {
        let available = selection.builds
        selection.builds.insert(candidate, at: 0)
        t.equal(selection.build?.name, release.lastPathComponent, "a newer review copy cannot displace a numbered release")
        selection.preferences.build = candidate.name
        t.equal(selection.build?.name, candidate.name, "an explicit review choice still works")
        selection.builds = [candidate, builds[1]]
        selection.preferences.build = "missing"
        t.expect(selection.build == nil, "request an explicit choice when only review and rollback folders remain")
        selection.preferences.build = builds[1].name
        t.equal(selection.build?.name, builds[1].name, "still permits explicit rollback")
        selection.builds = available
        try files.removeItem(at: candidate.url)
    } else {
        t.expect(false, "read review copy for selection test")
    }

    let localName = Builds.installedName + "-Next-Visual1.noindex"
    let localFolder = try make(localName, "Checkout at staging 0123456789abcdef0123456789abcdef01234567 clean\nRuntime release v0.2.3\nRuntime feature mod-menu-v1\n", day: 9)
    if let candidate = Builds.read(localFolder) {
        t.equal(candidate.name, localName, "preview identity includes the actual folder suffix")
        t.equal(candidate.title, "Local · Next-Visual1", "a local preview has a short display name")
        t.expect(candidate.about.contains("v0.2.3 runtime · source 0123456789ab"), "the runtime and revision come from provenance")
        t.expect(candidate.requiresSelection && candidate.currentRelease && candidate.requiresWineBus && candidate.supportsModMenu
                 && !candidate.supportsMaxVisuals, "local title leaves selection and release capabilities alone")
    } else { t.expect(false, "the preview is readable") }
    try files.removeItem(at: localFolder)

    // The older runtime keeps its name, selection and shader preparation.
    let before = try make(Builds.installedName + "-v0.1.4", "Runtime release v0.1.4\n", day: 3)
    selection.builds = Builds.find()
    selection.preferences.build = before.lastPathComponent
    t.equal(selection.build?.name, before.lastPathComponent, "staging v0.2.3 keeps the selected v0.1.4")
    t.expect(selection.otherReleaseAvailable, "with v0.1.4 selected, v0.2.3 is offered")
    selection.preferences.build = release.lastPathComponent
    t.expect(!selection.otherReleaseAvailable, "with v0.2.3 selected, v0.1.4 is not")
    t.expect(Builds.read(before)?.title.hasPrefix("v0.1.4 · ") == true, "the older release keeps its name")
    t.expect(Builds.read(before)?.about.contains("Built from v0.1.4 source. Prepares Metal pipelines") == true, "and what it can do")

    for version in ["v0.1.8", "v0.1.9", "v0.2.0", "v0.2.2"] {
        let stableFolder = try make(Builds.installedName + "-\(version)", "Runtime release \(version)\nRuntime feature mod-menu-v1\nRuntime feature max-visuals-v1\n", day: 3)
        selection.preferences.build = stableFolder.lastPathComponent
        selection.builds = Builds.find()
        guard let stableBuild = selection.build else { return t.expect(false, "missing \(version) rollback fixture") }
        t.equal(stableBuild.name, stableFolder.lastPathComponent, "refresh preserves the selected \(version)")
        t.expect(!stableBuild.currentRelease && selection.otherReleaseAvailable, "offer v0.2.3 with \(version) selected")
        t.expect(stableBuild.requiresWineBus && stableBuild.supportsModMenu && stableBuild.supportsMaxVisuals, "\(version) retains driver and feature checks")
        t.equal(await Builds.check(stableBuild), .whole(files: Builds.required.count + 2), "the \(version) runtime still verifies")
    }

    // A v0.1.7 rollback keeps the same feature markers and controller requirements.
    let earlier = try make(Builds.installedName + "-v0.1.7", "Runtime release v0.1.7\nRuntime feature mod-menu-v1\nRuntime feature max-visuals-v1\n", day: 3)
    selection.preferences.build = earlier.lastPathComponent
    selection.builds = Builds.find()
    guard let rollbackCheck = selection.build else { return t.expect(false, "missing v0.1.7 rollback fixture") }
    t.equal(rollbackCheck.name, earlier.lastPathComponent, "a refresh preserves the selected v0.1.7")
    t.expect(!rollbackCheck.currentRelease && selection.otherReleaseAvailable, "v0.2.3 is offered with v0.1.7 selected")
    t.expect(rollbackCheck.title.hasPrefix("v0.1.7 · ") && rollbackCheck.requiresWineBus, "the previous release keeps its name and driver checks")
    t.expect(rollbackCheck.supportsModMenu && rollbackCheck.supportsMaxVisuals, "v0.1.7 retains its declared capabilities")
    t.equal(await Builds.check(rollbackCheck), .whole(files: Builds.required.count + 2), "the previous runtime verifies with its driver")
    selection.profile.values[ModMenu.id] = "0"
    t.expect(selection.nextLaunch.modMenu == .disabled, "v0.1.7 preserves the saved overlay choice")
    selection.preferences.build = release.lastPathComponent
    t.expect(selection.nextLaunch.modMenu == .disabled && !selection.otherReleaseAvailable, "v0.2.3 keeps the same choice across the upgrade")
    selection.profile.values.removeValue(forKey: ModMenu.id)

    // Older releases without these markers still load and leave newer features dormant.
    let last = try make(Builds.installedName + "-v0.1.6", "Runtime release v0.1.6\n", day: 3)
    selection.builds = Builds.find()
    selection.preferences.build = last.lastPathComponent
    t.equal(selection.build?.name, last.lastPathComponent, "staging v0.2.3 keeps the selected v0.1.6")
    t.expect(!selection.modMenuAvailable && selection.nextLaunch.modMenu == .unavailable, "staging alone cannot activate the overlay on v0.1.6")
    selection.profile.values[ModMenu.id] = "0"
    t.expect(selection.otherReleaseAvailable, "with v0.1.6 selected, v0.2.3 is offered")
    selection.preferences.build = release.lastPathComponent
    t.expect(selection.modMenuAvailable && selection.nextLaunch.modMenu == .disabled, "v0.2.3 honours the saved overlay choice")
    t.expect(!selection.otherReleaseAvailable, "with v0.2.3 selected, v0.1.6 is not")
    selection.preferences.build = last.lastPathComponent
    t.expect(selection.nextLaunch.changes.isEmpty && selection.profile.values[ModMenu.id] == "0", "rollback leaves the choice dormant and intact")
    selection.profile.values.removeValue(forKey: ModMenu.id)
    t.equal(selection.build?.name, last.lastPathComponent, "back to v0.1.6")
    t.expect(Builds.read(last)?.title.hasPrefix("v0.1.6 · ") == true, "v0.1.6 keeps its name")
    t.expect(Builds.read(last)?.about.contains("Built from v0.1.6 source. Prepares Metal pipelines") == true, "and what it can do")

    let rollback = try make(Builds.installedName + "-V1.05", "Runtime release V1.05\n", day: 3)
    selection.preferences.build = rollback.lastPathComponent
    selection.builds = Builds.find()
    t.equal(selection.build?.name, rollback.lastPathComponent, "installing v0.2.3 keeps a V1.05 selection")
    t.expect(selection.otherReleaseAvailable, "v0.2.3 is offered with V1.05 selected")
    t.expect(selection.build?.title.hasPrefix("V1.05 · ") == true, "V1.05 keeps its release label")

    let preview = try make(Builds.installedName + "-preview", "Runtime release v0.2.3\n", day: 4)
    t.expect(Builds.read(preview)?.currentRelease == true && !ModMenu.available(in: Builds.read(preview)),
             "the menu requires feature provenance even on a locally built v0.2.3")
    try files.removeItem(at: preview)
    let rebuilt = try make(Builds.installedName + "-My copy", "Runtime release v0.2.3\nRuntime feature mod-menu-v1\n", day: 4)
    for name in ["M3 Max", "M4 Max", "M5 Max"] {
        guard let model = Presets.chips.first(where: { $0.name == name }) else {
            t.expect(false, "\(name) must remain available")
            continue
        }
        let available = Compose.run(model, for: Builds.read(release))
        let options = Compose.optionsFile(available)
        t.expect(options.contains("VICTORY_METAL_UPSCALE_QHD=1") && options.contains("VICTORY_METAL_CONTACT_RAYS=1"),
                 "\(model.name) uses both features on a capable runtime")
        for other in [rebuilt, last, before] {
            let limited = Compose.run(model, for: Builds.read(other))
            t.expect(Compose.optionsFile(limited).isEmpty && !limited.notes.isEmpty,
                     "\(model.name) leaves optional effects dormant after rollback")
            t.equal(Compose.gameFile(limited), Compose.gameFile(available), "compatible graphics choices survive rollback")
        }
    }
    let duplicate = try make(Builds.installedName + "-duplicate", "Runtime release v0.2.3\nRuntime feature max-visuals-v1\nRuntime feature max-visuals-v1\n", day: 4)
    t.expect(Builds.read(duplicate) == nil, "ambiguous feature metadata is never offered")
    try files.removeItem(at: duplicate)
    let taggedOld = try make(Builds.installedName + "-old-marked", "Runtime release v0.1.6\nRuntime feature mod-menu-v1\nRuntime feature max-visuals-v1\n", day: 3)
    t.expect(Builds.read(taggedOld)?.supportsModMenu == false && Builds.read(taggedOld)?.supportsMaxVisuals == false,
             "feature claims on a legacy runtime do not grant support")
    try files.removeItem(at: taggedOld)
    t.expect(Builds.read(release)?.supportsModMenu == true && Builds.read(release)?.supportsMaxVisuals == true,
             "v0.2.3 retains its declared overlay and display capabilities")
    let renamed = try make(Builds.installedName + "-v1.0.3-test1", "Older runtime\n", day: 3)
    t.expect(Builds.read(release)?.title.hasPrefix("v0.2.3 · ") == true, "release name from the packer")
    t.equal(Builds.read(rebuilt)?.title, "My copy", "a custom build keeps its name")
    t.expect(ModMenu.available(in: Builds.read(rebuilt)) && !ModMenu.available(in: Builds.read(renamed)), "overlay support follows runtime provenance")
    t.expect(Builds.read(rebuilt)?.about.contains("Metal pipelines") == true, "the description identifies the new runtime")
    t.expect(Builds.read(renamed)?.about.contains("Metal pipelines") == false, "a folder name alone cannot claim prebuild support")
    guard let current = Builds.read(release), let prior = Builds.read(last), let redirected = Builds.read(rebuilt) else {
        return t.expect(false, "expected release fixtures")
    }
    t.equal(await Builds.check(current), .whole(files: Builds.required.count + 2), "current runtime includes the controller driver")
    t.equal(await Builds.check(prior), .whole(files: Builds.required.count + 1), "pre-upgrade layout still verifies")
    let oldList = last / "RELEASE.sha256"
    let oldGood = try Data(contentsOf: oldList)
    let unlisted = String(decoding: oldGood, as: UTF8.self).split(separator: "\n").filter { !$0.hasSuffix("PROVENANCE.txt") }
    try Data(unlisted.joined(separator: "\n").utf8).write(to: oldList)
    t.equal(await Builds.check(prior), .damaged(["PROVENANCE.txt"]), "runtime metadata must be covered whenever present")
    try oldGood.write(to: oldList)
    let newList = release / "RELEASE.sha256"
    let good = try String(contentsOf: newList, encoding: .utf8)
    try Data(good.split(separator: "\n").filter { !$0.hasSuffix(Builds.wineBus) }.joined(separator: "\n").utf8).write(to: newList)
    try files.removeItem(at: release / Builds.wineBus)
    t.equal(await Builds.check(current), .damaged([Builds.wineBus]), "missing controller driver and entry do not cancel each other")
    let rollbackList = earlier / "RELEASE.sha256"
    let rollbackGood = try String(contentsOf: rollbackList, encoding: .utf8)
    try Data(rollbackGood.split(separator: "\n").filter { !$0.hasSuffix(Builds.wineBus) }.joined(separator: "\n").utf8).write(to: rollbackList)
    try files.removeItem(at: earlier / Builds.wineBus)
    t.equal(await Builds.check(rollbackCheck), .damaged([Builds.wineBus]), "missing v0.1.7 controller driver is detected")
    try Data("Runtime release v0.1.6\n".utf8).write(to: earlier / "PROVENANCE.txt")
    t.equal(await Builds.check(rollbackCheck), .damaged([Builds.wineBus]), "editing rollback metadata cannot drop the driver check")
    try Data("Runtime release v0.1.6\nRuntime release v0.2.3\n".utf8).write(to: release / "PROVENANCE.txt")
    t.expect(Builds.read(release) == nil, "reject conflicting releases even if one is current")
    t.equal(await Builds.check(current), .unreadable, "reject changed identity after discovery")
    let alias = try make(Builds.installedName + "-before-test", "Runtime release v1.0.6\n", day: 3)
    t.expect(Builds.read(alias)?.title.hasPrefix("v0.1.6 · ") == true, "historical label resolves to v0.1.6")
    try files.removeItem(at: alias)
    let bin = rebuilt / "target/wine-cx/bin", moved = rebuilt / "target/wine-cx/elsewhere"
    try files.moveItem(at: bin, to: moved)
    try files.createSymbolicLink(at: bin, withDestinationURL: moved)
    t.equal(await Builds.check(redirected), .damaged(["target/wine-cx/bin/wine", "target/wine-cx/bin/wineserver"]), "reject redirected launch dependencies")
    for url in [previous, before, last, earlier, rollback, release, rebuilt, renamed] { try files.removeItem(at: url) }

    t.equal(await Builds.check(builds[0]), .whole(files: Builds.required.count + 1), "an untouched build is whole")
    t.equal(await Builds.verify(builds[0]), true, "and verified")
    let server = "target/wine-cx/bin/wineserver"
    chmod((installed / server).path, 0o644)
    t.equal(await Builds.check(builds[0]), .damaged([server]), "the Wine server must be executable")
    chmod((installed / server).path, 0o755)
    let manifest = installed / "RELEASE.sha256"
    let lines = try String(contentsOf: manifest, encoding: .utf8)
    let truncated = lines.split(separator: "\n").filter { !$0.hasSuffix(server) }.joined(separator: "\n")
    try Data(truncated.utf8).write(to: manifest)
    t.equal(await Builds.check(builds[0]), .damaged([server]), "a missing launch dependency in the manifest")
    try Data((lines + lines).utf8).write(to: manifest)
    t.equal(await Builds.check(builds[0]), .unreadable, "duplicate paths are ambiguous")
    try Data(lines.utf8).write(to: manifest)
    try Data("changed\n".utf8).write(to: installed / "tools/macos/zver-r7.sh")
    t.equal(await Builds.check(builds[0]), .damaged(["tools/macos/zver-r7.sh"]), "a changed file is found")
    try files.removeItem(at: older / "PROVENANCE.txt")
    t.equal(await Builds.check(builds[2]), .damaged(["PROVENANCE.txt"]), "a missing file is found")
    t.equal(await Builds.verify(builds[2]), false, "and the build is refused")
    try Data("not a list\n".utf8).write(to: older / "RELEASE.sha256")
    t.equal(await Builds.check(builds[2]), .unreadable, "a list that cannot be read")

    // Sessions from the disk: newest first, a copied log once, the build's name by its number, the profile by the time of the start.
    var log = InventedLog(manifest: String(repeating: "0", count: 64))
    for i in 0..<8 { log.summary(30 + Double(i) * 5, fps: 15, gpu: 60) }
    var second = InventedLog("2026-12-23 10:00:00 -0800")
    second.summary(30, fps: 15, gpu: 60)
    try Data(log.text.utf8).write(to: installed / "runs/20261222_195013_recomendado_r7.log")
    try Data(log.text.utf8).write(to: older / "runs/20261222_195013_recomendado_r7.log")
    try Data(second.text.utf8).write(to: older / "runs/20261223_100000_recomendado_r7.log")
    try Data("x".utf8).write(to: installed / "runs/20261222_195013_recomendado_r7.cpu.txt")
    try StartRecord(date: log.start.addingTimeInterval(-8), profile: "More frames", build: "x", options: ["Picture: 1024 x 576"]).add()
    // Twice: the second time from what was kept.
    for time in ["read", "kept"] {
        let sessions = await Sessions.recent(40)
        t.equal(sessions.map { $0.log.lastPathComponent }, ["20261223_100000_recomendado_r7.log", "20261222_195013_recomendado_r7.log"], "newest first, each once, \(time)")
        t.equal(sessions.map(\.profile), ["", "More frames"], "the profile of a start, \(time)")
        t.equal(sessions.last?.options, ["Picture: 1024 x 576"], "its settings, \(time)")
        t.equal(sessions.last?.build, "Build 000000000000", "a build that is gone, \(time)")
        t.equal(sessions.last?.typical, 15, "its speed, \(time)")
    }
    // A log that grew is read again.
    log.summary(75, fps: 30, gpu: 60)
    try Data(log.text.utf8).write(to: installed / "runs/20261222_195013_recomendado_r7.log")
    t.equal(await Sessions.recent(40).last?.points.count, 9, "a log that grew is read again")
    t.equal(await Sessions.recent(1).count, 1, "no more than asked for")

    // "Last time" is the last session that is over: the one that runs has its log from the first second on.
    let app = AppModel.shared
    let (keptSessions, keptState, keptLog) = (app.sessions, app.runner.state, app.runner.log)
    app.sessions = await Sessions.recent(40)
    let newest = app.sessions[0], older2 = app.sessions[1]
    app.runner.state = .idle
    t.equal(app.lastSession?.id, newest.id, "no game: the newest session")
    app.runner.log = newest.log
    for state in [Runner.State.running(since: .now), .stopping] {
        app.runner.state = state
        t.expect(app.isRunning(newest) && !app.isRunning(older2), "the running one is known, \(state)")
        t.equal(app.lastSession?.id, older2.id, "the running one is not the last time, \(state)")
    }
    // A failed start keeps the log: that session is over.
    app.runner.state = .failed("The game crashed.")
    t.equal(app.lastSession?.id, newest.id, "a game that crashed is over")
    // Another launcher's game: known by a log that still grows.
    app.runner.state = .elsewhere
    app.runner.log = nil
    t.equal(app.lastSession?.id, older2.id, "somebody else's game runs too")
    try files.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -600)], ofItemAtPath: newest.log.path)
    t.equal(app.lastSession?.id, newest.id, "a log that stopped growing is over")
    app.sessions = [newest]
    app.runner.state = .running(since: .now)
    app.runner.log = newest.log
    t.equal(app.lastSession?.id, nil, "the first game ever: no last time yet")
    (app.sessions, app.runner.state, app.runner.log) = (keptSessions, keptState, keptLog)
}
