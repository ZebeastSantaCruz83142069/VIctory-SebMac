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

    /// For the graphics chip: how much it has to draw. Nothing here is about memory.
    static let chips: [Profile] = [
        preset(
            7, "Pro chip",
            "Less work for the graphics chip: renders at 1024 × 576 with less distant detail, simpler shadows and reflections.",
            [
                "display.render": "1024x576", "graphics.lod": "0.80", "graphics.small": "2.00", "graphics.vehicles": "0.00", "graphics.grass": "0.4",
                "graphics.smokeshadow": "0", "graphics.mirror": "256x128", "graphics.corners": "1", "graphics.marks": "2", "effects.flares": "3",
            ]),
        preset(
            8, "Max chip",
            "The full 1280 × 720 picture and its detail. Leaves out shadows of smoke and draws water reflections smaller.",
            ["graphics.smokeshadow": "0", "graphics.mirror": "256x128"]),
    ]

    /// For the Mac's memory: how much the game may keep for later. None of these changes the picture.
    static let memories: [Profile] = [
        preset(
            9, "16 GB memory",
            "Keeps as little as possible for later. The game still takes about 15 GB: close other apps before you play.",
            ["performance.textures": "512", "performance.files": "0", "performance.shaders": "1", "performance.compact": "1"]),
        preset(
            10, "32 GB memory",
            "Smaller caches, so that macOS and other apps keep room beside the game.",
            ["performance.textures": "2048", "performance.files": "256"]),
        preset(
            11, "64 GB memory",
            "Larger caches: places you return to load from memory instead of the disk.",
            ["performance.textures": "8192", "performance.files": "2048"]),
    ]

    /// One for the chip and one for the memory, used together.
    static let pairs: [Profile] = chips.enumerated().flatMap { c, chip in
        memories.enumerated().map { m, memory in
            preset(
                101 + c * 10 + m, "\(short(chip)) · \(short(memory))", "\(chip.name) and \(memory.name).",
                chip.values.merging(memory.values) { chip, _ in chip })
        }
    }
    /// All that have an identity of their own: a pair is found again after an update too.
    static let every = all + pairs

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
        let gone = parts(preset.id), now = parts(current.id)
        return together(gone.chip == nil ? now.chip : nil, gone.memory == nil ? now.memory : nil) ?? looks[0]
    }

    private static func together(_ chip: Profile?, _ memory: Profile?) -> Profile? {
        guard let chip, let memory else { return chip ?? memory }
        guard let c = chips.firstIndex(of: chip), let m = memories.firstIndex(of: memory) else { return nil }
        return pairs[c * memories.count + m]
    }

    /// Which of them fit a Mac with so much memory (GB) and this chip, as macOS names it. A Mac without “Max” or “Ultra” in
    /// its chip's name has at most the graphics cores of a Pro. 24 GB counts as 16, and 48 as 64: see the README.
    static func fitting(memory: Int, chip: String) -> Set<UUID> {
        let size = memory < 28 ? 0 : memory < 48 ? 1 : 2
        let strong = chip.contains("Max") || chip.contains("Ultra")
        return [memories[size].id, chips[strong ? 1 : 0].id]
    }

    private static func short(_ preset: Profile) -> String {
        preset.name.replacingOccurrences(of: " chip", with: "").replacingOccurrences(of: " memory", with: "")
    }

    private static func preset(_ number: Int, _ name: String, _ about: String, _ values: Values = [:]) -> Profile {
        let id = UUID(uuidString: String(format: "5EB3AC00-0000-4000-8000-%012d", number))!
        return Profile(id: id, name: name, about: about, values: values, builtIn: true)
    }
}
