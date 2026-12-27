// SPDX-License-Identifier: GPL-3.0-or-later
// Profiles that come with the launcher. Their ids never change, so that a chosen one is found again after an update.

import Foundation

enum Presets {
    /// Every preset the player sees.
    static let all = looks + chips + memories
    /// Those for the picture and the controls. One of them is in use at a time.
    static let looks: [Profile] = [
        preset(
            1, "Standard",
            "Renders at 1280 × 720 with MetalFX and frame generation on."),
        preset(
            2, "More frames",
            "Renders at 1024 × 576 to reduce GPU work. The picture will be softer.",
            ["display.render": "1024x576"]),
        preset(
            3, "Most frames",
            "Uses 960 × 540, reduces distant detail and limits reflections.",
            [
                "display.render": "960x540", "graphics.lod": "0.80", "graphics.small": "2.00", "graphics.vehicles": "0.00", "graphics.grass": "0.4",
                "graphics.smokeshadow": "0", "graphics.water": "0", "graphics.mirror": "256x128", "graphics.corners": "1", "graphics.marks": "2",
                "effects.blur": "0", "effects.flares": "3",
            ]),
        preset(
            4, "Best picture",
            "Adds detail to distant objects, grass and reflections. FPS may drop.",
            [
                "graphics.lod": "1.30", "graphics.small": "0.25", "graphics.vehicles": "0.50", "graphics.grass": "1.0",
                "graphics.angle": "8", "graphics.mirror": "1024x512", "graphics.corners": "4", "effects.flares": "1",
            ]),
        preset(
            5, "Clean picture",
            "Removes blur, dark edges, heat haze and the FPS counter. The first launch may take longer.",
            [
                "display.fps": "0", "effects.blur": "0", "effects.focus": "0", "effects.vignette": "0", "effects.edges": "0", "effects.aim": "0",
                "effects.haze": "0",
            ]),
        preset(
            6, "PlayStation controller",
            "PlayStation prompts and rumble, plus DualSense trigger effects. Launch tested without a controller.",
            [
                "controls.playstation": "1", "controls.psrumble": "1", "controls.triggers": "1", "controls.haptics": "1", "controls.prompts": "auto",
            ]),
    ]

    // MARK: For the player's Mac

    /// The first six look IDs, generic Pro/Max (7–8), memory (9–11) and
    /// every pair are stored in current.json. Keep the pair numbers independent
    /// of the order of cards and never replace an old selection with a hint.
    private struct Chip {
        let profile: Profile
        let pairBase: Int
        let model: String?
        let isBase: Bool

        init(_ id: Int, _ pairBase: Int, _ name: String, _ about: String, _ values: Values, model: String? = nil, isBase: Bool = false) {
            self.profile = Presets.preset(id, name, about, values)
            self.pairBase = pairBase
            self.model = model
            self.isBase = isBase
        }
    }

    private static let hardware: [Chip] = [
        Chip(
            7, 100, "Pro chip",
            "Renders at 1024 × 576 with less distant detail and simpler reflections. The picture is softer. Untested on Pro chips.",
            [
                "display.render": "1024x576", "graphics.lod": "0.80", "graphics.small": "2.00", "graphics.vehicles": "0.00", "graphics.grass": "0.4",
                "graphics.smokeshadow": "0", "graphics.mirror": "256x128", "graphics.corners": "1", "graphics.marks": "2", "effects.flares": "3",
            ]),
        Chip(
            8, 110, "Max chip",
            "Keeps 1280 × 720 and standard draw distance. Turns off smoke shadows and lowers water reflection resolution.",
            ["graphics.smokeshadow": "0", "graphics.mirror": "256x128"]),
        Chip(
            12, 120, "M1 Pro",
            "1024 × 576 with simpler grass, shadows and reflections. Keeps standard vehicle detail. Untested on M1 Pro.",
            ["display.render": "1024x576", "graphics.grass": "0.6", "graphics.corners": "1", "graphics.smokeshadow": "0",
             "graphics.mirror": "256x128"], model: "apple m1 pro"),
        Chip(
            13, 130, "M2 Pro",
            "1152 × 648 with smoke shadows off and smaller reflections. Keeps standard draw distance. Untested on M2 Pro.",
            ["display.render": "1152x648", "graphics.smokeshadow": "0", "graphics.mirror": "256x128"], model: "apple m2 pro"),
        Chip(
            14, 140, "M1 Max",
            "1280 × 720 with standard reflections, vehicle detail and draw distance. Turns off smoke and dust shadows.",
            ["graphics.smokeshadow": "0"], model: "apple m1 max"),
        Chip(
            15, 150, "M2 Max",
            "1280 × 720 with 8× filtering for roads at shallow angles. May cost GPU time. Untested on M2 Max.",
            ["graphics.angle": "8"], model: "apple m2 max"),
        Chip(
            16, 160, "M3 Max",
            "Experimental 1440p upscaling and ray-traced contact shading on visible surfaces. Uses 8× filtering. Untested on M3 Max.",
            ["display.qhd": "1", "graphics.contactRays": "1", "graphics.angle": "8"], model: "apple m3 max"),
        Chip(
            17, 170, "M4 Max",
            "Experimental 1440p upscaling with visible-surface contact rays and 16× filtering. Untested on M4 Max.",
            ["display.qhd": "1", "graphics.contactRays": "1", "graphics.angle": "16"], model: "apple m4 max"),
        Chip(
            18, 180, "M5 Max",
            "Experimental 1440p upscaling, visible-surface contact rays, 16× filtering and sharper water reflections. Untested on M5 Max.",
            ["display.qhd": "1", "graphics.contactRays": "1", "graphics.angle": "16", "graphics.mirror": "1024x512"], model: "apple m5 max"),
        Chip(
            19, 190, "M1",
            "Untested on the base M1. A softer 960 × 540 picture with coarser corner shading, smaller water reflections and no smoke or dust shadows. A 16 GB Mac may run out of memory.",
            ["display.render": "960x540", "graphics.smokeshadow": "0", "graphics.corners": "1", "graphics.mirror": "256x128"],
            model: "apple m1", isBase: true),
        Chip(
            20, 200, "M2",
            "Untested on the base M2. A softer 1024 × 576 picture with smaller water reflections and no smoke or dust shadows. A 16 GB Mac may run out of memory.",
            ["display.render": "1024x576", "graphics.smokeshadow": "0", "graphics.mirror": "256x128"],
            model: "apple m2", isBase: true),
    ]
    static let chips = hardware.map(\.profile)

    /// Cache and buffer settings are independent of the chip and picture.
    private static let tiers: [(suffix: Int, profile: Profile)] = [
        (1, preset(
            9, "16 GB memory",
            "Experimental. Even with compact buffers and smaller caches, the game alone can use about 15 GB. A 16 GB Mac may run out of memory.",
            ["performance.textures": "512", "performance.files": "0", "performance.shaders": "1", "performance.compact": "1"])),
        (2, preset(
            10, "32 GB memory",
            "Uses a 2 GB texture cache and a 256 MB file cache. Smaller caches can mean more reloading.",
            ["performance.textures": "2048", "performance.files": "256"])),
        (3, preset(
            11, "64 GB memory",
            "Allows up to 8 GB for cached textures and 2 GB for files. Revisiting areas may need fewer disk reads.",
            ["performance.textures": "8192", "performance.files": "2048"])),
    ]
    static let memories = tiers.map(\.profile)

    static let pairs: [Profile] = hardware.flatMap { entry in
        tiers.map { tier in
            let chip = entry.profile, memory = tier.profile
            return preset(
                entry.pairBase + tier.suffix, "\(short(chip)) · \(short(memory))", "\(chip.name) and \(memory.name).",
                chip.values.merging(memory.values) { chip, _ in chip })
        }
    }
    /// All that have an identity of their own: a pair is found again after an update too.
    static let every = all + pairs

    /// Older versions could save a built-in selection under a different id. Never infer
    /// a hardware selection from the name of a custom profile or from its settings.
    static func original(_ profile: Profile) -> Profile? {
        if let known = every.first(where: { $0.id == profile.id }) { return known }
        guard profile.builtIn || profile.name == looks[0].name else { return nil }
        return every.first { $0.name == profile.name }
    }

    /// The parts of a preset for a Mac, or of a pair; nil for what it says nothing about.
    static func parts(_ id: UUID) -> (chip: Profile?, memory: Profile?) {
        if let place = pairs.firstIndex(where: { $0.id == id }) {
            let (chip, memory) = place.quotientAndRemainder(dividingBy: memories.count)
            return (chips[chip], memories[memory])
        }
        return (chips.first { $0.id == id }, memories.first { $0.id == id })
    }

    static func isPart(_ preset: Profile) -> Bool { chips.contains(preset) || memories.contains(preset) }

    /// What “Use” makes of the one in use: a chip's and a memory's go together, anything else takes its place.
    static func using(_ preset: Profile, after current: Profile) -> Profile {
        let new = parts(preset.id), old = parts(current.id)
        guard new.chip != nil || new.memory != nil else { return preset }
        return together(new.chip ?? old.chip, new.memory ?? old.memory) ?? preset
    }

    /// The one in use without this part of it: the other part, or Standard.
    static func dropping(_ preset: Profile, from current: Profile) -> Profile {
        let now = parts(current.id)
        if preset.id == now.chip?.id { return now.memory ?? looks[0] }
        if preset.id == now.memory?.id { return now.chip ?? looks[0] }
        return current
    }

    private static func together(_ chip: Profile?, _ memory: Profile?) -> Profile? {
        guard let chip, let memory else { return chip ?? memory }
        guard let c = chips.firstIndex(of: chip), let m = memories.firstIndex(of: memory) else { return nil }
        return pairs[c * memories.count + m]
    }

    /// Independent hints for the picker. Installed memory is an upper bound, not free space.
    /// Recognise complete Apple chip names only. Ultra shares the Max graphics suggestion.
    static func suggested(memory: Int, chip: String) -> Set<UUID> {
        var ids: Set<UUID> = []
        let model = chip.lowercased().split(whereSeparator: \.isWhitespace).joined(separator: " ")
        if let exact = hardware.first(where: { $0.model == model }) {
            // Both base choices remain available manually below the smallest memory tier.
            if exact.isBase && memory < 16 { return [] }
            ids.insert(exact.profile.id)
        } else if model.wholeMatch(of: #/apple m[1-9][0-9]* pro/#) != nil {
            ids.insert(chips[0].id)
        } else if model.wholeMatch(of: #/apple m[1-9][0-9]* (max|ultra)/#) != nil {
            ids.insert(chips[1].id)
        }
        if memory >= 64 { ids.insert(memories[2].id) }
        else if memory >= 32 { ids.insert(memories[1].id) }
        else if memory >= 16 { ids.insert(memories[0].id) }
        return ids
    }

    private static func short(_ preset: Profile) -> String {
        preset.name.replacingOccurrences(of: " chip", with: "").replacingOccurrences(of: " memory", with: "")
    }

    private static func preset(_ number: Int, _ name: String, _ about: String, _ values: Values = [:]) -> Profile {
        let id = UUID(uuidString: String(format: "5EB3AC00-0000-4000-8000-%012d", number))!
        return Profile(id: id, name: name, about: about, values: values, builtIn: true)
    }
}
