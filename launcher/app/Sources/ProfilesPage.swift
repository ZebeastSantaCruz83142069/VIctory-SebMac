// SPDX-License-Identifier: GPL-3.0-or-later
// The page "Profiles": presets and the player's own sets of settings.

import AppKit
import SwiftUI
import UniformTypeIdentifiers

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

    private let fitting = Presets.fitting(memory: ThisMac.memory, chip: ThisMac.chip)

    private enum Naming: Equatable { case new, rename(Profile), copy(Profile) }

    var body: some View {
        PageFrame("Profiles", "Choose a preset or save your current settings as a custom profile.") {
            HStack(spacing: 8) {
                Button("Import…", action: importFile).buttonStyle(QuietButton())
                Button("Save as new…") { ask(.new, suggestion: app.profile.builtIn ? "My profile" : app.profile.name) }.buttonStyle(PrimaryButton())
            }
        } content: {
            if let said { message(said) }
            if isEdited { present }
            let own = app.profiles.filter { !$0.builtIn }
            if !own.isEmpty { section("Your profiles", own) }
            section("Presets", Presets.looks)
            section("For your Mac", Presets.chips + Presets.memories, "This is \(LookWords.mac). A chip preset and a memory preset work together.")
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
        .alert("Switch to “\(wanted?.name ?? "")”?", isPresented: Binding { wanted != nil } set: { if !$0 { wanted = nil } }) {
            Button("Switch") { if let wanted { choose(wanted) } }
            Button("Cancel", role: .cancel) {}
        } message: { Text("Switching will discard your edits to “\(app.profile.name)”. Choose “Save as new…” first to keep them.") }
    }

    // MARK: Pieces

    private var present: some View {
        let origin = origin(of: app.profile)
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

    private func section(_ title: String, _ profiles: [Profile], _ note: String = "") -> some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionTitle(text: title).padding(.leading, 3)
            if !note.isEmpty { Text(note).font(.system(size: 13)).foregroundStyle(Theme.dim).padding(.leading, 3) }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 14, alignment: .top), count: 3),
                      alignment: .leading, spacing: 14) {
                ForEach(profiles) { card($0) }
            }
        }
    }

    private func symbol(_ profile: Profile) -> String {
        switch profile.builtIn ? profile.name : "" {
        case "Standard": "checkmark.seal"
        case "More frames": "gauge.with.needle"
        case "Most frames": "bolt"
        case "Best picture": "mountain.2"
        case "Clean picture": "sparkles"
        case "PlayStation controller": "gamecontroller"
        case let name where name.hasSuffix(" chip"): "cpu"
        case let name where name.hasSuffix(" memory"): "memorychip"
        default: Page.profiles.symbol
        }
    }

    private func card(_ profile: Profile) -> some View {
        let used = isUsed(profile)
        let changes = changes(profile)
        let expanded = open.contains(profile.id)
        let shape = RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
        return VStack(alignment: .leading, spacing: 11) {
            HStack(spacing: 6) {
                Image(systemName: symbol(profile)).font(.system(size: 19, weight: .medium))
                    .foregroundStyle(used ? Theme.text : Theme.faint).accessibilityHidden(true)
                if fitting.contains(profile.id) { Tag(text: "Fits this Mac", symbol: "checkmark", tone: .plain) }
                Spacer()
                Menu {
                    if !profile.builtIn { Button("Rename…") { ask(.rename(profile), suggestion: profile.name) } }
                    Button("Duplicate…") { ask(.copy(profile), suggestion: profile.name) }
                    Button("Export…") { export(profile) }
                    if used, Presets.isPart(profile) { Button("Stop using") { use(Presets.dropping(profile, from: app.profile)) } }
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
                if !profile.about.isEmpty {
                    Text(profile.about).font(.system(size: 13)).foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 0)
            HStack(spacing: 6) {
                if used {
                    Label("In use", systemImage: "checkmark.circle.fill")
                        .font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.good)
                        .frame(height: 33)
                } else {
                    Button("Use") { if isEdited { wanted = profile } else { choose(profile) } }
                        .buttonStyle(QuietButton())
                        .accessibilityLabel("Use \(profile.name)")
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

    private func changes(_ profile: Profile) -> [(title: String, value: String)] {
        var found = Catalogue.all.compactMap { setting -> (title: String, value: String)? in
            guard let value = profile.values[setting.id], value != setting.standard else { return nil }
            return (setting.title, LookWords.label(setting, value, profile.values))
        }
        if !profile.extra.isEmpty { found.append(("Lines of your own", "\(profile.extra.count)")) }
        return found
    }

    private func summary(_ profile: Profile) -> String {
        // Each line of the player's own counts, as on the other pages.
        let count = changes(profile).count + max(profile.extra.count - 1, 0)
        return LookWords.count(count)
    }

    /// The saved profile the present one came from. A preset is known by its name too: its identity may change with an update.
    private func origin(of profile: Profile) -> Profile? {
        let known = app.profiles + Presets.pairs
        return known.first { $0.id == profile.id } ?? known.first { $0.builtIn && $0.name == profile.name }
    }

    /// Whether this one is in use as it is, alone or as a part of a pair.
    private func isUsed(_ profile: Profile) -> Bool {
        guard let origin = origin(of: app.profile), isSame(origin, app.profile) else { return false }
        let parts = Presets.parts(origin.id)
        return [origin.id, parts.chip?.id, parts.memory?.id].contains(profile.id)
    }

    private func isSame(_ a: Profile, _ b: Profile) -> Bool { a.values == b.values && a.extra == b.extra }

    /// The present settings are saved in no profile. Untouched standard ones are no loss.
    private var isEdited: Bool { origin(of: app.profile).map { !isSame($0, app.profile) } ?? !(app.profile.values.isEmpty && app.profile.extra.isEmpty) }

    // MARK: Doing

    private func title(_ naming: Naming) -> String {
        switch naming { case .new: "Save the present settings as"; case .rename: "New name"; case .copy: "Name of the copy" }
    }

    private func ask(_ what: Naming, suggestion: String) {
        if case .rename = what { name = suggestion } else { name = ProfileStore.freeName(suggestion, among: app.profiles) }
        naming = what
    }

    private func choose(_ profile: Profile) { use(Presets.using(profile, after: app.profile)) }

    private func use(_ profile: Profile) {
        app.profile = profile
        ProfileStore.saveCurrent(profile)
    }

    private func finishNaming() {
        guard let naming else { return }
        attempt {
            switch naming {
            case .new:
                let made = Profile(name: name, about: app.profile.builtIn ? "" : app.profile.about, values: app.profile.values, extra: app.profile.extra)
                try ProfileStore.save(made)
                reload()
                use(app.profiles.first { $0.id == made.id } ?? made)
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
