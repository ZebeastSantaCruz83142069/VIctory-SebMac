// SPDX-License-Identifier: GPL-3.0-or-later
// Check the effective launch switches and advice after profile overrides.
import Foundation

@MainActor
func chipComposeCapabilityChecks(_ t: Checks) {
    let url = t.folder.appendingPathComponent("fictional-R7", isDirectory: true)
    let full = Build(url: url, currentRelease: true, supportsModMenu: true, supportsMaxVisuals: true)
    let visuals = Build(url: url, currentRelease: true, supportsMaxVisuals: true)
    let menuOnly = Build(url: url, currentRelease: true, supportsModMenu: true)
    let old = Build(url: url, title: "v0.1.7")
    let q = "VICTORY_METAL_UPSCALE_QHD"
    let r = "VICTORY_METAL_CONTACT_RAYS"
    let m = "VICTORY_MOD_MENU"
    let a = "VICTORY_AMBIENT"
    let smooth = "VICTORY_METAL_PRESENT_SHARP"
    let depth = "VICTORY_METAL_AMBIENT_OPT"
    let cadence = "VICTORY_METAL_LIGHT_EVERY"
    let qhd = ["display.qhd": "1"]
    let rays = ["graphics.contactRays": "1"]
    let both = ["display.qhd": "1", "graphics.contactRays": "1"]

    // Expectations are literal. Do not infer permission from a profile field,
    // a substring in a line, or a value an earlier line supplied.
    @MainActor
    func check(_ name: String, _ build: Build?, _ values: Values, _ extra: [String], _ lines: [String],
               menu: ModMenu = .enabled, ownMenu: Bool = false, pixel: Bool = false,
               lighting: Bool = false, scaling: Bool = false, series: Bool = false, blockedBy: String? = nil,
               replaced: Set<String> = [], skipped: Bool = false, xml: String = "") {
        let profile = Profile(name: name, values: values, extra: extra)
        let result = Compose.run(profile, for: build)
        let actual = Compose.optionsFile(result).split(separator: "\n").map(String.init)
        t.equal(actual.sorted(), lines.sorted(), "\(name) final options including unsets and duplicates")
        t.equal(Compose.gameFile(result), xml, "\(name) XML preserved")
        t.equal(result.modMenu, menu, "\(name) resolved menu")
        t.equal(result.hasModMenuOverride, ownMenu, "\(name) final raw menu authority")
        t.equal(result.overridden, replaced, "\(name) surviving overrides")
        // Keep player wording free to change. One precise cue per relevant reason.
        let notes = result.notes.map { $0.lowercased() }
        let pixels = notes.filter { $0.contains("pixel art") || $0.contains("pixel-art") }
        let disabledLight = notes.filter { note in
            note.contains("contact") && !note.contains("victory_metal_") && (note.contains("light") || note.contains("ambient"))
        }
        for key in [depth, cadence] {
            let count = notes.filter { $0.contains("contact") && $0.contains(key.lowercased()) }.count
            t.equal(count, blockedBy == key ? 1 : 0, "\(name) contact conflict with \(key) \(result.notes)")
        }
        t.equal(pixels.count, pixel ? 1 : 0, "\(name) Pixel Art caveat \(result.notes)")
        t.equal(disabledLight.count, lighting ? 1 : 0, "\(name) lighting warning \(result.notes)")
        let output = notes.filter { $0.contains("1440p") && ($0.contains("smooth") || $0.contains("1920")) }
        let seriesNotes = notes.filter { $0.contains("contact") && $0.contains("series s") }
        t.equal(output.count, scaling ? 1 : 0, "\(name) scaling conflict \(result.notes)")
        t.equal(seriesNotes.count, series ? 1 : 0, "\(name) console conflict \(result.notes)")
        if build?.supportsMaxVisuals != true {
            let reasons = notes.filter { $0.contains("1440p") || $0.contains("contact") }
            t.equal(reasons.count, skipped ? 1 : 0, "\(name) build capability explanation \(result.notes)")
        }
        if build?.supportsMaxVisuals == true {
            if !lines.contains(q + "=1") {
                t.expect(!notes.contains { $0.contains("1440p") }, "\(name) stale QHD advice \(result.notes)")
            }
            if !lines.contains(r + "=1") {
                t.expect(!notes.contains { $0.contains("contact") }, "\(name) stale contact advice \(result.notes)")
            }
        }
        t.equal(profile.values, values, "\(name) no saved setting changes")
        t.equal(profile.extra, extra, "\(name) preserve saved line order")
    }

    // Pixel Art is lens 5 in the second nibble of a live menu word.
    // An enabled menu allows the choice. The launcher cannot claim it is selected.
    check("implicit menu alone", full, [:], [], [])
    check("implicit menu with QHD", full, qhd, [], [q + "=1"], pixel: true)
    check("explicit default", full, ["display.qhd": "1", "controls.modMenu": "1"], [],
          [q + "=1"], pixel: true)
    check("raw QHD only", full, [:], [q + "=1"], [q + "=1"], pixel: true)
    // A real gameinput.rs scripted() value is still one opaque option here.
    // Only Menu::keys can observe polls, foreground, readiness and intervening input.
    let lensKeys = "VICTORY_KEYS=1:F7,2:Down,3:Left,4:Esc,5:F7,6:R,7:Esc"
    check("lens sequence replaces startup keys", full, ["display.qhd": "1", "start.menus": "off"],
          [lensKeys], [q + "=1", lensKeys], pixel: true, replaced: ["start.menus"])
    check("lens sequence cannot turn on menu", full, qhd, [lensKeys, m + "=0"],
          [q + "=1", lensKeys, m + "=0"], menu: .disabled, ownMenu: true)
    check("lens sequence without QHD", full, [:], [lensKeys], [lensKeys])
    check("off control", full, ["display.qhd": "1", "controls.modMenu": "0"], [],
          [q + "=1", m + "=0"], menu: .disabled)
    check("last raw menu on", full, ["display.qhd": "1", "controls.modMenu": "0"],
          [m + "=0", m + "=1"], [q + "=1", m + "=1"], ownMenu: true, pixel: true, replaced: ["controls.modMenu"])
    check("last raw menu off", full, qhd, [m + "=1", m + "=0"],
          [q + "=1", m + "=0"], menu: .disabled, ownMenu: true)
    check("raw menu unset", full, qhd, [m + "=1", "-" + m],
          [q + "=1", "-" + m], menu: .disabled, ownMenu: true)
    for value in ["", "true", "01", " 1"] {
        check("menu custom <\(value)>", full, qhd, [m + "=" + value],
              [q + "=1", m + "=" + value], menu: .custom, ownMenu: true)
    }
    check("only visuals supported", visuals, qhd, [], [q + "=1"], menu: .unavailable)
    check("raw menu cannot supply capability", visuals, qhd, [m + "=1"], [q + "=1"], menu: .unavailable)
    check("smoothing disabled", full, ["display.qhd": "1", "display.smooth": "0"], [], [smooth + "=0"])
    check("smaller output", full, ["display.qhd": "1", "display.output": "1664x936"], [],
          ["VICTORY_OUTPUT=1664x936", "VICTORY_UI_SIZE=1664x936",
           "VICTORY_RENDER_SIZE=1280x720", "VICTORY_METAL_CONSERVATIVE_GRID=40x23"])
    check("both flags only in a value", full, [:], ["VICTORY_KEYS=" + q + "=1," + r + "=1"],
          ["VICTORY_KEYS=" + q + "=1," + r + "=1"])
    check("raw flags restore opted-out controls", full, ["display.qhd": "0", "graphics.contactRays": "0"],
          ["  " + q + "=1  ", r + "=1", a + "=0"], [q + "=1", r + "=1", a + "=0"], pixel: true, lighting: true)
    check("equal final flags clear override", full, both, [q + "=0", "-" + r, q + "=1", r + "=1"],
          [q + "=1", r + "=1"], pixel: true)
    for value in ["0", "01", "true", "", " 1"] {
        check("both non-opt-ins <\(value)>", full, both, [q + "=" + value, r + "=" + value, a + "=0"],
              [q + "=" + value, r + "=" + value, a + "=0"], replaced: ["display.qhd", "graphics.contactRays"])
    }
    check("both unset", full, both, ["-" + q, "-" + r, a + "=0"],
          ["-" + q, "-" + r, a + "=0"], replaced: ["display.qhd", "graphics.contactRays"])

    // A parent can suppress a typed child before the extra lines are processed.
    // Restoring only the parent cannot resurrect a switch the catalogue never emitted.
    let dark = ["graphics.contactRays": "1", "light.source": "0"]
    let rough = ["display.qhd": "1", "display.smooth": "0"]
    let x = ["graphics.contactRays": "1", "graphics.console": "series-x"]
    let console = "VICTORY_CONSOLE"
    check("lighting off without rays", full, [:], [a + "=0"], [a + "=0"])
    check("suppressed typed rays", full, dark, [], [a + "=0"])
    check("restore parent only", full, dark, [a + "=estimate"], [a + "=estimate"], replaced: ["light.source"])
    check("raw rays bypass typed gate", full, dark, [r + "=1"], [a + "=0", r + "=1"], lighting: true)
    check("cancel bypass", full, dark, [r + "=1", "-" + r], [a + "=0", "-" + r])
    check("restore both", full, dark, [r + "=1", a + "=estimate:0.25"],
          [r + "=1", a + "=estimate:0.25"], replaced: ["light.source"])
    check("restore via script default", full, dark, [r + "=1", "-" + a],
          [r + "=1", "-" + a], replaced: ["light.source"])
    check("last ambient wins", full, dark, [a + "=estimate", r + "=1", a + "=0"],
          [r + "=1", a + "=0"], lighting: true)
    check("typed rays with implicit estimate", full, rays, [], [r + "=1"])
    check("raw rays with implicit estimate", full, [:], [r + "=1"], [r + "=1"])
    check("raw ambient cancels implicit estimate", full, rays, [a + "=0"], [r + "=1", a + "=0"], lighting: true)
    check("custom rays and custom ambient", full, [:], [a + "=0", r + "=1"], [a + "=0", r + "=1"], lighting: true)
    // play-main-mac.sh defaults only absent keys. ambient_estimate_set::share
    // accepts a trimmed estimate or estimate: suffix, including a defaulted share.
    for value in ["", "0", "1", "false", "estimated", "estimate0", "estimate x"] {
        check("no estimate <\(value)>", full, rays, [a + "=" + value], [r + "=1", a + "=" + value], lighting: true)
    }
    for value in ["estimate", " EsTiMaTe", "estimate:0.25", "estimate:0", "estimate:bogus"] {
        check("estimate <\(value)>", full, rays, [a + "=0", a + "=" + value], [r + "=1", a + "=" + value])
    }
    check("console parent blocks rays", full, x, [], [console + "=series-x"])
    check("raw console changes default", full, rays, [console + "=series-x"],
          [r + "=1", console + "=series-x"], series: true)
    check("raw rays with blocked control", full, x, [r + "=1"], [console + "=series-x", r + "=1"], series: true)
    check("raw QHD with blocked control", full, rough, [q + "=1"], [smooth + "=0", q + "=1"], scaling: true)
    check("raw sharp off", full, qhd, [smooth + "=0"], [q + "=1", smooth + "=0"], scaling: true)
    check("removing output restores the script's 720p fallback", full, qhd, ["-VICTORY_OUTPUT"],
          [q + "=1", "-VICTORY_OUTPUT", "VICTORY_METAL_CONSERVATIVE_GRID=27x15"], scaling: true)
    check("empty console uses Series S", full, rays, [console + "="], [r + "=1", console + "="])
    check("raw output too small", full, qhd, ["VICTORY_OUTPUT=1664x936"],
          [q + "=1", "VICTORY_OUTPUT=1664x936", "VICTORY_METAL_CONSERVATIVE_GRID=35x20"], scaling: true)
    // The loader trims each number and accepts either separator. Keep the actual raw line.
    for size in ["1920X1080", " 01920 X 01080", "1920 x 1080"] {
        let output = "VICTORY_OUTPUT=" + size
        check("restored output \(size)", full, qhd, ["-VICTORY_OUTPUT", output], [q + "=1", output], pixel: true)
    }
    for line in ["-VICTORY_OUTPUT", "VICTORY_OUTPUT=1920xx1080", "VICTORY_OUTPUT=19 20X1080"] {
        check("final invalid or smaller output \(line)", full, qhd, ["VICTORY_OUTPUT=1920X1080", line],
              [q + "=1", line, "VICTORY_METAL_CONSERVATIVE_GRID=" + (line == "-VICTORY_OUTPUT" ? "27x15" : "1")], scaling: true)
    }
    check("uppercase output still needs smoothing", full, qhd, ["VICTORY_OUTPUT=1920X1080", smooth + "=0"],
          [q + "=1", "VICTORY_OUTPUT=1920X1080", smooth + "=0"], scaling: true)
    check("restore smoothing only", full, rough, ["-" + smooth], ["-" + smooth], replaced: ["display.smooth"])
    check("restore smoothing and QHD", full, rough, [q + "=1", "-" + smooth],
          [q + "=1", "-" + smooth], pixel: true, replaced: ["display.smooth"])
    check("independent conflicts", full, both, [a + "=0", smooth + "=0"],
          [q + "=1", r + "=1", a + "=0", smooth + "=0"], lighting: true, scaling: true)
    check("only rays cancelled", full, both, [a + "=0", r + "=0"],
          [q + "=1", a + "=0", r + "=0"], pixel: true, replaced: ["graphics.contactRays"])
    check("only QHD cancelled", full, both, [a + "=0", "-" + q],
          [r + "=1", a + "=0", "-" + q], lighting: true, replaced: ["display.qhd"])

    // R7 supplies depth,g84,area before overrides. The bridge checks the first "depth" match.
    for line in ["-" + depth, depth + "=", depth + "=g84,area", depth + "=Depth", depth + "=area, depth",
                 depth + "=all,area", depth + "=nodepth,depth"] {
        check("no depth \(line)", full, rays, [depth + "=all", line], [r + "=1", line], blockedBy: depth)
    }
    for value in ["depth", "all", "g84,depth,area", "area,depth"] {
        let line = depth + "=" + value
        check("restore depth \(value)", full, rays, ["-" + depth, line], [r + "=1", line])
    }
    for line in ["-" + cadence, cadence + "=1", cadence + "=02", cadence + "= 2"] {
        check("restore cadence \(line)", full, rays, [cadence + "=2", line], [r + "=1", line])
    }
    let alternate = cadence + "=2", noDepth = "-" + depth
    check("raw rays on alternate frames", visuals, [:], [r + "=1", alternate],
          [r + "=1", alternate], menu: .unavailable, blockedBy: cadence)
    check("cadence forces depth but disables contact", full, both, [noDepth, alternate],
          [q + "=1", r + "=1", noDepth, alternate], pixel: true, blockedBy: cadence)
    check("restore cadence without depth", full, rays, [alternate, noDepth, "-" + cadence],
          [r + "=1", noDepth, "-" + cadence], blockedBy: depth)
    check("lighting takes priority", full, rays, [alternate, a + "=0"], [r + "=1", alternate, a + "=0"], lighting: true)
    check("console takes priority", full, rays, [noDepth, console + "=series-x"],
          [r + "=1", noDepth, console + "=series-x"], series: true)
    check("cancel contact after conflict", full, rays, [alternate, "-" + r], [alternate, "-" + r],
          replaced: ["graphics.contactRays"])
    check("unavailable contact skips advice", menuOnly, rays, [noDepth, alternate], [noDepth, alternate], skipped: true)

    // Unrelated child switches and values containing names must never act as parents.
    check("dark suppresses lighting children", full,
          ["light.source": "0", "light.shade": "0", "light.night": "0", "graphics.contactRays": "1"],
          [r + "=1"], [a + "=0", r + "=1"], lighting: true)
    check("zero floor and night still estimate", full,
          ["light.shade": "0", "light.night": "0", "graphics.contactRays": "1"], [],
          [r + "=1", "VICTORY_AMBIENT_FLOOR=0.00", "VICTORY_AMBIENT_SKY=0.36,0.00,0.4"])
    let nested = ["display.upscaler": "own", "frames.light": "0", "graphics.contactRays": "1", "display.qhd": "1"]
    check("extra frame light switch is independent", full, rays,
          ["VICTORY_FRAMEGEN_LIGHT=0"], [r + "=1", "VICTORY_FRAMEGEN_LIGHT=0"])
    check("nested frame repair blocked", full, nested, [], ["-VICTORY_METAL_UPSCALER", q + "=1", r + "=1"], pixel: true)
    check("second frame repair parent blocked", full, ["frames.plane": "0", "frames.light": "0"],
          [r + "=1", a + "=0"], ["VICTORY_FRAMEGEN_PLANE=0", r + "=1", a + "=0"], lighting: true)
    check("unrelated extras and nested text", full, both,
          ["VICTORY_KEYS=" + a + "=0," + m + "=0", depth + "=depth,g84,area", cadence + "=1", "# " + q + "=0"],
          [q + "=1", r + "=1", "VICTORY_KEYS=" + a + "=0," + m + "=0", depth + "=depth,g84,area", cadence + "=1"], pixel: true)

    // Build filtering must remove both typed and raw requests, including stale
    // override badges. It must preserve unrelated lines, game settings and profile.
    check("menu only", menuOnly, both, [a + "=0", "-" + q], [a + "=0"], skipped: true)
    check("unknown build", nil, [:], [m + "=1", q + "=1", r + "=1", a + "=0"], [a + "=0"],
          menu: .unavailable, skipped: true)
    check("version title grants nothing", old, both, [q + "=0", r + "=1", m + "=0", a + "=0"],
          [a + "=0"], menu: .unavailable, skipped: true)
    check("older with final opt-outs", old, both, [q + "=0", "-" + r, a + "=0"],
          [a + "=0"], menu: .unavailable)
    check("inactive choices on menu-only build", menuOnly,
          ["display.qhd": "1", "display.smooth": "0", "graphics.contactRays": "1", "light.source": "0"],
          [], [smooth + "=0", a + "=0"])
    check("old defaults", old, [:], [], [], menu: .unavailable)
    check("visuals independently supported", visuals, both, [m + "=1", a + "=0"],
          [q + "=1", r + "=1", a + "=0"], menu: .unavailable, lighting: true)
    let maxXML = [
        ("M3 Max", "anisotropicFiltering=8\n"),
        ("M4 Max", "anisotropicFiltering=16\n"),
        ("M5 Max", "anisotropicFiltering=16\nwaterReflectionResX=1024\nwaterReflectionResY=512\n")
    ]
    for (name, xml) in maxXML {
        guard let chip = Presets.chips.first(where: { $0.name == name }) else {
            t.expect(false, "\(name) missing chip preset")
            continue
        }
        check(name, full, chip.values, chip.extra, [q + "=1", r + "=1"], pixel: true, xml: xml)
        check(name + " older", old, chip.values, chip.extra, [], menu: .unavailable, skipped: true, xml: xml)
        check(name + " custom", full, chip.values, ["-" + q, a + "=0"], [r + "=1", "-" + q, a + "=0"],
              lighting: true, replaced: ["display.qhd"], xml: xml)
    }

    // In-memory availability, including switching back with the same profile.
    // No load, set, reset, save, runner or update calls.
    guard let up = Catalogue.byID["display.qhd"], let contact = Catalogue.byID["graphics.contactRays"],
          let menu = Catalogue.byID["controls.modMenu"], let repair = Catalogue.byID["frames.light"] else {
        t.expect(false, "missing visual, menu or frame repair setting")
        return
    }
    t.equal(Catalogue.blocker(repair, nested)?.parent.id, "display.upscaler", "recursive parent")
    t.equal(Catalogue.blocker(contact, dark)?.parent.id, "light.source", "contact needs estimate")
    t.equal(Catalogue.blocker(contact, x)?.parent.id, "graphics.console", "contact needs Series S")
    t.equal(Catalogue.blocker(up, rough)?.parent.id, "display.smooth", "QHD needs smoothing")
    let model = AppModel()
    let saved = Profile(name: "Independent features", values: both, extra: ["-" + q, q + "=1"])
    model.profile = saved
    let builds: [(Build?, Bool, Bool)] = [
        (full, true, true), (visuals, true, false), (menuOnly, false, true),
        (old, false, false), (nil, false, false), (full, true, true)
    ]
    for (build, canUseVisuals, canUseMenu) in builds {
        model.builds = build.map { [$0] } ?? []
        let label = "visuals \(canUseVisuals), menu \(canUseMenu), build present \(build != nil)"
        t.equal(model.isIdle(up), !canUseVisuals, "\(label) QHD availability")
        t.equal(model.isIdle(contact), !canUseVisuals, "\(label) contact availability")
        t.equal(model.isIdle(menu), !canUseMenu, "\(label) menu availability")
        // Exercise the exact decisions for the switch rows, saved lines and Add/Return.
        for (key, available) in [(q, canUseVisuals), (r, canUseVisuals), (m, canUseMenu), (depth, true), (cadence, true)] {
            let reason = AdvancedPage.requirement(for: key, in: model.build)
            t.equal(reason == nil, available, "\(label) advanced row \(key)")
            for line in [key + "=1", key + "=0", "-" + key] {
                t.equal(AdvancedPage.lineProblem(line, in: model.build), reason, "\(label) advanced line \(line)")
            }
        }
        t.expect(AdvancedPage.lineProblem("VICTORY_KEYS=" + q + "=1", in: model.build) == nil, "\(label) opaque value")
        t.expect(AdvancedPage.lineProblem("VICTORY_GAME_DIR=x", in: model.build) != nil, "\(label) reserved switch")
        let launch = model.nextLaunch
        for setting in [up, contact] {
            let row = PlayPage.visualRow(setting, in: model, launch: launch)
            let card = ProfilesPage.savedValue(setting, values: saved.values, in: model)
            t.equal(row?.value, canUseVisuals ? "Requested" : "Unavailable", "\(label) Play \(setting.id)")
            t.equal(card, canUseVisuals ? "On · saved" : "On · unavailable here", "\(label) Profiles \(setting.id)")
        }
        for (name, _) in maxXML {
            guard let chip = Presets.chips.first(where: { $0.name == name }) else { continue }
            let about = LookWords.profileAbout(chip, in: model)
            t.equal(about == chip.about, canUseVisuals, "\(label) \(name) preset description")
        }
        t.equal(launch.modMenu, canUseMenu ? .enabled : .unavailable, "\(label) next menu")
        let lines = Compose.optionsFile(launch).split(separator: "\n").map(String.init).sorted()
        t.equal(lines, canUseVisuals ? [q + "=1", r + "=1"].sorted() : [], "\(label) next options")
        t.equal(model.profile, saved, "\(label) saved opt-ins survive switching")
    }
    model.profile = Profile(name: "Only lighting blocked", values: dark)
    t.expect(model.isIdle(contact) && !model.isIdle(up), "darkness blocks only contact")
    model.profile = Profile(name: "Only smoothing blocked", values: rough)
    t.expect(model.isIdle(up) && !model.isIdle(contact), "smoothing off blocks only QHD")
    t.expect(AdvancedPage.requirement(for: q, in: model.build) == nil, "a blocked setting still permits raw overrides")

    @MainActor
    func review(_ setting: Setting, _ values: Values, _ extra: [String], _ expected: String?,
                advanced: Bool = false, parent: String? = nil) {
        let profile = Profile(name: "Preview", values: values, extra: extra)
        model.profile = profile
        let launch = model.nextLaunch
        let shown = PlayPage.reviewSettings(in: model, launch: launch).filter { $0.id == setting.id }
        let row = shown.first.flatMap { PlayPage.visualRow($0, in: model, launch: launch) }
        let label = "\(setting.id) \(values) \(extra)"
        t.equal(shown.count, expected == nil ? 0 : 1, "\(label) review count")
        t.equal(row?.value, expected, "\(label) launch label")
        if let row { t.equal(row.advanced, advanced, "\(label) All switches destination") }
        if let parent, let title = Catalogue.byID[parent]?.title {
            t.expect(row?.detail.contains(title) == true, "\(label) explains the blocking control")
        }
        t.equal(model.profile, profile, "\(label) preview leaves the profile intact")
    }

    model.builds = [full]
    review(up, rough, [], "Inactive", parent: "display.smooth")
    review(contact, dark, [], "Inactive", parent: "light.source")
    review(contact, x, [], "Inactive", parent: "graphics.console")
    review(contact, dark, ["-" + a], "Inactive")
    review(contact, dark, [r + "=1", "-" + a], "Requested", advanced: true)
    review(up, rough, [q + "=1"], "Requested", advanced: true)
    review(up, qhd, ["-" + q], "Not requested", advanced: true)
    review(contact, rays, [r + "=1", r + "=0"], "Not requested", advanced: true)
    review(contact, rays, [cadence + "=2"], "Requested")
    review(up, [:], [q + "=1"], "Requested", advanced: true)
    review(up, [:], [q + "=1", "-" + q], nil)
    model.builds = [old]
    review(up, [:], [q + "=1"], nil)
    review(contact, dark, [r + "=1"], "Unavailable")
    t.equal(ProfilesPage.savedValue(up, values: qhd, in: model), "On · unavailable here", "another card's saved value")
    let custom = Profile(name: "M5 Max", about: "My choices", values: both)
    t.equal(LookWords.profileAbout(custom, in: model), custom.about, "preserve custom descriptions")
    if let angle = Catalogue.byID["graphics.angle"] {
        t.equal(ProfilesPage.savedValue(angle, values: ["graphics.angle": "8"], in: model), "8×", "filtering stays available")
    }
    t.expect(PlayPage.visualRow(menu, in: model, launch: model.nextLaunch) == nil, "menu keeps its own labels")
}
