// SPDX-License-Identifier: GPL-3.0-or-later
// The builds of the layer that lie side by side in ~/Skydive. A start can use any of them; none is ever renamed or changed.

import CryptoKit
import Foundation

struct Build: Identifiable, Hashable {
    var url: URL
    /// The folder's name.
    var name: String { url.lastPathComponent }
    var id: String { url.path }
    /// The first 12 digits of the source commit and of the manifest's SHA-256.
    var commit = ""
    var manifest = ""
    /// When it was packed.
    var date = Date.distantPast
    var installed = false
    /// A custom folder remains available for a deliberate choice or rollback.
    var requiresSelection = false
    /// Set from the packer's provenance, never by sorting version strings.
    var currentRelease = false
    var requiresWineBus = false
    var supportsModMenu = false
    var supportsMaxVisuals = false
    /// What it is called in the launcher.
    var title = ""
    /// What this build is, in a few plain words.
    var about = ""
}

enum Builds {
    static let installedName = "VIctory-SebMac-1.0.0-R7"

    /// The releases whose runtime prepares Metal pipelines, the newest first, by the name the packer writes into
    /// PROVENANCE.txt. pack-r7.py and start.sh know the same ones.
    static let releases = ["v0.2.3", "v0.2.2", "v0.2.0", "v0.1.9", "v0.1.8", "v0.1.7", "v0.1.6", "V1.05", "v0.1.4"]
    static let wineBus = "target/wine-cx/lib/wine/x86_64-unix/winebus.so"

    /// The controller driver and feature markers arrived together. Updating the
    /// newest release must keep those checks for an older installed runtime.
    static func usesFeatureMarkers(_ release: String, in ordered: [String] = Builds.releases) -> Bool {
        guard let firstSupported = ordered.firstIndex(of: "v0.1.7"),
              let index = ordered.firstIndex(of: release) else { return false }
        return index <= firstSupported
    }

    /// Check components only within the chosen package. System paths above the
    /// package may legitimately be aliases (for example /var on macOS).
    private static func direct(_ path: String, in folder: URL) -> Bool {
        var item = folder
        for part in path.split(separator: "/", omittingEmptySubsequences: false) {
            guard !part.isEmpty, part != ".", part != ".." else { return false }
            item.appendPathComponent(String(part))
            if (try? item.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) != false { return false }
        }
        return true
    }

    private static func details(_ folder: URL) -> (release: String, menu: Bool, maxVisuals: Bool, text: String)? {
        let file = folder / "PROVENANCE.txt"
        if !FileManager.default.fileExists(atPath: file.path) { return ("", false, false, "") }
        guard direct("PROVENANCE.txt", in: folder),
              let text = try? String(contentsOf: file, encoding: .utf8) else { return nil }
        let lines = text.split(separator: "\n")
        let versions = lines.filter { $0.hasPrefix("Runtime release ") }
        let menus = lines.filter { $0 == "Runtime feature mod-menu-v1" }
        let visuals = lines.filter { $0 == "Runtime feature max-visuals-v1" }
        guard versions.count <= 1, menus.count <= 1, visuals.count <= 1 else { return nil }
        let version = versions.first.map { String($0.dropFirst("Runtime release ".count)) } ?? ""
        return (version == "v1.0.6" ? "v0.1.6" : version, menus.count == 1, visuals.count == 1, text)
    }

    /// What is known about the builds of December 2026, by the start of the manifest's SHA-256: the folder's name says only
    /// what was installed after it, and says that wrongly once a folder is copied.
    private static let known: [String: (title: String, about: String)] = [
        "4e4afd688304": (
            "v1.00 · Visual",
            "Improved thin lines, shadows and generated frames. One GPU error during automated testing. Long sessions remain untested."),
        "5e452e72297a": (
            "Even rhythm",
            "Smoother frame pacing, improved car shadows and crash diagnostics. Adds a little display latency compared with Clean skin."),
        "1e17c03d3b6d": (
            "Clean skin",
            "Fixes dark rings on skin and clothing. Lower display latency than Even rhythm, with less consistent frame pacing."),
        "25e19a3ebaee": (
            "Lamps at night",
            "Corrects clipped streetlights at night. Dark rings may appear on skin."),
        "bbe9d92c08cf": (
            "Whole palms",
            "Restores palm trunks and utility poles. Streetlights can still clip at night."),
        "9ff3e32d0a48": (
            "First picture fixes",
            "Early fixes for water, overhead wires and textures at speed. Palm trees may lose detail."),
        "863097f5db25": (
            "Before the picture fixes",
            "The build from before the picture fixes of 22 December. Only to compare."),
        "ff1f0fb1c97a": ("Early build 3", "An early build of 1.0.0, without the picture fixes. Only to compare."),
        "da3ca0908d8d": ("Early build 2", "An early build of 1.0.0, without the picture fixes. Only to compare."),
        "a3713f16aad1": ("Early build 1", "The first build of 1.0.0, without the picture fixes. Only to compare."),
    ]

    /// Every folder in ~/Skydive that is a whole build: the installed one first, then the newest.
    static func find() -> [Build] {
        let names = (try? FileManager.default.contentsOfDirectory(atPath: Paths.skydive.path)) ?? []
        return names.filter { $0 == installedName || ($0.hasPrefix(installedName + "-") && $0.count > installedName.count + 1) }
            .compactMap { read(Paths.skydive / $0) }
            .sorted { $0.installed != $1.installed ? $0.installed : $0.date > $1.date }
    }

    static func read(_ folder: URL) -> Build? {
        // start.sh refuses a link in place of the folder, so it is not offered here.
        let values = try? folder.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
        guard values?.isDirectory == true, values?.isSymbolicLink != true,
            direct("RELEASE.sha256", in: folder), direct("tools/macos/zver-r7.sh", in: folder),
            let list = try? Data(contentsOf: folder / "RELEASE.sha256"),
            let identity = details(folder)
        else { return nil }
        var build = Build(url: folder)
        build.installed = build.name == installedName
        build.requiresWineBus = usesFeatureMarkers(identity.release)
        build.manifest = String(hex(SHA256.hash(data: list)).prefix(12))
        build.date = (try? (folder / "RELEASE.sha256").resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
        if let found = identity.text.prefix(4000).firstMatch(of: #/(?:Base commit|Checkout at staging|Source base) ([0-9a-f]{12})/#) {
            build.commit = String(found.1)
        }
        let day = build.date.formatted(.dateTime.day().month(.abbreviated))
        let prefix = installedName + "-"
        let suffix = build.name.hasPrefix(prefix) ? String(build.name.dropFirst(prefix.count)) : ""
        let identifier = String(build.manifest.prefix(6))
        // Keep named test and rollback folders out of automatic fallback. A numbered
        // suffix grants no capabilities. Those still come from the package itself.
        build.requiresSelection = !build.installed && suffix.wholeMatch(of: #/[vV][0-9]+\.[0-9]+(?:\.[0-9]+)?/#) == nil
        // Keep known labels tied to the manifest. A folder name alone says nothing about its contents.
        if let notes = known[build.manifest] {
            (build.title, build.about) = notes
        } else if releases.contains(identity.release) {
            let release = identity.release
            build.currentRelease = release == releases[0]
            build.supportsModMenu = build.requiresWineBus && identity.menu
            build.supportsMaxVisuals = build.requiresWineBus && identity.maxVisuals
            // The packer produces unique manifests for local builds. A renamed folder alone cannot establish a version.
            if build.requiresSelection, suffix.hasSuffix(".noindex"), !suffix.hasPrefix("before-") {
                // The folder identifies a local copy. Only its provenance
                // names the runtime and source. Keep the full path for selection.
                let name = suffix.dropLast(".noindex".count)
                let label = name.wholeMatch(of: #/[A-Za-z0-9][A-Za-z0-9_.-]{0,79}/#) == nil ? identifier : String(name)
                let revision = build.commit.isEmpty ? "ID \(build.manifest)" : "source \(build.commit)"
                build.title = "Local · \(label)"
                build.about = "Local build · \(release) runtime · \(revision). Prepares Metal pipelines before play."
            } else {
                build.title = suffix.isEmpty || suffix == release || suffix.hasPrefix("before-") ? "\(release) · \(identifier)" : suffix
                build.about = "Built from \(release) source. Prepares Metal pipelines before play."
            }
        } else {
            build.title = suffix.isEmpty || suffix.hasPrefix("before-")
                ? "Build \(day) · \(identifier)" : suffix
            build.about = "No release notes available."
        }
        return build
    }

    /// The name of a build that a log was written by, also when its folder is gone.
    static func title(manifest: String, among builds: [Build]) -> String {
        if manifest.isEmpty { return "" }
        return builds.first { $0.manifest == manifest }?.title ?? known[manifest]?.title ?? "Build \(manifest)"
    }

    /// Every file against the build's own list of checksums.
    static func verify(_ build: Build) async -> Bool {
        if case .whole = await check(build) { return true }
        return false
    }

    enum Verdict: Equatable {
        case whole(files: Int)
        /// These files are missing or differ from the list.
        case damaged([String])
        /// There is no list that can be read.
        case unreadable
    }

    // Keep the launcher's verification and the preflight in start.sh in step with the R7 packer.
    static let executables: Set<String> = [
        "tools/macos/forjavi-play.sh", "tools/macos/play-main-mac.sh", "tools/macos/victory.sh",
        "target/wine-cx/bin/wine", "target/wine-cx/bin/wineserver", "target/dxc-d3dmetal",
    ]
    static let required = executables.union([
        "tools/macos/zver-r7.sh", "target/x86_64-pc-windows-gnullvm/release/victory.exe",
        "target/metal-forja/x86_64-unix/victory_metal.so", "target/metal-forja/x86_64-windows/victory_metal.dll",
        "target/wine-cx/lib/wine/x86_64-unix/ntdll.so", "target/wine-cx/lib/wine/x86_64-unix/winemac.so",
        "target/wine-cx/lib/wine/x86_64-windows/winemac.drv", "target/wine-cx/lib/external/D3DMetal.framework/Versions/A/D3DMetal",
        "target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib",
    ])

    /// As `shasum -a 256 -c RELEASE.sha256`, but on several cores. Reads only.
    static func check(_ build: Build) async -> Verdict {
        let folder = build.url
        return await Task.detached(priority: .userInitiated) { () -> Verdict in
            guard (try? folder.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) == false,
                  direct("RELEASE.sha256", in: folder), let identity = details(folder),
                  let text = try? String(contentsOf: folder / "RELEASE.sha256", encoding: .utf8) else { return .unreadable }
            // A line is 64 digits, a space, a space or a star, and the path.
            let lines = text.split(separator: "\n").map { line -> (String, String)? in
                guard let fields = line.wholeMatch(of: #/([0-9a-f]{64}) [ *](.+)/#),
                    !fields.2.split(separator: "/", omittingEmptySubsequences: false).contains(where: { $0.isEmpty || $0 == "." || $0 == ".." })
                else { return nil }
                return (String(fields.1), String(fields.2))
            }
            guard !lines.isEmpty, !lines.contains(where: { $0 == nil }) else { return .unreadable }
            let files = lines.compactMap { $0 }
            let paths = Set(files.map { $0.1 })
            guard paths.count == files.count else { return .unreadable }
            var needed = required
            if FileManager.default.fileExists(atPath: (folder / "PROVENANCE.txt").path) { needed.insert("PROVENANCE.txt") }
            if build.currentRelease || build.requiresWineBus || usesFeatureMarkers(identity.release) {
                needed.formUnion([wineBus, "PROVENANCE.txt"])
            }
            let missing = needed.subtracting(paths)
            guard missing.isEmpty else { return .damaged(missing.sorted()) }
            let redirected = needed.filter { !direct($0, in: folder) }
            guard redirected.isEmpty else { return .damaged(redirected.sorted()) }
            let bad = Bad()
            let workers = 6
            DispatchQueue.concurrentPerform(iterations: workers) { worker in
                for index in stride(from: worker, to: files.count, by: workers) {
                    let (wanted, path) = files[index]
                    if autoreleasepool(invoking: { digest(folder / path, path: path) }) != wanted { bad.add(path) }
                }
            }
            return bad.paths.isEmpty ? .whole(files: files.count) : .damaged(bad.paths.sorted())
        }.value
    }

    private final class Bad: @unchecked Sendable {
        private let lock = NSLock()
        private(set) var paths: [String] = []
        func add(_ path: String) { lock.withLock { paths.append(path) } }
    }

    private static func digest(_ file: URL, path: String) -> String? {
        if required.contains(path) || path == wineBus {
            guard let info = try? file.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .isExecutableKey]),
                info.isRegularFile == true, info.isSymbolicLink != true, (info.fileSize ?? 0) > 0,
                !executables.contains(path) || info.isExecutable == true
            else { return nil }
        }
        guard let handle = try? FileHandle(forReadingFrom: file) else { return nil }
        defer { try? handle.close() }
        var hash = SHA256()
        do {
            while let part = try handle.read(upToCount: 4 << 20), !part.isEmpty { hash.update(data: part) }
        } catch { return nil }
        return hex(hash.finalize())
    }

    private static func hex(_ digest: SHA256.Digest) -> String { digest.map { String(format: "%02x", $0) }.joined() }
}
