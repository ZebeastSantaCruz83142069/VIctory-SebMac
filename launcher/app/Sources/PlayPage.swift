// SPDX-License-Identifier: GPL-3.0-or-later
// The first page: start the game, and what this start will be like.

import SwiftUI

struct PlayPage: View {
    @Environment(AppModel.self) private var app
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var position = ScrollPosition(idType: String.self)
    /// Free bytes on the disk of the home folder; read when the page opens and when a game starts or ends, never by a clock.
    @State private var free: Int64?
    /// A profile the player chose while the present one has changes that are saved nowhere.
    @State private var wanted: Profile?
    @State private var switchFailure: String?

    static let words: CGFloat = 560
    private static let maxWidth: CGFloat = 1060

    /// start.sh asks before it starts below this: the caches of translated graphics programs need it.
    static let enough: Int64 = 8 << 30

    var body: some View {
        GeometryReader { window in
            let height = max(232, min(328, window.size.height * 0.39, window.size.width * 0.33))
            // Leave some breathing room above short content without pushing controls off screen.
            let remaining = window.size.height - height - 295 // 53 build info + 20 gap + 222 summaries
            ScrollView {
                VStack(spacing: 20) {
                    Card {
                        stage
                            .padding(.horizontal, 32)
                            .padding(.vertical, 32)
                            .frame(maxWidth: .infinity, minHeight: height, alignment: .leading)
                            .background {
                                if app.build != nil && app.runner.state == .idle { Causeway() }
                            }
                        RowLine(inset: 0)
                        systemBar
                    }
                    VStack(spacing: 18) {
                        lastStart
                        if app.otherReleaseAvailable, let chosen = app.build {
                            Card {
                                list(["Your next session will use \(chosen.title). To switch to \(Builds.releases[0]), select it in Builds and choose Verify files."])
                            }
                        }
                        if let free, free < Self.enough {
                            Card { list(["Only \(LookWords.size(free)) free. Keep at least 8 GiB available for the shader cache to avoid stuttering."]) }
                        }
                        HStack(spacing: 18) {
                            quickSettings
                            lastSession
                        }
                        differences.id("changes")
                    }
                }
                .padding(.horizontal, 36)
                .padding(.top, max(40, min(88, remaining * 0.40)))
                .padding(.bottom, 32)
                .frame(maxWidth: Self.maxWidth)
                .frame(maxWidth: .infinity)
            }
            .scrollBounceBehavior(.basedOnSize)
            .scrollPosition($position)
        }
        .ignoresSafeArea(.container, edges: .top)
        .task(id: app.runner.state) {
            free = (try? Paths.home.resourceValues(forKeys: [.volumeAvailableCapacityKey]))?.volumeAvailableCapacity.map(Int64.init)
        }
        .alert("Couldn’t switch profiles", isPresented: Binding(get: { switchFailure != nil }, set: { if !$0 { switchFailure = nil } })) {
            Button("OK", role: .cancel) {}
        } message: { Text(switchFailure ?? "") }
        .confirmationDialog("Switch to “\(wanted?.name ?? "")”?", isPresented: Binding(get: { wanted != nil }, set: { if !$0 { wanted = nil } }), presenting: wanted) { profile in
            Button("Switch") { use(profile) }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Switching will discard your edits to “\(app.profile.name)”. To keep them, cancel and save a copy in Profiles.")
        }
    }

    // MARK: The stage

    private var stage: some View {
        let state = app.runner.state
        let missing = app.build == nil && state == .idle
        let needsChoice = missing && !app.builds.isEmpty
        let warning = state.isFailed || missing
        return VStack(alignment: .leading, spacing: 0) {
            Text("VIctory-SebMac")
                .font(.system(size: 33, weight: .semibold)).tracking(-0.85)
                .accessibilityAddTraits(.isHeader)
                .padding(.bottom, 10)
            HStack(spacing: 8) {
                if warning {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.warn)
                } else if case .starting = state {
                    ProgressView().controlSize(.small).accessibilityHidden(true)
                } else if case .stopping = state {
                    ProgressView().controlSize(.small).accessibilityHidden(true)
                } else if case .preparing = state {
                    ProgressView().controlSize(.small).accessibilityHidden(true)
                } else {
                    Circle().fill(Theme.good).frame(width: 7, height: 7).accessibilityHidden(true)
                }
                Text(needsChoice ? "Choose a build" : missing ? "No build found" : LookWords.headline(state))
                    .foregroundStyle(warning ? Theme.warn : Theme.dim)
                if state == .idle && !missing && app.profile.changes > 0 {
                    Text("·").foregroundStyle(Theme.faint)
                    Button {
                        withAnimation(Theme.motion(reduceMotion)) { position.scrollTo(id: "changes", anchor: .top) }
                    } label: {
                        HStack(spacing: 5) {
                            Text(summary)
                            Image(systemName: "arrow.down").font(.system(size: 11, weight: .medium))
                        }
                        .foregroundStyle(Theme.accent)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Review changes")
                    .accessibilityValue(summary)
                }
            }
            .font(.system(size: 14, weight: .medium))
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: Self.words, alignment: .leading)
            if state != .idle || missing {
                Text(needsChoice
                     ? "Select a local build in Builds and choose Verify files before playing."
                     : LookWords.detail(state, LookWords.missingBuild))
                    .font(.system(size: 15)).foregroundStyle(Theme.text)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: Self.words, alignment: .leading)
                    .padding(.top, 7)
            }
            if case .preparing(let step, let done, let total) = state { prepared(step, done, total) }
            HStack(spacing: 10) {
                if missing {
                    Button("Check builds") { app.page = .builds }.buttonStyle(PrimaryButton(large: true))
                    RuntimeSetupButton()
                } else {
                    PlayControls(large: true)
                    if !app.runner.isBusy && !state.isFailed { picker }
                }
            }
            .padding(.top, 28)
            if state.isFailed { picker.padding(.top, 12) }
            // The selected profile describes the next launch, never an already running game.
            if state == .idle, !missing, let menu = Catalogue.byID[ModMenu.id] {
                let tip = LookWords.modMenuTip(app.nextLaunch.modMenu)
                Button { LookState.shared.show(menu, in: app) } label: {
                    HStack(spacing: 7) {
                        Image(systemName: "keyboard")
                        Text(tip).multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
                        chevron
                    }
                    .font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.dim)
                    .contentShape(Rectangle())
                }
                .buttonStyle(InlineButton())
                .accessibilityLabel("Mod Menu settings")
                .accessibilityValue(tip)
                .accessibilityHint("Shows the in-game shortcuts and availability in Controls")
                .help("View Mod Menu settings in Controls")
                .padding(.top, 10)
            }
        }
    }

    /// How far the shaders or their pipelines are. The bar runs without an end until the first count is there.
    private func prepared(_ step: Runner.Step, _ done: Int, _ total: Int) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Group {
                if total > 0 { ProgressView(value: Double(done), total: Double(total)) } else { ProgressView() }
            }
            .progressViewStyle(.linear)
            .tint(Theme.accent)
            .animation(Theme.motion(reduceMotion), value: done)
            .accessibilityLabel(step == .shaders ? "Shaders prepared" : "Shaders built for this Mac")
            .accessibilityValue(LookWords.share(done, total) ?? "Not known yet")
            Text(total > 0 ? "\(done.formatted()) of \(total.formatted()) \(step == .shaders ? "shaders" : "built for this Mac")" : "Reading the game’s files")
                .font(.system(size: 13)).monospacedDigit().foregroundStyle(Theme.dim)
        }
        .frame(maxWidth: Self.words, alignment: .leading)
        .padding(.top, 18)
    }

    private var summary: String {
        let count = app.profile.changes
        let untried = app.changed.count { !$0.isTried(app.value($0)) } + app.profile.extra.count
        return LookWords.count(count) + (untried == 0 ? "" : " · \(untried) untested")
    }

    private var picker: some View {
        Menu {
            let own = app.profiles.filter { !$0.builtIn }
            Section("Presets") { ForEach(Presets.looks) { item($0) } }
            Section("Chip presets") { ForEach(Presets.chips) { item($0) } }
            Section("Memory presets") { ForEach(Presets.memories) { item($0) } }
            if !own.isEmpty { Section("Yours") { ForEach(own) { item($0) } } }
            Section { Button("Manage profiles…") { app.page = .profiles } }
        } label: {
            HStack(spacing: 8) {
                Text(isEdited ? "Edited" : "Profile").font(.system(size: 13)).foregroundStyle(isEdited ? Theme.accent : Theme.dim).fixedSize()
                Text(app.profile.name).font(.system(size: 14, weight: .medium)).lineLimit(1).truncationMode(.middle)
                Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.faint)
                    .padding(.leading, 4)
            }
            .padding(.horizontal, 15)
            .frame(height: 44)
            .frame(maxWidth: 260)
            .background(Theme.raised, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.line))
            .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(ProfileButton())
        .menuIndicator(.hidden)
        .fixedSize()
        .help((isEdited ? "Unsaved edits · " : "Choose profile · ") + app.profile.name)
        .accessibilityLabel("Profile")
        .accessibilityValue(app.profile.name + (isEdited ? ", edited" : ""))
    }

    private func item(_ profile: Profile) -> some View {
        Toggle(isOn: Binding(get: { app.uses(profile) }, set: { _ in
            let target = app.selection(profile)
            if isEdited { wanted = target } else { use(target) }
        })) {
            Text(profile.name)
            let about = LookWords.profileAbout(profile, in: app)
            if !about.isEmpty { Text(about) }
        }
    }

    private func use(_ profile: Profile) {
        wanted = nil
        do { try app.activateProfile(profile) }
        catch { switchFailure = error.localizedDescription }
    }

    /// The present values are saved in no profile.
    private var isEdited: Bool { app.profileIsEdited }

    // MARK: The panels

    /// Include a visual requested only in All switches. Compose has already filtered this build.
    @MainActor
    static func reviewSettings(in app: AppModel, launch: Compose.Result) -> [Setting] {
        Catalogue.all.filter { setting in
            if app.isChanged(setting) { return true }
            guard let request = Catalogue.visualRequest(for: setting) else { return false }
            return launch.changes.contains(request)
        }
    }

    /// A switch in the launch options is a request. The renderer decides per frame.
    @MainActor
    static func visualRow(_ setting: Setting, in app: AppModel, launch: Compose.Result)
        -> (detail: String, value: String, advanced: Bool)? {
        guard let request = Catalogue.visualRequest(for: setting) else { return nil }
        if app.unavailable(setting) { return ("Saved in profile", "Unavailable", false) }

        let requested = launch.changes.contains(request)
        let parent = LookWords.blocking(setting, app.profile.values)
        // A blocked or absent control emitted nothing for a custom line to replace.
        if launch.overridden.contains(setting.id) || (requested && (parent != nil || !app.isChanged(setting))) {
            return ("All switches", requested ? "Requested" : "Not requested", true)
        }
        if requested { return (setting.page.title, "Requested", false) }
        if let parent { return ("Blocked in profile by \(parent.title)", "Inactive", false) }
        return (setting.page.title, "Inactive", false)
    }

    @ViewBuilder private var differences: some View {
        let launch = app.nextLaunch
        let notes = launch.notes
        let changed = Self.reviewSettings(in: app, launch: launch)
        if !changed.isEmpty || !app.profile.extra.isEmpty || !notes.isEmpty {
            Card("Changes from tested settings") {
                ForEach(changed) { setting in
                    let values = app.profile.values
                    let visual = Self.visualRow(setting, in: app, launch: launch)
                    let overridden = visual?.advanced ?? launch.overridden.contains(setting.id)
                    Button {
                        if overridden { app.page = .advanced } else { LookState.shared.show(setting, in: app) }
                    } label: {
                        let chosen = LookWords.label(setting, LookWords.used(setting, values), values)
                        if let visual {
                            row(setting.title, visual.detail, visual.value)
                        } else if app.unavailable(setting) {
                            row(setting.title, "Saved for R7 v0.1.7+", "Unavailable")
                        } else if overridden {
                            row(setting.title, "\(setting.page.title) · profile value \(chosen)", "Override in All switches")
                        } else if setting.id == ModMenu.id {
                            row(setting.title, "Controls · On by default in R7 v0.1.7+", chosen)
                        } else {
                            row(setting.title, "\(setting.page.title) · tested with \(LookWords.label(setting, setting.standard, values))", chosen)
                        }
                    }
                    .buttonStyle(RowButton())
                    .accessibilityHint(overridden ? "Opens All switches" : "Goes to this setting")
                    if setting.id != changed.last?.id || !app.profile.extra.isEmpty { Rectangle().fill(Theme.line).frame(height: 1).padding(.leading, 20) }
                }
                if !app.profile.extra.isEmpty {
                    Button { app.page = .advanced } label: { row("Your own lines", Page.advanced.title, "\(app.profile.extra.count)") }.buttonStyle(RowButton())
                }
                // What a start leaves out or adjusts, and why.
                if !notes.isEmpty {
                    Rectangle().fill(Theme.line).frame(height: 1).padding(.leading, 20)
                    list(notes)
                }
            }
        }
    }

    /// What the last start could not do; what the profile itself says stands below already.
    @ViewBuilder private var lastStart: some View {
        let known = app.nextLaunch.notes
        let notes = app.runner.notes.filter { !known.contains($0) }
        if !notes.isEmpty {
            Card("About the last start") {
                list(notes)
                HStack {
                    Spacer()
                    Button("Done") { app.runner.notes = [] }.buttonStyle(QuietButton())
                }
                .padding(.horizontal, 20).padding(.bottom, 14)
            }
        }
    }

    private func list(_ notes: [String]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(notes.enumerated()), id: \.offset) { _, note in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.warn).accessibilityLabel("Note")
                    Text(note).font(.system(size: 13)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 20).padding(.vertical, 14)
    }

    private func row(_ title: String, _ place: String, _ value: String) -> some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.system(size: 14, weight: .medium)).foregroundStyle(Theme.text)
                Text(place).font(.system(size: 12)).foregroundStyle(Theme.faint)
            }
            Spacer(minLength: 12)
            Circle().fill(Theme.accent).frame(width: 7, height: 7).accessibilityHidden(true)
            Text(value).font(.system(size: 14, weight: .semibold)).monospacedDigit().foregroundStyle(Theme.text)
            Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.faint).accessibilityHidden(true)
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 11)
        .contentShape(Rectangle())
    }

    private var quickSettings: some View {
        Card {
            HStack(spacing: 9) {
                Image(systemName: "slider.horizontal.3").font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.faint).accessibilityHidden(true)
                Text("Quick settings")
            }
                .accessibilityAddTraits(.isHeader)
                .font(.system(size: 16, weight: .semibold))
                .padding(.horizontal, 20)
                .frame(height: 58)
            shortcut(Catalogue.outputID)
            RowLine()
            shortcut(Catalogue.renderID)
            RowLine()
            shortcut("frames.mode")
        }
    }

    @ViewBuilder private func shortcut(_ id: String) -> some View {
        if let setting = Catalogue.byID[id] {
            let values = app.profile.values
            let used = LookWords.used(setting, values)
            let value = app.isIdle(setting) ? "Inactive" : LookWords.label(setting, used, values)
            Button { LookState.shared.show(setting, in: app) } label: {
                HStack(spacing: 10) {
                    Text(setting.title).foregroundStyle(Theme.dim).fixedSize()
                    Spacer(minLength: 0)
                    Text(value).fontWeight(.medium).monospacedDigit().lineLimit(1)
                        .foregroundStyle(app.isChanged(setting) ? Theme.accent : Theme.text)
                    chevron
                }
                .font(.system(size: 14))
                .padding(.horizontal, 20)
                .frame(height: 54)
            }
            .buttonStyle(RowButton())
            .accessibilityLabel("Open \(setting.title)")
            .accessibilityValue(value)
            .accessibilityHint("Opens \(setting.title) in \(setting.page.title)")
            .help("\(setting.title) · \(value)")
        }
    }

    private var chevron: some View {
        Image(systemName: "chevron.right").font(.system(size: 11, weight: .bold))
            .foregroundStyle(Theme.faint).accessibilityHidden(true)
    }

    private var lastSession: some View {
        Card {
            Button {
                LookState.shared.sessionID = app.lastSession?.id
                app.page = .sessions
            } label: {
                VStack(alignment: .leading, spacing: 0) {
                    HStack(spacing: 9) {
                        Image(systemName: Page.sessions.symbol).font(.system(size: 14, weight: .medium))
                            .foregroundStyle(Theme.faint).accessibilityHidden(true)
                        Text("Last session")
                        Spacer()
                        chevron
                    }
                    .font(.system(size: 16, weight: .semibold))
                    .frame(height: 58)
                    if let session = app.lastSession {
                        HStack(spacing: 10) {
                            Figure(value: SessionText.length(session.duration), label: "Play time").frame(maxWidth: .infinity, alignment: .leading)
                            Figure(value: SessionText.rate(session.typical), label: "Real FPS")
                                .frame(maxWidth: .infinity, alignment: .leading)
                            if session.shown != nil {
                                Figure(value: SessionText.rate(session.shown), label: "Displayed FPS")
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            } else {
                                Figure(value: SessionText.rate(session.slowest), label: "Slowest 30 s")
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                        if session.points.count > 1 {
                            FrameTrace(session: session).frame(height: 45).padding(.vertical, 15)
                        } else {
                            Text("No frame data recorded.").foregroundStyle(Theme.faint).frame(height: 75)
                        }
                        HStack(spacing: 8) {
                            Tag(text: session.crashed ? "Crashed" : "Ended normally", symbol: session.crashed ? "exclamationmark.triangle.fill" : "checkmark", tone: session.crashed ? .bad : .good)
                            Spacer(minLength: 0)
                            Text(session.start.formatted(.dateTime.month(.abbreviated).day().hour().minute()))
                                .font(.system(size: 12)).foregroundStyle(Theme.dim)
                        }
                    } else {
                        Image(systemName: "gamecontroller").font(.system(size: 32)).foregroundStyle(Theme.selection)
                            .padding(.top, 9).padding(.bottom, 15)
                        Text("No sessions yet").font(.system(size: 16, weight: .semibold))
                        Text("Play time and frame rate will appear here after your first session.")
                            .font(.system(size: 13)).foregroundStyle(Theme.dim).padding(.top, 5)
                    }
                }
                .multilineTextAlignment(.leading)
                .padding(.horizontal, 20)
                .frame(maxWidth: .infinity, minHeight: 222, alignment: .topLeading)
            }
            .buttonStyle(RowButton())
            .accessibilityHint("Shows all sessions")
            .help("View session details · Displayed FPS includes generated frames. The graph shows real FPS.")
        }
    }

    private var systemBar: some View {
        HStack(spacing: 20) {
            Button { app.page = .builds } label: {
                HStack(spacing: 7) {
                    Image(systemName: Page.builds.symbol)
                    Text(app.build.map { "SebMac R7  ·  \($0.title)" } ?? "Choose build").lineLimit(1)
                    chevron
                }
            }
            .buttonStyle(InlineButton())
            .help(app.build.map { $0.name + ($0.commit.isEmpty ? "" : " · Source \($0.commit)") } ?? "Show builds")
            .accessibilityLabel("Choose build")
            .accessibilityValue(app.build?.title ?? "No build")
            .accessibilityHint("Shows all builds")
            Spacer(minLength: 4)
            Button { app.page = .saves } label: {
                HStack(spacing: 6) {
                    Image(systemName: app.preferences.backupBeforePlay ? "checkmark.shield" : "shield.slash")
                    Text(app.preferences.backupBeforePlay ? "Auto-backup on" : "Auto-backup off")
                }
            }
            .buttonStyle(InlineButton())
            .accessibilityLabel("Manage save backups")
            .accessibilityValue(app.preferences.backupBeforePlay ? "Automatic backups on" : "Automatic backups off")
            .help("Manage save backups")
            if let free {
                Label("\(LookWords.size(free)) free", systemImage: "internaldrive")
                    .foregroundStyle(free < Self.enough ? Theme.warn : Theme.faint)
            }
        }
        .font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.faint)
        .padding(.horizontal, 24)
        .frame(height: 52)
    }
}

private struct ProfileButton: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.modifier(PressFeedback(pressed: configuration.isPressed))
    }
}

/// Compact view of the last session's real FPS. Never connect across a loading gap.
private struct FrameTrace: View {
    let session: Session
    var body: some View {
        let segments = SessionChart.thinned(session.points, most: 135)
        Canvas { context, size in
            guard let first = segments.first?.first, let last = segments.last?.last, last.second > first.second else { return }
            let rates = segments.joined().map(\.fps)
            let low = (rates.min() ?? 0) - 1, high = (rates.max() ?? 0) + 1
            for points in segments {
                let line = points.map { point in
                    CGPoint(x: size.width * (point.second - first.second) / (last.second - first.second),
                            y: size.height * (high - point.fps) / (high - low))
                }
                guard let start = line.first, let end = line.last else { continue }
                if line.count == 1 {
                    context.fill(Path(ellipseIn: CGRect(x: start.x - 1.5, y: start.y - 1.5, width: 3, height: 3)), with: .color(Theme.accent))
                    continue
                }
                var curve = Path()
                curve.addLines(line)
                context.stroke(curve, with: .color(Theme.accent), style: StrokeStyle(lineWidth: 1.4, lineCap: .round, lineJoin: .round))
                curve.addLine(to: CGPoint(x: end.x, y: size.height))
                curve.addLine(to: CGPoint(x: start.x, y: size.height))
                context.fill(curve, with: .linearGradient(Gradient(colors: [Theme.accent.opacity(0.15), .clear]),
                                                         startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
            }
        }
        .accessibilityHidden(true)
    }
}
