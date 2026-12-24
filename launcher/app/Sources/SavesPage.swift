// SPDX-License-Identifier: GPL-3.0-or-later
// The page "Saves": what is there, back up, restore.

import AppKit
import SwiftUI

/// A text field on dark ground. Its hint is drawn faint, so that nobody takes it for something already written.
struct EntryField: View {
    let label: String
    var hint = ""
    var isCode = false
    var ground = Theme.ground
    @Binding var text: String

    var body: some View {
        TextField(label, text: $text, prompt: Text(verbatim: ""))
            .textFieldStyle(.plain)
            .accessibilityLabel(label)
            .foregroundStyle(Theme.text)
            .background(alignment: .leading) {
                if text.isEmpty { Text(hint).foregroundStyle(Theme.faint).lineLimit(1).accessibilityHidden(true) }
            }
            .font(isCode ? .system(size: 12, design: .monospaced) : .system(size: 13))
            .padding(.horizontal, 11)
            .padding(.vertical, 7)
            .background(ground, in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Theme.line))
    }
}

struct SavesPage: View {
    @Environment(AppModel.self) private var app
    @State private var present = Saves.Present()
    @State private var backups: [SaveBackup] = []
    @State private var note = ""
    @State private var asked: Question?
    @State private var said: Message?
    @State private var working = false

    private enum Question: Identifiable {
        case restore(SaveBackup), discard(SaveBackup)
        var id: String { switch self { case .restore(let b): "r" + b.id; case .discard(let b): "d" + b.id } }
    }

    private struct Message { var text: String; var good: Bool }

    var body: some View {
        PageFrame("Saves", "Back up your progress and restore an earlier save.") {
            if let said { note(said) }
            Card("Current saves") {
                HStack(alignment: .top, spacing: 44) {
                    Figure(value: "\(present.games)", label: present.games == 1 ? "Saved game" : "Saved games")
                    Figure(value: present.written.map(ago) ?? "Never", label: "Last saved")
                    Figure(value: size(present.bytes), label: "Size")
                    Spacer(minLength: 0)
                    Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([Paths.saves]) }
                        .buttonStyle(QuietButton())
                        .disabled(present.files == 0)
                }
                .padding(20)
                RowLine(inset: 0)
                HStack(spacing: 12) {
                    EntryField(label: "Backup note", hint: "Backup note (optional)", text: $note).onSubmit { if present.files > 0 && !working { backUp() } }
                        .disabled(present.files == 0 || working)
                    Button("Back up now", action: backUp)
                        .buttonStyle(PrimaryButton())
                        .disabled(present.files == 0 || working)
                }
                .padding(16)
            }
            automatic
            Card("Backups") {
                if backups.isEmpty {
                    Text("Your manual and automatic backups will appear here.").font(.system(size: 13)).foregroundStyle(Theme.dim).padding(20)
                }
                ForEach(backups) { backup in
                    row(backup)
                    if backup != backups.last { RowLine() }
                }
            }
            Text("Restoring replaces your saves, player profile and in-game settings. Launcher settings stay unchanged.")
                .font(.system(size: 12)).foregroundStyle(Theme.faint).fixedSize(horizontal: false, vertical: true)
        }
        .onAppear(perform: look)
        .alert(item: $asked, content: alert)
    }

    private var automatic: some View {
        @Bindable var app = app
        return Card {
            HStack(spacing: 14) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Automatic backups before launch").font(.system(size: 14, weight: .medium)).foregroundStyle(Theme.text)
                    Text("Back up changed saves when you press Play. Manual backups are kept separately.")
                        .font(.system(size: 12)).foregroundStyle(Theme.dim)
                }
                Spacer()
                LookMenu(
                    title: "Backups to keep", shown: "Keep \(app.preferences.keepBackups)", options: [5, 10, 20, 50].map { Option(value: "\($0)", label: "Keep \($0)") },
                    value: "\(app.preferences.keepBackups)") { app.preferences.keepBackups = Int($0) ?? 10 }
                    .disabled(!app.preferences.backupBeforePlay)
                    .opacity(app.preferences.backupBeforePlay ? 1 : 0.6)
                Toggle("Automatic backups before launch", isOn: $app.preferences.backupBeforePlay).toggleStyle(LookSwitch())
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)
        }
        .onChange(of: app.preferences) { app.savePreferences() }
    }

    private func row(_ backup: SaveBackup) -> some View {
        HStack(spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text(backup.date.formatted(date: .abbreviated, time: .shortened)).font(.system(size: 14, weight: .medium)).monospacedDigit().foregroundStyle(Theme.text)
                    if backup.automatic { Tag(text: "Automatic", symbol: "clock.arrow.circlepath") }
                }
                Text(backup.note.isEmpty ? "\(ago(backup.date)) · \(size(backup.bytes))" : "\(backup.note) · \(size(backup.bytes))")
                    .font(.system(size: 12)).foregroundStyle(Theme.dim).lineLimit(2)
            }
            Spacer(minLength: 12)
            Button("Restore…") { asked = .restore(backup) }.buttonStyle(QuietButton()).disabled(working || app.runner.isBusy)
            Menu {
                Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([backup.url]) }
                Button("Move to Trash…") { asked = .discard(backup) }
            } label: { MoreSign() }
                .menuStyle(.button).buttonStyle(QuietButton()).menuIndicator(.hidden).fixedSize().accessibilityLabel("More")
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 12)
    }

    private func note(_ message: Message) -> some View {
        HStack(spacing: 10) {
            Image(systemName: message.good ? "checkmark.circle.fill" : "exclamationmark.triangle.fill").foregroundStyle(message.good ? Theme.good : Theme.warn)
            Text(message.text).font(.system(size: 13)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 8)
            Button { said = nil } label: { Image(systemName: "xmark") }.buttonStyle(.plain).foregroundStyle(Theme.dim).accessibilityLabel("Close")
        }
        .padding(14)
        .background(Theme.raised, in: RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
    }

    private func alert(_ question: Question) -> Alert {
        switch question {
        case .restore(let backup):
            Alert(
                title: Text("Go back to the saves of \(backup.date.formatted(date: .abbreviated, time: .shortened))?"),
                message: Text("They replace the present ones, written \(present.written.map(ago) ?? "never"). The present saves are backed up first, so you can come back to them."),
                primaryButton: .default(Text("Restore")) { restore(backup) }, secondaryButton: .cancel())
        case .discard(let backup):
            Alert(
                title: Text("Move this backup to the Trash?"),
                message: Text("The backup of \(backup.date.formatted(date: .abbreviated, time: .shortened))\(backup.note.isEmpty ? "" : ", “\(backup.note)”"). Your present saves are not touched."),
                primaryButton: .destructive(Text("Move to Trash")) { attempt("The backup is in the Trash.") { try Saves.discard(backup) } }, secondaryButton: .cancel())
        }
    }

    // MARK: Doing

    private func look() {
        present = Saves.present()
        backups = Saves.backups()
    }

    private func backUp() {
        guard present.files > 0, !working else { return }
        let text = note
        attempt("Your saves are backed up.") {
            try Saves.backUp(note: text, automatic: false, keep: 0)
        } then: { note = "" }
    }

    private func restore(_ backup: SaveBackup) { attempt("Your saves are back as they were. What you had before is in the list too.") { try Saves.restore(backup) } }

    /// Off the main thread: a copy can wait for the game to finish writing.
    private func attempt(_ done: String, _ work: @escaping () throws -> Void, then: @escaping () -> Void = {}) {
        working = true
        Task {
            let failure = await Task.detached { () -> String? in
                do { try work(); return nil } catch { return error.localizedDescription }
            }.value
            working = false
            said = Message(text: failure ?? done, good: failure == nil)
            if failure == nil { then() }
            look()
        }
    }

    private func size(_ bytes: Int64) -> String {
        let format = ByteCountFormatter()
        // "0 KB", not "Zero KB".
        format.allowsNonnumericFormatting = false
        return format.string(fromByteCount: bytes)
    }

    private func ago(_ date: Date) -> String {
        if -date.timeIntervalSinceNow < 60 { return "just now" }
        return date.formatted(.relative(presentation: .named, unitsStyle: .wide))
    }
}
