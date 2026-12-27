// SPDX-License-Identifier: GPL-3.0-or-later
// The look and the words of the pages: contrast, search, sliders, sentences.

import AppKit
import SwiftUI

private func luminance(_ colour: Color) -> Double {
    let c = NSColor(colour).usingColorSpace(.sRGB)!
    func linear(_ v: CGFloat) -> Double { let v = Double(v); return v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
    return 0.2126 * linear(c.redComponent) + 0.7152 * linear(c.greenComponent) + 0.0722 * linear(c.blueComponent)
}

private func contrast(_ a: Color, _ b: Color) -> Double {
    let (x, y) = (luminance(a), luminance(b))
    return (max(x, y) + 0.05) / (min(x, y) + 0.05)
}

@MainActor func pageChecks(_ t: Checks) async throws {
    // Text needs 4.5 to 1, the parts of a control 3 to 1 (WCAG 2.2, 1.4.3 and 1.4.11).
    let grounds = [("ground", Theme.ground), ("panel", Theme.panel), ("raised", Theme.raised), ("sidebar", Theme.sidebar)]
    for (place, back) in grounds {
        for (name, ink) in [("text", Theme.text), ("dim", Theme.dim), ("faint", Theme.faint)] {
            t.expect(contrast(ink, back) >= 4.5, "\(name) on \(place): \(contrast(ink, back))")
        }
        for (name, ink) in [("accent", Theme.accent), ("good", Theme.good), ("warn", Theme.warn), ("bad", Theme.bad), ("selection", Theme.selection), ("edge", Theme.edge)] {
            t.expect(contrast(ink, back) >= 3, "\(name) on \(place): \(contrast(ink, back))")
        }
    }
    t.expect(contrast(Theme.ground, Theme.text) >= 7, "primary action contrast")
    t.expect(contrast(Theme.ground, Theme.accent) >= 4.5, "words on a changed control")
    t.expect(contrast(Theme.ground, Theme.selection) >= 4.5, "words on a chosen segment")

    let order = Page.library + Page.settings + Page.tools
    t.equal(Set(order), Set(Page.allCases), "all pages in the sidebar")
    t.equal(order.count, Set(order).count, "no duplicate pages")
    t.equal(ProjectLink.github.url.absoluteString, "https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac", "the repository link")
    t.equal(ProjectLink.coffee.url.absoluteString, "https://buymeacoffee.com/sebastianletamendi", "the verified creator page")
    t.equal(Builds.title(manifest: "4e4afd688304", among: []), "v1.00 · Visual", "identify the benchmark build by its manifest")
    for link in ProjectLink.allCases { t.expect(NSImage(systemSymbolName: link.symbol, accessibilityDescription: nil) != nil, "the sign of \(link.title) exists") }
    t.expect(Theme.motion(true) == nil, "reduce motion disables custom animations")
    if let illustration = Causeway.illustration {
        t.expect(illustration.isValid, "the optional illustration decodes")
    }
    // The words stand in the darkest part. They have to be readable there on any picture, a white one too.
    let shading = Causeway.shading
    t.expect(shading.first?.at == 0 && zip(shading, shading.dropFirst()).allSatisfy { $0.at < $1.at && $0.strength > $1.strength }, "the shade only gets lighter to the right")
    t.expect(shading.last.map { $0.at <= 0.7 && $0.strength == 0 } == true, "the right part of the picture has its own colours")
    for stop in shading where stop.at <= 0.46 {
        // Mixed as the window mixes them: the sRGB values themselves, not the light they stand for.
        let shade = NSColor(Causeway.shade).usingColorSpace(.sRGB)!
        func mix(_ part: CGFloat) -> Double { Double(part) * stop.strength + 1 - stop.strength }
        let back = Color(.sRGB, red: mix(shade.redComponent), green: mix(shade.greenComponent), blue: mix(shade.blueComponent))
        for (name, ink) in [("text", Theme.text), ("dim", Theme.dim), ("faint", Theme.faint), ("accent", Theme.accent)] {
            t.expect(contrast(ink, back) >= 4.5, "\(name) on the picture at \(stop.at): \(contrast(ink, back))")
        }
    }
    for side in [16, 32, 128, 512] {
        let mark = ImageRenderer(content: AppMark().frame(width: CGFloat(side), height: CGFloat(side)))
        t.equal(mark.cgImage?.width, side, "icon at \(side) points")
    }
    for (query, id) in [("render resolution", Catalogue.renderID), ("3D picture size", Catalogue.renderID),
                         ("2x", "frames.mode"), ("MVFG", "frames.mode"), ("fps\tlimit", "performance.limit"), ("VSync", "display.sync"), ("generated frames", "frames.mode"),
                         ("DOF", "effects.focus"), ("1080p", Catalogue.outputID), ("deadzone", "controls.deadzone")] {
        t.equal(LookSearch.find(query, Catalogue.all).first?.id, id, "find \(query)")
    }
    for query in ["mod menu", "Fn+F7", "Command+Shift+M", "in-game overlay", "stick swap", "throttle limit", "VICTORY_MOD_MENU"] {
        t.equal(LookSearch.find(query, Catalogue.all).first?.id, "controls.modMenu", "find the in-game overlay by \(query)")
    }
    if let menu = Catalogue.byID[ModMenu.id] {
        for words in ["frontmost", "F7 or Fn+F7", "if Wine forwards it", "does not pause"] {
            t.expect(menu.help.contains(words), "overlay help explains \(words)")
        }
        for words in ["arrow keys", "Enter advances", "R resets", "Esc or F7"] {
            t.expect(menu.note.contains(words), "overlay navigation includes \(words)")
        }
        t.expect(LookWords.modMenuOptions.contains("only for this session"), "live adjustments are temporary")
        t.expect(LookWords.modMenuTip(.enabled).contains("F7"), "Play advertises the enabled overlay")
        for state in [ModMenu.disabled, .custom, .unavailable] {
            t.expect(!LookWords.modMenuTip(state).contains("F7"), "Play avoids promising a shortcut for \(state)")
        }
    }
    if let mode = Catalogue.byID["frames.mode"] {
        t.equal(LookWords.label(mode, "mvfg", [:]), "2×", "state the configured 2x multiplier")
        t.equal(LookWords.label(mode, "0", [:]), "Off", "generation can still be disabled")
    }
    if let child = Catalogue.byID["frames.fill"] {
        t.equal(LookWords.blocking(child, [:])?.id, nil, "active settings have no blocking links")
        t.equal(LookWords.blocking(child, ["frames.mode": "0"])?.id, "frames.mode", "link to the immediate parent")
        t.equal(LookWords.blocking(child, ["display.upscaler": "own"])?.id, "display.upscaler", "link across pages")
    }
    if let repair = Catalogue.byID["frames.light"] {
        let model = AppModel()
        let checks: [(Values, String?)] = [
            ([:], nil),
            (["frames.camera": "0"], "frames.camera"),
            (["frames.plane": "0"], "frames.plane"),
            (["frames.plane": "0", "frames.camera": "0"], "frames.camera"),
            (["frames.plane": "0", "frames.mode": "0"], "frames.mode"),
            (["frames.fill": "0"], "frames.fill"),
            (["display.upscaler": "own"], "display.upscaler")
        ]
        for (values, blocker) in checks {
            model.profile.values = values
            t.equal(LookWords.blocking(repair, values)?.id, blocker, "car shadow repair links to its blocker")
            t.equal(LookWords.idle(repair, values) != nil, blocker != nil, "car shadow repair explains inactivity")
            t.equal(model.isIdle(repair), blocker != nil, "the review agrees with the control")
        }
        t.expect(LookWords.idle(repair, ["frames.plane": "0"])?.contains("Separate map and text") == true,
                 "the explanation names the inactive HUD setting")
    } else { t.expect(false, "the car shadow repair setting exists") }
    for page in Page.allCases {
        t.expect(NSImage(systemSymbolName: page.symbol, accessibilityDescription: nil) != nil, "the sign of \(page.rawValue) exists")
        t.expect(!page.title.isEmpty, "\(page.rawValue) has a title")
    }
    for page in Page.settings { t.expect(!LookWords.about(page).isEmpty, "\(page.rawValue) says what it is about") }

    // Sliders: the tested value need not lie on a step and can always be reached; written values are the setting's own.
    t.equal(LookNumber.snap(1.119, 0.05...1.5, 0.05, "1.12"), "1.12", "near the tested value")
    t.equal(LookNumber.snap(1.104, 0.05...1.5, 0.05, "1.12"), "1.10", "nearer to a step")
    t.equal(LookNumber.snap(0.5, 0.25...16, 0.25, "0.50"), "0.50", "the tested value keeps its spelling")
    t.equal(LookNumber.snap(99, 0...1, 0.05, "0.2"), "1.00", "not past the end")
    t.equal(LookNumber.snap(-3, 0...1, 0.05, "0.2"), "0.00", "not before the start")
    t.equal(LookNumber.snap(4097, 512...8192, 256, "4096"), "4096", "whole numbers stay whole")
    // By keys: a step away from the tested value must not fall back to it.
    t.expect(LookNumber.snap(1.12 + 0.05, 0.05...1.5, 0.05, "1.12", away: 1) != "1.12", "a key leaves the tested value")
    t.equal(LookNumber.text("0.50", "×"), "0.5×", "a sign stands close")
    t.equal(LookNumber.text("4096", "MB"), "4096 MB", "a word stands apart")
    t.equal(LookNumber.text("fit", ""), "fit", "no number")

    // Search, labels and reasons, on settings of their own.
    let on = Setting(id: "x.on", page: .frames, group: "G", title: "Generated frames", help: "Smoother movement.", kind: .toggle, standard: "1") { _, _ in [] }
    var pace = Setting(id: "x.pace", page: .frames, group: "G", title: "Rhythm", help: "How frames are spread.", kind: .choice([Option(value: "a", label: "Even"), Option(value: "b", label: "Quick")]), standard: "a") { _, _ in [] }
    pace.note = "Costs nothing."
    t.equal(LookSearch.find("frames", [pace, on]).map(\.id), ["x.on", "x.pace"], "titles come first")
    t.equal(LookSearch.find("  SPREAD frames ", [on, pace]).map(\.id), ["x.pace"], "every word, any case")
    t.equal(LookSearch.find("   ", [on, pace]).count, 0, "no words, no hits")
    t.equal(LookWords.label(on, "0", [:]), "Off", "a switch")
    t.equal(LookWords.label(pace, "b", [:]), "Quick", "a choice")
    t.equal(LookWords.label(pace, "old", [:]), "old", "a value no choice has")
    t.equal(LookWords.whole("at least 1920 × 1080."), "at least 1920\u{00A0}×\u{00A0}1080.", "a size stays on one line")
    if let size = Catalogue.byID[Catalogue.renderID] {
        t.equal(LookWords.used(size, [:]), size.standard, "the tested size")
        t.equal(LookWords.used(size, [size.id: "640x360"]), "960x540", "too small for the output: the nearest that fits")
    } else { t.expect(false, "there is a picture size") }
    for setting in Catalogue.all {
        t.expect(!LookWords.label(setting, setting.standard, [:]).isEmpty, "\(setting.id) shows its tested value")
        guard let needs = setting.needs, let other = Catalogue.byID[needs.id] else { continue }
        for value in ["0", "1"] + Catalogue.options(other, [:]).map(\.value) {
            let all = [other.id: value]
            // What it needs may itself need something that is off.
            t.equal(LookWords.idle(setting, all) == nil, needs.values.contains(value) && LookWords.idle(other, all) == nil, "\(setting.id) with \(other.id) = \(value)")
        }
    }
    let states: [Runner.State] = [.idle, .starting("Checking the build"), .preparing(.shaders, done: 0, total: 0), .preparing(.shaders, done: 13420, total: 26503), .preparing(.pipelines, done: 1200, total: 4100), .running(since: Date()), .stopping, .failed("No game."), .elsewhere]
    for state in states {
        t.expect(!LookWords.headline(state).isEmpty && !LookWords.detail(state, "All as tested.").isEmpty, "words for \(state)")
    }
    t.equal(LookWords.short(.preparing(.shaders, done: 0, total: 0)), "Preparing shaders", "no share before the first count")
    t.equal(LookWords.short(.preparing(.shaders, done: 13420, total: 26503)), "Preparing shaders, 50%", "the share in the bar")
    t.equal(LookWords.short(.preparing(.pipelines, done: 1025, total: 4100)), "Building shaders for this Mac, 25%", "the share of the second step")
    t.equal([LookWords.share(0, 26503), LookWords.share(26502, 26503), LookWords.share(26503, 26503)], ["0%", "99%", "100%"], "never all of them while one is left")
    // The common recovery messages should fit in five lines. Longer errors can grow vertically.
    for what in ["The game stopped while it was loading.", "The game closed with an error while it was loading (code 134).", "Rosetta reported an error while the game was loading."] {
        for text in [Runner.suspect(1), Runner.suspect(96), Runner.again] {
            let whole = "\(what) \(text)" as NSString
            let box = whole.boundingRect(with: NSSize(width: PlayPage.words, height: 1000), options: [.usesLineFragmentOrigin], attributes: [.font: NSFont.systemFont(ofSize: 15)])
            let line = ("X" as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 15)]).height
            t.expect(box.height <= 5 * line + 1, "five lines are enough: \(whole), \(box.height / line)")
        }
    }
    t.expect(Runner.suspect(2).contains(PlayControls.once), "the text names the button as it is labelled")
    t.equal(LookWords.length(20), "Under 1 min", "short")
    t.equal(LookWords.length(48 * 60), "48 min", "minutes")
    t.equal(LookWords.length(3720), "1 h 2 min", "hours")
    t.equal(LookWords.size(63 << 30), "63 GiB", "whole GiB")
    t.equal(LookWords.size(7_516_192_768), "7.0 GiB", "small GiB")
}
