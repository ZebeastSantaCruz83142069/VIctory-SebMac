// SPDX-License-Identifier: GPL-3.0-or-later
// The window: pages on the left, the page, and on every page but Play a slim bar to start from.

import SwiftUI

struct RootView: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(AppModel.self) private var app

    var body: some View {
        HStack(spacing: 0) {
            Sidebar()
            Rectangle().fill(Theme.line).frame(width: 1)
            VStack(spacing: 0) {
                ZStack {
                    page.id(app.page)
                        .transition(.asymmetric(insertion: .opacity, removal: .identity))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .animation(Theme.motion(reduceMotion), value: app.page)
                if app.page != .play { StartBar() }
            }
        }
        // The window has no title bar of its own; the pages begin at its upper edge.
        .ignoresSafeArea(.container, edges: .top)
        .background(Theme.ground)
        .foregroundStyle(Theme.text)
        .tint(Theme.accent)
        // A game has ended: its session is on the disk now.
        .onChange(of: app.runner.isBusy) { was, busy in
            if was, !busy { Task { app.sessions = await Sessions.recent(40) } }
        }
    }

    @ViewBuilder private var page: some View {
        switch app.page {
        case .play: PlayPage()
        case .profiles: ProfilesPage()
        case .saves: SavesPage()
        case .builds: BuildsPage()
        case .sessions: SessionsPage()
        case .advanced: AdvancedPage()
        default: SettingsPage(page: app.page)
        }
    }
}

private struct Sidebar: View {
    @Environment(AppModel.self) private var app
    @FocusState private var typing: Bool
    /// The window gives the keyboard to its first text field. That must not be the search: Return is to start the game.
    @State private var ready = false
    @State private var highlighted = 0
    private var query: String { app.search.trimmingCharacters(in: .whitespacesAndNewlines) }
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 9) {
                VIMark(monochrome: true).frame(width: 23, height: 18)
                Text("VIctory Launcher").font(.system(size: 15, weight: .semibold)).tracking(-0.25)
            }
            .padding(.horizontal, 21)
            .padding(.top, 41)
            .padding(.bottom, 17)
            search.padding(.horizontal, 14).padding(.bottom, 13)
            GeometryReader { space in
                ScrollViewReader { scroll in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 1) {
                            if query.isEmpty {
                                pages(height: max(26, min(38, floor((space.size.height - 106) / CGFloat(Page.allCases.count)))))
                            } else { results }
                        }
                        .padding(.horizontal, 12)
                        .padding(.bottom, 8)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                    .onChange(of: app.search) {
                        highlighted = 0
                        scroll.scrollTo("search-top", anchor: .top)
                    }
                    .onChange(of: highlighted) {
                        guard !query.isEmpty else { return }
                        if highlighted == 0 { scroll.scrollTo("search-top", anchor: .top) }
                        else { scroll.scrollTo(highlighted) }
                    }
                }
                .onMoveCommand { direction in
                    let order = Page.library + Page.settings + Page.tools
                    guard !typing, query.isEmpty, let at = order.firstIndex(of: app.page) else { return }
                    if direction == .down, at + 1 < order.count { app.page = order[at + 1] }
                    if direction == .up, at > 0 { app.page = order[at - 1] }
                }
            }
            links
        }
        .frame(width: 210, alignment: .leading)
        .onChange(of: app.page) {
            typing = false
            if !app.search.isEmpty { app.search = "" }
        }
        .background(Theme.sidebar)
    }

    /// Below the pages and always in view. They open in the browser. The launcher itself goes online for one thing only,
    /// and only when asked: the update check on the page Builds.
    private var links: some View {
        VStack(alignment: .leading, spacing: 1) {
            ForEach(ProjectLink.allCases) { LinkRow(link: $0) }
        }
        .padding(.horizontal, 12)
        .padding(.top, 7)
        .padding(.bottom, 9)
        .overlay(alignment: .top) { Rectangle().fill(Theme.line).frame(height: 1) }
    }

    private var search: some View {
        @Bindable var app = app
        return HStack(spacing: 7) {
            Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .medium)).foregroundStyle(Theme.faint)
            TextField("Search settings", text: $app.search, prompt: Text(verbatim: ""))
                .textFieldStyle(.plain)
                .font(.system(size: 13))
                .foregroundStyle(Theme.text)
                .background(alignment: .leading) {
                    if app.search.isEmpty { Text("Search settings").font(.system(size: 13)).foregroundStyle(Theme.faint).accessibilityHidden(true) }
                }
                .accessibilityLabel("Search settings")
                .focused($typing)
                .disabled(!ready)
                .task { try? await Task.sleep(for: .milliseconds(250)); ready = true }
                .onKeyPress(.downArrow) { move(1) }
                .onKeyPress(.upArrow) { move(-1) }
                .onSubmit { submit() }
                .onExitCommand { app.search = ""; typing = false }
            if !app.search.isEmpty {
                Button { app.search = ""; typing = true } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.faint) }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Clear the search")
            } else if !typing {
                Text("⌘F").font(.system(size: 11)).foregroundStyle(Theme.faint)
                    .accessibilityHidden(true)
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 34)
        .background(Theme.ground, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(typing ? Theme.accent : Theme.line))
        .contentShape(Rectangle())
        .simultaneousGesture(TapGesture().onEnded { ready = true; typing = true })
        .animation(Theme.motion(reduceMotion), value: typing)
        .onChange(of: typing) { LookState.shared.searching = typing }
        .background {
            Button("Find a setting") { ready = true; typing = true }.keyboardShortcut("f").opacity(0).accessibilityHidden(true)
        }
    }

    private func move(_ delta: Int) -> KeyPress.Result {
        guard !query.isEmpty else { return .ignored }
        let count = LookSearch.find(query, Catalogue.all).count
        highlighted = max(0, min(count - 1, highlighted + delta))
        return .handled
    }

    private func submit() {
        guard !query.isEmpty else { return }
        let found = LookSearch.find(query, Catalogue.all)
        if found.isEmpty { searchSwitches() }
        else { open(found[min(highlighted, found.count - 1)]) }
    }

    private func searchSwitches() {
        typing = false
        LookState.shared.switchSearch = query
        app.search = ""
        app.page = .advanced
    }

    private func open(_ setting: Setting) {
        typing = false
        app.search = ""
        LookState.shared.show(setting, in: app)
    }

    @ViewBuilder private func pages(height: CGFloat) -> some View {
        ForEach(Page.library) { page in SidebarRow(page: page, height: height) }
        heading("Settings")
        ForEach(Page.settings) { page in
            SidebarRow(page: page, height: height, changed: Catalogue.all.count { $0.page == page && app.isChanged($0) })
        }
        heading("Tools")
        ForEach(Page.tools) { page in
            SidebarRow(page: page, height: height, changed: page == .advanced ? app.profile.extra.count : 0)
        }
    }

    @ViewBuilder private var results: some View {
        let found = LookSearch.find(query, Catalogue.all)
        heading(found.isEmpty ? "Nothing found" : found.count == 1 ? "1 setting" : "\(found.count) settings")
            .id("search-top")
        ForEach(Array(found.enumerated()), id: \.element.id) { index, setting in
            let active = highlighted == index
            Button { open(setting) } label: {
                HStack(spacing: 6) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(setting.title).font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.text)
                        Text(setting.page.title).font(.system(size: 11)).foregroundStyle(Theme.faint)
                    }
                    Spacer(minLength: 0)
                    if active && typing {
                        Image(systemName: "return").font(.system(size: 10)).foregroundStyle(Theme.dim)
                            .accessibilityHidden(true)
                    }
                }
                .multilineTextAlignment(.leading)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .id(index)
            .buttonStyle(SidebarButton(chosen: active))
            .accessibilityAddTraits(active ? .isSelected : [])
        }
        if found.isEmpty {
            Text("Search advanced switches for this term.")
                .font(.system(size: 12)).foregroundStyle(Theme.dim)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 10)
            Button("Search all switches", action: searchSwitches)
            .buttonStyle(QuietButton()).padding(.horizontal, 10).padding(.top, 8)
        }
    }

    private func heading(_ text: String) -> some View {
        Text(text).font(.system(size: 12, weight: .medium)).foregroundStyle(Theme.faint)
            .accessibilityAddTraits(.isHeader)
            .padding(.horizontal, 11).padding(.top, 14).padding(.bottom, 5)
    }
}

private struct SidebarRow: View {
    @Environment(AppModel.self) private var app
    let page: Page
    let height: CGFloat
    var changed = 0

    var body: some View {
        let chosen = app.page == page
        Button { app.page = page } label: {
            HStack(spacing: 9) {
                Image(systemName: page.symbol).font(.system(size: 13)).frame(width: 17)
                    .foregroundStyle(chosen ? Theme.text : Theme.faint)
                Text(page.title).font(.system(size: 13.5, weight: chosen ? .semibold : .regular))
                    .foregroundStyle(chosen ? Theme.text : Theme.dim)
                Spacer(minLength: 4)
                if changed > 0 {
                    Text("\(changed)").font(.system(size: 11, weight: .semibold)).monospacedDigit().foregroundStyle(Theme.accent)
                        .padding(.horizontal, 6).frame(minWidth: 18, minHeight: 16).background(Theme.accent.opacity(0.11), in: Capsule(style: .circular))
                }
            }
            .padding(.horizontal, 10)
            .frame(height: height)
            .contentShape(Rectangle())
        }
        .buttonStyle(SidebarButton(chosen: chosen))
        .accessibilityLabel(page.title)
        .accessibilityValue(changed > 0 ? LookWords.count(changed) : "")
        .accessibilityAddTraits(chosen ? [.isSelected] : [])
    }
}

/// The project on the web.
enum ProjectLink: String, CaseIterable, Identifiable {
    case github, coffee
    var id: Self { self }
    var title: String { self == .github ? "GitHub" : "Buy me a coffee" }
    var symbol: String { self == .github ? "curlybraces" : "cup.and.saucer" }
    /// Only the project's pinned public destinations can be opened.
    var url: URL {
        switch self {
        case .github: URL(string: "https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac")!
        case .coffee: URL(string: "https://buymeacoffee.com/sebastianletamendi")!
        }
    }
    var hint: String {
        self == .github ? "Opens the project on GitHub in your browser" :
            "Opens the creator’s Buy Me a Coffee page in your browser"
    }
}

private struct LinkRow: View {
    @Environment(\.openURL) private var open
    let link: ProjectLink

    var body: some View {
        Button { open(link.url) } label: {
            HStack(spacing: 9) {
                Image(systemName: link.symbol).font(.system(size: 13)).frame(width: 17)
                Text(link.title).font(.system(size: 13)).foregroundStyle(Theme.dim)
                Spacer(minLength: 4)
                Image(systemName: "arrow.up.right")
                    .font(.system(size: 10, weight: .medium)).accessibilityHidden(true)
            }
            .foregroundStyle(Theme.faint)
            .padding(.horizontal, 10)
            .frame(height: 26)
            .contentShape(Rectangle())
        }
        .buttonStyle(SidebarButton(chosen: false))
        .help(link.url.absoluteString)
        .accessibilityLabel(link.title)
        .accessibilityHint(link.hint)
    }
}

private struct SidebarButton: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let chosen: Bool
    @State private var over = false
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(Color.white.opacity(configuration.isPressed ? 0.12 : chosen ? 0.085 : over ? 0.045 : 0),
                        in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .onHover { over = $0 }
            .animation(Theme.motion(reduceMotion), value: over)
            .animation(Theme.motion(reduceMotion), value: chosen)
    }
}

/// The bar under every page but Play.
private struct StartBar: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        VStack(spacing: 0) {
            Rectangle().fill(Theme.line).frame(height: 1)
            HStack(spacing: 14) {
                Button { app.page = .play } label: {
                    HStack(spacing: 8) {
                        Image(systemName: Page.profiles.symbol).foregroundStyle(Theme.selection)
                        Text(app.profile.name).font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.text).lineLimit(1)
                        Text(LookWords.count(app.profile.changes)).font(.system(size: 13)).foregroundStyle(Theme.dim).lineLimit(1)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(InlineButton())
                .help("Review current settings on Play")
                .accessibilityHint("Shows what is changed")
                Spacer(minLength: 12)
                if app.runner.state.isFailed {
                    // No room here for the reason and for what else can be done: both are on the page Play.
                    Button { app.page = .play } label: {
                        HStack(spacing: 7) {
                            Text(LookWords.headline(app.runner.state)).foregroundStyle(Theme.dim).lineLimit(1).truncationMode(.tail)
                            Text("Details").fontWeight(.semibold).foregroundStyle(Theme.accent).fixedSize()
                        }
                        .font(.system(size: 13))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("Show the reason and what you can do")
                    .accessibilityLabel("Why the last start did not work")
                } else if app.runner.state != .idle {
                    Text(LookWords.short(app.runner.state)).font(.system(size: 13)).foregroundStyle(Theme.dim).lineLimit(1).truncationMode(.tail)
                }
                PlayControls(large: false).fixedSize()
            }
            .padding(.horizontal, 24)
            .frame(height: 60)
        }
        .background(Theme.sidebar)
    }
}

extension Runner.State {
    var isFailed: Bool { if case .failed = self { true } else { false } }
}

extension LookWords {
    /// A state in a few words, for the bar.
    static func short(_ state: Runner.State) -> String {
        switch state {
        case .idle: ""
        case .starting(let what): what
        case .preparing(_, let done, let total): headline(state) + (share(done, total).map { ", \($0)" } ?? "")
        case .running(let since): "Running since \(clock(since))"
        case .stopping: "Closing the game"
        case .failed: headline(state)
        case .elsewhere: headline(state)
        }
    }

    /// How far the shaders are, in whole percent. Never 100 while some are left: the last ones take the longest.
    static func share(_ done: Int, _ total: Int) -> String? {
        guard total > 0 else { return nil }
        return "\(done >= total ? 100 : min(99, done * 100 / total))%"
    }
}

/// Play, or what can be done instead: the same on the page Play and in the bar.
struct PlayControls: View {
    @Environment(AppModel.self) private var app
    let large: Bool
    @State private var asking = false

    /// After a start that the game itself ended: whether the changed settings are to blame shows in one start without them.
    static let once = "Start once with the tested settings"
    private var offersOnce: Bool { large && app.runner.state.isFailed && app.runner.gameFailed && app.profile.changes > 0 }

    private func play(_ profile: Profile) {
        guard let build = app.build, !app.runner.isBusy else { return }
        app.runner.play(profile, build: build, preferences: app.preferences)
    }

    var body: some View {
        HStack(spacing: 12) {
            switch app.runner.state {
            case .idle, .failed:
                Button { play(app.profile) } label: { label(app.runner.state.isFailed ? "Try again" : "Play", "play.fill") }
                    .buttonStyle(PrimaryButton(large: large))
                    .keyboardShortcut(large && app.search.isEmpty && !LookState.shared.searching ? .defaultAction : nil)
                    .disabled(app.build == nil)
                    .accessibilityHint("Starts the game with the profile \(app.profile.name)")
                if offersOnce {
                    // Not app.profile = …: the player's settings stay in use, with changes that are saved nowhere yet.
                    Button(PlayControls.once) { play(.testedOnce) }
                        .buttonStyle(QuietButton())
                        .disabled(app.build == nil)
                        .help("“\(app.profile.name)” stays as it is and is used again the next time")
                }
            case .starting:
                Button {} label: { label("Starting", "hourglass") }.buttonStyle(PrimaryButton(large: large)).disabled(true)
                Button("Cancel") { app.runner.stop() }.buttonStyle(QuietButton())
            case .preparing:
                Button {} label: { label("Preparing", "hourglass") }.buttonStyle(PrimaryButton(large: large)).disabled(true)
                if large {
                    Button("Skip") { app.runner.skipShaders() }
                        .buttonStyle(QuietButton())
                        .help("Starts the game now. It may stutter while it builds the rest.")
                        .accessibilityHint("Starts the game now. It may stutter while it builds the rest.")
                }
                Button("Cancel") { app.runner.stop() }.buttonStyle(QuietButton())
            case .running:
                Button { asking = true } label: { label("Stop the game", "stop.fill") }.buttonStyle(QuietButton())
            case .stopping:
                Button {} label: { label("Closing", "hourglass") }.buttonStyle(PrimaryButton(large: large)).disabled(true)
            case .elsewhere:
                Button("Look again") { app.runner.refresh() }.buttonStyle(QuietButton())
            }
        }
        .confirmationDialog("Stop the game now?", isPresented: $asking) {
            Button("Stop the game", role: .destructive) { app.runner.stop() }
            Button("Keep playing", role: .cancel) {}
        } message: {
            Text("Unsaved progress will be lost. Quit from the game menu if it still responds.")
        }
    }

    private func label(_ text: String, _ symbol: String) -> some View {
        HStack(spacing: large ? 10 : 7) {
            Image(systemName: symbol).font(.system(size: large ? 13 : 10, weight: .semibold)).accessibilityHidden(true)
            Text(text)
            if large && text == "Play" && app.build != nil && app.search.isEmpty && !LookState.shared.searching {
                Image(systemName: "return").font(.system(size: 11, weight: .medium))
                    .opacity(0.55).padding(.leading, 3).accessibilityHidden(true)
            }
        }
    }
}
