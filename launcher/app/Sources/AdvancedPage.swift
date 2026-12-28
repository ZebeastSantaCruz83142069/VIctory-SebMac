// SPDX-License-Identifier: GPL-3.0-or-later
// The page "All switches": the whole list with a search, and the player's own lines.

import AppKit
import SwiftUI

struct AdvancedPage: View {
    @Environment(AppModel.self) private var app
    /// Its own search: the one in the sidebar looks through the settings.
    @State private var search = ""
    @State private var filter: Switch.State?
    @State private var open: String?
    @State private var showStart = false
    @State private var removing = false

    // Check build support only. Custom lines can override profile controls.
    static func requirement(for name: String, in build: Build?) -> String? {
        if name == ModMenu.name && !ModMenu.available(in: build) { return ModMenu.requirement }
        if Compose.needsMaxVisuals(name) && build?.supportsMaxVisuals != true {
            return "Choose a compatible R7 build, v0.1.7 or later, to use this switch."
        }
        return nil
    }

    static func lineProblem(_ line: String, in build: Build?) -> String? {
        switch OwnLine.parse(line) {
        case .env(let key, _), .unset(let key): requirement(for: key, in: build)
        default: OwnLine.problem(line)
        }
    }

    var body: some View {
        let build = app.build
        let present = present
        let found = Switches.find(search, filter, among: Switches.all)
        PageFrame("All switches", "Custom switches override profile settings. Remove a line to undo its override.") {
            Button("Preview launch") { showStart = true }.buttonStyle(QuietButton())
        } content: {
            OwnLines(removing: $removing)
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 10) {
                    HStack(spacing: 8) {
                        Image(systemName: "magnifyingglass").foregroundStyle(Theme.faint)
                        TextField("Search", text: $search, prompt: Text(verbatim: "")).textFieldStyle(.plain).foregroundStyle(Theme.text).accessibilityLabel("Search")
                            .background(alignment: .leading) {
                                if search.isEmpty { Text("Search switches by name or description").foregroundStyle(Theme.faint).accessibilityHidden(true) }
                            }
                        if !search.isEmpty {
                            Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                                .buttonStyle(.plain).foregroundStyle(Theme.faint).accessibilityLabel("Clear the search")
                        }
                    }
                    .font(.system(size: 13))
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
                    .background(Theme.panel, in: RoundedRectangle(cornerRadius: 9))
                    .overlay(RoundedRectangle(cornerRadius: 9).strokeBorder(Theme.line))
                    LookMenu(
                        title: "Show", shown: filter?.title ?? "All", options: [Option(value: "", label: "All")] + Switch.State.allCases.map { Option(value: $0.rawValue, label: $0.title) },
                        value: filter?.rawValue ?? "") { filter = Switch.State(rawValue: $0) }
                }
                Text(found.count == Switches.all.count ? "\(found.count) switches" : "\(found.count) of \(Switches.all.count) switches")
                    .font(.system(size: 12)).monospacedDigit().foregroundStyle(Theme.faint)
                // Lazy: there are hundreds of rows.
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(found) { item in
                        if let requirement = Self.requirement(for: item.name, in: build) {
                            VStack(alignment: .leading, spacing: 5) {
                                Text(item.name).font(.system(size: 12, weight: .semibold, design: .monospaced))
                                Text(requirement).font(.system(size: 12)).foregroundStyle(Theme.dim)
                            }
                            .padding(16)
                        } else {
                            SwitchRow(item: item, present: present[item.name] ?? .build, isOpen: open == item.name) {
                                open = open == item.name ? nil : item.name
                            }
                        }
                        if item.id != found.last?.id { RowLine(inset: 16) }
                    }
                }
                .background(Theme.panel, in: RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).strokeBorder(Theme.line))
                if found.isEmpty {
                    Text("No matching switches. Try a shorter search or clear the filter.").font(.system(size: 13)).foregroundStyle(Theme.dim)
                }
            }
        }
        .onChange(of: LookState.shared.switchSearch, initial: true) {
            if let text = LookState.shared.switchSearch { search = text; LookState.shared.switchSearch = nil }
        }
        .sheet(isPresented: $showStart) { StartSheet() }
        .alert("Remove all your lines?", isPresented: $removing) {
            Button("Remove all", role: .destructive) {
                app.profile.extra = []
                ProfileStore.saveCurrent(app.profile)
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text("The settings on the other pages stay as they are.") }
    }

    /// What the next start gives each switch that differs from the build.
    private var present: [String: SwitchRow.Present] {
        var found: [String: SwitchRow.Present] = [:]
        for change in app.nextLaunch.changes {
            switch change {
            case .env(let name, let value): found[name] = .set(value)
            case .unset(let name): found[name] = .away
            case .xml: break
            }
        }
        return found
    }
}

/// The player's lines, each with the reason when it cannot be used.
private struct OwnLines: View {
    @Environment(AppModel.self) private var app
    @Binding var removing: Bool
    @State private var fresh = ""

    var body: some View {
        Card("Your lines") {
            if app.profile.extra.isEmpty {
                Text("Choose a switch below or enter a custom override.").font(.system(size: 13)).foregroundStyle(Theme.dim).padding(.horizontal, 16).padding(.top, 14)
            }
            ForEach(app.profile.extra.indices, id: \.self) { index in
                line(Binding { index < app.profile.extra.count ? app.profile.extra[index] : "" } set: { new in
                    guard index < app.profile.extra.count else { return }
                    app.profile.extra[index] = new
                    ProfileStore.saveCurrent(app.profile)
                }, label: "Line \(index + 1)") {
                    Button {
                        guard index < app.profile.extra.count else { return }
                        app.profile.extra.remove(at: index)
                        ProfileStore.saveCurrent(app.profile)
                    } label: { Image(systemName: "minus.circle") }
                        .buttonStyle(.plain).foregroundStyle(Theme.dim).accessibilityLabel("Remove line \(index + 1)")
                }
            }
            line($fresh, label: "New line", hint: "NAME=value, or -NAME to take a switch away") {
                Button("Add", action: add).buttonStyle(QuietButton()).disabled(!canAdd)
            }
            .onSubmit(add)
            .padding(.bottom, 4)
            if !app.profile.extra.isEmpty {
                RowLine(inset: 0)
                HStack {
                    Spacer()
                    Button("Remove all") { removing = true }.buttonStyle(QuietButton())
                }
                .padding(12)
            }
        }
    }

    // Keep saved lines visible and removable when changing builds. Gate both Add and Return.
    private var canAdd: Bool { AdvancedPage.lineProblem(fresh, in: app.build) == nil }

    private func add() {
        guard canAdd else { return }
        app.profile.extra.append(fresh.trimmingCharacters(in: .whitespaces))
        ProfileStore.saveCurrent(app.profile)
        fresh = ""
    }

    private func line(_ text: Binding<String>, label: String, hint: String = "", @ViewBuilder end: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 10) {
                EntryField(label: label, hint: hint, isCode: true, text: text)
                end()
            }
            if !text.wrappedValue.isEmpty, let problem = AdvancedPage.lineProblem(text.wrappedValue, in: app.build) {
                Label(problem, systemImage: "exclamationmark.triangle").font(.system(size: 12)).foregroundStyle(Theme.warn)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }
}

/// One switch: closed, what it does and its value; open, where it can be set.
struct SwitchRow: View {
    enum Present: Equatable {
        /// As the build has it.
        case build
        case set(String)
        case away
    }

    let item: Switch
    let present: Present
    let isOpen: Bool
    let toggle: () -> Void
    @Environment(AppModel.self) private var app
    @State private var text = ""

    private var value: String? {
        switch present { case .build: item.installed; case .set(let value): value; case .away: nil }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button(action: toggle) {
                HStack(alignment: .top, spacing: 14) {
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 8) {
                            Text(item.name).font(.system(size: 12, weight: .semibold, design: .monospaced)).foregroundStyle(Theme.text)
                            Tag(text: item.state.title, symbol: item.state.symbol, tone: item.state == .used ? .good : item.state == .refuted ? .warn : .plain)
                            if item.isKept { Tag(text: "Set by the launcher", symbol: "lock") }
                        }
                        Text(what).font(.system(size: 12)).foregroundStyle(Theme.dim).multilineTextAlignment(.leading)
                            .lineLimit(isOpen ? nil : 2).fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 12)
                    Text(item.isKept ? "" : value.map { $0.isEmpty ? "empty" : $0 } ?? "not set")
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(present != .build ? Theme.accent : value == nil ? Theme.faint : Theme.text)
                        .lineLimit(1).truncationMode(.tail)
                        .frame(maxWidth: 200, minHeight: 21, alignment: .trailing)
                    Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.faint)
                        .rotationEffect(.degrees(isOpen ? 90 : 0)).frame(minHeight: 21)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 11)
                .contentShape(Rectangle())
            }
            .buttonStyle(RowButton())
            .accessibilityLabel("\(item.name), \(item.state.title), \(item.isKept ? "set by the launcher" : value.map { $0.isEmpty ? "empty" : $0 } ?? "not set"). \(what)")
            .accessibilityHint(isOpen ? "Closes" : "Shows where it can be set")
            if isOpen { details }
        }
    }

    private var what: String {
        if item.what.isEmpty { return "No description available. Defined in \(item.place)." }
        return item.quoted == true ? "Note in the source: \(item.what)" : item.what
    }

    private var details: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let note = item.note { Label(note, systemImage: "info.circle").foregroundStyle(Theme.text) }
            if let values = item.values, !values.isEmpty { fact("Takes", values.joined(separator: ", ")) }
            if !item.isKept { fact("This build", item.installed.map { $0.isEmpty ? "empty" : $0 } ?? "not set") }
            if !item.what.isEmpty { fact("Read in", item.place) }
            if !item.isKept {
                HStack(spacing: 10) {
                    if let choices = item.choices {
                        ForEach(choices, id: \.self) { choice in
                            Button(choice) { set(choice) }.buttonStyle(QuietButton()).disabled(value == choice)
                        }
                    }
                    EntryField(label: "Value", hint: item.choices == nil ? "New value" : "Another value", isCode: true, text: $text)
                        .frame(maxWidth: 200)
                        .onSubmit { set(text) }
                    Button("Set") { set(text) }.buttonStyle(QuietButton()).disabled(text.isEmpty || !OwnLine.isValue(text))
                    if item.installed != nil {
                        Button("Leave it out") { put(.unset(item.name)) }.buttonStyle(QuietButton()).disabled(present == .away)
                    }
                    Spacer(minLength: 0)
                    if hasLine { Button("Remove my line") { put(nil) }.buttonStyle(QuietButton()) }
                }
                if !text.isEmpty, !OwnLine.isValue(text) {
                    Label("The value has a character that is not allowed.", systemImage: "exclamationmark.triangle").foregroundStyle(Theme.warn)
                }
            }
        }
        .font(.system(size: 12))
        .padding(.horizontal, 16)
        .padding(.bottom, 14)
    }

    private func fact(_ name: String, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(name).foregroundStyle(Theme.faint).frame(width: 74, alignment: .leading)
            Text(text).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.dim).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        }
    }

    // MARK: The line of this switch among the player's own

    private func isMine(_ line: String) -> Bool {
        switch OwnLine.parse(line) { case .env(let name, _), .unset(let name): name == item.name; default: false }
    }

    private var hasLine: Bool { app.profile.extra.contains(where: isMine) }

    private func set(_ value: String) {
        guard OwnLine.isValue(value), !value.isEmpty else { return }
        put(.env(item.name, value))
        text = ""
    }

    private func put(_ change: Change?) {
        app.profile.extra = Switches.lines(of: app.profile, setting: item, to: change)
        ProfileStore.saveCurrent(app.profile)
    }
}

/// What the next start is given: first what differs from the build, then on request everything.
struct StartSheet: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var everything: String?
    @State private var looking = false
    @State private var copied = false

    private var short: String {
        let result = app.nextLaunch
        let options = Compose.optionsFile(result), game = Compose.gameFile(result)
        var text = options.isEmpty ? "# No switch differs from the tested build.\n" : "# Switches\n" + options
        if !game.isEmpty { text += "\n# The game's own graphics settings\n" + game }
        if !result.notes.isEmpty { text += "\n" + result.notes.map { "# \($0)\n" }.joined() }
        return text
    }

    var body: some View {
        let text = everything ?? short
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 5) {
                Text("Preview launch").font(.system(size: 20, weight: .semibold)).foregroundStyle(Theme.text)
                Text(everything == nil ? "Only what differs from the build “\(app.build?.name ?? "none")”. Nothing is started." : "The full environment and the command, as the build itself prints them. Nothing was started.")
                    .font(.system(size: 13)).foregroundStyle(Theme.dim)
            }
            ScrollView {
                Text(text).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.text).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(14)
            }
            .background(Theme.ground, in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Theme.line))
            HStack(spacing: 10) {
                if everything == nil {
                    Button(looking ? "Looking…" : "Show everything") { look() }.buttonStyle(QuietButton()).disabled(looking || app.build == nil || app.runner.isBusy)
                } else {
                    Button("Only what differs") { everything = nil }.buttonStyle(QuietButton())
                }
                Button(copied ? "Copied" : "Copy") {
                    NSPasteboard.general.clearContents()
                    copied = NSPasteboard.general.setString(text, forType: .string)
                }
                .buttonStyle(QuietButton())
                Spacer()
                Button("Done") { dismiss() }.buttonStyle(PrimaryButton()).keyboardShortcut(.defaultAction)
            }
        }
        .padding(24)
        .frame(width: 720, height: 520)
        .background(Theme.panel)
        .onChange(of: everything) { copied = false }
    }

    private func look() {
        guard let build = app.build else { return }
        looking = true
        Task {
            let result = await app.runner.dryRun(app.profile, build: build, preferences: app.preferences)
            everything = result.ok ? result.text : "The build could not be asked:\n\n\(result.text)"
            looking = false
        }
    }
}
