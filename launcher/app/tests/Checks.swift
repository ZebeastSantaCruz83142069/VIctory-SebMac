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
    private static func stop(_ message: String) -> Never {
        FileHandle.standardError.write(Data("FAILED: \(message)\n".utf8))
        exit(2)
    }

    @MainActor static func main() {
        // `build.sh test OUT_DIR page click` runs these parts alone.
        let chosen = Set(CommandLine.arguments.dropFirst())
        let parts: [(String, @MainActor (Checks) async throws -> Void)] = [
            ("catalogue", catalogueChecks), ("start", startChecks), ("page", pageChecks), ("session", sessionChecks), ("save", saveChecks), ("update", updateChecks), ("click", clickChecks),
        ]
        let unknown = chosen.subtracting(parts.map { $0.0 })
        guard unknown.isEmpty else { stop("Unknown test group(s) \(unknown.sorted().joined(separator: ", "))") }
        let selected = parts.filter { chosen.isEmpty || chosen.contains($0.0) }
        guard !selected.isEmpty else { stop("No test groups selected") }
        // Paths reads the variable once. Never fall back to an old fixture or the player's files.
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("victory-checks-\(UUID())")
        let home = folder.appendingPathComponent("home")
        guard setenv("VICTORY_LAUNCHER_HOME", home.path, 1) == 0, Paths.home.path == home.path else {
            stop("Could not isolate the test home")
        }
        do { try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true) }
        catch { stop("Could not create the test home. \(error)") }
        let t = Checks(folder)
        // The click checks need a running app; it shows nothing and has no icon in the Dock.
        NSApplication.shared.setActivationPolicy(.accessory)
        Task { @MainActor in
            for (name, body) in selected {
                let before = t.passed + t.failed
                do { try await body(t) } catch { t.expect(false, "\(name) stopped: \(error)") }
                if t.passed + t.failed == before { t.expect(false, "\(name) ran no checks") }
            }
            try? FileManager.default.removeItem(at: folder)
            print("\(t.passed) passed, \(t.failed) failed")
            exit(t.failed == 0 ? 0 : 1)
        }
        NSApplication.shared.run()
        stop("The application exited before the checks finished")
    }
}
