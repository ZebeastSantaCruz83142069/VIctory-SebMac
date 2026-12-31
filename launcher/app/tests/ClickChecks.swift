// SPDX-License-Identifier: GPL-3.0-or-later
// The launcher's real content in a window that nobody sees: transparent and far off the screen. Buttons and switches are
// found as an assistive app finds them, by role and label, and pressed; then the checks look at what changed. So they also
// show that everything has a label. Menus and dialogs are not opened: those would come up on the screen.

import AppKit
import SwiftUI

@MainActor
final class Hand {
    let window: NSWindow
    private(set) var openedURLs: [URL] = []
    private let program = AXUIElementCreateApplication(getpid())

    init(width: CGFloat = 1180, height: CGFloat = 3200) {
        NSApplication.shared.setActivationPolicy(.accessory)
        window = NSWindow(contentRect: NSRect(x: -6000, y: -6000, width: width, height: height), styleMask: [.borderless], backing: .buffered, defer: false)
        let root = RootView().environment(AppModel.shared).frame(width: width, height: height).environment(\.colorScheme, .dark)
            .environment(\.openURL, OpenURLAction { [weak self] url in
                self?.openedURLs.append(url)
                return .handled
            })
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: root)
        window.alphaValue = 0
        // On every desktop: the accessibility interface lists only the windows of the one in front, and a swipe would empty it.
        window.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary]
        window.ignoresMouseEvents = true
        window.orderBack(nil)
    }

    func settle(_ milliseconds: Int = 90) async {
        try? await Task.sleep(for: .milliseconds(milliseconds))
        window.contentView?.layoutSubtreeIfNeeded()
    }

    struct Thing {
        let element: AXUIElement
        let role: String
        let label: String
        let value: String
        let enabled: Bool
        /// The labels of the groups around it.
        let groups: [String]
    }

    private func get(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }

    /// Everything an assistive app would find in the window, in reading order.
    func things() -> [Thing] {
        var found: [Thing] = []
        func walk(_ element: AXUIElement, _ groups: [String]) {
            // The parts of a scroll bar are the system's own and have no names.
            guard groups.count < 40, get(element, "AXRole") as? String != "AXScrollBar" else { return }
            let label = [get(element, "AXTitle"), get(element, "AXDescription")].compactMap { $0 as? String }.first { !$0.isEmpty } ?? ""
            found.append(Thing(
                element: element, role: get(element, "AXRole") as? String ?? "", label: label,
                value: get(element, "AXValue").map { "\($0)" } ?? "", enabled: get(element, "AXEnabled") as? Bool ?? true, groups: groups))
            for child in get(element, "AXChildren") as? [AXUIElement] ?? [] { walk(child, groups + [label]) }
        }
        if let own = (get(program, "AXWindows") as? [AXUIElement])?.first { walk(own, []) }
        return found
    }

    /// Send a key only to the off-screen test window.
    func key(_ keyCode: UInt16, _ text: String) async {
        let flags: NSEvent.ModifierFlags = keyCode >= 123 ? [.function, .numericPad] : []
        if let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags,
                                       timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                       context: nil, characters: text, charactersIgnoringModifiers: text,
                                       isARepeat: false, keyCode: keyCode) {
            window.sendEvent(event)
        }
        await settle(125)
    }

    func focusSearch() async {
        if let field = find("Search settings", "AXTextField") {
            AXUIElementSetAttributeValue(field.element, "AXFocused" as CFString, kCFBooleanTrue)
        }
        await settle(150)
    }

    /// On a short window, confirm a jump moves the content, not just the selection.
    func top(_ label: String) -> CGFloat? {
        guard let thing = find(label, "AXButton"), let position = get(thing.element, "AXPosition") else { return nil }
        var point = CGPoint.zero
        return AXValueGetValue(position as! AXValue, .cgPoint, &point) ? point.y : nil
    }

    /// The first enabled thing with this label, on request only inside a group with that label.
    func find(_ label: String, _ role: String? = nil, in group: String? = nil) -> Thing? {
        things().first { $0.label == label && $0.enabled && (role == nil || $0.role == role) && (group.map($0.groups.contains) ?? true) }
    }

    /// Presses it. False when there is none.
    @discardableResult func press(_ label: String, _ role: String? = nil, in group: String? = nil) async -> Bool {
        guard let thing = find(label, role, in: group) else { return false }
        let done = AXUIElementPerformAction(thing.element, "AXPress" as CFString) == .success
        await settle()
        return done
    }
}

@MainActor func clickChecks(_ t: Checks) async throws {
    let app = AppModel.shared
    app.profile = Profile(name: "Standard")
    app.page = .display
    let hand = Hand()
    // On a busy Mac the window is not known to the accessibility interface at once.
    for _ in 0..<150 where hand.find("Display", "AXButton") == nil { await hand.settle(100) }
    t.expect(hand.find("Display", "AXButton") != nil, "the window can be read within 15 s")
    if ProcessInfo.processInfo.environment["SHOW_THINGS"] != nil { hand.things().forEach { print("\($0.role) | \($0.label) | \($0.value) | \($0.enabled)") } }
    let controls = ["AXButton", "AXCheckBox", "AXRadioButton", "AXSlider", "AXTextField", "AXPopUpButton", "AXMenuButton", "AXDisclosureTriangle"]

    // Capture the real button actions without launching a browser or making network requests.
    let github = GitHub()
    app.updates.fetch = { try await github.fetch($0) }
    var expectedURLs: [URL] = []
    t.equal(hand.openedURLs, expectedURLs, "no site opens on launch")
    for link in ProjectLink.allCases {
        t.expect(hand.find(link.title, "AXButton") != nil, "enabled button for “\(link.title)”")
        t.expect(await hand.press(link.title, "AXButton"), "press “\(link.title)”")
        expectedURLs.append(link.url)
        t.equal(hand.openedURLs, expectedURLs, "one correct destination per press of “\(link.title)”")
    }
    for page in Page.allCases {
        t.expect(await hand.press(page.title, "AXButton"), "the sidebar has “\(page.title)”")
        t.equal(app.page, page, "pressing “\(page.title)” opens it")
        if page == .start {
            t.expect(hand.find("Choose BCPack file", "AXButton") != nil, "Launch options offers a local texture table file")
        }
        let things = hand.things()
        for thing in things where controls.contains(thing.role) {
            t.expect(!thing.label.isEmpty, "\(page.rawValue): a \(thing.role) without a label, value “\(thing.value)”")
        }
        // Every setting of the page is there with its title, and every switch turns over and back.
        for setting in Catalogue.all where setting.page == page {
            t.expect(things.contains { $0.label.contains(setting.title) || $0.value.contains(setting.title) }, "\(setting.id) is on its page")
            guard case .toggle = setting.kind, !app.isIdle(setting) else { continue }
            let before = app.value(setting)
            t.expect(await hand.press(setting.title, "AXCheckBox"), "\(setting.id) can be pressed")
            t.expect(app.value(setting) != before && app.isChanged(setting), "\(setting.id) turned over")
            t.expect(await hand.press(setting.title, "AXCheckBox"), "\(setting.id) can be pressed again")
            t.expect(!app.isChanged(setting), "\(setting.id) is back")
        }
        // Sliders: a step up or down changes the value, and the page's own way back resets it.
        for setting in Catalogue.all where setting.page == page {
            guard case .slider = setting.kind, !app.isIdle(setting) else { continue }
            guard let slider = hand.find(setting.title, "AXSlider") else { t.expect(false, "\(setting.id) is a slider"); continue }
            for step in ["AXIncrement", "AXDecrement"] {
                let before = app.value(setting)
                t.expect(AXUIElementPerformAction(slider.element, step as CFString) == .success, "\(setting.id) takes \(step)")
                await hand.settle(40)
                if step == "AXIncrement", app.value(setting) == before { continue } // It stands at its upper end already.
                t.expect(app.value(setting) != before, "\(setting.id) moved with \(step)")
                t.expect(ProfileStore.accepted(app.value(setting), by: setting) != nil, "\(setting.id) took a value that it can have: \(app.value(setting))")
            }
            app.set(setting, setting.standard)
            await hand.settle(40)
        }
        // Choices side by side: every one of them, then the tested one again.
        for setting in Catalogue.all where setting.page == page {
            guard case .choice = setting.kind, !app.isIdle(setting) else { continue }
            let options = Catalogue.options(setting, app.profile.values)
            guard options.allSatisfy({ option in things.contains { $0.label == option.label && $0.groups.contains(setting.title) } }) else { continue }
            for option in options.filter({ $0.value != setting.standard }) + options.filter({ $0.value == setting.standard }) {
                t.expect(await hand.press(option.label, "AXButton", in: setting.title), "\(setting.id): “\(option.label)” can be pressed")
                t.equal(app.value(setting), option.value, "\(setting.id) after “\(option.label)”")
            }
        }
    }
    t.expect(app.changed.isEmpty, "nothing is left changed: \(app.changed.map(\.id))")

    // The update check: a press asks once, and what is found opens in the browser.
    t.expect(github.requests.isEmpty, "no page asks GitHub by itself")
    app.page = .builds
    await hand.settle()
    func says(_ words: String) -> Bool { hand.things().contains { $0.value.contains(words) || $0.label.contains(words) } }
    t.expect(says("VIctory-SebMac \(Builds.releases[0])"), "Builds names the release that is there")
    t.expect(await hand.press("Check for updates", "AXButton"), "Builds has a button for updates")
    for _ in 0..<50 where app.updates.state == .checking { await hand.settle(20) }
    await hand.settle()
    t.equal(github.requests.count, 1, "one press, one request")
    t.expect(says("You’re up to date"), "without a later release it says so")
    github.fail()
    await hand.press("Check for updates", "AXButton")
    await hand.settle(150)
    t.expect(says("Couldn’t check for updates") && says("Check your connection"), "without a connection it says why")
    t.expect(hand.find("Check for updates", "AXButton") != nil, "and can be asked again")
    github.say("[\(GitHub.entry("v9.0.0", assets: GitHub.zip("v9.0.0")))]")
    await hand.press("Check for updates", "AXButton")
    await hand.settle(150)
    t.expect(says("v9.0.0 is available"), "a later release is named")
    t.equal(hand.openedURLs, expectedURLs, "nothing opens by itself")
    t.expect(await hand.press("Release notes", "AXButton"), "its notes can be read")
    t.expect(await hand.press("Download", "AXButton"), "it can be downloaded")
    let release = ProjectLink.github.url.absoluteString + "/releases"
    expectedURLs += [URL(string: "\(release)/tag/v9.0.0")!, URL(string: "\(release)/download/v9.0.0/VIctory-SebMac-v9.0.0-macOS-arm64.zip")!]
    t.equal(hand.openedURLs, expectedURLs, "both in the browser, at the project's own address")
    t.expect(await hand.press("Display", "AXButton"), "to another page")
    t.expect(await hand.press("Builds", "AXButton"), "and back")
    t.expect(says("v9.0.0 is available"), "the answer is still there")
    t.equal(github.requests.count, 3, "without asking again")

    // One change, and the way back that stands beside it.
    app.page = .display
    await hand.settle()
    await hand.press("Full screen", "AXCheckBox")
    let back = "Put Full screen back to On"
    t.expect(hand.find(back, "AXButton") != nil, "a changed setting offers the way back")
    await hand.press(back, "AXButton")
    t.expect(app.changed.isEmpty, "the way back works")

    // The search finds a setting, and a press on it leads there.
    app.search = "sharpening"
    await hand.settle(200)
    if let hit = hand.things().first(where: { $0.role == "AXButton" && $0.label.hasPrefix("Sharpening") }) {
        app.page = .play
        _ = AXUIElementPerformAction(hit.element, "AXPress" as CFString)
        await hand.settle()
        t.equal(app.page, .display, "a found setting opens its page")
        t.equal(app.search, "", "a search result restores navigation")
        t.equal(LookState.shared.target, "display.sharpen", "search highlights the matching row")
    } else { t.expect(false, "the search shows Sharpening") }

    // What no setting has is looked for among all switches: the words move over to that page.
    app.search = "VICTORY_FRAMEGEN_QUEUE"
    await hand.settle(200)
    t.expect(await hand.press("Search all switches", "AXButton"), "nothing found offers all switches")
    t.equal(app.page, .advanced, "it opens the page")
    t.equal(app.search, "", "the sidebar shows the pages again")
    t.equal(hand.find("Search", "AXTextField")?.value ?? "", "VICTORY_FRAMEGEN_QUEUE", "the words are in that page's search")
    app.search = ""

    // After a start that the game itself ended: the same again, or once with the tested settings. The player's own settings,
    // with a change that is saved nowhere, stay in use. A script stands in for start.sh; it notes what it was given.
    let files = FileManager.default
    let folder = t.folder / "once", current = ProfileStore.current()
    try files.createDirectory(at: folder, withIntermediateDirectories: true)
    let script = folder / "say.sh"
    try admittedFixture("#!/bin/sh\ncat \"$2\" \"$3\" > '\(folder.path)/given.txt'\necho 'PROBLEM Only a check.'\nexit 1\n").write(to: script)
    let (builds, preferences, oldScript, oldProgram) = (app.builds, app.preferences, app.runner.script, app.runner.program)
    (app.builds, app.runner.script, app.runner.program) = ([Build(url: folder)], script, script)
    app.preferences.backupBeforePlay = false
    app.page = .play
    app.runner.state = .failed("The game stopped while it was loading.")
    app.runner.gameFailed = true
    await hand.settle(200)
    t.expect(hand.find("Try again", "AXButton") != nil, "after a failed start: the same again")
    t.expect(hand.find(PlayControls.once, "AXButton") == nil, "nothing is changed: no other settings to offer")
    guard let detail = Catalogue.byID["graphics.lod"] else { return t.expect(false, "there is a setting for the detail") }
    app.profile = Profile(name: "Mine")
    app.set(detail, "0.80")
    let mine = app.profile
    await hand.settle(200)
    t.expect(hand.find("Try again", "AXButton") != nil && hand.find(PlayControls.once, "AXButton") != nil, "with a change: both")
    app.runner.gameFailed = false
    await hand.settle(200)
    t.expect(hand.find(PlayControls.once, "AXButton") == nil, "a full disk or a damaged build: other settings do not help")
    app.runner.gameFailed = true
    // The bar of the other pages has no room for the reason: it leads to it.
    app.page = .graphics
    await hand.settle(200)
    t.expect(hand.find(PlayControls.once, "AXButton") == nil && hand.find("Try again", "AXButton") != nil, "the bar has the one button")
    t.expect(await hand.press("Why the last start did not work", "AXButton"), "and a way to the reason")
    t.equal(app.page, .play, "which is on the page Play")
    await hand.settle(200)
    t.expect(await hand.press(PlayControls.once, "AXButton"), "the button can be pressed")
    for _ in 0..<100 where app.runner.isBusy { await hand.settle(50) }
    t.equal(app.runner.state, .failed("Only a check."), "the stand-in was started")
    t.equal(try String(contentsOf: folder / "given.txt", encoding: .utf8), "", "with nothing changed")
    t.equal(StartRecord.all().last?.profile, "Tested settings, once", "and noted as such")
    t.equal(app.profile, mine, "the player's own settings are still in use")
    t.equal(ProfileStore.current(), mine, "also after the launcher is opened again")
    await hand.settle(200)
    t.expect(hand.find(PlayControls.once, "AXButton") == nil, "after a reason that has nothing to do with settings it is gone")
    t.expect(await hand.press("Try again", "AXButton"), "the same again")
    for _ in 0..<100 where app.runner.isBusy { await hand.settle(50) }
    t.equal(try String(contentsOf: folder / "given.txt", encoding: .utf8), "VICTORY_LOD_SCALE=0.80\n", "starts with the player's own settings")
    t.equal(StartRecord.all().last?.profile, "Mine", "and is noted with their name")
    // While the shaders are prepared: how far they are, a way past them and a way out. The bar of the other pages has the way out.
    app.runner.state = .preparing(.shaders, done: 1200, total: 2400)
    await hand.settle(200)
    t.expect(hand.find("Skip", "AXButton") != nil && hand.find("Cancel", "AXButton") != nil, "the rest can be left out, and the start called off")
    t.expect(hand.find("Try again", "AXButton") == nil && hand.things().contains { $0.role == "AXButton" && $0.label == "Preparing" && !$0.enabled }, "no second start")
    t.expect(hand.things().contains { $0.role == "AXProgressIndicator" && $0.label == "Shaders prepared" }, "the bar has a name")
    t.expect(hand.things().contains { $0.value.contains("1,200 of 2,400 shaders") || $0.label.contains("1,200 of 2,400 shaders") }, "the count can be read")
    app.runner.state = .preparing(.pipelines, done: 1200, total: 4100)
    await hand.settle(200)
    t.expect(hand.find("Skip", "AXButton") != nil && hand.find("Cancel", "AXButton") != nil, "the same while Metal builds them")
    t.expect(hand.things().contains { $0.role == "AXProgressIndicator" && $0.label == "Shaders built for this Mac" }, "that bar has a name too")
    t.expect(hand.things().contains { $0.value.contains("1,200 of 4,100 built for this Mac") || $0.label.contains("1,200 of 4,100 built for this Mac") }, "and its count can be read")
    app.page = .graphics
    await hand.settle(200)
    t.expect(hand.find("Skip", "AXButton") == nil && hand.find("Cancel", "AXButton") != nil, "the bar keeps to the way out")
    app.page = .play
    (app.builds, app.preferences, app.runner.script, app.runner.program, app.runner.state) = (builds, preferences, oldScript, oldProgram, .idle)
    app.runner.gameFailed = false
    app.profile = current ?? Profile(name: "Standard")
    ProfileStore.saveCurrent(app.profile)
    try? files.removeItem(at: folder)
    hand.window.orderOut(nil)
    await presetChecks(t)
    await shortcutChecks(t)
}

/// A chip's preset and a memory's, one after the other, in a window tall enough for all of them.
@MainActor private func presetChecks(_ t: Checks) async {
    let app = AppModel.shared
    let (page, profiles, profile) = (app.page, app.profiles, app.profile)
    app.profiles = Presets.all
    app.profile = Presets.all[2]
    app.page = .profiles
    let hand = Hand(height: 5250)
    defer {
        hand.window.orderOut(nil)
        (app.page, app.profiles, app.profile) = (page, profiles, profile)
        ProfileStore.saveCurrent(profile)
    }
    for _ in 0..<50 where hand.find("Use Standard", "AXButton") == nil { await hand.settle(100) }
    let (chip, memory, less) = (Presets.chips[1], Presets.memories[2], Presets.memories[1])
    t.equal(app.profile, Presets.all[2], "opening Profiles does not apply a suggestion")
    let count = Presets.suggested(memory: ThisMac.memory, chip: ThisMac.chip).count
    t.equal(hand.things().filter { $0.value == "Suggested" || $0.label == "Suggested" }.count, count, "only detected suggestions are marked")
    t.expect(await hand.press("Use \(chip.name)", "AXButton"), "use a chip's preset")
    t.equal(app.profile, chip, "it takes the place of another preset")
    t.expect(await hand.press("Use \(memory.name)", "AXButton"), "use a memory's preset")
    t.equal(app.profile.name, "Max · 64 GB", "the two are used together")
    t.equal(ProfileStore.current(), app.profile, "the pair survives reopening")
    t.expect(hand.find("Use \(chip.name)", "AXButton") == nil && hand.find("Use \(memory.name)", "AXButton") == nil, "both say they are in use")
    t.expect(await hand.press("Use \(less.name)", "AXButton"), "another size of memory")
    t.equal(app.profile.name, "Max · 32 GB", "the chip's preset stays")
    t.expect(hand.find("Use \(memory.name)", "AXButton") != nil, "the size before it can be used again")
    for model in Presets.chips.dropFirst(2) {
        t.expect(await hand.press("Use \(model.name)", "AXButton"), "select \(model.name)")
        t.equal(ProfileStore.current(), Presets.using(model, after: less), "\(model.name) preserves 32 GB")
    }
    t.expect(await hand.press("Use Pro chip", "AXButton"), "replace just the chip")
    t.equal(app.profile, Presets.pairs[1], "replacing the chip keeps 32 GB")
    t.expect(await hand.press("Stop using Pro chip", "AXButton"), "remove the active chip")
    t.equal(ProfileStore.current(), less, "only the memory selection persists")
    t.expect(await hand.press("Use Max chip", "AXButton"), "combine in reverse order")
    t.expect(await hand.press("Stop using 32 GB memory", "AXButton"), "remove just the memory preset")
    t.equal(ProfileStore.current(), chip, "only the chip selection persists")
    t.expect(await hand.press("Stop using Max chip", "AXButton"), "remove the last part")
    t.equal(ProfileStore.current(), Presets.looks[0], "removing the last part returns to Standard")
    await hand.press("Use Pro chip", "AXButton")
    await hand.press("Use 16 GB memory", "AXButton")
    t.equal(app.profile, Presets.pairs[0], "experimental memory stays manually selectable")
    for (name, index, pair) in [("M1", 9, 27), ("M2", 10, 30)] {
        t.expect(await hand.press("Use \(name)", "AXButton"), "choose base \(name) explicitly")
        t.equal(Presets.chips.firstIndex { $0.name == name }, index, "\(name) follows the existing chip cards")
        t.equal(Presets.pairs.firstIndex { $0.id == app.profile.id }, pair, "\(name) keeps the 16 GB tier")
        t.equal(ProfileStore.current()?.name, "\(name) · 16 GB", "the selected base pair persists")
        t.expect(hand.find("Stop using \(name)", "AXButton") != nil && hand.find("Stop using 16 GB memory", "AXButton") != nil,
                 "both active choices have accessible controls")
    }
    t.expect(await hand.press("Use Standard", "AXButton"), "back to Standard")
    t.equal(app.profile, Presets.all[0], "Standard takes the place of both")
}

@MainActor private func shortcutChecks(_ t: Checks) async {
    let app = AppModel.shared
    let (page, profiles, profile, builds) = (app.page, app.profiles, app.profile, app.builds)
    app.builds = [Build(url: t.folder)]
    app.profiles = Presets.all
    app.profile = Presets.all[0]
    app.page = .play
    let hand = Hand(width: 1040, height: 700)
    defer {
        hand.window.orderOut(nil)
        (app.page, app.profiles, app.profile, app.builds) = (page, profiles, profile, builds)
        ProfileStore.saveCurrent(profile)
    }
    await hand.settle(500)
    t.expect(!LookState.shared.searching, "the search leaves Return available on launch")
    t.expect(hand.find("Search settings", "AXTextField") != nil, "search stays accessible in a compact window")
    t.expect(hand.find("Review changes", "AXButton") == nil, "a clean profile needs no review action")
    let menuTitle = "Victory-SebMac Mod Menu"
    t.expect(hand.find("Mod Menu settings", "AXButton")?.value.contains("Requires R7 v0.1.7 or later") == true, "an unidentified build shows the requirement")
    t.expect(await hand.press("Mod Menu settings", "AXButton"), "the tip opens Controls")
    t.expect(app.page == .controls && LookState.shared.target == ModMenu.id, "the tip targets the overlay setting")
    t.expect(hand.find(menuTitle, "AXCheckBox") == nil, "older builds have no active overlay toggle")
    app.builds = [Build(url: t.folder, currentRelease: true, supportsModMenu: true)]
    await hand.settle(200)
    t.expect(await hand.press(menuTitle, "AXCheckBox"), "disable the R7 overlay")
    t.equal(ProfileStore.current()?.values, [ModMenu.id: "0"], "only the launch toggle is saved")
    app.page = .play
    await hand.settle(200)
    t.expect(hand.find("Mod Menu settings", "AXButton")?.value.contains("Off") == true, "the disabled tip follows the profile")
    t.expect(await hand.press("Mod Menu settings", "AXButton"), "return to the overlay toggle")
    t.expect(await hand.press(menuTitle, "AXCheckBox"), "restore the default overlay")
    t.equal(app.profile, Presets.looks[0], "turning the overlay back on restores Standard")
    app.page = .play
    await hand.settle(200)
    t.expect(hand.find("Mod Menu settings", "AXButton")?.value.contains("Fn+F7") == true, "Play exposes the in-game shortcut")
    app.builds = []
    await hand.settle(250)
    t.expect(hand.find("Mod Menu settings", "AXButton") == nil, "setup does not promise a live menu without a runtime")
    let guide = "https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.2.2/docs/sebmac-setup.md"
    t.expect(hand.openedURLs.isEmpty, "an empty installation opens no site by itself")
    t.expect(await hand.press("Setup guide", "AXButton"), "the empty Play page offers setup")
    t.equal(hand.openedURLs.map(\.absoluteString), [guide], "the guide matches the release tag")
    t.expect(await hand.press("Check builds", "AXButton"), "an empty installation offers build selection")
    t.equal(app.page, .builds, "the empty state opens Builds")
    t.expect(await hand.press("Setup guide", "AXButton"), "the empty Builds page offers setup")
    t.equal(hand.openedURLs.map(\.absoluteString), [guide, guide], "both pages use the same setup guide")
    t.expect(await hand.press("Refresh builds", "AXButton"), "build list can be refreshed")
    await hand.focusSearch()
    t.expect(LookState.shared.searching, "the test search has focus")
    app.search = "resolution"
    await hand.settle(150)
    await hand.key(125, "\u{F701}")
    await hand.key(125, "\u{F701}")
    await hand.key(126, "\u{F700}")
    await hand.key(36, "\r")
    t.equal(app.page, .display, "the keyboard opens a result")
    t.equal(LookState.shared.target, Catalogue.renderID, "arrow keys select the second result")
    t.equal(app.search, "", "return restores the sidebar")
    await hand.focusSearch()
    app.search = "v-sync"
    await hand.settle(120)
    await hand.key(53, "\u{1B}")
    t.equal(app.search, "", "Escape clears the query")
    t.equal(app.page, .display, "Escape does not navigate")
    await hand.focusSearch()
    app.search = "VICTORY_FRAMEGEN_QUEUE"
    await hand.settle(120)
    await hand.key(36, "\r")
    t.equal(app.page, .advanced, "Return takes an unmatched switch to All switches")
    t.equal(app.search, "", "the switch search releases the sidebar")
    t.equal(hand.find("Search", "AXTextField")?.value ?? "", "VICTORY_FRAMEGEN_QUEUE", "the switch name carries over")
    await hand.settle(200)
    app.builds = [Build(url: t.folder)]
    app.page = .play
    await hand.settle(250)
    for id in [Catalogue.outputID, Catalogue.renderID, "frames.mode"] {
        guard let item = Catalogue.byID[id] else { t.expect(false, "missing shortcut setting \(id)"); continue }
        t.expect(await hand.press("Open \(item.title)", "AXButton"), "open \(id) from Play")
        t.equal(app.page, item.page, "\(id) opens its settings page")
        t.equal(LookState.shared.target, id, "correct setting highlighted")
        t.expect(await hand.press("Play", "AXButton"), "return to Play")
    }
    t.expect(await hand.press("Manage save backups", "AXButton"), "saves from Play")
    t.equal(app.page, .saves, "opens Saves")
    await hand.press("Play", "AXButton")
    t.expect(await hand.press("Choose build", "AXButton"), "build selection from Play")
    t.equal(app.page, .builds, "opens Builds")
    app.builds = [Build(url: t.folder)]
    await hand.press("Profiles", "AXButton")
    t.expect(await hand.press("Show changes for Most frames", "AXButton"), "expand preset details")
    t.expect(hand.find("Hide changes for Most frames", "AXButton") != nil, "detail toggle changes")
    t.equal(app.profile, Presets.all[0], "preview does not apply the preset")
    await hand.press("Hide changes for Most frames", "AXButton")
    t.expect(await hand.press("Use Most frames", "AXButton"), "switch presets")
    t.equal(app.profile, Presets.all[2], "selected the right preset")
    t.equal(ProfileStore.current(), Presets.all[2], "profile survives reopening")
    await hand.press("Play", "AXButton")
    await hand.settle(200)
    let top = hand.top("Open Render resolution")
    t.expect(await hand.press("Review changes", "AXButton"), "jump to profile changes")
    await hand.settle(450)
    t.expect(top != nil && (hand.top("Open Render resolution") ?? .infinity) < (top ?? 0) - 100, "changes scroll into view")
    app.profile = Profile(name: "Manual", values: ["display.upscaler": "own"])
    app.page = .frames
    await hand.settle(200)
    t.expect(await hand.press("Go to Upscaler", "AXButton"), "jump to the reason frame generation is inactive")
    t.equal(app.page, .display, "the link leads to Display")
    t.equal(LookState.shared.target, "display.upscaler", "the link highlights the upscaler")
    t.equal(app.profile.values, ["display.upscaler": "own"], "visiting the dependency never changes it")
}
