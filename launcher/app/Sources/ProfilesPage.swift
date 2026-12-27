// SPDX-License-Identifier: GPL-3.0-or-later
// The page "Profiles": presets and the player's own sets of settings.

import AppKit
import SwiftUI
import UniformTypeIdentifiers

extension LookWords {
    /// Show the build limitation in both the picker and collapsed preset cards.
    @MainActor
    static func profileAbout(_ profile: Profile, in app: AppModel) -> String {
        guard profile.builtIn, profile.values.contains(where: { entry in
            guard entry.value == "1", let setting = Catalogue.byID[entry.key] else { return false }
            return Catalogue.visualRequest(for: setting) != nil && app.unavailable(setting)
        }) else { return profile.about }
        return "This build skips 1440p upscaling and contact shading. " + profile.about
    }
}

struct ProfilesPage: View {
    @Environment(AppModel.self) private var app
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var naming: Naming?
    @State private var name = ""
    @State private var deleting: Profile?
    /// A profile the player chose while the present settings are saved nowhere.
    @State private var wanted: Profile?
    @State private var open: Set<UUID> = []
    @State private var said: (title: String, lines: [String], good: Bool)?

    private let suggested = Presets.suggested(memory: ThisMac.memory, chip: ThisMac.chip)

    private enum Naming: Equatable { case new, rename(Profile), copy(Profile) }

    var body: some View {
        PageFrame("Profiles", "Choose a preset or save your current settings as a custom profile.") {
            HStack(spacing: 8) {
                Button("Import…", action: importFile).buttonStyle(QuietButton())
                Button("Save as new…") { ask(.new, suggestion: app.profile.builtIn ? "My profile" : app.profile.name) }.buttonStyle(PrimaryButton())
            }
        } content: {
            if let said { message(said) }
            if app.profileIsEdited { present }
            let own = app.profiles.filter { !$0.builtIn }
            if !own.isEmpty { section("Your profiles", own) }
            section("Presets", Presets.looks)
            section("Chip presets", Presets.chips,
                    "\(LookWords.mac). Suggestions match the model name and never apply automatically. Only an M1 Max is available for testing. You can pair one chip with one memory preset. A regular or custom profile replaces both.",
                    columns: 2)
            section("Memory presets", Presets.memories,
                    LookWords.memoryHelp(ThisMac.memory) + " Memory presets adjust caching and buffers. To trade distant detail for lower memory use, try “Texture detail by distance” in Graphics.")
        }
        .alert(naming.map(title) ?? "", isPresented: Binding { naming != nil } set: { if !$0 { naming = nil } }) {
            TextField("Name", text: $name)
            Button("Save", action: finishNaming).disabled(name.allSatisfy(\.isWhitespace))
            Button("Cancel", role: .cancel) {}
        }
        .alert("Delete “\(deleting?.name ?? "")”?", isPresented: Binding { deleting != nil } set: { if !$0 { deleting = nil } }) {
            Button("Delete", role: .destructive) { if let deleting { delete(deleting) } }
            Button("Cancel", role: .cancel) {}
        } message: { Text("The profile is removed for good. Export it first if you may want it again. The settings in use do not change.") }
        .alert("Switch to “\(wanted?.name ?? "")”?", isPresented: Binding(get: { wanted != nil }, set: { if !$0 { wanted = nil } }), presenting: wanted) { target in
            Button("Switch") { use(target) }
            Button("Cancel", role: .cancel) {}
        } message: { _ in Text("Switching will discard your edits to “\(app.profile.name)”. Choose “Save as new…” first to keep them.") }
    }

    // MARK: Pieces

    private var present: some View {
        let origin = app.profileOrigin
        return Card("Current settings") {
            HStack(spacing: 16) {
                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 8) {
                        Text(app.profile.name).font(.system(size: 18, weight: .semibold)).foregroundStyle(Theme.text)
                        Tag(text: "Unsaved edits", symbol: "pencil", tone: .changed)
                    }
                    Text(summary(app.profile)).font(.system(size: 13)).foregroundStyle(Theme.dim)
                }
                Spacer(minLength: 12)
                if let origin {
                    Button("Undo changes") { use(origin) }.buttonStyle(QuietButton())
                    if !origin.builtIn { Button("Save changes", action: saveChanges).buttonStyle(QuietButton()) }
                }
            }
            .padding(20)
        }
    }

    private func section(_ title: String, _ profiles: [Profile], _ note: String = "", columns: Int = 3) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionTitle(text: title).padding(.leading, 3)
            if !note.isEmpty { Text(note).font(.system(size: 13)).foregroundStyle(Theme.dim).padding(.leading, 3) }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 14, alignment: .top), count: columns),
                      alignment: .leading, spacing: 14) {
                ForEach(profiles) { card($0) }
            }
        }
    }

    private func symbol(_ profile: Profile) -> String {
        if Presets.chips.contains(where: { $0.id == profile.id }) { return "cpu" }
        return switch profile.builtIn ? profile.name : "" {
        case "Standard": "checkmark.seal"
        case "More frames": "gauge.with.needle"
        case "Most frames": "bolt"
        case "Best picture": "mountain.2"
        case "Clean picture": "sparkles"
        case "PlayStation controller": "gamecontroller"
        case let name where name.hasSuffix(" memory"): "memorychip"
        default: Page.profiles.symbol
        }
    }

    private func card(_ profile: Profile) -> some View {
        let used = app.uses(profile)
        let changes = changes(profile)
        let expanded = open.contains(profile.id)
        let shape = RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
        return VStack(alignment: .leading, spacing: 11) {
            HStack(spacing: 6) {
                Image(systemName: symbol(profile)).font(.system(size: 19, weight: .medium))
                    .foregroundStyle(used ? Theme.text : Theme.faint).accessibilityHidden(true)
                if suggested.contains(profile.id) { Tag(text: "Suggested", symbol: "lightbulb", tone: .plain) }
                Spacer()
                Menu {
                    if !profile.builtIn { Button("Rename…") { ask(.rename(profile), suggestion: profile.name) } }
                    Button("Duplicate…") { ask(.copy(profile), suggestion: profile.name) }
                    Button("Export…") { export(profile) }
                    if !profile.builtIn {
                        Divider()
                        Button("Delete…") { deleting = profile }
                    }
                } label: { MoreSign().frame(width: 30, height: 26).contentShape(Rectangle()) }
                    .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden)
                    .accessibilityLabel("More options for \(profile.name)").help("Profile options")
            }
            VStack(alignment: .leading, spacing: 6) {
                Text(profile.name).font(.system(size: 16, weight: .semibold)).lineLimit(2)
                    .help(profile.name)
                let about = LookWords.profileAbout(profile, in: app)
                if !about.isEmpty {
                    Text(about).font(.system(size: 13)).foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 0)
            HStack(spacing: 6) {
                if used && Presets.isPart(profile) {
                    Button("Stop using") { choose(profile) }
                        .buttonStyle(QuietButton())
                        .accessibilityLabel("Stop using \(profile.name)")
                        .help("Stop using \(profile.name) and switch to \(app.selection(profile).name)")
                } else if used {
                    Label("In use", systemImage: "checkmark.circle.fill")
                        .font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.good)
                        .frame(height: 33)
                } else {
                    Button("Use") { choose(profile) }
                        .buttonStyle(QuietButton())
                        .accessibilityLabel("Use \(profile.name)")
                        .help("Switch to \(app.selection(profile).name)")
                }
                Spacer(minLength: 0)
                if !changes.isEmpty {
                    let count = profile.changes
                    Button {
                        withAnimation(Theme.motion(reduceMotion)) {
                            if open.remove(profile.id) == nil { open.insert(profile.id) }
                        }
                    } label: {
                        HStack(spacing: 5) {
                            Text(count == 1 ? "1 change" : "\(count) changes")
                            Image(systemName: "chevron.down").font(.system(size: 10, weight: .bold))
                                .rotationEffect(.degrees(expanded ? 180 : 0))
                        }
                        .font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.dim)
                        .frame(height: 32).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("\(expanded ? "Hide" : "Show") changes for \(profile.name)")
                }
            }
            if expanded {
                RowLine(inset: 0)
                ForEach(changes, id: \.title) { change in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text(change.title).foregroundStyle(Theme.dim)
                        Spacer(minLength: 0)
                        Text(change.value).monospacedDigit().multilineTextAlignment(.trailing)
                    }
                    .font(.system(size: 12)).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .padding(17)
        .frame(maxWidth: .infinity, minHeight: 200, alignment: .topLeading)
        .background(Theme.panel, in: shape)
        .overlay(shape.strokeBorder(used ? Theme.good.opacity(0.38) : Theme.line))
    }

    private func message(_ said: (title: String, lines: [String], good: Bool)) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: said.good ? "checkmark.circle.fill" : "exclamationmark.triangle.fill").foregroundStyle(said.good ? Theme.good : Theme.warn)
            VStack(alignment: .leading, spacing: 4) {
                Text(said.title).font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.text)
                ForEach(said.lines, id: \.self) { Text($0).font(.system(size: 12)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true) }
            }
            Spacer(minLength: 8)
            Button { self.said = nil } label: { Image(systemName: "xmark") }.buttonStyle(.plain).foregroundStyle(Theme.dim).accessibilityLabel("Close")
        }
        .padding(14)
        .background(Theme.raised, in: RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
    }

    // MARK: What a profile holds

    /// Each card describes its own saved choices, independently of the active profile.
    @MainActor
    static func savedValue(_ setting: Setting, values: Values, in app: AppModel) -> String? {
        guard let value = values[setting.id], value != setting.standard else { return nil }
        let label = LookWords.label(setting, value, values)
        guard Catalogue.visualRequest(for: setting) != nil else { return label }
        return app.unavailable(setting) ? "\(label) · unavailable here" : "\(label) · saved"
    }

    private func changes(_ profile: Profile) -> [(title: String, value: String)] {
        var found = Catalogue.all.compactMap { setting -> (title: String, value: String)? in
            guard let value = Self.savedValue(setting, values: profile.values, in: app) else { return nil }
            return (setting.title, value)
        }
        if !profile.extra.isEmpty { found.append(("Lines of your own", "\(profile.extra.count)")) }
        return found
    }

    private func summary(_ profile: Profile) -> String {
        // Each line of the player's own counts, as on the other pages.
        let count = changes(profile).count + max(profile.extra.count - 1, 0)
        return LookWords.count(count)
    }

    // MARK: Doing

    private func title(_ naming: Naming) -> String {
        switch naming { case .new: "Save the present settings as"; case .rename: "New name"; case .copy: "Name of the copy" }
    }

    private func ask(_ what: Naming, suggestion: String) {
        if case .rename = what { name = suggestion } else { name = ProfileStore.freeName(suggestion, among: app.profiles) }
        naming = what
    }

    private func choose(_ profile: Profile) {
        let target = app.selection(profile)
        if app.profileIsEdited { wanted = target } else { use(target) }
    }

    private func use(_ profile: Profile) {
        attempt { try app.activateProfile(profile) }
    }

    private func finishNaming() {
        guard let naming else { return }
        attempt {
            switch naming {
            case .new:
                let made = Profile(name: name, about: app.profile.builtIn ? "" : app.profile.about, values: app.profile.values, extra: app.profile.extra)
                try ProfileStore.save(made)
                reload()
                try app.activateProfile(app.profiles.first { $0.id == made.id } ?? made)
            case .rename(var profile):
                let used = app.profile.id == profile.id
                profile.name = name
                try ProfileStore.save(profile)
                reload()
                if used, let saved = app.profiles.first(where: { $0.id == profile.id }) {
                    app.profile.name = saved.name
                    ProfileStore.saveCurrent(app.profile)
                }
            case .copy(let profile):
                try ProfileStore.save(Profile(name: name, about: profile.about, values: profile.values, extra: profile.extra))
                reload()
            }
        }
    }

    private func saveChanges() {
        attempt {
            try ProfileStore.save(app.profile)
            reload()
        }
    }

    private func delete(_ profile: Profile) {
        attempt {
            try ProfileStore.delete(profile)
            reload()
        }
    }

    private func reload() { app.profiles = ProfileStore.all() }

    private func attempt(_ work: () throws -> Void) {
        do { try work(); said = nil } catch { said = (error.localizedDescription, [], false) }
    }

    private func export(_ profile: Profile) {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = profile.name.replacingOccurrences(of: "/", with: "-") + "." + ProfileStore.fileExtension
        panel.canCreateDirectories = true
        guard panel.runModal() == .OK, let file = panel.url else { return }
        attempt { try ProfileStore.export(profile, to: file) }
    }

    private func importFile() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [UTType(filenameExtension: ProfileStore.fileExtension) ?? .json, .json]
        panel.message = "Choose a profile (.\(ProfileStore.fileExtension))"
        guard panel.runModal() == .OK, let file = panel.url else { return }
        do {
            let result = try ProfileStore.read(import: file, among: app.profiles)
            try ProfileStore.save(result.profile)
            reload()
            said = ("“\(result.profile.name)” is in your profiles. It is not in use yet.", result.notes, true)
        } catch { said = (error.localizedDescription, ["Nothing was imported."], false) }
    }
}
