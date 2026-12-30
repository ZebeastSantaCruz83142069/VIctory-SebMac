// SPDX-License-Identifier: GPL-3.0-or-later
// Which build the next start uses. Choosing an older one here is the way back after an update.

import SwiftUI

/// Use the guide at this release tag even when main moves on.
struct RuntimeSetupButton: View {
    @Environment(\.openURL) private var open
    private static let guide = ProjectLink.github.url.appending(path: "blob/\(Builds.releases[0])/docs/sebmac-setup.md")

    var body: some View {
        Button { open(Self.guide) } label: {
            Label("Setup guide", systemImage: "arrow.up.right")
        }
        .buttonStyle(QuietButton())
        .help(Self.guide.absoluteString)
        .accessibilityLabel("Setup guide")
        .accessibilityHint("Opens the \(Builds.releases[0]) runtime instructions on GitHub in your browser")
    }
}

/// Asks GitHub for a newer release when the player wants to know, never by itself.
struct UpdateCard: View {
    @Environment(\.openURL) private var open
    @Environment(AppModel.self) private var app

    var body: some View {
        let state = app.updates.state
        let words = LookWords.update(state)
        Card("Updates") {
            HStack(alignment: .center, spacing: 14) {
                sign(state).font(.system(size: 17)).frame(width: 20).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 4) {
                    Text(words.title).font(.system(size: 15, weight: .semibold)).foregroundStyle(Theme.text)
                    Text(words.detail).font(.system(size: 13)).foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                    if case .available(let release) = state, !LookWords.facts(release).isEmpty {
                        Text(LookWords.facts(release)).font(.system(size: 12)).monospacedDigit().foregroundStyle(Theme.faint)
                    }
                }
                Spacer(minLength: 12)
                buttons(state).fixedSize()
            }
            .padding(18)
        }
    }

    @ViewBuilder private func sign(_ state: Updates.State) -> some View {
        switch state {
        case .idle, .checking: Image(systemName: "shippingbox").foregroundStyle(Theme.faint)
        case .current: Image(systemName: "checkmark.circle.fill").foregroundStyle(Theme.good)
        case .available: Image(systemName: "arrow.down.circle.fill").foregroundStyle(Theme.accent)
        case .failed: Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.warn)
        }
    }

    @ViewBuilder private func buttons(_ state: Updates.State) -> some View {
        if case .available(let release) = state {
            HStack(spacing: 8) {
                Button("Release notes") { open(release.page) }
                    .buttonStyle(QuietButton())
                    .help(release.page.absoluteString)
                    .accessibilityHint("Opens the release on GitHub in your browser")
                if let file = release.download {
                    Button("Download") { open(file) }
                        .buttonStyle(PrimaryButton())
                        .help(file.absoluteString)
                        .accessibilityHint("Downloads \(release.tag) from GitHub in your browser")
                }
            }
        } else {
            Button { Task { await app.updates.check() } } label: {
                HStack(spacing: 6) {
                    if state == .checking { ProgressView().controlSize(.small) }
                    Text(state == .checking ? "Checking…" : "Check for updates")
                }
                .frame(minWidth: 122)
            }
            .buttonStyle(QuietButton())
            .disabled(state == .checking)
            .accessibilityLabel("Check for updates")
            .help("Ask GitHub for a release after \(Updates.installed)")
        }
    }
}

struct BuildsPage: View {
    @Environment(AppModel.self) private var app
    @State private var checking: Set<String> = []
    @State private var refreshed = false
    @State private var verdicts: [String: Builds.Verdict] = [:]

    var body: some View {
        PageFrame("Builds", "Choose a build for your next session.") {
            Button {
                app.builds = Builds.find()
                verdicts.removeAll()
                refreshed = true
            } label: {
                Label(refreshed ? "Updated" : "Refresh", systemImage: refreshed ? "checkmark" : "arrow.clockwise")
                    .frame(minWidth: 76)
            }
            .buttonStyle(QuietButton())
            .disabled(!checking.isEmpty)
            .accessibilityLabel("Refresh builds")
            .help("Look for new R7 builds in Skydive")
            .task(id: refreshed) {
                guard refreshed else { return }
                try? await Task.sleep(for: .seconds(1.6))
                if !Task.isCancelled { refreshed = false }
            }
        } content: {
            UpdateCard()
            if app.builds.isEmpty {
                Card {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("No build found").font(.system(size: 15, weight: .semibold)).foregroundStyle(Theme.text)
                        Text(LookWords.missingBuild)
                            .font(.system(size: 13)).foregroundStyle(Theme.dim)
                            .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                        RuntimeSetupButton().padding(.top, 6)
                    }
                    .padding(18)
                }
            } else {
                Card("On this Mac") {
                    ForEach(app.builds) { build in
                        if build.id != app.builds.first?.id { Rectangle().fill(Theme.line).frame(height: 1) }
                        row(build)
                    }
                }
                Text("Builds share your saves. \(Builds.releases.formatted(.list(type: .and))) prepare Metal pipelines before play. You can choose an older build here at any time.")
                    .font(.system(size: 13)).foregroundStyle(Theme.dim)
            }
        }
        .onAppear { app.builds = Builds.find() }
    }

    private func row(_ build: Build) -> some View {
        let chosen = app.build?.id == build.id
        return HStack(alignment: .top, spacing: 14) {
            Button {
                choose(build)
            } label: {
                HStack(alignment: .top, spacing: 14) {
                    Image(systemName: chosen ? "largecircle.fill.circle" : "circle")
                        .font(.system(size: 17))
                        .foregroundStyle(chosen ? Theme.accent : Theme.faint)
                        .padding(.top, 1)
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: 8) {
                            Text(build.title).font(.system(size: 15, weight: .semibold)).foregroundStyle(Theme.text)
                                .lineLimit(2).truncationMode(.middle).multilineTextAlignment(.leading)
                            if build.installed { Tag(text: "Installed", symbol: "checkmark", tone: .good) }
                            if chosen { Tag(text: "Selected", symbol: "play.fill", tone: .changed) }
                        }
                        Text(build.about).font(.system(size: 13)).foregroundStyle(Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                            .multilineTextAlignment(.leading)
                        Text(facts(build)).font(.system(size: 12)).monospacedDigit().foregroundStyle(Theme.faint)
                            .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
                        result(build)
                    }
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(RowButton())
            .help(build.name)
            .accessibilityAddTraits(chosen ? .isSelected : [])
            .accessibilityHint(chosen ? "" : "Uses this build for the next start")

            VStack(alignment: .trailing, spacing: 8) {
                Button { check(build) } label: {
                    HStack(spacing: 6) {
                        if checking.contains(build.id) { ProgressView().controlSize(.small) }
                        Text(checking.contains(build.id) ? "Checking…" : "Verify files")
                    }
                }
                    .disabled(checking.contains(build.id))
                if chosen { Button("Show in Finder") { show(build) } }
            }
            .buttonStyle(QuietButton())
        }
        .padding(18)
        .background {
            if chosen { RoundedRectangle(cornerRadius: Theme.radius - 5, style: .continuous).fill(Theme.accent.opacity(0.07)).padding(5) }
        }
        .contextMenu {
            Button("Use for the next start") { choose(build) }
            Button("Verify files") { check(build) }
            Button("Show in Finder") { show(build) }
        }
    }

    private func show(_ build: Build) { NSWorkspace.shared.activateFileViewerSelecting([build.url]) }

    private func facts(_ build: Build) -> String {
        let packed = build.date.formatted(.dateTime.day().month(.abbreviated).year().hour().minute())
        return [packed, build.commit.isEmpty ? nil : "Source \(build.commit.prefix(7))", "ID \(build.manifest)"]
            .compactMap { $0 }.joined(separator: "  ·  ")
    }

    @ViewBuilder private func result(_ build: Build) -> some View {
        switch verdicts[build.id] {
        case nil: EmptyView()
        case .whole(let files):
            Label("Verified all \(files.formatted()) files.", systemImage: "checkmark.circle.fill")
                .foregroundStyle(Theme.good).font(.system(size: 12, weight: .medium))
        case .damaged(let files):
            VStack(alignment: .leading, spacing: 4) {
                Label(files.count == 1 ? "One file is missing, changed or unusable. Choose another build." : "\(files.count.formatted()) files are missing, changed or unusable. Choose another build.", systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Theme.bad).font(.system(size: 12, weight: .medium))
                Text(files.prefix(3).joined(separator: "\n") + (files.count > 3 ? "\n…" : ""))
                    .font(.system(size: 11)).foregroundStyle(Theme.faint)
            }
        case .unreadable:
            Label("Couldn’t read the file list. Choose another build.", systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(Theme.bad).font(.system(size: 12, weight: .medium))
        }
    }

    private func choose(_ build: Build) {
        app.preferences.build = build.installed ? "" : build.name
        app.savePreferences()
    }

    private func check(_ build: Build) {
        guard checking.insert(build.id).inserted else { return }
        Task {
            verdicts[build.id] = await Builds.check(build)
            checking.remove(build.id)
        }
    }
}
