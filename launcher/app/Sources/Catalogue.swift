// SPDX-License-Identifier: GPL-3.0-or-later
// Every setting a player can use: what it is called, what one sees, which values it takes and what they change.
//
// `standard` is what the installed build really gets: tools/macos/zver-r7.sh of the package, then the defaults of
// forjavi-play.sh, play-main-mac.sh and victory.sh. The accepted values were read in the code that takes each switch.
// `tried` names only values that ran in the game in our own tests.
//
// Left out on purpose:
// - VICTORY_METAL_TEX_MIP_DROP: with streaming on the graphics chip it reaches about 2 % of the textures, the start screens' art.
// - VICTORY_ALPHA_LIGHT: an experimental adjustment, available in All switches.
// - rtDynamicShadows, rtLODLightShadows, treeTessellationEnabled: the layer skips the shadow rays and draws no tessellation.
// - fsrSharpen, fsrQuality: the layer's own upscaler answers in the place of FidelityFX.
// - lodScale, smallCullThreshold, vehicleLodBias in settings.xml: the layer's switches win over them.

import Foundation

/// R7 builds supporting the overlay enable it by default starting in v0.1.7.
/// Use the feature recorded in the manifest-covered provenance. Early local builds may share the tag.
enum ModMenu: Equatable {
    case enabled, disabled, custom, unavailable

    static let id = "controls.modMenu"
    static let name = "VICTORY_MOD_MENU"
    static let requirement = "Choose R7 v0.1.7 or later with the Mod Menu."

    static func available(in build: Build?) -> Bool { build?.supportsModMenu == true }

    static func matches(_ change: Change) -> Bool {
        switch change {
        case .env(let key, _), .unset(let key): key == name
        case .xml: false
        }
    }

    /// A custom line may have a value outside the two choices offered by Controls.
    static func state(for change: Change) -> ModMenu {
        switch change {
        case .env(_, "1"): .enabled
        case .env(_, "0"), .unset: .disabled
        default: .custom
        }
    }
}

enum Catalogue {
    static let all: [Setting] = (display + frames + graphics + effects + light + controls + sound + performance + stability + start).map {
        var setting = $0
        setting.tried.formUnion(started[setting.id] ?? [])
        return setting
    }
    static let byID = Dictionary(uniqueKeysWithValues: all.map { ($0.id, $0) })

    /// The values of the presets that reached the game's world in a real start on 23 December 2026 and ran without an error.
    private static let started: [String: Set<String>] = [
        "graphics.lod": ["0.80", "1.30"], "graphics.small": ["2.00", "0.25"], "graphics.vehicles": ["0.00", "0.50"], "graphics.grass": ["0.4", "1.0"],
        "graphics.smokeshadow": ["0"], "graphics.water": ["0"], "graphics.mirror": ["256x128", "1024x512"], "graphics.corners": ["1", "4"],
        "graphics.marks": ["2"], "graphics.angle": ["8"], "effects.flares": ["1", "3"], "effects.blur": ["0"], "effects.focus": ["0"],
        "effects.vignette": ["0"], "effects.edges": ["0"], "effects.aim": ["0"], "effects.haze": ["0"], "display.fps": ["0"],
    ]

    /// The choices that fit the other values: a picture size only if the chosen output takes it.
    static func options(_ setting: Setting, _ all: Values) -> [Option] {
        guard case .choice(let options) = setting.kind else { return [] }
        guard setting.id == renderID else { return options }
        let fitting = Set(sizes(for: value(outputID, all)))
        return options.filter { fitting.contains($0.value) }
    }

    /// A setting's value among these, its standard one if it has none.
    static func value(_ id: String, _ all: Values) -> String { all[id] ?? byID[id]?.standard ?? "" }

    /// The value as the launcher keeps it, or nil if the setting does not take it. A number is written with the decimals
    /// of the slider's step, so that 0.5 and 0.50 are the same value.
    static func clean(_ setting: Setting, _ value: String) -> String? {
        switch setting.kind {
        case .toggle: return value == "0" || value == "1" ? value : nil
        case .choice(let options): return options.contains { $0.value == value } ? value : nil
        case .slider(let range, _, _):
            guard let number = Double(value), number.isFinite, range.contains(number) else { return nil }
            return text(number, setting)
        }
    }

    /// A slider's number as the text of a value.
    static func text(_ number: Double, _ setting: Setting) -> String {
        guard case .slider(_, let step, _) = setting.kind else { return String(number) }
        let decimals = step >= 1 ? 0 : step >= 0.1 ? 1 : 2
        let text = String(format: "%.\(decimals)f", locale: Locale(identifier: "en_US_POSIX"), number)
        return Double(text) == 0 && text.hasPrefix("-") ? String(text.dropFirst()) : text
    }

    /// Resolve the same first blocker for the setting row, the review and the launch options.
    static func blocker(_ setting: Setting, _ all: Values) -> (parent: Setting, values: Set<String>)? {
        for case let needs? in [setting.needs, setting.alsoNeeds] {
            guard let other = byID[needs.id] else { continue }
            if !needs.values.contains(value(other.id, all)) { return (other, needs.values) }
            if let blocked = blocker(other, all) { return blocked }
        }
        return nil
    }

    static func acts(_ setting: Setting, _ all: Values) -> Bool {
        blocker(setting, all) == nil
    }

    // MARK: Picture sizes

    static let outputID = "display.output"
    static let renderID = "display.render"
    static let standardOutput = "1920x1080"
    static let standardRender = "1280x720"

    /// The game's own display modes; it takes no other output size. Two more are left out: at 2560x1440 the game stopped itself while
    /// loading, because its fixed memory for pictures of the output size was full (23 December 2026), and 3840x2160 is larger still.
    static let outputs = ["1280x720", "1664x936", "1920x1080"]

    /// 16:9 with both sides divisible by 4: at an odd width dotted lines stood in window glass.
    /// None above the standard size: as a Series S the game keeps a fixed 1,277 MiB for its picture buffers, and at 1600x900 that was
    /// full and the game stopped itself while loading (two of two starts on 23 December 2026). 1408x792 and 1536x864 were not tried.
    static let renderSizes = ["640x360", "768x432", "832x468", "896x504", "960x540", "1024x576", "1152x648", "1280x720"]

    static func sides(_ size: String) -> (width: Int, height: Int) {
        let parts = size.split(separator: "x").compactMap { Int($0) }
        return parts.count == 2 ? (parts[0], parts[1]) : (0, 0)
    }

    /// Picture sizes for an output: half of it to all of it. The layer would take up to twice the output, but Apple's
    /// upscaler refuses a picture larger than its output (asked on this M1 Max), and nothing would sharpen it then.
    static func sizes(for output: String) -> [String] {
        let whole = sides(output)
        return renderSizes.filter { let part = sides($0); return part.width * 2 >= whole.width && part.width <= whole.width }
    }

    /// The picture size itself if the output takes it, else the nearest one it takes.
    static func fitted(_ size: String, to output: String) -> String {
        let fitting = sizes(for: output)
        if fitting.contains(size) { return size }
        return fitting.min { abs(sides($0).width - sides(size).width) < abs(sides($1).width - sides(size).width) } ?? standardRender
    }

    /// The grid the game sorts its lamps and fog into: a cell for 32x32 pixels, rounded up.
    static func grid(_ size: String) -> String {
        let (width, height) = sides(size)
        return "\((width + 31) / 32)x\((height + 31) / 32)"
    }

    /// Without a size the game draws two thirds of its output: 1280x720 only at 1920x1080. So the
    /// size and its grid are always said, unless both sizes are the standard ones.
    private static func picture(_ all: Values) -> [Change] {
        let output = value(outputID, all), size = fitted(value(renderID, all), to: output)
        if output == standardOutput && size == standardRender { return [] }
        return [.env("VICTORY_RENDER_SIZE", size), .env("VICTORY_METAL_CONSERVATIVE_GRID", grid(size))]
    }

    // MARK: What a value changes

    private typealias Emit = (String, Values) -> [Change]

    private static func env(_ name: String) -> Emit { { value, _ in [.env(name, value)] } }

    /// A key of settings.xml that is on or off.
    private static func xmlFlag(_ key: String) -> Emit { { value, _ in [.xml(key, value == "1" ? "true" : "false")] } }
    private static func xmlWhole(_ key: String) -> Emit { { value, _ in [.xml(key, value)] } }
    /// A key with a fraction: the game writes six decimals.
    private static func xmlNumber(_ key: String) -> Emit { { value, _ in [.xml(key, six(value))] } }
    private static func six(_ value: String) -> String {
        String(format: "%.6f", locale: Locale(identifier: "en_US_POSIX"), Double(value) ?? 0)
    }

    private static let translates = "Changing this rebuilds shaders and makes the next launch take longer."
    /// For the game's own settings: we know their names, not yet what they do here.
    private static let own = "In-game option. Its effect on this Mac hasn’t been measured."

    // The preview matches these opt-ins against Compose's final changes.
    private static let qhd = (id: "display.qhd", request: Change.env("VICTORY_METAL_UPSCALE_QHD", "1"))
    private static let contact = (id: "graphics.contactRays", request: Change.env("VICTORY_METAL_CONTACT_RAYS", "1"))

    static func visualRequest(for setting: Setting) -> Change? {
        switch setting.id {
        case qhd.id: qhd.request
        case contact.id: contact.request
        default: nil
        }
    }

    // MARK: Display

    private static let display: [Setting] = [
        Setting(
            id: outputID, page: .display, group: "Resolution and scaling", title: "Output resolution",
            help: "Sets the game’s picture and interface size before scaling to the window. Larger game buffers can exceed the memory budget.",
            kind: .choice([
                Option(value: "1280x720", label: "1280 × 720"),
                Option(value: "1664x936", label: "1664 × 936"),
                Option(value: "1920x1080", label: "1920 × 1080", note: "Tested output size."),
            ]),
            standard: standardOutput,
            emit: { value, all in
                var with = all
                with[outputID] = value
                return [.env("VICTORY_OUTPUT", value), .env("VICTORY_UI_SIZE", value)] + picture(with)
            }),
        Setting(
            id: renderID, page: .display, group: "Resolution and scaling", title: "Render resolution",
            help: "Sets the 3D picture size before upscaling. Lower resolutions trade sharpness for higher FPS. The memory limit is 1280 × 720.",
            kind: .choice(renderSizes.map { size in
                let notes = [
                    "960x540": "Lowest rendering cost and softest picture.",
                    "1024x576": "Used by the More frames profile.",
                    "1152x648": "19% fewer pixels than Standard.",
                    "1280x720": "Standard render size.",
                ]
                return Option(value: size, label: size.replacingOccurrences(of: "x", with: " × "), note: notes[size] ?? "")
            }),
            standard: standardRender, tried: ["1152x648", "1024x576", "960x540"],
            emit: { value, all in
                var with = all
                with[renderID] = value
                return picture(with)
            }),
        Setting(
            id: qhd.id, page: .display, group: "Resolution and scaling", title: "1440p and higher upscaling",
            help: "Request experimental scaling of the 1080p scene before the HUD. The fitted picture must be at least 2560 × 1440. Pixel Art bypasses this filter. The game keeps its 1080p buffers.",
            kind: .toggle, standard: "0", needs: ("display.output", ["1920x1080"]), alsoNeeds: ("display.smooth", ["1"]),
            emit: { _, _ in [qhd.request] }),
        Setting(
            id: "display.upscaler", page: .display, group: "Resolution and scaling", title: "Upscaler",
            help: "Choose how the game scales the rendered scene to the output size.",
            kind: .choice([
                Option(value: "metalfx", label: "Apple MetalFX"),
                Option(value: "own", label: "The game's own", note: "No generated frames with it."),
            ]),
            standard: "metalfx", needs: ("graphics.console", ["series-s"]),
            emit: { _, _ in [.unset("VICTORY_METAL_UPSCALER")] }),
        Setting(
            id: "display.sharpen", page: .display, group: "Resolution and scaling", title: "Sharpening",
            help: "Increase edge contrast after upscaling. High values can make edges look harsh.",
            kind: .slider(0...1, step: 0.05, unit: ""), standard: "0.60", needs: ("display.upscaler", ["metalfx"]),
            emit: env("VICTORY_METAL_UPSCALER_SHARPEN")),
        Setting(
            id: "display.fullscreen", page: .display, group: "Window and screen", title: "Full screen",
            help: "Turn off to launch in a window. Press Control-Command-F to exit full screen during play.",
            kind: .toggle, standard: "1", emit: env("VICTORY_METAL_FULLSCREEN")),
        Setting(
            id: "display.window", page: .display, group: "Window and screen", title: "Window size",
            help: "Choose the maximum starting size in Mac points. You can resize the window while playing.",
            kind: .choice([
                Option(value: "fit", label: "As large as the desktop allows"),
                Option(value: "960x540", label: "960 × 540"),
                Option(value: "1280x720", label: "1280 × 720"),
                Option(value: "1600x900", label: "1600 × 900"),
            ]),
            standard: "fit", needs: ("display.fullscreen", ["0"]), emit: env("VICTORY_WINDOW_MAX")),
        Setting(
            id: "display.second", page: .display, group: "Window and screen", title: "Use second display",
            help: "Open the game on a secondary display. If you have several, you can’t choose which one.",
            kind: .toggle, standard: "0", emit: env("VICTORY_WINDOW_SECONDARY")),
        Setting(
            id: "display.shape", page: .display, group: "Window and screen", title: "Maintain aspect ratio",
            help: "Keep the 16:9 picture with black bars on taller screens. Turn off to stretch it to fill the display.",
            kind: .toggle, standard: "1",
            emit: { _, _ in [.env("VICTORY_METAL_PRESENT_ASPECT", "stretch")] }),
        Setting(
            id: "display.retina", page: .display, group: "Window and screen", title: "Use Retina resolution",
            help: "Scale directly to the display’s native pixels to preserve fine detail.",
            kind: .toggle, standard: "1", emit: env("VICTORY_METAL_RETINA")),
        Setting(
            id: "display.smooth", page: .display, group: "Window and screen", title: "Smooth scaling",
            help: "Soften blocky pixels when the image is enlarged.",
            kind: .toggle, standard: "1", emit: env("VICTORY_METAL_PRESENT_SHARP")),
        Setting(
            id: "display.sync", page: .display, group: "Window and screen", title: "Vertical sync",
            help: "Wait for the display before presenting a full frame. Turning this off can cause screen tearing.",
            kind: .toggle, standard: "1", emit: env("VICTORY_METAL_DISPLAY_SYNC")),
        Setting(
            id: "display.fps", page: .display, group: "Overlay", title: "Show FPS counter",
            help: "Display the frame rate in the corner of the screen.",
            kind: .toggle, standard: "1", emit: env("VICTORY_METAL_FPS_OVERLAY")),
    ]

    // MARK: Generated frames

    private static let generator: (id: String, values: Set<String>) = ("frames.mode", ["mvfg"])

    private static let frames: [Setting] = [
        Setting(
            id: "frames.mode", page: .frames, group: "Motion", title: "Frame generation",
            help: "2× adds an intermediate frame for smoother motion. Controls still update at the real frame rate.",
            kind: .choice([
                Option(value: "mvfg", label: "2×"),
                Option(value: "metalfx", label: "MetalFX", note: "Looked worse and took longer in our comparison outside the game."),
                Option(value: "1", label: "Frame blend", note: "Whatever moves is seen twice."),
                Option(value: "0", label: "Off", note: "Real frames only: half as many pictures, nothing made up."),
            ]),
            standard: "mvfg", needs: ("display.upscaler", ["metalfx"]), emit: env("VICTORY_FRAMEGEN")),
        Setting(
            id: "frames.rhythm", page: .frames, group: "Motion", title: "Frame pacing",
            help: "Even spacing smooths motion. Shorter delays make controls feel more responsive.",
            kind: .choice([
                Option(value: "seen", label: "Even", note: "Shown about 13 ms later than with the shortest delay."),
                Option(value: "even", label: "Nearly even"),
                Option(value: "0.80", label: "Shortest delay", note: "The rhythm of the build before this one, less even."),
            ]),
            standard: "seen", tried: ["even", "0.80"], needs: ("frames.mode", ["mvfg", "metalfx"]), emit: env("VICTORY_FRAMEGEN_PACE")),
        Setting(
            id: "frames.fill", page: .frames, group: "Artifact reduction", title: "Fill motion gaps",
            help: "Reduce dark streaks and duplicate edges as nearby trees and poles pass the camera.",
            kind: .toggle, standard: "1", needs: generator, emit: env("VICTORY_FRAMEGEN_FILL")),
        Setting(
            id: "frames.edges", page: .frames, group: "Artifact reduction", title: "Clean up moving edges",
            help: "Reduce checkerboard patterns behind moving objects.",
            kind: .toggle, standard: "1", needs: ("frames.fill", ["1"]), emit: env("VICTORY_FRAMEGEN_EDGES")),
        Setting(
            id: "frames.camera", page: .frames, group: "Artifact reduction", title: "Track camera turns",
            help: "Reduce tearing at the edges of the screen during turns.",
            kind: .toggle, standard: "1", needs: ("frames.fill", ["1"]), emit: env("VICTORY_FRAMEGEN_CAMERA")),
        Setting(
            id: "frames.plane", page: .frames, group: "Artifact reduction", title: "Separate map and text",
            help: "Keep the map and text separate from the scene to avoid visual noise during turns.",
            kind: .toggle, standard: "1", needs: generator, emit: env("VICTORY_FRAMEGEN_PLANE")),
        Setting(
            id: "frames.light", page: .frames, group: "Artifact reduction", title: "Car shadow repair",
            help: "Reduce tearing under the car while driving.",
            kind: .toggle, standard: "1", note: "Requires “Track camera turns” and “Separate map and text”.",
            needs: ("frames.camera", ["1"]), alsoNeeds: ("frames.plane", ["1"]),
            emit: env("VICTORY_FRAMEGEN_LIGHT")),
        Setting(
            id: "frames.rim", page: .frames, group: "Artifact reduction", title: "Bottom edge shadows",
            help: "Reduce smearing along the lower edge of the picture.",
            kind: .toggle, standard: "1", needs: ("frames.fill", ["1"]), emit: env("VICTORY_FRAMEGEN_RIM")),
    ]

    // MARK: Graphics

    private static let graphics: [Setting] = [
        Setting(
            id: "graphics.lod", page: .graphics, group: "Level of detail", title: "Draw distance",
            help: "How far away buildings, trees and cars keep full detail. The console uses 1.00×. Higher values increase GPU load.",
            kind: .slider(0.25...1.5, step: 0.01, unit: "×"), standard: "1.12", note: "At 1.30 we saw no difference in an earlier build.",
            emit: env("VICTORY_LOD_SCALE")),
        Setting(
            id: "graphics.small", page: .graphics, group: "Level of detail", title: "Small object distance",
            help: "How far away signs, bins and other small objects remain visible.",
            kind: .choice([
                Option(value: "0.25", label: "Longest"),
                Option(value: "0.50", label: "Longer"),
                Option(value: "1.00", label: "As on the console"),
                Option(value: "2.00", label: "Shorter"),
                Option(value: "3.50", label: "Shortest", note: "The least work; things appear close to you."),
            ]),
            standard: "0.50", emit: env("VICTORY_SMALL_CULL")),
        Setting(
            id: "graphics.vehicles", page: .graphics, group: "Level of detail", title: "Vehicle detail distance",
            help: "Higher values keep cars detailed at greater distances. The console uses 0.",
            kind: .slider(-0.5...2, step: 0.05, unit: ""), standard: "0.35",
            emit: { value, _ in [.env("VICTORY_VEHICLE_LOD_BIAS", Double(value) == 0 ? "0" : value)] }),
        Setting(
            id: "graphics.speed", page: .graphics, group: "Level of detail", title: "Textures at high speed",
            help: "Above about 100 km/h the console shows coarser textures. This build does not.",
            kind: .choice([
                Option(value: "1", label: "Full detail"),
                Option(value: "2", label: "Full detail ahead of you only"),
                Option(value: "0", label: "As on the console"),
            ]),
            standard: "1", emit: env("VICTORY_SPEED_DETAIL_PATCH")),
        Setting(
            id: "graphics.fade", page: .graphics, group: "Level of detail", title: "Detail transitions",
            help: "Blend between detail levels as you approach trees and buildings.",
            kind: .toggle, standard: "1", emit: env("VICTORY_LOD_MASK_ALL")),
        Setting(
            id: "graphics.grass", page: .graphics, group: "Level of detail", title: "Grass distance",
            help: "Drawing less distant grass reduces GPU load.",
            kind: .choice([
                Option(value: "0.4", label: "Near you only"),
                Option(value: "0.6", label: "Less"),
                Option(value: "0.8", label: "As on the console"),
                Option(value: "1.0", label: "More"),
                Option(value: "1.2", label: "Most"),
            ]),
            standard: "0.8", note: own, emit: xmlNumber("grassLod")),
        Setting(
            id: "graphics.cars", page: .graphics, group: "Level of detail", title: "High-detail vehicles",
            help: "Limit how many cars can use the most detailed model at once.",
            kind: .choice([
                Option(value: "0", label: "As on the console"), Option(value: "2", label: "2"), Option(value: "4", label: "4"), Option(value: "8", label: "8"),
            ]),
            standard: "0", note: own, emit: xmlWhole("vehicleHDCount")),

        Setting(
            id: "graphics.bias", page: .graphics, group: "Textures", title: "Texture sharpness",
            help: "Sharper textures show more detail and can shimmer when you move.",
            kind: .choice([
                Option(value: "0", label: "Softest"), Option(value: "-0.5", label: "Softer"), Option(value: "-1", label: "A little softer"),
                Option(value: "-1.5", label: "As on the console"), Option(value: "-2", label: "Sharper"),
            ]),
            standard: "-1.5", note: own, emit: xmlNumber("manualMipBias")),
        Setting(
            id: "graphics.angle", page: .graphics, group: "Textures", title: "Anisotropic filtering",
            help: "Keep roads and walls sharp when viewed at a shallow angle.",
            kind: .choice([
                Option(value: "0", label: "As on the console"), Option(value: "4", label: "4×"), Option(value: "8", label: "8×"), Option(value: "16", label: "16×"),
            ]),
            standard: "0", note: own, emit: xmlWhole("anisotropicFiltering")),
        Setting(
            id: "graphics.texture", page: .graphics, group: "Textures", title: "Texture detail by distance",
            help: "Coarser textures in the distance may save memory at the cost of detail. Memory presets leave this choice alone.",
            kind: .choice([
                Option(value: "0.5", label: "Finest"), Option(value: "0.75", label: "Finer"), Option(value: "1", label: "As on the console"),
                Option(value: "1.5", label: "Coarser"), Option(value: "2", label: "Coarsest"),
            ]),
            standard: "1", note: own, emit: xmlNumber("texLodScale_Global")),
        Setting(
            id: "graphics.upgrades", page: .graphics, group: "Textures", title: "Texture streaming rate",
            help: "Replace more textures per frame for faster loading. A high rate can increase frame times.",
            kind: .choice([
                Option(value: "3", label: "Slower"), Option(value: "5", label: "As on the console"), Option(value: "10", label: "Faster"), Option(value: "20", label: "Fastest"),
            ]),
            standard: "5", note: "The game's own setting. With “Faster” we saw no difference in an earlier build.", emit: xmlWhole("maxTexUpgradesPerFrame")),

        Setting(
            id: "graphics.sunshadow", page: .graphics, group: "Shadows", title: "Fine shadows from the sun",
            help: "Small shadows close to things that stand in the sun.",
            kind: .choice([Option(value: "0", label: "As on the console"), Option(value: "0.5", label: "Finer"), Option(value: "1", label: "Finest")]),
            standard: "0", note: own, emit: xmlNumber("directionalScreenSpaceShadowQuality")),
        Setting(
            id: "graphics.farshadow", page: .graphics, group: "Shadows", title: "Shadows of far hills and buildings",
            help: "How finely large, distant shadows are drawn.",
            kind: .choice([Option(value: "0", label: "As on the console"), Option(value: "0.5", label: "Finer"), Option(value: "1", label: "Finest")]),
            standard: "0", note: own, emit: xmlNumber("worldHeightShadowQuality")),
        Setting(
            id: "graphics.longshadow", page: .graphics, group: "Shadows", title: "Long shadows at a low sun",
            help: "Morning and evening shadows reach farther.",
            kind: .toggle, standard: "0", note: own, emit: xmlFlag("shadowLongShadows")),
        Setting(
            id: "graphics.glassshadow", page: .graphics, group: "Shadows", title: "Coloured shadows behind glass",
            help: "Tinted glass colours the shadow it throws.",
            kind: .toggle, standard: "0", note: own, emit: xmlFlag("shadowAlphaTintedShadows")),
        Setting(
            id: "graphics.smokeshadow", page: .graphics, group: "Shadows", title: "Shadows of smoke and dust",
            help: "Off: smoke and dust throw no shadow, which is less work.",
            kind: .toggle, standard: "1", note: own, emit: xmlFlag("shadowParticleShadows")),
        Setting(
            id: contact.id, page: .graphics, group: "Shadows", title: "Ray-traced contact shading",
            help: "Request experimental contact shading on visible surfaces only. It needs Metal ray tracing and fresh depth data. Use Series S and set Light from walls and ground to Worked out from the picture.",
            kind: .toggle, standard: "0", needs: ("graphics.console", ["series-s"]), alsoNeeds: standIn,
            emit: { _, _ in [contact.request] }),
        Setting(
            id: "graphics.corners", page: .graphics, group: "Shadows", title: "Darker corners and creases",
            help: "How finely the shade in corners is worked out.",
            kind: .choice([Option(value: "1", label: "Coarser"), Option(value: "2", label: "As on the console"), Option(value: "4", label: "Finer")]),
            standard: "2", note: own, emit: xmlWhole("ssroSampleCount")),

        Setting(
            id: "graphics.water", page: .graphics, group: "Water, fog and marks", title: "Water reflections",
            help: "Reflect the scene in water. Turn off to show only sky and simplified shapes.",
            kind: .toggle, standard: "1", note: own, emit: xmlFlag("waterReflectionSSR")),
        Setting(
            id: "graphics.mirror", page: .graphics, group: "Water, fog and marks", title: "Water reflection resolution",
            help: "Larger reflections look sharper and take more work to draw.",
            kind: .choice([
                Option(value: "256x128", label: "256 × 128"), Option(value: "512x256", label: "512 × 256", note: "As on the console."),
                Option(value: "1024x512", label: "1024 × 512"), Option(value: "2048x1024", label: "2048 × 1024"),
            ]),
            standard: "512x256", note: own,
            emit: { value, _ in
                let (width, height) = sides(value)
                return [.xml("waterReflectionResX", "\(width)"), .xml("waterReflectionResY", "\(height)")]
            }),
        Setting(
            id: "graphics.fog", page: .graphics, group: "Water, fog and marks", title: "Finer fog and light beams",
            help: "Works fog out at a higher resolution, which is more work.",
            kind: .toggle, standard: "0", note: own, emit: xmlFlag("volumetricsRaymarchResolutionUnclamped")),
        Setting(
            id: "graphics.marks", page: .graphics, group: "Water, fog and marks", title: "Prints and marks painted on",
            help: "How finely details painted onto people and things are drawn.",
            kind: .choice([Option(value: "0", label: "Finer"), Option(value: "1", label: "As on the console"), Option(value: "2", label: "Coarser")]),
            standard: "1", note: own, emit: xmlWhole("decorationResolutionShift")),
        Setting(
            id: "graphics.damage", page: .graphics, group: "Water, fog and marks", title: "Dents and damage",
            help: "Off: cars and things keep their undamaged shape.",
            kind: .toggle, standard: "1", note: own, emit: xmlFlag("damageModelsEnabled")),
        Setting(
            id: "graphics.map", page: .graphics, group: "Water, fog and marks", title: "Smoother lines on the map",
            help: "Smooths the edges of roads on the map.",
            kind: .toggle, standard: "0", note: own, emit: xmlFlag("mapMSAA")),

        Setting(
            id: "graphics.console", page: .graphics, group: "Console", title: "Console model",
            help: "Series X uses more memory and renders more detail. It uses the game’s own upscaler and disables MetalFX and frame generation.",
            kind: .choice([
                Option(value: "series-s", label: "Xbox Series S"),
                Option(value: "series-x", label: "Xbox Series X", note: "Expect far fewer frames a second."),
            ]),
            standard: "series-s", note: "The game may write new graphics settings of its own for the other console.", emit: env("VICTORY_CONSOLE")),
    ]

    // MARK: Effects

    private static let effects: [Setting] = [
        Setting(
            id: "effects.blur", page: .effects, group: "Movement", title: "Motion blur",
            help: "Fast things and fast turns are blurred.",
            kind: .toggle, standard: "1", note: own, emit: xmlFlag("motionBlur")),
        Setting(
            id: "effects.blurstrength", page: .effects, group: "Movement", title: "Motion blur strength",
            help: "The console uses 1.0×.",
            kind: .slider(0.1...2, step: 0.1, unit: "×"), standard: "1.0", note: own, needs: ("effects.blur", ["1"]), emit: xmlNumber("motionBlurScale")),
        Setting(
            id: "effects.focus", page: .effects, group: "Camera", title: "Depth of field",
            help: "Blur the background during cutscenes and while aiming.",
            kind: .toggle, standard: "1", note: translates, emit: env("VICTORY_POSTFX_DOF")),
        Setting(
            id: "effects.letterbox", page: .effects, group: "Camera", title: "Reduce blur along cutscene bars",
            help: "Try this if the black bars blur the edges of the picture. It can cause glare in indoor scenes.",
            kind: .toggle, standard: "0", emit: { _, _ in [.env("VICTORY_NO_DEPTH_WRITE", "edc1cad8ffb79bc9")] }),
        Setting(
            id: "effects.vignette", page: .effects, group: "Camera", title: "Vignette",
            help: "Darken the corners of the picture.",
            kind: .toggle, standard: "1", note: translates, emit: env("VICTORY_POSTFX_VIGNETTE")),
        Setting(
            id: "effects.edges", page: .effects, group: "Camera", title: "Dark upper and lower edge",
            help: "At night the picture gets much darker towards its top and bottom.",
            kind: .toggle, standard: "1", note: translates, emit: env("VICTORY_POSTFX_DARK_EDGES")),
        Setting(
            id: "effects.aim", page: .effects, group: "Camera", title: "Darker edges while aiming or going fast",
            help: "Off: the picture keeps its brightness when you aim or drive fast.",
            kind: .toggle, standard: "1", emit: env("VICTORY_POSTFX_AIM_VIGNETTE")),
        Setting(
            id: "effects.haze", page: .effects, group: "Air and lens", title: "Heat haze",
            help: "Hot air shimmers over roads and exhausts.",
            kind: .toggle, standard: "1", note: translates, emit: env("VICTORY_POSTFX_HEAT_HAZE")),
        Setting(
            id: "effects.flares", page: .effects, group: "Air and lens", title: "Lens flares",
            help: "How finely flares around bright lamps and the sun are drawn.",
            kind: .choice([Option(value: "1", label: "Finer"), Option(value: "2", label: "As on the console"), Option(value: "3", label: "Coarser")]),
            standard: "2", note: own, emit: xmlWhole("lensFlaresScreenResDivExponent")),
        Setting(
            id: "effects.sharpen", page: .effects, group: "Air and lens", title: "The game's own sharpening",
            help: "Comes on top of the sharpening on the page Display.",
            kind: .choice([
                Option(value: "0", label: "Off"), Option(value: "0.5", label: "Weaker"), Option(value: "1", label: "As on the console"), Option(value: "1.5", label: "Stronger"),
            ]),
            standard: "1", note: own,
            emit: { value, _ in value == "0" ? [.xml("sharpenEnabled", "false")] : [.xml("sharpenIntensity", six(value))] }),
    ]

    // MARK: Light

    /// The light this build puts in the place of the console's traced one.
    private static let standIn: (id: String, values: Set<String>) = ("light.source", ["estimate"])

    private static let light: [Setting] = [
        Setting(
            id: "light.brightness", page: .light, group: "Picture", title: "Brightness",
            help: "The same brightness as in the game's own menu. Leave it alone to keep what you chose there.",
            kind: .choice([Option(value: "keep", label: "As set in the game")] + ["10", "15", "20", "25", "30", "35"].map {
                Option(value: $0, label: $0, note: $0 == "25" ? "What the game was set to in our tests." : "")
            }),
            standard: "keep", emit: xmlWhole("gamma")),
        Setting(
            id: "light.eyes", page: .light, group: "Picture", title: "Real-time exposure",
            help: "Adjust brightness quickly after a cut or when leaving a tunnel.",
            kind: .toggle, standard: "1", emit: env("VICTORY_EXPOSURE_REALTIME")),
        Setting(
            id: "light.source", page: .light, group: "Light in the shade", title: "Light from walls and ground",
            help: "Estimate indirect light from the scene. Turning this off also disables ray-traced contact shading.",
            kind: .choice([
                Option(value: "estimate", label: "Worked out from the picture"),
                Option(value: "0", label: "None", note: "Expect very dark rooms and shade, and fewer frames a second."),
            ]),
            standard: "estimate", emit: env("VICTORY_AMBIENT")),
        Setting(
            id: "light.shade", page: .light, group: "Light in the shade", title: "Least light in the shade",
            help: "Lifts rooms, alleys and the dark side of buildings. 0: none, 1: no shade is darker than an even light.",
            kind: .slider(0...1, step: 0.05, unit: ""), standard: "0.30", needs: standIn, emit: env("VICTORY_AMBIENT_FLOOR")),
        Setting(
            id: "light.night", page: .light, group: "Light in the shade", title: "Light at night",
            help: "How dark it gets where no lamp reaches. Higher is brighter.",
            kind: .slider(0...0.2, step: 0.01, unit: ""), standard: "0.05", needs: standIn,
            emit: { value, _ in [.env("VICTORY_AMBIENT_SKY", "0.36,\(value),0.4")] }),
        Setting(
            id: "light.reflections", page: .light, group: "Light in the shade", title: "Least light in reflections",
            help: "Keeps glass and paint from going black where nothing can be mirrored.",
            kind: .slider(0...0.5, step: 0.05, unit: ""), standard: "0.15", needs: standIn, emit: env("VICTORY_AMBIENT_REFLECT_FLOOR")),
        Setting(
            id: "light.tone", page: .light, group: "Light in the shade", title: "Tone of the shade",
            help: "The colour of the light in the shade.",
            kind: .choice([
                Option(value: "1,0.94,0.84", label: "Warmer"),
                Option(value: "1,0.98,0.94", label: "Slightly warm"),
                Option(value: "1,1,1", label: "Neutral"),
                Option(value: "0.92,0.97,1", label: "Cooler"),
            ]),
            standard: "1,0.98,0.94", needs: standIn, emit: env("VICTORY_AMBIENT_TINT")),
    ]

    // MARK: Controls

    private static let dualSense: (id: String, values: Set<String>) = ("controls.playstation", ["1"])

    private static let controls: [Setting] = [
        Setting(
            id: ModMenu.id, page: .controls, group: "In-game overlay", title: "Victory-SebMac Mod Menu",
            help: "With the game frontmost, press F7 or Fn+F7 to open the overlay. Command+Shift+M also works if Wine forwards it. The game does not pause.",
            kind: .toggle, standard: "1",
            note: "Use the arrow keys to move and change values. Enter advances, R resets, and Esc or F7 closes the menu.",
            emit: env(ModMenu.name)),
        Setting(
            id: "controls.rumble", page: .controls, group: "Controller", title: "Rumble",
            help: "The controller vibrates. It is off because a vibration that gets stuck can stop the controller from answering: switch it off again if that happens.",
            kind: .toggle, standard: "0", note: "For Xbox controllers. PlayStation controllers have their own switch below.", emit: env("VICTORY_PAD_RUMBLE")),
        Setting(
            id: "controls.deadzone", page: .controls, group: "Controller", title: "Stick dead zone",
            help: "How far a stick moves before the game notices. Raise it if the camera drifts by itself, lower it for finer steering.",
            kind: .slider(0...0.6, step: 0.01, unit: ""), standard: "0.15", emit: env("VICTORY_STICK_DEADZONE")),
        Setting(
            id: "controls.rearm", page: .controls, group: "Controller", title: "Reconnect unresponsive controllers",
            help: "If the controller goes silent while a stick or trigger is held, the build starts reading it again.",
            kind: .toggle, standard: "1", emit: env("VICTORY_PAD_REARM")),
        Setting(
            id: "controls.release", page: .controls, group: "Controller", title: "Release stuck inputs",
            help: "If nothing new comes from the controller for this long, the game sees it released. A trigger you really hold still that long is released too.",
            kind: .choice([
                Option(value: "0", label: "Never"), Option(value: "5", label: "After 5 seconds"), Option(value: "10", label: "After 10 seconds"),
                Option(value: "20", label: "After 20 seconds"), Option(value: "30", label: "After 30 seconds"),
            ]),
            standard: "0", needs: ("controls.rearm", ["1"]), emit: env("VICTORY_PAD_STALE_REST")),
        Setting(
            id: "controls.onepad", page: .controls, group: "Controller", title: "Keyboard and controllers as one",
            help: "The game sees one controller that is always there. Helps if it says “controller disconnected” when you switch yours on.",
            kind: .toggle, standard: "0", emit: env("VICTORY_ONE_PAD")),

        Setting(
            id: "controls.mouse", page: .controls, group: "Mouse and keyboard", title: "Mouse",
            help: "The mouse moves the camera, its buttons aim and shoot, and the wheel changes weapons while you aim.",
            kind: .toggle, standard: "1", emit: env("VICTORY_MOUSE")),
        Setting(
            id: "controls.mousespeed", page: .controls, group: "Mouse and keyboard", title: "Mouse sensitivity",
            help: "Increase mouse speed to turn the camera faster.",
            kind: .slider(0.2...4, step: 0.1, unit: "×"), standard: "1.0", needs: ("controls.mouse", ["1"]), emit: env("VICTORY_MOUSE_SENS")),
        Setting(
            id: "controls.taps", page: .controls, group: "Mouse and keyboard", title: "Catch short presses",
            help: "A quick press between two frames still counts, on a controller too.",
            kind: .toggle, standard: "1", emit: env("VICTORY_INPUT_LATCH")),
        Setting(
            id: "controls.refocus", page: .controls, group: "Mouse and keyboard", title: "Ignore keys held while you switch back",
            help: "Keys that are down when you return to the game wait until you let go of them.",
            kind: .toggle, standard: "1", emit: env("VICTORY_INPUT_REFOCUS")),
        Setting(
            id: "controls.hidepointer", page: .controls, group: "Mouse and keyboard", title: "Hide the mouse pointer",
            help: "No arrow in the middle of the picture while you play. With a controller connected, the game also leaves the mouse alone.",
            kind: .toggle, standard: "1", emit: env("VICTORY_HIDE_CURSOR")),

        Setting(
            id: "controls.playstation", page: .controls, group: "PlayStation controller", title: "Play with a DualSense or DualShock 4",
            help: "Enable DualSense and DualShock 4 input. Xbox controllers still work.",
            kind: .toggle, standard: "0", note: "A DualSense was read on this Mac outside the game, but never used in it.", emit: env("VICTORY_DUALSENSE")),
        Setting(
            id: "controls.psrumble", page: .controls, group: "PlayStation controller", title: "Rumble on the PlayStation controller",
            help: "The controller vibrates, shared between its two motors as on a PlayStation 5.",
            kind: .toggle, standard: "0", needs: dualSense, emit: env("VICTORY_DS_RUMBLE")),
        Setting(
            id: "controls.triggers", page: .controls, group: "PlayStation controller", title: "Trigger resistance and light bar",
            help: "The triggers push back and the light bar changes colour with the game.",
            kind: .toggle, standard: "0", note: "DualSense only.", needs: dualSense, emit: env("VICTORY_DS_TRIGGERS")),
        Setting(
            id: "controls.haptics", page: .controls, group: "PlayStation controller", title: "Controller haptics",
            help: "Plays the PlayStation 5 version's vibration sounds in the controller.",
            kind: .toggle, standard: "0", note: "DualSense on a USB cable only.", needs: dualSense, emit: env("VICTORY_DS_HAPTICS")),
        Setting(
            id: "controls.hapticsgain", page: .controls, group: "PlayStation controller", title: "Haptic strength",
            help: "Higher is stronger.",
            kind: .slider(-12...20, step: 1, unit: "dB"), standard: "8", needs: ("controls.haptics", ["1"]), emit: env("VICTORY_DS_HAPTICS_GAIN_DB")),
        Setting(
            id: "controls.prompts", page: .controls, group: "PlayStation controller", title: "Button prompts",
            help: "Which buttons the game shows in its hints.",
            kind: .choice([
                Option(value: "xbox", label: "Xbox"),
                Option(value: "auto", label: "PlayStation while one is connected", note: "Requires DualSense or DualShock 4 input to be enabled."),
                Option(value: "playstation", label: "Always PlayStation"),
            ]),
            standard: "xbox", emit: env("VICTORY_PROMPTS")),
    ]

    // MARK: Sound

    private static let sound: [Setting] = [
        Setting(
            id: "sound.mute", page: .sound, group: "Sound", title: "Mute game audio",
            help: "Turn off all in-game sound.",
            kind: .toggle, standard: "0", emit: env("VICTORY_SILENT_AUDIO")),
        Setting(
            id: "sound.speakers", page: .sound, group: "Sound", title: "Echo, phone calls and TVs",
            help: "Turn off to mute phone calls and TVs and remove room echoes.",
            kind: .toggle, standard: "1", emit: env("VICTORY_DSP_CONVOLVE")),
        Setting(
            id: "sound.speakervolume", page: .sound, group: "Sound", title: "Volume of echo, phone calls and TVs",
            help: "Adjust these sounds relative to the rest of the game audio.",
            kind: .slider(0.5...4, step: 0.1, unit: "×"), standard: "2.0", needs: ("sound.speakers", ["1"]), emit: env("VICTORY_DSP_GAIN")),
        Setting(
            id: "sound.updates", page: .sound, group: "Sound", title: "Update sounds less often",
            help: "May reduce CPU use. Sounds can lag behind movement.",
            kind: .toggle, standard: "0", note: own, emit: xmlFlag("lowFrequencySoundUpdate")),
    ]

    // MARK: Performance

    private static let performance: [Setting] = [
        Setting(
            id: "performance.limit", page: .performance, group: "Frame rate", title: "Real FPS limit",
            help: "30 uses the game’s own setting. 60 requests a higher limit before frame generation. The game may keep its own limit, and demanding scenes can still run slower.",
            kind: .choice([Option(value: "30", label: "30", note: "Use the game’s setting."), Option(value: "60", label: "60")]),
            standard: "30", note: own,
            emit: { value, _ in [.xml("frameRateLimit", value), .xml("desiredFPS", value), .xml("vSync", "1")] }),
        Setting(
            id: "performance.clock", page: .performance, group: "Frame rate", title: "When the frame rate falls below 15",
            help: "The game's clock slows down below 15 frames a second. It can keep real time instead, in longer steps the game was not made for.",
            kind: .choice([
                Option(value: "0", label: "Slow down, as on the console"),
                Option(value: "0.1", label: "Keep real time down to 10"),
                Option(value: "0.2", label: "Keep real time down to 5"),
            ]),
            standard: "0", emit: env("VICTORY_TIME_STEP_MAX")),
        Setting(
            id: "performance.wait", page: .performance, group: "Rendering", title: "Wait for things seen for the first time",
            help: "How long a frame waits until something new can be drawn. Longer: fewer things missing for a moment, but longer hitches.",
            kind: .choice([
                Option(value: "0", label: "Not at all"), Option(value: "25", label: "25 ms"), Option(value: "50", label: "50 ms"),
                Option(value: "100", label: "100 ms"), Option(value: "250", label: "250 ms"), Option(value: "500", label: "500 ms"),
            ]),
            standard: "50", emit: env("VICTORY_PIPELINE_WAIT_MS")),
        Setting(
            id: "performance.checks", page: .performance, group: "Rendering", title: "Fast path for shadows and smoke",
            help: "Leaves out safety checks while shadows, smoke and marks are drawn, which saved about 2.5 ms a frame in our tests. Turn it off if one of them looks broken.",
            kind: .toggle, standard: "1", emit: { _, _ in [.unset("VICTORY_METAL_NOBOUNDS"), .unset("VICTORY_METAL_NOBOUNDS_ALL")] }),
        Setting(
            id: "performance.textures", page: .performance, group: "Memory", title: "Texture cache",
            help: "A smaller cache leaves less room for previously seen textures. They may take longer to sharpen when you turn back.",
            kind: .choice([
                Option(value: "512", label: "512 MB"), Option(value: "1024", label: "1 GB"), Option(value: "2048", label: "2 GB"),
                Option(value: "4096", label: "4 GB"), Option(value: "8192", label: "8 GB"),
            ]),
            standard: "4096", emit: env("VICTORY_KEPT_MIPS_MB")),
        Setting(
            id: "performance.files", page: .performance, group: "Memory", title: "File cache",
            help: "Keeps unpacked files in memory. A smaller cache can mean unpacking the same file again.",
            kind: .choice([
                Option(value: "0", label: "None"), Option(value: "256", label: "256 MB"), Option(value: "512", label: "512 MB"),
                Option(value: "1024", label: "1 GB"), Option(value: "2048", label: "2 GB"),
            ]),
            standard: "512", emit: env("VICTORY_DSTORAGE_INFLATE_CACHE")),
        Setting(
            id: "performance.shaders", page: .performance, group: "Memory", title: "Keep shader code on disk",
            help: "Reads the code of a shader from the disk when it is needed, instead of holding all of it in memory.",
            kind: .toggle, standard: "0", emit: env("VICTORY_SPILL_SHADERS")),
        Setting(
            id: "performance.compact", page: .performance, group: "Memory", title: "Compact graphics buffers",
            help: "Reduces geometry buffering and releases unused graphics memory sooner. The GPU may do less work in parallel.",
            kind: .toggle, standard: "0",
            emit: { _, _ in [.env("VICTORY_METAL_MESH_PULL_AHEAD", "0"), .env("VICTORY_METAL_KEEP_HEAPS", "0,0,0")] }),
        Setting(
            id: "performance.graphics", page: .performance, group: "Memory", title: "Graphics memory budget",
            help: "Automatic uses the Mac’s memory size. Above the budget, Metal releases empty heaps sooner. Active graphics data and total memory use can still exceed it.",
            kind: .choice([
                Option(value: "0", label: "Automatic"), Option(value: "12", label: "12 GB"), Option(value: "16", label: "16 GB"), Option(value: "24", label: "24 GB"),
            ]),
            standard: "0", emit: env("VICTORY_METAL_BUDGET_GB")),
        Setting(
            id: "performance.first", page: .performance, group: "Task priority", title: "Inside the game",
            help: "Which work gets the processor first when there is too much of it.",
            kind: .choice([
                Option(value: "record_fixed", label: "Drawing at fixed priority", note: "Requires v0.1.6 or later."),
                Option(value: "record_high", label: "Drawing at high priority"),
                Option(value: "ds", label: "Loading the world"),
                Option(value: "title_ds", label: "Loading and the game's own work"),
                Option(value: "title", label: "The game's own work"),
                Option(value: "off", label: "No order"),
            ]),
            standard: "record_fixed", tried: ["record_high", "ds"], emit: env("VICTORY_THREAD_PRIORITY")),
        Setting(
            id: "performance.picture", page: .performance, group: "Task priority", title: "GPU submission priority",
            help: "Choose how the processor prioritizes sending work to the graphics chip.",
            kind: .choice([
                Option(value: "0", label: "Like the rest"), Option(value: "1", label: "First"), Option(value: "2", label: "First, with textures", note: "On another Mac, loading into the world got worse with it."),
            ]),
            standard: "1", emit: env("VICTORY_METAL_HIGH_PRIORITY")),
        Setting(
            id: "performance.apps", page: .performance, group: "Task priority", title: "Game priority",
            help: "Asks macOS to put the game before other apps.",
            kind: .choice([
                Option(value: "0", label: "As usual"), Option(value: "1", label: "Before other apps"), Option(value: "app", label: "Before other apps, as the front app"),
            ]),
            standard: "0", emit: env("VICTORY_QOS")),
        Setting(
            id: "performance.parallel", page: .performance, group: "Task priority", title: "Async compute",
            help: "Allow the game to run some graphics tasks in parallel.",
            kind: .toggle, standard: "1", note: own, emit: xmlFlag("asyncComputeEnabled")),
    ]

    // MARK: Stability

    private static let stability: [Setting] = [
        Setting(
            id: "stability.record", page: .stability, group: "If the game crashes", title: "Keep a crash record",
            help: "After a crash, a file shows what the game last loaded and drew, so that the cause can be found. It holds pieces of the game's memory and stays on this Mac.",
            kind: .toggle, standard: "0", note: "Uses about 35 MB of memory. Leave this off unless you need to investigate a crash.", emit: env("VICTORY_CRASH_TRAIL")),
        Setting(
            id: "stability.load", page: .stability, group: "If the game crashes", title: "Log CPU usage",
            help: "Once a minute, a file beside the log says which apps kept the Mac busy.",
            kind: .toggle, standard: "0", emit: env("VICTORY_CPU_LOAD")),
        Setting(
            id: "stability.palms", page: .stability, group: "Loading and recovery", title: "Wait for every part while loading",
            help: "Off: loading can leave gaps that stay until the next start, for example palms without some of their leaves.",
            kind: .toggle, standard: "1", emit: env("VICTORY_DISPATCH_WAIT")),
        Setting(
            id: "stability.patience", page: .stability, group: "Loading and recovery", title: "Wait through freezes",
            help: "The game normally exits after a frame stalls for about 30 seconds. Turn this on to keep waiting.",
            kind: .toggle, standard: "0", emit: env("VICTORY_NO_HANG_WATCHDOG")),
        Setting(
            id: "stability.lists", page: .stability, group: "Loading and recovery", title: "Go on when one of the game's lists is full",
            help: "The game normally stops there. On: it goes on without the thing that no longer fits.",
            kind: .toggle, standard: "0", emit: { _, _ in [.env("VICTORY_STEP_OVER", "pool")] }),
    ]

    // MARK: Start

    private static let start: [Setting] = [
        Setting(
            id: "start.menus", page: .start, group: "Startup", title: "Advance startup screens",
            help: "Automatically press Enter at the chosen interval until the world loads.",
            kind: .choice([
                Option(value: "2", label: "Every 2 seconds"), Option(value: "3", label: "Every 3 seconds"),
                Option(value: "5", label: "Every 5 seconds"), Option(value: "off", label: "Manual"),
            ]),
            standard: "3",
            // Empty, not taken away: a later script would otherwise set presses at fixed times.
            emit: { value, _ in [.env("VICTORY_KEYS", value == "off" ? "" : "menu:Enter:\(value)")] }),
        Setting(
            id: "start.skipintro", page: .start, group: "Startup", title: "Skip the studio intro",
            help: "Goes straight to the loading screen. Off plays the 15-second film first.",
            kind: .toggle, standard: "1", emit: env("VICTORY_SKIP_INTRO")),
    ]
}
