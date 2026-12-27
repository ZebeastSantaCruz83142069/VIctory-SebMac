// SPDX-License-Identifier: GPL-3.0-or-later
// Where the launcher starts: the window, or one of the command-line modes for start.sh, the build and the tests.

import AppKit
import SwiftUI

@main
enum Main {
    @MainActor static func main() {
        let arguments = Array(CommandLine.arguments.dropFirst())
        if let mode = arguments.first, mode.hasPrefix("--") { exit(Modes.run(mode, Array(arguments.dropFirst()))) }
        LauncherApp.main()
    }
}

struct LauncherApp: App {
    @NSApplicationDelegateAdaptor(Delegate.self) private var delegate
    @State private var app = AppModel.shared

    var body: some Scene {
        Window("VIctory", id: "main") {
            RootView()
                .environment(app)
                .frame(minWidth: 1040, minHeight: 700)
                .background(Theme.ground)
                .preferredColorScheme(.dark)
                .onAppear {
                    app.load()
                    Rehearsal.begin(app)
                }
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentMinSize)
        .defaultSize(width: 1180, height: 780)
        .commands { Menus(app: app) }
    }
}

/// For tests of the real window on a home of copies, and only there: VICTORY_LAUNCHER_PLAY presses Play once the window is
/// there, and the signal USR1 presses Stop.
@MainActor
enum Rehearsal {
    private static var source: DispatchSourceSignal?

    static func listen(_ app: AppModel) {
        guard ProcessInfo.processInfo.environment["VICTORY_LAUNCHER_HOME"] != nil, source == nil else { return }
        signal(SIGUSR1, SIG_IGN)
        let new = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
        new.setEventHandler { MainActor.assumeIsolated { app.runner.stop() } }
        new.resume()
        source = new
    }

    static func begin(_ app: AppModel) {
        listen(app)
        guard source != nil, ProcessInfo.processInfo.environment["VICTORY_LAUNCHER_PLAY"] != nil, let build = app.build else { return }
        app.runner.play(app.profile, build: build, preferences: app.preferences)
    }
}

struct Menus: Commands {
    let app: AppModel
    @MainActor private var cannotPlay: Bool { app.runner.isBusy || app.build == nil }

    @MainActor var body: some Commands {
        CommandGroup(replacing: .newItem) {}
        CommandGroup(replacing: .appInfo) {
            Button("About VIctory Launcher") {
                NSApp.orderFrontStandardAboutPanel(options: [
                    .credits: NSAttributedString(
                        string: "VIctory-SebMac \(Builds.releases[0]) · R7 · GPL-3.0-or-later\nRequires a locally built runtime and your own compatible game files.",
                        attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor]),
                ])
            }
        }
        CommandMenu("Game") {
            Button("Play") {
                app.page = .play
                if let build = app.build { app.runner.play(app.profile, build: build, preferences: app.preferences) }
            }
            .keyboardShortcut("r")
            .disabled(cannotPlay)
            Button("Show the last log") { if let log = app.runner.log ?? app.sessions.first?.log { NSWorkspace.shared.activateFileViewerSelecting([log]) } }
        }
        CommandMenu("Go") {
            Button(Page.play.title) { app.page = .play }.keyboardShortcut("1")
            ForEach(Page.library.dropFirst()) { page in Button(page.title) { app.page = page } }
            Divider()
            ForEach(Page.settings) { page in Button(page.title) { app.page = page } }
            Divider()
            ForEach(Page.tools) { page in Button(page.title) { app.page = page } }
        }
    }
}

@MainActor
final class Delegate: NSObject, NSApplicationDelegate {
    /// Closing the window ends the launcher, never the game: that runs on by itself.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    func applicationDidBecomeActive(_ notification: Notification) {
        let app = AppModel.shared
        app.runner.refresh()
        if !app.runner.isBusy { Task { app.sessions = await Sessions.recent(40) } }
    }
}

@MainActor
enum Modes {
    static func run(_ mode: String, _ arguments: [String]) -> Int32 {
        do {
            switch (mode, arguments.count) {
            case ("--print-options", 1), ("--print-options", 2):
                // A profile alone describes the R7 defaults. With a build folder,
                // resolve its capabilities just as Play does, without selecting it.
                let profile = try JSONDecoder().decode(Profile.self, from: Data(contentsOf: URL(fileURLWithPath: arguments[0])))
                let result: Compose.Result
                if arguments.count == 2 {
                    let folder = URL(fileURLWithPath: arguments[1], isDirectory: true)
                    guard let build = Builds.read(folder) else { throw SaveError("Cannot read the supplied build.") }
                    result = Compose.run(profile, for: build)
                } else {
                    result = Compose.run(profile)
                }
                print(Compose.optionsFile(result), terminator: "")
                print(Compose.gameFile(result).split(separator: "\n").map { "XML:\($0)\n" }.joined(), terminator: "")
                result.notes.forEach { print("# \($0)") }
            case ("--game-settings", 3):
                // start.sh, with the game closed and the lock held: WANTED SETTINGS.XML MEMORY
                var wanted: [String: String] = [:]
                for line in try String(contentsOfFile: arguments[0], encoding: .utf8).split(separator: "\n") {
                    let parts = line.split(separator: "=", maxSplits: 1).map(String.init)
                    if parts.count == 2 { wanted[parts[0]] = parts[1] }
                }
                try GameSettings.apply(wanted, to: URL(fileURLWithPath: arguments[1]), memory: URL(fileURLWithPath: arguments[2])).forEach { print($0) }
            case ("--presets", 1), ("--all-presets", 1):
                // DIR: every preset as a file, for tests that start the game with it.
                let folder = URL(fileURLWithPath: arguments[0], isDirectory: true)
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                let encoder = JSONEncoder()
                encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
                for preset in (mode == "--all-presets" ? Presets.every : Presets.all) {
                    let name = preset.name.lowercased().replacingOccurrences(of: " ", with: "-")
                    try encoder.encode(preset).write(to: folder / "\(name).json")
                    print(name)
                }
            case ("--play", 1):
                // A profile's file: does what the Play button does and prints each state until the game has ended. For tests
                // on a home of copies: without one it refuses.
                guard ProcessInfo.processInfo.environment["VICTORY_LAUNCHER_HOME"] != nil else {
                    FileHandle.standardError.write(Data("--play is for tests with VICTORY_LAUNCHER_HOME\n".utf8))
                    return 2
                }
                return try play(JSONDecoder().decode(Profile.self, from: Data(contentsOf: URL(fileURLWithPath: arguments[0]))))
            case ("--restore", 1):
                // A backup's folder name: does what "Restore" on the page Saves does. For tests on a home of copies too.
                guard ProcessInfo.processInfo.environment["VICTORY_LAUNCHER_HOME"] != nil, let backup = Saves.backups().first(where: { $0.url.lastPathComponent == arguments[0] }) else {
                    FileHandle.standardError.write(Data("--restore is for tests with VICTORY_LAUNCHER_HOME, with the name of a backup there\n".utf8))
                    return 2
                }
                try Saves.restore(backup)
                print("restored \(arguments[0])")
            case ("--icon", 1):
                try Pictures.icon(URL(fileURLWithPath: arguments[0], isDirectory: true))
            case ("--snapshot", 1...):
                // DIR [page …]: pictures of the pages, without a window on the screen.
                try Pictures.pages(URL(fileURLWithPath: arguments[0], isDirectory: true), arguments.dropFirst().compactMap(Page.init(rawValue:)))
            default:
                FileHandle.standardError.write(Data("unknown mode: \(mode)\n".utf8))
                return 2
            }
            return 0
        } catch {
            FileHandle.standardError.write(Data("\(error.localizedDescription)\n".utf8))
            return 1
        }
    }
}

extension Modes {
    private static func play(_ profile: Profile) -> Int32 {
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        let app = AppModel.shared
        app.load()
        guard let build = app.build else { print("no build"); return 1 }
        app.runner.play(profile, build: build, preferences: app.preferences)
        Rehearsal.listen(app)
        var last: Runner.State?, front: String?
        repeat {
            // Which program is in front: the launcher hides when that is the build's own Wine.
            let now = NSWorkspace.shared.frontmostApplication?.executableURL?.path
            if now != front {
                front = now
                print("\(Date().formatted(.iso8601)) in front: \(now ?? "none")")
                fflush(stdout)
            }
            if app.runner.state != last {
                last = app.runner.state
                print("\(Date().formatted(.iso8601)) \(app.runner.state)")
                fflush(stdout)
            }
            RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        } while app.runner.isBusy
        print("\(Date().formatted(.iso8601)) \(app.runner.state)")
        app.runner.notes.forEach { print("note: \($0)") }
        if case .failed = app.runner.state { return 1 }
        return 0
    }
}

@MainActor
enum Pictures {
    static func png(_ image: NSBitmapImageRep, _ file: URL) throws {
        try image.representation(using: .png, properties: [:])?.write(to: file)
    }

    static func icon(_ folder: URL) throws {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        for size in [16, 32, 128, 256, 512] {
            for scale in [1, 2] {
                let renderer = ImageRenderer(content: AppMark().frame(width: CGFloat(size), height: CGFloat(size)))
                renderer.scale = CGFloat(scale)
                guard let image = renderer.cgImage else { continue }
                try png(NSBitmapImageRep(cgImage: image), folder / "icon_\(size)x\(size)\(scale == 2 ? "@2x" : "").png")
            }
        }
    }

    static func pages(_ folder: URL, _ pages: [Page]) throws {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        let app = AppModel.shared
        app.load()
        let width = CGFloat(Double(ProcessInfo.processInfo.environment["SNAPSHOT_WIDTH"] ?? "") ?? 1180)
        let height = CGFloat(Double(ProcessInfo.processInfo.environment["SNAPSHOT_HEIGHT"] ?? "") ?? 780)
        for page in pages.isEmpty ? Page.allCases : pages {
            app.page = page
            let view = NSHostingView(rootView: RootView().environment(app).frame(width: width, height: height).background(Theme.ground).environment(\.colorScheme, .dark))
            view.frame = NSRect(x: 0, y: 0, width: width, height: height)
            let window = NSWindow(contentRect: view.frame, styleMask: [.borderless], backing: .buffered, defer: false)
            window.appearance = NSAppearance(named: .darkAqua)
            window.contentView = view
            for _ in 0..<12 { RunLoop.main.run(until: Date().addingTimeInterval(0.05)) }
            view.layoutSubtreeIfNeeded()
            guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { continue }
            view.cacheDisplay(in: view.bounds, to: rep)
            try png(rep, folder / "\(page.rawValue).png")
        }
    }
}
