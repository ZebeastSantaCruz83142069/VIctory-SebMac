// SPDX-License-Identifier: GPL-3.0-or-later
// What the pages say: values, states and differences in plain words, and the search over all settings.

import Foundation
import Observation

/// What the pages share beyond the app's own state.
@MainActor @Observable
final class LookState {
    static let shared = LookState()
    /// A setting to scroll to and to show for a moment.
    var target: String?
    /// When the player opens a finished session while another one is running.
    var sessionID: String?
    /// The search field has the keyboard: Return then belongs to it, not to the play button.
    var searching = false
    /// What the sidebar did not find, for the search on the page "All switches".
    var switchSearch: String?

    func show(_ setting: Setting, in app: AppModel) {
        target = setting.id
        app.page = setting.page
    }
}

enum LookWords {
    static let modMenuOptions = "In-game changes last only for this session. Adjust camera speed, inverted look, sprint, jump repeat, stick swap, steering, throttle limit, color filters, lens, zoom, crosshair, guides and FPS."

    static func modMenuTip(_ state: ModMenu) -> String {
        switch state {
        case .enabled: "In-game Mod Menu · Press F7 or Fn+F7 with the game frontmost"
        case .disabled: "In-game Mod Menu · Off for the next launch"
        case .custom: "In-game Mod Menu · Custom value in All switches"
        case .unavailable: "In-game Mod Menu · Requires R7 v0.1.7 or later"
        }
    }

    static let missingBuild = "Follow the setup guide to build the R7 runtime in ~/Skydive/\(Builds.installedName)-\(Builds.releases[0]), then refresh Builds."

    static let mac = hardware(chip: ThisMac.chip, memory: ThisMac.memory)

    static func hardware(chip: String, memory: Int) -> String {
        let name = chip.trimmingCharacters(in: .whitespacesAndNewlines)
        let capacity = memory > 0 ? "\(memory) GB of memory" : "Memory unknown"
        return "\(name.isEmpty ? "Chip unknown" : name) · \(capacity)"
    }

    static func memoryHelp(_ memory: Int) -> String {
        if memory <= 0 { return "Memory size is unknown, so there’s no memory suggestion." }
        if memory < 16 { return "This Mac has less memory than any preset targets. The game may run out of memory." }
        if memory < 32 { return "The 16 GB preset is experimental. macOS and other apps also need memory." }
        return "Suggestions use installed memory. They don’t guarantee the game will run."
    }

    /// A value as the player reads it.
    static func label(_ setting: Setting, _ value: String, _ all: Values) -> String {
        switch setting.kind {
        case .toggle: value == "1" ? "On" : "Off"
        case .choice(let own):
            whole((Catalogue.options(setting, all) + own).first { $0.value == value }?.label ?? value)
        case .slider(_, _, let unit): LookNumber.text(value, unit)
        }
    }

    /// Keeps a size such as 1920 × 1080 on one line.
    static func whole(_ text: String) -> String { text.replacingOccurrences(of: " × ", with: "\u{00A0}×\u{00A0}") }

    /// The value a start will use: a picture that the output size does not take is replaced by the nearest one.
    static func used(_ setting: Setting, _ all: Values) -> String {
        let value = all[setting.id] ?? setting.standard
        return setting.id == Catalogue.renderID ? Catalogue.fitted(value, to: Catalogue.value(Catalogue.outputID, all)) : value
    }

    static func blocking(_ setting: Setting, _ all: Values) -> Setting? {
        Catalogue.blocker(setting, all)?.parent
    }

    static func idle(_ setting: Setting, _ all: Values) -> String? {
        guard let needs = Catalogue.blocker(setting, all) else { return nil }
        let other = needs.parent
        if case .toggle = other.kind {
            return needs.values.contains("1") ? "Works only while “\(other.title)” is on." : "Works only while “\(other.title)” is off."
        }
        // In the order of the choices; a long list says less than what is in the way now.
        let fitting = Catalogue.options(other, all).filter { needs.values.contains($0.value) }.map(\.label)
        if fitting.isEmpty || fitting.count > 3 { return "No effect while “\(other.title)” is \(label(other, all[other.id] ?? other.standard, all))." }
        return "Works only while “\(other.title)” is \(fitting.formatted(.list(type: .or).locale(Locale(identifier: "en_US")))) ."
            .replacingOccurrences(of: " .", with: ".")
    }

    static func count(_ n: Int) -> String {
        switch n {
        case 0: "Tested settings"
        case 1: "1 setting changed"
        default: "\(n) settings changed"
        }
    }

    static func headline(_ state: Runner.State) -> String {
        switch state {
        case .idle: "Ready to play"
        case .starting: "Launching"
        case .preparing(.shaders, _, _): "Preparing shaders"
        case .preparing(.pipelines, _, _): "Building shaders for this Mac"
        case .running: "Game running"
        case .stopping: "Closing the game"
        case .failed: "Launch failed"
        case .elsewhere: "A game is already running"
        }
    }

    static func detail(_ state: Runner.State, _ idle: String) -> String {
        switch state {
        case .idle: idle
        case .starting(let what): what
        case .preparing(.shaders, _, _): "Translating shaders can take several minutes. If you skip this step, play may stutter while the remaining shaders load."
        case .preparing(.pipelines, _, _): "Metal is building pipelines for this Mac. If you skip, the next start will resume preparation."
        case .running(let since): "Since \(clock(since))."
        case .stopping: "This takes a few seconds."
        case .failed(let why): why
        case .elsewhere: "Close the other game before launching another session."
        }
    }

    /// What the card "Updates" says: a heading, and a line below it.
    static func update(_ state: Updates.State) -> (title: String, detail: String) {
        let own = "VIctory-SebMac \(Updates.installed)"
        return switch state {
        case .idle: (own, "Check GitHub for a newer release.")
        case .checking: (own, "Asking GitHub…")
        case .current: ("You’re up to date", "There is no release after \(Updates.installed).")
        case .available(let release):
            ("\(release.tag) is available", release.download == nil
                ? "The release page opens in your browser. Your saves and current build stay as they are."
                : "The download opens in your browser. Your saves and current build stay as they are.")
        case .failed(let problem): ("Couldn’t check for updates", why(problem))
        }
    }

    private static func why(_ problem: Updates.Problem) -> String {
        switch problem {
        case .offline: "GitHub didn’t answer. Check your connection and try again."
        case .busy: "GitHub is limiting requests from this network. Try again in an hour."
        case .missing: "The project’s releases weren’t found on GitHub."
        case .unreadable: "GitHub’s answer couldn’t be read. Try again later."
        }
    }

    /// "3 January 2027 · 9.2 MB"
    static func facts(_ release: Release) -> String {
        [release.published.map { $0.formatted(date: .long, time: .omitted) }, release.bytes.map { $0.formatted(.byteCount(style: .file)) }]
            .compactMap { $0 }.joined(separator: "  ·  ")
    }

    static func clock(_ date: Date) -> String { date.formatted(date: .omitted, time: .shortened) }

    static func length(_ seconds: TimeInterval) -> String {
        let minutes = Int((seconds / 60).rounded())
        if minutes < 1 { return "Under 1 min" }
        return minutes < 60 ? "\(minutes) min" : "\(minutes / 60) h \(minutes % 60) min"
    }

    static func size(_ bytes: Int64) -> String {
        let gib = Double(bytes) / 1_073_741_824
        return (gib < 10 ? String(format: "%.1f", gib) : String(format: "%.0f", gib)) + " GiB"
    }

    /// What a page of settings is about, in one line.
    static func about(_ page: Page) -> String {
        switch page {
        case .display: "Adjust resolution, upscaling and window placement."
        case .frames: "Add frames between rendered ones for smoother motion."
        case .graphics: "Balance draw distance, textures and shadows against frame rate."
        case .effects: "Adjust camera effects, motion blur and lens flares."
        case .light: "Tune brightness, exposure and indirect light."
        case .controls: "Set up the in-game Mod Menu, mouse, keyboard and controller."
        case .sound: "Adjust game audio, environmental sounds and audio updates."
        case .performance: "Manage frame limits, memory use and processing priority."
        case .stability: "Troubleshoot crashes, freezes and missing scenery."
        case .start: "Choose the game folder and what happens when you press Play."
        default: ""
        }
    }
}

enum LookSearch {
    /// Common shortcuts and names used by earlier versions of the launcher.
    private static let keywords = [
        Catalogue.outputID: "output size 1080p", Catalogue.renderID: "render size 720p",
        "display.sync": "vsync v-sync", "display.fullscreen": "fullscreen",
        "display.fps": "frame rate overlay", "frames.mode": "generated frames framegen frame gen 2x 2× interpolation mvfg",
        "frames.rhythm": "rhythm latency stutter pacing", "controls.deadzone": "deadzone",
        ModMenu.id: "mods modmenu hotkey shortcut \(ModMenu.name) \(LookWords.modMenuOptions)",
        "graphics.lod": "detail distance LOD", "effects.focus": "blurred background DOF",
        "effects.vignette": "dark corners", "performance.limit": "highest frame rate cap fps limit",
        "sound.mute": "play without sound",
    ]

    /// Settings that hold every word of the text. Hits in the title come first; the catalogue's order otherwise.
    static func find(_ text: String, _ settings: [Setting]) -> [Setting] {
        let words = text.split(whereSeparator: \.isWhitespace).map(String.init)
        guard !words.isEmpty else { return [] }
        func holds(_ place: String) -> Bool { words.allSatisfy { place.localizedStandardContains($0) } }
        // A short exact name wins over longer matches even if listed later.
        let exact = words.joined(separator: " ")
        var title = settings.filter { holds($0.title) }
        if let match = title.firstIndex(where: { $0.title.caseInsensitiveCompare(exact) == .orderedSame }), match != 0 {
            let item = title.remove(at: match)
            title.insert(item, at: 0)
        }
        let named = Set(title.map(\.id))
        return title + settings.filter { !named.contains($0.id) && holds("\($0.title) \($0.help) \($0.note) \($0.group) \($0.page.title) \(keywords[$0.id] ?? "")") }
    }
}
