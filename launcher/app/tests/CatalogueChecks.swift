// SPDX-License-Identifier: GPL-3.0-or-later
// The catalogue, what a profile becomes, and the presets.

import Foundation

/// Every value a setting takes beside standard ones; of a slider its ends, its middle and the steps beside its standard value.
private func allowed(_ setting: Setting) -> [String] {
    switch setting.kind {
    case .toggle: return ["0", "1"]
    case .choice: return Catalogue.options(setting, [:]).map(\.value)
    case .slider(let range, let step, _):
        let standard = Double(setting.standard) ?? range.lowerBound
        return [range.lowerBound, range.upperBound, (range.lowerBound + range.upperBound) / 2, standard - step, standard, standard + step]
            .filter(range.contains).map { Catalogue.text($0, setting) }
    }
}

/// Values that let a setting act: what it needs, and what that needs.
private func groundwork(_ setting: Setting) -> Values {
    guard let needs = setting.needs, let other = Catalogue.byID[needs.id] else { return [:] }
    var values = groundwork(other)
    if !needs.values.contains(other.standard) { values[other.id] = needs.values.sorted().first }
    return values
}

/// The layer's own rule for a picture size (crates/victory-loader/src/resolution.rs, parse_render_size), in its 32-bit arithmetic.
private func layerTakes(_ size: String, _ output: String) -> Bool {
    let (width, height) = Catalogue.sides(size), whole = Catalogue.sides(output)
    let first = Float(width) / Float(whole.width)
    for scale in [first, first.nextUp] {
        let across = Int(Float(whole.width) * scale), down = Int(Float(whole.height) * scale)
        if across == width && down == height { return scale >= 0.5 && scale <= 2 }
    }
    return false
}

@MainActor func catalogueChecks(_ t: Checks) async throws {
    modMenuChecks(t)
    chipComposeCapabilityChecks(t)
    // The list itself.
    t.equal(Set(Catalogue.all.map(\.id)).count, Catalogue.all.count, "ids are unique")
    for page in Page.settings { t.expect(Catalogue.all.contains { $0.page == page }, "the page \(page.rawValue) has settings") }
    for setting in Catalogue.all {
        t.expect(setting.id.hasPrefix(setting.page.rawValue + "."), "\(setting.id) is on its page")
        t.equal(Catalogue.clean(setting, setting.standard), setting.standard, "\(setting.id): the standard value")
        t.expect(!setting.title.isEmpty && !setting.help.isEmpty && !setting.group.isEmpty, "\(setting.id) has its texts")
        for text in [setting.title, setting.help, setting.note] { t.expect(!text.contains("VICTORY_"), "\(setting.id): no switch names in its texts") }
        for value in setting.tried { t.expect(Catalogue.clean(setting, value) == value && value != setting.standard, "\(setting.id): tried \(value)") }
        if let needs = setting.needs {
            let other = Catalogue.byID[needs.id]
            t.expect(other != nil && needs.values.allSatisfy { Catalogue.clean(other!, $0) == $0 }, "\(setting.id): what it needs exists")
        }
        if case .choice(let options) = setting.kind {
            t.equal(Set(options.map(\.value)).count, options.count, "\(setting.id): its choices are unique")
        }
    }

    // The standard gives nothing at all.
    let standard = Compose.run(Profile(name: "Standard"))
    t.expect(standard.changes.isEmpty && standard.notes.isEmpty, "the standard profile changes nothing")
    let spelled = Compose.run(Profile(name: "Spelled out", values: Dictionary(uniqueKeysWithValues: Catalogue.all.map { ($0.id, $0.standard) })))
    t.expect(spelled.changes.isEmpty && spelled.notes.isEmpty, "every standard value spelled out changes nothing")

    // Every other value of every setting gives something start.sh and the game's file take.
    for setting in Catalogue.all {
        for value in Set(allowed(setting)).subtracting([setting.standard]) {
            var values = groundwork(setting)
            values[setting.id] = value
            let base = Compose.run(Profile(name: "", values: groundwork(setting))).changes
            let result = Compose.run(Profile(name: "", values: values))
            t.expect(result.changes != base, "\(setting.id)=\(value) changes something")
            // The only note a single value may bring: the largest output takes no standard picture size.
            t.expect(result.notes.isEmpty, "\(setting.id)=\(value): \(result.notes)")
            for change in result.changes {
                switch change {
                case .env(let name, let text): t.expect(OwnLine.isName(name) && OwnLine.isValue(text), "\(setting.id)=\(value): \(name)=\(text)")
                case .unset(let name): t.expect(OwnLine.isName(name), "\(setting.id)=\(value): -\(name)")
                case .xml(let key, let text):
                    t.expect(key.wholeMatch(of: #/[A-Za-z][A-Za-z0-9_]*/#) != nil && text.wholeMatch(of: #/true|false|-?[0-9]+(\.[0-9]{6})?/#) != nil, "\(setting.id)=\(value): \(key)=\(text)")
                }
            }
        }
    }

    // Everything at once: each name once, and the file says the same.
    let everything = Dictionary(uniqueKeysWithValues: Catalogue.all.map { s in (s.id, allowed(s).first { $0 != s.standard } ?? s.standard) })
    let names = Compose.optionsFile(Compose.run(Profile(name: "", values: everything))).split(separator: "\n").map { $0.drop { $0 == "-" }.prefix { $0 != "=" } }
    t.expect(!names.isEmpty && Set(names).count == names.count, "no name twice in the options file")

    // Picture sizes: the layer takes each one offered, whole cells cover it, and an odd one is moved.
    for output in Catalogue.outputs {
        let offered = Catalogue.options(Catalogue.byID[Catalogue.renderID]!, [Catalogue.outputID: output]).map(\.value)
        t.expect(offered.count >= 4, "\(output) offers sizes")
        // Larger ones fill the memory the game keeps for its picture buffers, and it stops while loading.
        t.expect(offered.allSatisfy { Catalogue.sides($0).width <= 1280 }, "\(output) offers no size that stops the game")
        for size in offered {
            let (width, height) = Catalogue.sides(size)
            t.expect(width % 4 == 0 && height % 4 == 0 && width * 9 == height * 16 && layerTakes(size, output), "\(size) for \(output)")
        }
        for size in Catalogue.renderSizes { t.expect(offered.contains(Catalogue.fitted(size, to: output)), "\(size) is moved to one that \(output) takes") }
    }
    for (size, grid) in [("1280x720", "40x23"), ("1152x648", "36x21"), ("1024x576", "32x18"), ("960x540", "30x17"), ("1920x1080", "60x34")] {
        t.equal(Catalogue.grid(size), grid, "the lamp grid of \(size)")
    }
    func options(_ values: Values, _ extra: [String] = []) -> String { Compose.optionsFile(Compose.run(Profile(name: "", values: values, extra: extra))) }
    t.equal(options([Catalogue.renderID: "1024x576"]), "VICTORY_RENDER_SIZE=1024x576\nVICTORY_METAL_CONSERVATIVE_GRID=32x18\n", "a smaller picture")
    let priorRender: Values = [Catalogue.renderID: "1152x648"]
    let renderLine = "VICTORY_RENDER_SIZE=1024x576"
    let lampName = "VICTORY_METAL_CONSERVATIVE_GRID"
    let lampLine = lampName + "=32x18"
    t.equal(options(priorRender, [renderLine]), "\(renderLine)\n\(lampLine)\n", "custom size replaces a preset grid")
    t.equal(options([:], [renderLine]), "\(renderLine)\n\(lampLine)\n", "custom size replaces the R7 grid")
    t.equal(options(priorRender, [renderLine, "-VICTORY_RENDER_SIZE"]), "-VICTORY_RENDER_SIZE\n", "clearing the size clears an inherited grid")
    for output in Catalogue.outputs {
        for size in Catalogue.renderSizes {
            let customSize = "VICTORY_RENDER_SIZE=" + size
            let settings: Values = [Catalogue.renderID: "1152x648", Catalogue.outputID: output]
            let changes = options(settings, [renderLine, customSize]).split(separator: "\n").map(String.init)
            let part = Catalogue.sides(size), whole = Catalogue.sides(output)
            let fallback = Catalogue.grid("\(whole.width * 2 / 3)x\(whole.height * 2 / 3)")
            let expected = part.width * 2 >= whole.width ? Catalogue.grid(size) : fallback
            t.equal(changes.filter { $0.hasPrefix(lampName + "=") }, [lampName + "=" + expected], "grid follows \(size) at \(output)")
            t.equal(changes.filter { $0.hasPrefix("VICTORY_RENDER_SIZE=") }, [customSize], "one final size \(size)")
        }
    }
    let half = "VICTORY_RENDER_SCALE=0.5"
    let clear = "-VICTORY_RENDER_SIZE"
    let gridCases: [([String], String)] = [
        ([clear, half], "30x17"), ([half, clear], "30x17"), ([half, renderLine], "32x18"),
        ([half], "36x21"), ([clear, half, "-VICTORY_RENDER_SCALE"], "40x23"),
        (["VICTORY_RENDER_SIZE=640x360", half], "40x23"),
        (["VICTORY_RENDER_SIZE=1152X648"], "36x21"),
        (["VICTORY_RENDER_SIZE=4294967295x0"], "40x23"),
        (["VICTORY_RENDER_SIZE=960x541"], "40x23"),
        ([clear, "VICTORY_RENDER_SCALE=nan"], "40x23"),
        ([clear, "VICTORY_RENDER_SCALE=1e90"], "40x23"),
        ([clear, "-VICTORY_OUTPUT"], "27x15"), ([clear, "VICTORY_OUTPUT=1664x936"], "35x20")
    ]
    for (lines, expected) in gridCases {
        let gridLines = options(priorRender, lines).split(separator: "\n").filter { $0.hasPrefix(lampName + "=") }
        let effective = gridLines.first.map(String.init) ?? lampName + "=40x23"
        t.expect(gridLines.count <= 1 && effective == lampName + "=" + expected, "lighting grid for \(lines)")
    }
    for explicit in [lampName + "=40x23", "-" + lampName] {
        for lines in [[explicit, renderLine], [renderLine, explicit]] {
            t.equal(options(priorRender, lines), lines.joined(separator: "\n") + "\n", "preserve explicit grid in either order")
        }
    }
    t.equal(
        options([Catalogue.outputID: "1664x936"]),
        "VICTORY_OUTPUT=1664x936\nVICTORY_UI_SIZE=1664x936\nVICTORY_RENDER_SIZE=1280x720\nVICTORY_METAL_CONSERVATIVE_GRID=40x23\n",
        "another output keeps the standard picture size, said out loud")
    let moved = Compose.run(Profile(name: "", values: [Catalogue.renderID: "640x360"]))
    t.expect(Compose.optionsFile(moved).contains("VICTORY_RENDER_SIZE=960x540\nVICTORY_METAL_CONSERVATIVE_GRID=30x17\n") && moved.notes.count == 1, "a size too small for the output is moved, with a note")

    t.equal(options(["effects.letterbox": "0"]), "", "leave cutscene depth writes alone by default")
    t.equal(options(["effects.letterbox": "1"]), "VICTORY_NO_DEPTH_WRITE=edc1cad8ffb79bc9\n", "opt in to the letterbox workaround")
    t.equal(options(["controls.hidepointer": "0"]), "VICTORY_HIDE_CURSOR=0\n", "allow the pointer for troubleshooting")
    t.equal(options(["start.skipintro": "1", "controls.hidepointer": "1"]), "", "use the package defaults for the intro and cursor")
    t.equal(options(["start.skipintro": "0"]), "VICTORY_SKIP_INTRO=0\n", "allow the studio intro")
    t.equal(options(["performance.first": "record_fixed"]), "", "the package supplies the standard priority")
    t.equal(options(["performance.first": "record_high"]), "VICTORY_THREAD_PRIORITY=record_high\n", "can request the older scheduler")
    // What cannot act is not passed on.
    t.equal(options(["frames.light": "0"]), "VICTORY_FRAMEGEN_LIGHT=0\n", "Standard supports car shadow repair")
    t.equal(options(["frames.camera": "0", "frames.light": "0"]), "VICTORY_FRAMEGEN_CAMERA=0\n", "repair requires camera tracking")
    t.equal(options(["frames.plane": "0", "frames.light": "0"]), "VICTORY_FRAMEGEN_PLANE=0\n", "repair requires the separate HUD")
    t.equal(options(["frames.plane": "0", "frames.camera": "0", "frames.light": "0"]),
            "VICTORY_FRAMEGEN_CAMERA=0\nVICTORY_FRAMEGEN_PLANE=0\n", "camera and HUD are independent")
    t.equal(options(["frames.mode": "0", "frames.rhythm": "0.80", "frames.light": "0"]), "VICTORY_FRAMEGEN=0\n", "no repairs without generated frames")
    t.equal(options(["graphics.console": "series-x", "frames.mode": "0", "display.sharpen": "0.50"]), "VICTORY_CONSOLE=series-x\n", "no MetalFX settings on a Series X")
    t.equal(options(["controls.psrumble": "1"]), "", "nothing for a PlayStation controller that is not switched on")

    // Values from a file nobody checked.
    for (id, bad) in [
        ("graphics.lod", "9"), ("graphics.lod", "nan"), ("graphics.lod", "1;rm"), ("display.fullscreen", "yes"), ("display.render", "1279x719"), ("display.render", "1600x900"), ("display.output", "3840x2160"), ("display.output", "2560x1440"),
        ("start.menus", "$(id)"), ("graphics.small", ""),
    ] {
        let result = Compose.run(Profile(name: "", values: [id: bad]))
        t.expect(result.changes.isEmpty && result.notes.count == 1, "\(id)=\(bad) is left out with a note")
    }
    t.equal(Compose.run(Profile(name: "", values: ["no.such": "1"])).notes.count, 1, "an unknown setting is left out with a note")
    t.equal(options(["graphics.lod": "1.1200"]), "", "the standard number written another way")
    t.equal(options(["graphics.lod": "1.3"]), "VICTORY_LOD_SCALE=1.30\n", "a number is written one way")

    // The player's own lines.
    t.equal(options(["graphics.lod": "1.30"], ["VICTORY_LOD_SCALE=0.9"]), "VICTORY_LOD_SCALE=0.9\n", "an own line wins over a setting")
    t.equal(options([:], ["", "# a remark", "-VICTORY_FOG_FIX", "VICTORY_X=1", "VICTORY_X=2"]), "-VICTORY_FOG_FIX\nVICTORY_X=2\n", "own lines in their order, each name once")
    let refused = Compose.run(Profile(name: "", extra: ["VICTORY_DATA_DIR=C:/x", "PATH=/tmp", "VICTORY_X=`id`", "nonsense"]))
    t.expect(refused.changes.isEmpty && refused.notes.count == 4, "own lines that cannot be used are left out with a note each")

    // The game's own settings.
    let game = Compose.run(Profile(name: "", values: ["graphics.grass": "0.4", "graphics.mirror": "256x128", "effects.blur": "0", "effects.sharpen": "0", "light.brightness": "20"]))
    t.equal(
        Set(Compose.gameFile(game).split(separator: "\n").map(String.init)),
        ["grassLod=0.400000", "waterReflectionResX=256", "waterReflectionResY=128", "motionBlur=false", "sharpenEnabled=false", "gamma=20"], "the game's own file")
    t.equal(Compose.optionsFile(game), "", "its keys are not in the options file")

    // Presets.
    t.equal(Set(Presets.all.map(\.id)).count, Presets.all.count, "presets have ids of their own")
    t.equal(Presets.all.first?.id.uuidString, "5EB3AC00-0000-4000-8000-000000000001", "the ids stay as they are")
    t.expect(Presets.all.first?.values.isEmpty == true, "the first preset is the standard")
    for preset in Presets.every {
        t.expect(preset.builtIn && !preset.name.isEmpty && !preset.about.isEmpty, "\(preset.name) is built in and says what it is for")
        for (id, value) in preset.values {
            let setting = Catalogue.byID[id]
            t.expect(setting != nil && Catalogue.clean(setting!, value) == value && value != setting!.standard, "\(preset.name): \(id)=\(value)")
            t.expect(setting.map { Catalogue.acts($0, preset.values) } ?? false, "\(preset.name): \(id) acts")
        }
        t.expect(Compose.run(preset).notes.isEmpty, "\(preset.name) needs no note")
    }
    // Those for the player's Mac: one for the chip and one for the memory go together, in either order.
    t.equal(Presets.chips.map(\.name), ["Pro chip", "Max chip", "M1 Pro", "M2 Pro", "M1 Max", "M2 Max",
                                      "M3 Max", "M4 Max", "M5 Max", "M1", "M2"], "generic and exact chip choices")
    t.equal(Presets.memories.map(\.name), ["16 GB memory", "32 GB memory", "64 GB memory"], "a preset for each size of memory")
    t.equal(Presets.all.count, 20, "six looks, eleven chips and three memory tiers")
    t.equal(Set(Presets.every.map(\.id)).count, Presets.all.count + 33, "each pair has an id of its own")
    t.equal(Presets.pairs.map { String($0.id.uuidString.suffix(3)) }, [
        "101", "102", "103", "111", "112", "113", "121", "122", "123",
        "131", "132", "133", "141", "142", "143", "151", "152", "153",
        "161", "162", "163", "171", "172", "173", "181", "182", "183",
        "191", "192", "193", "201", "202", "203",
    ], "all existing and new chip and memory pairs have fixed identities")
    t.equal(Presets.chips.map { String($0.id.uuidString.suffix(3)) }, [
        "007", "008", "012", "013", "014", "015", "016", "017", "018", "019", "020",
    ], "chip IDs")
    t.equal(Presets.memories.map { String($0.id.uuidString.suffix(3)) }, ["009", "010", "011"], "memory IDs")
    let m1pro = Presets.chips[2], m2pro = Presets.chips[3], m1max = Presets.chips[4], m2max = Presets.chips[5]
    for (chip, render, grid) in [(m1pro, "1024x576", "32x18"), (m2pro, "1152x648", "36x21")] {
        t.equal(options(chip.values), "VICTORY_RENDER_SIZE=\(render)\nVICTORY_METAL_CONSERVATIVE_GRID=\(grid)\n", "\(chip.name) has the matching lamp grid")
    }
    let m2small = Presets.using(m2pro, after: Presets.memories[0])
    t.equal(String(m2small.id.uuidString.suffix(3)), "131", "M2 Pro with 16 GB has a stable pair")
    let low = options(m2small.values)
    for flag in ["RENDER_SIZE=1152x648", "METAL_CONSERVATIVE_GRID=36x21", "KEPT_MIPS_MB=512",
                 "SPILL_SHADERS=1", "DSTORAGE_INFLATE_CACHE=0", "METAL_MESH_PULL_AHEAD=0", "METAL_KEEP_HEAPS=0,0,0"] {
        t.expect(low.split(separator: "\n").map(String.init).contains("VICTORY_\(flag)"), "M2 Pro with 16 GB emits \(flag)")
    }
    t.expect(!low.contains("CONTACT_RAYS") && !low.contains("UPSCALE_QHD"), "M2 Pro 16 GB keeps both experimental effects off")
    for name in ["M3 Max", "M4 Max", "M5 Max"] {
        guard let max = Presets.chips.first(where: { $0.name == name }) else {
            t.expect(false, "\(name) must remain available")
            continue
        }
        let changes = options(max.values)
        t.expect(changes.contains("VICTORY_METAL_UPSCALE_QHD=1") && changes.contains("VICTORY_METAL_CONTACT_RAYS=1"),
                 "\(max.name) requests post-upscale and ray-traced shading")
        t.expect(!changes.contains("VICTORY_OUTPUT") && !changes.contains("VICTORY_RENDER_SIZE") && !changes.contains("VICTORY_UI_SIZE"),
                 "\(max.name) leaves the console allocations unchanged")
        let older = Compose.run(max, for: nil)
        t.expect(Compose.optionsFile(older).isEmpty && !older.notes.isEmpty, "unknown runtime declines the two visual options")
        var limited = max.values
        limited["display.output"] = "1664x936"
        t.expect(!options(limited).contains("VICTORY_METAL_UPSCALE_QHD"), "only a 1080p input uses the extra upscale")
    }
    for chip in [m1pro, m2pro, m1max, m2max] {
        t.expect(chip.values["graphics.vehicles"] == nil && chip.values["graphics.texture"] == nil && chip.values["graphics.lod"] == nil,
                 "\(chip.name) keeps full vehicle, texture and draw distances")
        t.expect(!Compose.gameFile(Compose.run(chip)).isEmpty, "\(chip.name) emits game settings")
    }
    t.equal(m1max.values, ["graphics.smokeshadow": "0"], "M1 Max keeps the standard reflection resolution")
    t.equal(m2max.values, ["graphics.angle": "8"], "M2 Max changes filtering only")
    t.equal(Compose.gameFile(Compose.run(m2max)), "anisotropicFiltering=8\n", "M2 Max requests 8× filtering")
    for (name, render, grid, corners) in [("M1", "960x540", "30x17", true), ("M2", "1024x576", "32x18", false)] {
        guard let chip = Presets.chips.first(where: { $0.name == name }) else {
            t.expect(false, "missing base \(name)")
            continue
        }
        var expected: Values = ["display.render": render, "graphics.smokeshadow": "0", "graphics.mirror": "256x128"]
        if corners { expected["graphics.corners"] = "1" }
        t.equal(chip.values, expected, "\(name) changes only render size and the listed effects")
        t.equal(Presets.all.filter { $0.values == expected }.count, 1, "\(name) is distinct from every other choice")
        t.expect(chip.extra.isEmpty && layerTakes(render, Catalogue.standardOutput), "\(name) fits Standard without custom switches")
        t.expect(chip.about.contains("Untested") && chip.about.contains("softer") && chip.about.contains("16 GB") && chip.about.contains("run out"),
                 "\(name) explains the picture and memory tradeoffs")
        let xml = "shadowParticleShadows=false\n" + (corners ? "ssroSampleCount=1\n" : "") + "waterReflectionResX=256\nwaterReflectionResY=128\n"
        for result in [Compose.run(chip), Compose.run(chip, for: nil)] {
            t.equal(Compose.optionsFile(result), "VICTORY_RENDER_SIZE=\(render)\nVICTORY_METAL_CONSERVATIVE_GRID=\(grid)\n",
                    "\(name) keeps the standard output and needs no optional runtime features")
            t.equal(Compose.gameFile(result), xml, "\(name) exact graphics settings")
            t.expect(result.notes.isEmpty, "\(name) needs no fallback")
        }
    }
    let (chipKeys, memoryKeys) = (Set(Presets.chips.flatMap(\.values.keys)), Set(Presets.memories.flatMap(\.values.keys)))
    t.expect(chipKeys.isDisjoint(with: memoryKeys), "a chip's preset and a memory's never set the same thing")
    t.expect(memoryKeys.allSatisfy { $0.hasPrefix("performance.") }, "a preset for the memory leaves the picture alone")
    let standardProfile = Presets.all[0], best = Presets.all[3]
    for (c, chip) in Presets.chips.enumerated() {
        for (m, memory) in Presets.memories.enumerated() {
            let pair = Presets.pairs[c * 3 + m]
            t.expect(Presets.using(memory, after: chip) == pair && Presets.using(chip, after: memory) == pair, "\(pair.name): in either order")
            t.expect(pair.values == chip.values.merging(memory.values) { a, _ in a } && pair.builtIn, "\(pair.name) has all of both")
            t.expect(Compose.run(pair).notes.isEmpty, "\(pair.name) needs no note")
            t.expect(Presets.parts(pair.id).chip == chip && Presets.parts(pair.id).memory == memory, "\(pair.name) is known by its parts")
            t.expect(Presets.dropping(chip, from: pair) == memory && Presets.dropping(memory, from: pair) == chip, "\(pair.name): one of them can go")
            t.equal(Presets.using(best, after: pair), best, "\(pair.name) gives way to another preset")
            for other in Presets.memories { t.equal(Presets.parts(Presets.using(other, after: pair).id).chip, chip, "\(pair.name): another size keeps the chip") }
            for other in Presets.chips {
                t.equal(Presets.using(other, after: pair), Presets.using(other, after: memory), "\(pair.name): replacing a chip keeps only the memory settings")
                if other.id != chip.id { t.equal(Presets.dropping(other, from: pair), pair, "removing an inactive chip has no effect") }
            }
            let launch = Compose.run(pair)
            t.equal(Compose.gameFile(launch), Compose.gameFile(Compose.run(chip)), "\(pair.name): memory leaves picture settings alone")
            t.equal(Compose.optionsFile(launch), options(chip.values) + options(memory.values), "\(pair.name): both sets of switches reach the launch")
        }
        t.equal(Presets.dropping(chip, from: chip), standardProfile, "\(chip.name) alone gives way to Standard")
    }
    t.equal(Presets.using(Presets.memories[2], after: best), Presets.memories[2], "after any other preset it stands alone")
    let compact = Presets.memories[0]
    var coarser = compact
    coarser.values["graphics.texture"] = "1.5"
    t.equal(Compose.gameFile(Compose.run(compact)), "", "compact buffers leave texture detail alone")
    t.equal(Compose.gameFile(Compose.run(coarser)), "texLodScale_Global=1.500000\n", "coarser textures are a separate opt-in")
    t.equal(options(coarser.values), options(compact.values), "optional detail changes leave memory switches intact")
    let compactOptions = ["VICTORY_KEPT_MIPS_MB=512", "VICTORY_DSTORAGE_INFLATE_CACHE=0", "VICTORY_SPILL_SHADERS=1",
                          "VICTORY_METAL_MESH_PULL_AHEAD=0", "VICTORY_METAL_KEEP_HEAPS=0,0,0"]
    t.equal(options(compact.values), compactOptions.joined(separator: "\n") + "\n", "compact memory settings are explicit and leave detail alone")
    t.equal(options(Presets.memories[1].values), "VICTORY_KEPT_MIPS_MB=2048\nVICTORY_DSTORAGE_INFLATE_CACHE=256\n", "32 GB resets compact buffers and shader spill")
    t.equal(options(Presets.memories[2].values), "VICTORY_KEPT_MIPS_MB=8192\nVICTORY_DSTORAGE_INFLATE_CACHE=2048\n", "64 GB changes only the two caches")
    var overridden = Presets.pairs[0]
    overridden.extra = ["VICTORY_KEPT_MIPS_MB=2048", "-VICTORY_METAL_KEEP_HEAPS", "VICTORY_SPILL_SHADERS=0", "VICTORY_SPILL_SHADERS=1"]
    let launch = Compose.run(overridden)
    t.equal(launch.overridden, ["performance.textures", "performance.compact"], "review flags only final overrides, including one half of compact buffers")
    t.expect(launch.changes.contains(.env("VICTORY_METAL_MESH_PULL_AHEAD", "0")) && launch.changes.contains(.unset("VICTORY_METAL_KEEP_HEAPS")), "the other compact switch stays active")
    t.expect(!launch.changes.contains(.env("VICTORY_KEPT_MIPS_MB", "512")), "the old cache value is absent")
    t.expect(compact.about.contains("Experimental") && compact.about.contains("run out"), "small caches do not guarantee a 16 GB launch")
    for (memory, chip, names) in [
        (-1, "", []), (0, "Unknown", []), (8, "Apple M1", []), (15, "Intel Max", []),
        (0, "Apple M1 Pro", ["M1 Pro"]), (16, "Apple M1 Pro", ["M1 Pro", "16 GB memory"]), (18, "Apple M3 Pro", ["Pro chip", "16 GB memory"]),
        (28, "Apple M4", ["16 GB memory"]), (31, "Maxwell", ["16 GB memory"]),
        (24, "Apple M4 Pro", ["Pro chip", "16 GB memory"]), (32, "Apple M2 Pro", ["M2 Pro", "32 GB memory"]), (32, "Apple M1 Max", ["M1 Max", "32 GB memory"]),
        (16, "Apple M2 Pro", ["M2 Pro", "16 GB memory"]), (36, "Apple M3 Max", ["M3 Max", "32 GB memory"]),
        (48, "Apple M4 Max", ["M4 Max", "32 GB memory"]), (128, "Apple M5 Max", ["M5 Max", "64 GB memory"]), (64, "Apple M1 Max", ["M1 Max", "64 GB memory"]),
        (0, "Apple M1", []), (15, "Apple M1", []), (8, "Apple M2", []), (15, "Apple M2", []),
        (16, "Apple M1", ["M1", "16 GB memory"]), (16, "Apple M2", ["M2", "16 GB memory"]),
        (24, "Apple M2", ["M2", "16 GB memory"]), (16, "  APPLE  m1\n", ["M1", "16 GB memory"]),
        (16, "Apple M10", ["16 GB memory"]), (16, "Apple M2 extra", ["16 GB memory"]), (16, "M2", ["16 GB memory"]),
        (64, "Apple M2 Max", ["M2 Max", "64 GB memory"]), (32, "  APPLE  m2  MaX\n", ["M2 Max", "32 GB memory"]),
        (16, "Apple M1 pro extended", ["16 GB memory"]), (8, "M1 Pro", []), (8, "Apple M2 Maximus", []),
        (63, "  apple  M12 MAX\n", ["Max chip", "32 GB memory"]), (64, "Apple M3 Maximus", ["64 GB memory"]),
        (128, "Apple M3 Ultra", ["Max chip", "64 GB memory"]), (64, "", ["64 GB memory"]),
    ] as [(Int, String, [String])] {
        let suggested = Presets.suggested(memory: memory, chip: chip)
        t.equal(Set(Presets.every.filter { suggested.contains($0.id) }.map(\.name)), Set(names), "suggestions for \(memory) GB and “\(chip)”")
    }
    t.equal(LookWords.hardware(chip: "  ", memory: 0), "Chip unknown · Memory unknown", "missing detection never displays 0 GB")
    t.expect(LookWords.memoryHelp(8).contains("less memory") && LookWords.memoryHelp(0).contains("unknown"), "too little memory and unknown memory are distinct")
    t.equal(ThisMac.memory, Int(ProcessInfo.processInfo.physicalMemory >> 30), "only whole GB count toward a suggestion")
    let picker = AppModel()
    t.equal(picker.profile, standardProfile, "detection never applies a suggestion")
    picker.profile = Presets.pairs[0]
    t.equal(picker.selection(Presets.chips[0]), compact, "unchecking the active chip leaves memory")
    t.equal(picker.selection(compact), Presets.chips[0], "unchecking memory leaves the chip")
    picker.profile.extra = ["-VICTORY_SPILL_SHADERS"]
    t.expect(picker.profileIsEdited && !picker.uses(compact), "overrides require confirmation before replacing the pair")
    t.equal(picker.selection(Presets.chips[1]), Presets.pairs[3], "the confirmation previews the full replacement")
    t.equal(picker.profile.extra, ["-VICTORY_SPILL_SHADERS"], "preview keeps the override")

    // A preset that says it was tested uses only tested values.
    for preset in Presets.all where preset.about.contains("Tested in the game") {
        for (id, value) in preset.values { t.expect(Catalogue.byID[id]?.isTried(value) == true, "\(preset.name): \(id)=\(value) was tried") }
    }
}

@MainActor private func modMenuChecks(_ t: Checks) {
    guard let setting = Catalogue.byID["controls.modMenu"], case .toggle = setting.kind else {
        return t.expect(false, "Controls has a Mod Menu toggle")
    }
    t.equal(setting.page, .controls, "the overlay lives in Controls")
    t.equal(setting.standard, "1", "the packaged R7 default is on")
    t.equal(setting.emit("1", [:]), [.env("VICTORY_MOD_MENU", "1")], "the toggle uses the runtime switch")
    let current = Build(url: t.folder / "renamed", currentRelease: true, supportsModMenu: true)
    let earlier = Build(url: t.folder / "v0.1.7", title: "v0.1.7")
    let standard = Compose.run(Presets.looks[0], for: current)
    t.expect(standard.modMenu == .enabled && standard.changes.isEmpty, "Standard inherits the enabled R7 overlay")
    let off = Profile(name: "No overlay", values: [setting.id: "0", "controls.rumble": "1"])
    let launch = Compose.run(off, for: current)
    t.equal(launch.modMenu, .disabled, "the toggle disables the overlay for the next launch")
    t.equal(Compose.optionsFile(launch), "VICTORY_MOD_MENU=0\nVICTORY_PAD_RUMBLE=1\n", "the overlay and controller remain independent")
    t.equal(Compose.gameFile(launch), "", "the overlay writes no game settings")
    for build in [earlier, nil] as [Build?] {
        let unavailable = Compose.run(off, for: build)
        t.equal(unavailable.modMenu, .unavailable, "a folder name or missing runtime cannot enable the overlay")
        t.equal(Compose.optionsFile(unavailable), "VICTORY_PAD_RUMBLE=1\n", "legacy runtimes keep other controls")
        t.equal(unavailable.notes, [ModMenu.requirement], "explain an inactive saved choice")
        let unchanged = Compose.run(Presets.looks[0], for: build)
        t.expect(unchanged.modMenu == .unavailable && unchanged.notes.isEmpty && unchanged.changes.isEmpty, "an older Standard launch stays untouched")
    }
    var custom = off
    custom.extra = ["VICTORY_MOD_MENU=0", "VICTORY_MOD_MENU=1"]
    let forced = Compose.run(custom, for: current)
    t.expect(forced.hasModMenuOverride && forced.modMenu == .enabled && forced.overridden.contains(setting.id), "the tip respects the last override")
    t.equal(forced.changes.filter(ModMenu.matches), [.env("VICTORY_MOD_MENU", "1")], "only one menu switch reaches R7")
    custom.extra.append("-VICTORY_MOD_MENU")
    t.equal(Compose.run(custom, for: current).modMenu, .disabled, "unsetting the R7 switch turns the overlay off")
    custom.extra.append("VICTORY_MOD_MENU=unknown")
    t.equal(Compose.run(custom, for: current).modMenu, .custom, "an unknown override has no promised shortcut")
    let old = Compose.run(custom, for: earlier)
    t.expect(!old.hasModMenuOverride && !old.changes.contains(where: ModMenu.matches) && old.modMenu == .unavailable, "raw lines cannot claim support on older builds")
    let defaultOverride = Profile(name: "Advanced", extra: ["VICTORY_MOD_MENU=0"])
    let explicitOff = Compose.run(defaultOverride, for: current)
    t.expect(explicitOff.hasModMenuOverride && explicitOff.modMenu == .disabled, "a custom line also overrides an implicit default")
    t.equal(Compose.run(off, for: current).changes, launch.changes, "switching back restores the saved toggle")
}
