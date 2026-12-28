// SPDX-License-Identifier: GPL-3.0-or-later
// A page of settings, drawn from the catalogue.

import SwiftUI
import UniformTypeIdentifiers

struct SettingsPage: View {
    let page: Page
    @Environment(AppModel.self) private var app
    @State private var asking = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var settings: [Setting] { Catalogue.all.filter { $0.page == page } }

    /// The headings in the catalogue's order.
    private var groups: [String] {
        settings.reduce(into: []) { if !$0.contains($1.group) { $0.append($1.group) } }
    }

    var body: some View {
        let changed = settings.count(where: app.isChanged)
        ScrollViewReader { place in
            PageFrame(page.title, LookWords.about(page)) {
                if changed > 0 {
                    Button("Reset page") { if changed > 1 { asking = true } else { app.reset(page) } }
                        .buttonStyle(QuietButton())
                }
            } content: {
                ForEach(groups, id: \.self) { group in
                    Card(group) {
                        let rows = settings.filter { $0.group == group }
                        ForEach(rows) { setting in
                            SettingRow(setting: setting).id(setting.id)
                            if setting.id != rows.last?.id { Rectangle().fill(Theme.line).frame(height: 1).padding(.leading, 20) }
                        }
                    }
                }
                if page == .start { LauncherPreferences() }
            }
            .task(id: LookState.shared.target) {
                guard let target = LookState.shared.target, settings.contains(where: { $0.id == target }) else { return }
                // The page has to stand before it can scroll.
                try? await Task.sleep(for: .milliseconds(60))
                guard !Task.isCancelled else { return }
                withAnimation(Theme.motion(reduceMotion)) { place.scrollTo(target, anchor: .center) }
                try? await Task.sleep(for: .seconds(2))
                if LookState.shared.target == target { withAnimation(Theme.motion(reduceMotion)) { LookState.shared.target = nil } }
            }
        }
        .confirmationDialog("Reset \(changed) settings?", isPresented: $asking) {
            Button("Reset page") { app.reset(page) }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This restores the tested values on this page only.")
        }
    }
}

struct SettingRow: View {
    let setting: Setting
    @Environment(AppModel.self) private var app

    var body: some View {
        if setting.id == ModMenu.id {
            modMenu
        } else {
            standardRow
        }
    }

    /// Only the launch toggle belongs to the profile. All live adjustments happen in the game.
    private var modMenu: some View {
        let launch = app.nextLaunch
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 16) {
                Text(setting.title).font(.system(size: 15, weight: .semibold))
                Spacer(minLength: 8)
                if launch.modMenu == .unavailable {
                    Tag(text: "Unavailable", symbol: "info.circle")
                    Button("Choose build") { app.page = .builds }.buttonStyle(QuietButton())
                } else if launch.hasModMenuOverride {
                    Button("Review override") {
                        LookState.shared.switchSearch = ModMenu.name
                        app.page = .advanced
                    }
                    .buttonStyle(QuietButton())
                } else {
                    control(launch.modMenu == .enabled ? "1" : "0", [])
                }
            }
            if launch.modMenu == .unavailable {
                Text(ModMenu.requirement).foregroundStyle(Theme.dim)
            } else {
                if launch.hasModMenuOverride {
                    Text("A line in All switches controls the overlay. Remove it to use the toggle.").foregroundStyle(Theme.warn)
                } else {
                    Text("This switch applies at the next launch. It’s on by default in supported R7 builds starting with v0.1.7.").foregroundStyle(Theme.dim)
                }
                if launch.modMenu == .enabled {
                    Text(setting.help).foregroundStyle(Theme.dim)
                } else {
                    Text(LookWords.modMenuTip(launch.modMenu)).foregroundStyle(Theme.dim)
                }
                line(setting.note, "keyboard")
                line(LookWords.modMenuOptions, "slider.horizontal.3")
            }
        }
        .font(.system(size: 13))
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 20)
        .padding(.vertical, 16)
        .background(Theme.accent.opacity(LookState.shared.target == setting.id ? 0.13 : 0),
                    in: RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
        .accessibilityElement(children: .contain)
    }

    private var standardRow: some View {
        let values = app.profile.values, wanted = app.value(setting), changed = app.isChanged(setting)
        // The row shows what a start will use, which can differ from what was chosen.
        let value = LookWords.used(setting, values)
        let unavailable = app.unavailable(setting)
        let idle = unavailable ? "Requires a compatible R7 runtime, v0.1.7 or later" : LookWords.idle(setting, values)
        let options = Catalogue.options(setting, values)
        return HStack(alignment: .center, spacing: 32) {
            VStack(alignment: .leading, spacing: 5) {
                Text(setting.title).font(.system(size: 15, weight: .semibold)).foregroundStyle(idle == nil ? Theme.text : Theme.faint)
                Text(setting.help).font(.system(size: 13)).foregroundStyle(idle == nil ? Theme.dim : Theme.faint)
                if let note = options.first(where: { $0.value == value })?.note, !note.isEmpty { line(note, "checkmark.seal") }
                if !setting.note.isEmpty { line(setting.note, "info.circle") }
                if value != wanted { line("\(LookWords.label(setting, wanted, values)) does not fit this output size, so the nearest one is used.", "exclamationmark.triangle") }
                if unavailable, let idle {
                    Button { app.page = .builds } label: {
                        Label(idle, systemImage: "arrow.up.right")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.selection)
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint("Choose a build")
                } else if let idle, let required = LookWords.blocking(setting, values) {
                    Button { LookState.shared.show(required, in: app) } label: {
                        HStack(alignment: .firstTextBaseline, spacing: 6) {
                            Image(systemName: "lock").font(.system(size: 11, weight: .medium))
                            Text(idle).font(.system(size: 12))
                            Image(systemName: "arrow.up.right").font(.system(size: 10, weight: .semibold))
                        }
                        .multilineTextAlignment(.leading)
                        .foregroundStyle(Theme.selection)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Go to \(required.title)")
                    .accessibilityHint(idle)
                }
                if changed {
                    HStack(spacing: 8) {
                        if !setting.isTried(value) { Tag(text: "Not tried yet", symbol: "questionmark.circle", tone: .warn) }
                        Button("Reset to \(LookWords.label(setting, setting.standard, values))") { app.set(setting, setting.standard) }
                            .buttonStyle(LinkButton())
                            .accessibilityLabel("Put \(setting.title) back to \(LookWords.label(setting, setting.standard, values))")
                    }
                    .padding(.top, 4)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            control(value, options)
                .frame(maxWidth: 330, alignment: .trailing)
                .disabled(idle != nil)
                .opacity(idle == nil ? 1 : 0.6)
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 16)
        .background(Theme.accent.opacity(LookState.shared.target == setting.id ? 0.13 : 0),
                    in: RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
        .overlay(alignment: .leading) {
            if changed { Capsule(style: .circular).fill(Theme.accent).frame(width: 3).padding(.vertical, 16).padding(.leading, 7) }
        }
        .accessibilityElement(children: .contain)
    }

    private func line(_ text: String, _ symbol: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: symbol).font(.system(size: 11, weight: .medium)).accessibilityHidden(true)
            Text(LookWords.whole(text)).font(.system(size: 12))
        }
        .foregroundStyle(Theme.faint)
    }

    @ViewBuilder private func control(_ value: String, _ options: [Option]) -> some View {
        switch setting.kind {
        case .toggle:
            Toggle(setting.title, isOn: Binding(get: { value == "1" }, set: { app.set(setting, $0 ? "1" : "0") }))
                .toggleStyle(LookSwitch(changed: value != setting.standard))
        case .choice:
            // Side by side while the words fit beside the text.
            if options.count <= 4, options.reduce(0, { $0 + $1.label.count + 4 }) <= 38 {
                // Without effect it is shown without the colour of a change, which could not be read when dimmed.
                LookSegments(title: setting.title, options: options, value: value, standard: app.isIdle(setting) ? value : setting.standard) { app.set(setting, $0) }
            } else {
                LookMenu(title: setting.title, shown: LookWords.label(setting, value, app.profile.values), options: options, value: value, standard: setting.standard) { app.set(setting, $0) }
            }
        case .slider(let range, let step, let unit):
            LookSlider(title: setting.title, range: range, step: step, unit: unit, standard: setting.standard, value: value) { app.set(setting, $0) }
                .frame(width: 270)
        }
    }
}

/// A button that reads as part of the text beside it.
struct LinkButton: ButtonStyle {
    @State private var over = false
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 4) {
            Image(systemName: "arrow.uturn.backward").font(.system(size: 10, weight: .semibold))
            configuration.label.font(.system(size: 12, weight: .medium)).underline(over)
        }
        .foregroundStyle(Theme.text)
        .opacity(configuration.isPressed ? 0.7 : 1)
        .contentShape(Rectangle())
        .onHover { over = $0 }
    }
}

/// What the launcher itself does; kept apart from the profiles.
private struct LauncherPreferences: View {
    @Environment(AppModel.self) private var app
    @State private var choosing = false
    @State private var choosingTables = false
    @State private var problem: String?

    private var folder: URL { app.preferences.gameFolder.isEmpty ? Paths.defaultGame : URL(fileURLWithPath: app.preferences.gameFolder) }

    private static func holdsGame(_ folder: URL) -> Bool {
        let game = (folder / "game_scarlett_master.exe").resolvingSymlinksInPath()
        guard let info = try? game.resourceValues(forKeys: [.isRegularFileKey, .isReadableKey, .fileSizeKey]) else { return false }
        return info.isRegularFile == true && info.isReadable == true && (info.fileSize ?? 0) > 0
    }

    var body: some View {
        @Bindable var app = app
        Card("This launcher") {
            row("Hide while you play", "Hide the launcher when the game opens and show it again when you quit.") {
                Toggle("Hide while you play", isOn: $app.preferences.hideWhilePlaying).toggleStyle(LookSwitch())
            }
            line
            row("Back up the saves before every start", "Create a backup only when your saves have changed.") {
                Toggle("Back up the saves before every start", isOn: $app.preferences.backupBeforePlay).toggleStyle(LookSwitch())
            }
            if app.preferences.backupBeforePlay {
                line
                row("Backups to keep", "Older automatic backups are removed. Manual backups stay until you delete them.") {
                    LookSegments(title: "Backups to keep", options: ["5", "10", "20", "50"].map { Option(value: $0, label: $0) }, value: "\(app.preferences.keepBackups)", standard: "\(app.preferences.keepBackups)") {
                        app.preferences.keepBackups = Int($0) ?? 10
                    }
                }
            }
        }
        .onChange(of: app.preferences) { app.savePreferences() }
        Card("The game") {
            let found = Self.holdsGame(folder)
            HStack(alignment: .center, spacing: 32) {
                VStack(alignment: .leading, spacing: 6) {
                    Text("The game's folder").font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.text)
                    Text(app.preferences.gameFolder.isEmpty ? "Use the selected build’s default folder" : folder.path.replacingOccurrences(of: Paths.home.path, with: "~"))
                        .font(.system(size: 12)).foregroundStyle(Theme.dim).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                    if !app.preferences.gameFolder.isEmpty {
                        Tag(text: found ? "Game found" : "Game missing from this folder", symbol: found ? "checkmark" : "exclamationmark.triangle", tone: found ? .good : .bad)
                    } else {
                        Text("New R7 builds use ~/Games/VIctory/game-view").font(.caption).foregroundStyle(Theme.dim)
                    }
                    if let problem { Text(problem).font(.system(size: 12)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                VStack(alignment: .trailing, spacing: 8) {
                    Button("Choose a folder…") { choosing = true }.buttonStyle(QuietButton())
                    if !app.preferences.gameFolder.isEmpty {
                        Button("Use the usual place") { app.preferences.gameFolder = ""; problem = nil }.buttonStyle(LinkButton())
                    }
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 16)
        }
        .fileImporter(isPresented: $choosing, allowedContentTypes: [.folder]) { answer in
            guard case .success(let url) = answer else { return }
            if Self.holdsGame(url) {
                app.preferences.gameFolder = url.path
                problem = nil
            } else {
                problem = "Choose the folder containing a readable, nonempty game_scarlett_master.exe."
            }
        }
        Card("Packed textures") {
            let automatic = app.preferences.tablesFile.isEmpty
            row("BCPack texture tables", automatic
                ? "Looks for bcpack-tables.bin in local R7 builds and Application Support. You can also choose your own file."
                : app.preferences.tablesFile.replacingOccurrences(of: Paths.home.path, with: "~")) {
                VStack(alignment: .trailing, spacing: 8) {
                    Button("Choose file…") { choosingTables = true }
                        .buttonStyle(QuietButton())
                        .accessibilityLabel("Choose BCPack file")
                    if !automatic {
                        Button("Use automatic lookup") { app.preferences.tablesFile = "" }.buttonStyle(LinkButton())
                    }
                }
            }
            Text("The launcher checks the file before each start and leaves it in place.")
                .font(.caption).foregroundStyle(Theme.dim)
                .padding(.horizontal, 20).padding(.bottom, 16)
        }
        .fileImporter(isPresented: $choosingTables, allowedContentTypes: [.data]) { answer in
            if case .success(let url) = answer { app.preferences.tablesFile = url.path }
        }
    }

    private var line: some View { Rectangle().fill(Theme.line).frame(height: 1).padding(.leading, 20) }

    private func row(_ title: String, _ help: String, @ViewBuilder control: () -> some View) -> some View {
        HStack(alignment: .center, spacing: 32) {
            VStack(alignment: .leading, spacing: 5) {
                Text(title).font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.text)
                Text(help).font(.system(size: 13)).foregroundStyle(Theme.dim)
            }
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            control()
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 16)
    }
}
