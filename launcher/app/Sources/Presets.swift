// SPDX-License-Identifier: GPL-3.0-or-later
// Profiles that come with the launcher. Their ids never change, so that a chosen one is found again after an update.

import Foundation

enum Presets {
    static let all: [Profile] = [
        preset(
            1, "Standard",
            "Tested defaults. Around 18 real FPS at the test location, with frame generation on."),
        preset(
            2, "More frames",
            "Renders at 1024 × 576 for a softer picture. Tested in the game at about 20 real FPS.",
            ["display.render": "1024x576"]),
        preset(
            3, "Most frames",
            "Uses 960 × 540 with fewer details and reflections. Tested in the game. Combined gain unmeasured.",
            [
                "display.render": "960x540", "graphics.lod": "0.80", "graphics.small": "2.00", "graphics.vehicles": "0.00", "graphics.grass": "0.4",
                "graphics.smokeshadow": "0", "graphics.water": "0", "graphics.mirror": "256x128", "graphics.corners": "1", "graphics.marks": "2",
                "effects.blur": "0", "effects.flares": "3",
            ]),
        preset(
            4, "Best picture",
            "Adds detail to distant objects, grass and reflections. Tested in the game. FPS may drop.",
            [
                "graphics.lod": "1.30", "graphics.small": "0.25", "graphics.vehicles": "0.50", "graphics.grass": "1.0",
                "graphics.angle": "8", "graphics.mirror": "1024x512", "graphics.corners": "4", "effects.flares": "1",
            ]),
        preset(
            5, "Clean picture",
            "Removes blur, dark edges, heat haze and the FPS counter. Tested in the game. First launch takes longer.",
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

    private static func preset(_ number: Int, _ name: String, _ about: String, _ values: Values = [:]) -> Profile {
        let id = UUID(uuidString: String(format: "5EB3AC00-0000-4000-8000-%012d", number))!
        return Profile(id: id, name: name, about: about, values: values, builtIn: true)
    }
}
