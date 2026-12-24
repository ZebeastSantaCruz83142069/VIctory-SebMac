// SPDX-License-Identifier: GPL-3.0-or-later
// build.sh test: the checks of all parts, in a folder of their own. No visible window, no game, nothing of the player's.

import AppKit

@MainActor
final class Checks {
    var passed = 0
    var failed = 0
    /// An empty folder for this run. Paths.home is inside it.
    let folder: URL

    init(_ folder: URL) { self.folder = folder }

    func expect(_ ok: Bool, _ what: String) {
        if ok { passed += 1 } else { failed += 1; print("FAILED: \(what)") }
    }

    func equal<T: Equatable>(_ a: T, _ b: T, _ what: String) { expect(a == b, "\(what): \(a) is not \(b)") }

    func throwing(_ what: String, _ body: () throws -> Void) {
        do { try body(); failed += 1; print("FAILED: \(what): no error") } catch { passed += 1 }
    }
}

@main
enum Main {
    @MainActor static func main() {
        // Paths reads the variable once, so it is set before anything else runs.
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("victory-checks-\(getpid())")
        setenv("VICTORY_LAUNCHER_HOME", folder.appendingPathComponent("home").path, 1)
        try? FileManager.default.createDirectory(at: folder.appendingPathComponent("home"), withIntermediateDirectories: true)
        precondition(Paths.home.path.hasPrefix(folder.path), "the checks must never see the player's own files")
        let t = Checks(folder)
        // `build.sh test OUT_DIR page click` runs these parts alone.
        let chosen = Set(CommandLine.arguments.dropFirst())
        let parts: [(String, @MainActor (Checks) async throws -> Void)] = [
            ("catalogue", catalogueChecks), ("start", startChecks), ("page", pageChecks), ("session", sessionChecks), ("save", saveChecks), ("click", clickChecks),
        ]
        // The click checks need a running app; it shows nothing and has no icon in the Dock.
        NSApplication.shared.setActivationPolicy(.accessory)
        Task { @MainActor in
            for (name, body) in parts where chosen.isEmpty || chosen.contains(name) {
                do { try await body(t) } catch { t.expect(false, "\(name) stopped: \(error)") }
            }
            try? FileManager.default.removeItem(at: folder)
            print("\(t.passed) passed, \(t.failed) failed")
            exit(t.failed == 0 ? 0 : 1)
        }
        NSApplication.shared.run()
    }
}
