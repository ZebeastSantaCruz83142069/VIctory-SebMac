// SPDX-License-Identifier: GPL-3.0-or-later
// Copies of the player's saves, and the way back.
//
// The title keeps a save as a folder of its own under `saves`, with a manifest and its data; `storage` holds its graphics
// settings and two cloud folders. A backup copies both, a restore puts back `saves` alone: the graphics settings belong to
// the launcher's pages and to the game's own menu, not to a save.

import CryptoKit
import Darwin
import Foundation

struct SaveBackup: Identifiable, Hashable {
    var url: URL
    var id: String { url.path }
    var date: Date
    var files: Int
    var bytes: Int64
    var note: String
    var automatic = false
}

/// Why something with the saves did not work, in words for the player.
struct SaveError: LocalizedError, Equatable {
    let text: String
    init(_ text: String) { self.text = text }
    var errorDescription: String? { text }
}

enum Saves {
    /// The saves as they are now.
    struct Present: Equatable {
        var games = 0
        var files = 0
        var bytes: Int64 = 0
        var written: Date?
    }

    private struct Manifest: Codable {
        struct File: Codable, Equatable { var path: String; var bytes: Int64; var sha256: String }
        var version = 1
        var date: Date
        var note: String
        var automatic: Bool
        var files: [File]
        /// The files of the saves alone: what a restore puts back, and what tells whether anything changed.
        var saves: [File] { files.filter { $0.path.hasPrefix("saves/") } }
    }

    static var folder: URL { Paths.support / "save-backups" }
    private static let parts = ["saves", "storage"]
    private static var files: FileManager { .default }

    // MARK: Looking

    static func present() -> Present {
        finishInterrupted()
        guard let entries = try? list(Paths.saves) else { return Present() }
        var found = Present()
        var games: Set<Substring> = []
        for file in entries {
            found.files += 1
            found.bytes += file.bytes
            found.written = max(found.written ?? .distantPast, file.date)
            // A saved game is a folder SARC…, with a folder for its version. The title keeps the player's profile and the
            // settings of its menu the same way: they are not games.
            if let name = file.path.split(separator: "/").first(where: { $0.hasPrefix("SARC") }) { games.insert(name) }
        }
        found.games = games.count
        return found
    }

    /// All backups, the newest first. A folder without a readable manifest is not one.
    static func backups() -> [SaveBackup] {
        let names = (try? files.contentsOfDirectory(atPath: folder.path)) ?? []
        return names.compactMap { name -> SaveBackup? in
            guard !name.hasPrefix("."), let manifest = try? manifest(folder / name) else { return nil }
            return SaveBackup(
                url: folder / name, date: manifest.date, files: manifest.saves.count,
                bytes: manifest.saves.reduce(0) { $0 + $1.bytes }, note: manifest.note, automatic: manifest.automatic)
        }.sorted { ($0.date, $0.url.path) > ($1.date, $1.url.path) }
    }

    // MARK: Copying

    /// Copies the saves of the play prefix. `keep`: automatic backups beyond this many are removed, oldest first; the player's
    /// own never. An automatic one is left out (nil) when no save changed since the newest backup, or when there is none yet.
    @discardableResult
    static func backUp(note: String, automatic: Bool, keep: Int) throws -> SaveBackup? {
        finishInterrupted()
        guard isFolder(Paths.saves) else {
            if automatic { return nil }
            throw SaveError("There are no saves yet. Play once, then back them up.")
        }
        // The game may be writing a save at this moment: a copy counts only if nothing moved while it was made.
        for attempt in 0..<4 {
            if attempt > 0 { Thread.sleep(forTimeInterval: 0.4) }
            let before = try listParts()
            if before.allSatisfy({ !$0.path.hasPrefix("saves/") }) {
                if automatic { return nil }
                throw SaveError("There are no saves yet. Play once, then back them up.")
            }
            if automatic, let last = backups().first, let old = try? manifest(last.url), isSame(old, before), (try? check(last, old)) != nil {
                try prune(keep)
                return nil
            }
            guard let made = try copy(before, note: note, automatic: automatic) else { continue }
            if automatic { try prune(keep) }
            return made
        }
        throw SaveError("The game is saving right now. Try again in a moment.")
    }

    /// One try; nil when a file changed meanwhile.
    private static func copy(_ before: [Entry], note: String, automatic: Bool) throws -> SaveBackup? {
        try files.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let date = Date()
        let scratch = folder / ".new-\(UUID().uuidString)"
        defer { try? files.removeItem(at: scratch) }
        try files.createDirectory(at: scratch, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        do {
            // copyItem clones on APFS: the copy takes no room until one of the two changes.
            for part in parts where isFolder(Paths.data / part) { try files.copyItem(at: Paths.data / part, to: scratch / part) }
        } catch {
            if (try? listParts()) != before { return nil }
            throw SaveError("The saves could not be copied: \(error.localizedDescription)")
        }
        guard try listParts() == before else { return nil }
        let sums = try before.map { Manifest.File(path: $0.path, bytes: $0.bytes, sha256: try sum(scratch / $0.path)) }
        let manifest = Manifest(date: date, note: tidy(note), automatic: automatic, files: sums)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        encoder.dateEncodingStrategy = .secondsSince1970
        try encoder.encode(manifest).write(to: scratch / "backup.json", options: .atomic)
        var name = stamp(date) + (automatic ? "-automatic" : "")
        var number = 2
        while files.fileExists(atPath: (folder / name).path) {
            name = stamp(date) + (automatic ? "-automatic" : "") + "-\(number)"
            number += 1
        }
        try files.moveItem(at: scratch, to: folder / name)
        return backups().first { $0.url.lastPathComponent == name }
    }

    /// Removes automatic backups beyond `keep`, the oldest first.
    private static func prune(_ keep: Int) throws {
        for old in backups().filter(\.automatic).dropFirst(max(keep, 1)) { try files.removeItem(at: old.url) }
    }

    /// Moves one of the player's own backups to the Trash.
    static func discard(_ backup: SaveBackup) throws {
        guard backup.url.deletingLastPathComponent().standardizedFileURL == folder.standardizedFileURL else {
            throw SaveError("That is not one of the launcher's backups.")
        }
        try files.trashItem(at: backup.url, resultingItemURL: nil)
    }

    // MARK: Putting back

    /// Puts a backup in place. The present saves are backed up first; if anything goes wrong they stay as they are.
    static func restore(_ backup: SaveBackup) throws {
        finishInterrupted()
        let manifest: Manifest
        do { manifest = try self.manifest(backup.url) } catch {
            throw SaveError("This backup cannot be read. Nothing was changed.")
        }
        try check(backup, manifest)
        try withoutGame { checkOwner in
            guard isFolder(Paths.data), !isLink(Paths.data), !isLink(Paths.saves) else {
                throw SaveError("The game's save folder is missing or is a link. Nothing was changed.")
            }
            // Nothing is pruned here: the oldest automatic backup may be the very one that is wanted.
            try checkOwner()
            try backUp(note: "Before a restore", automatic: true, keep: .max)
            try checkOwner()
            if isFolder(Paths.saves), try !hasVerifiedCopy(Paths.saves) {
                throw SaveError("The current saves have no verified backup. Nothing was restored.")
            }

            // The new state is built beside the old one and checked there. Then two renames change them over: a stop at any
            // point leaves either the old saves or the new ones, never a mix.
            let new = Paths.data / ".saves-new-\(getpid())", old = Paths.data / ".saves-old-\(getpid())"
            defer { if (try? checkOwner()) != nil { try? files.removeItem(at: new) } }
            do {
                try files.copyItem(at: backup.url / "saves", to: new)
                for file in manifest.saves where try sum(new / String(file.path.dropFirst("saves/".count))) != file.sha256 {
                    throw SaveError("A file came out different when it was copied.")
                }
            } catch { throw SaveError("The backup could not be copied. Your saves were not changed. (\(error.localizedDescription))") }
            let had = isFolder(Paths.saves)
            do {
                try checkOwner()
                if had { try files.moveItem(at: Paths.saves, to: old) }
                try beforeSwap?()
                try checkOwner()
                try files.moveItem(at: new, to: Paths.saves)
            } catch {
                try checkOwner()
                if had, !files.fileExists(atPath: Paths.saves.path) { try files.moveItem(at: old, to: Paths.saves) }
                throw SaveError("The saves could not be changed over. Your old ones are back in place. (\(error.localizedDescription))")
            }
            try checkOwner()
            try? files.removeItem(at: old)
        }
    }

    /// Keep the same exclusion through inspection, both renames and recovery.
    /// Callers such as AppModel.load() must never tidy after losing admission.
    static func finishInterrupted() {
        // A normal visit to Saves should never compete with Play for a lock.
        // This check grants no access. Recovery checks again after admission.
        var info = stat()
        if lstat(Paths.lock.path, &info) != 0, errno == ENOENT,
           (try? pendingRestore().isEmpty) == true { return }
        try? withoutGame(recoveryOnly: true) { _ in }
    }

    // Legacy launchers may unlink a PID-first restore on a failed probe.
    private static func restoring(_ pid: pid_t) -> String { "restore-v1 \(pid)\n" }

    /// A failed probe alone cannot distinguish a dead process from inaccessible metadata.
    private static func isGone(_ pid: pid_t, _ owner: stat) -> Bool {
        guard pid > 0 else { return false }
        var program = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &program, size) == size else {
            // PID 1 is always launchd on macOS and can never own a user restore.
            return pid == 1 || (kill(pid, 0) == -1 && errno == ESRCH)
        }
        return program.pbi_uid != getuid() || Int(program.pbi_start_tvsec) > owner.st_ctimespec.tv_sec + 1
    }

    static func pendingRestore() throws -> [String] {
        do {
            return try files.contentsOfDirectory(atPath: Paths.data.path).filter {
                $0.hasPrefix(".saves-old-") || $0.hasPrefix(".saves-new-")
            }
        } catch CocoaError.fileReadNoSuchFile { return [] }
    }

    /// Reject ambiguous staging sets before touching the last complete copy.
    private static func recover(_ names: [String], check: () throws -> Void) throws {
        let uncertain = SaveError("An interrupted restore needs attention. The game must stay closed.")
        var old: URL?, new: URL?, source: pid_t?
        for name in names {
            let previous = name.hasPrefix(".saves-old-")
            let suffix = name.dropFirst(".saves-old-".count)
            let path = Paths.data / name
            guard let pid = pid_t(suffix), pid > 0, suffix == String(pid),
                  source == nil || source == pid, isFolder(path), !isLink(path) else { throw uncertain }
            source = pid
            if previous { old = path } else { new = path }
        }
        var info = stat()
        if lstat(Paths.saves.path, &info) == 0 {
            guard info.st_mode & S_IFMT == S_IFDIR, old == nil || new == nil else { throw uncertain }
            // If the last rename completed there must be a known-good copy of
            // both states. An empty or unrelated folder is not proof of success.
            if let old {
                guard try !list(Paths.saves).isEmpty, try hasVerifiedCopy(Paths.saves),
                      try hasVerifiedCopy(old) else { throw uncertain }
            }
        } else {
            guard errno == ENOENT, let old else { throw uncertain }
            _ = try list(old)
            try check()
            try files.moveItem(at: old, to: Paths.saves)
        }
        for path in [new, old].compactMap({ $0 }) where isFolder(path) {
            try check()
            try files.removeItem(at: path)
        }
    }

    /// The checks make a restore fail here.
    nonisolated(unsafe) static var beforeSwap: (() throws -> Void)?

    /// Compare every relative path, byte count and checksum with a copy
    /// whose own bytes can still be read. Used only for a restore or recovery.
    private static func hasVerifiedCopy(_ root: URL) throws -> Bool {
        let entries = try list(root)
        if entries.isEmpty { return true }
        let expected = try entries.map {
            Manifest.File(path: "saves/" + $0.path, bytes: $0.bytes, sha256: try sum(root / $0.path))
        }.sorted { $0.path < $1.path }
        return backups().contains { backup in
            guard let stored = try? manifest(backup.url),
                  stored.saves.sorted(by: { $0.path < $1.path }) == expected else { return false }
            return (try? check(backup, stored)) != nil
        }
    }

    /// Every file of a backup against its manifest, and nothing in it that the manifest does not name.
    private static func check(_ backup: SaveBackup, _ manifest: Manifest) throws {
        let damaged = SaveError("This backup is damaged: a file is missing or was changed. Nothing was restored.")
        guard isFolder(backup.url), !isLink(backup.url), !isLink(backup.url / "backup.json"),
              !manifest.saves.isEmpty, let found = try? list(backup.url / "saves"),
              found.count == manifest.saves.count else { throw damaged }
        guard Set(found.map { "saves/\($0.path)" }) == Set(manifest.saves.map(\.path)) else { throw damaged }
        for file in manifest.saves where try sum(backup.url / file.path) != file.sha256 { throw damaged }
    }

    // MARK: The game

    /// Never release an abandoned restore and try to reacquire its name.
    /// Serialize recovery on the original owner inode while wine.lock still excludes Play.
    private static func withoutGame(recoveryOnly: Bool = false, _ body: (() throws -> Void) throws -> Void) throws {
        let running = SaveError("The game is running or another restore is in progress. Try again after it ends.")
        let changed = SaveError("The session owner could not be verified. Check the restore before playing.")
        let root = Paths.lock.deletingLastPathComponent()
        for path in ["Library", "Library/Caches", "Library/Caches/victory-macos", "Library/Caches/victory-macos/harness"] {
            guard !isLink(Paths.home / path) else { throw changed }
        }
        if !isFolder(root) { try files.createDirectory(at: root, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700]) }
        let fresh = mkdir(Paths.lock.path, 0o700) == 0
        if !fresh {
            guard errno == EEXIST else { throw changed }
            guard recoveryOnly else { throw running }
        }
        let dir = open(Paths.lock.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard dir >= 0 else { throw changed }
        defer { close(dir) }
        let flags = O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK
        let owner = openat(dir, "owner", flags | (fresh ? O_RDWR | O_CREAT | O_EXCL : O_RDONLY), mode_t(0o600))
        guard owner >= 0 else { throw changed }
        defer { close(owner) }
        var directory = stat(), marker = stat()
        guard fstat(dir, &directory) == 0, directory.st_uid == getuid(),
              fstat(owner, &marker) == 0, marker.st_mode & S_IFMT == S_IFREG,
              marker.st_uid == getuid(), marker.st_nlink == 1 else { throw changed }
        func contents() -> String? {
            var bytes = [UInt8](repeating: 0, count: 64)
            let count = pread(owner, &bytes, 64, 0)
            guard count > 0, count < 64 else { return nil }
            return String(bytes: bytes.prefix(count), encoding: .utf8)
        }
        let expected: String
        if fresh {
            expected = restoring(getpid())
        } else {
            guard let text = contents(),
                  let pid = text.split(whereSeparator: { $0 == " " || $0 == "\n" }).compactMap({ pid_t($0) }).first,
                  text == restoring(pid) || text == "\(pid) launcher-restore\n",
                  isGone(pid, marker) else { throw running }
            expected = text
        }
        guard flock(owner, LOCK_EX | LOCK_NB) == 0 else { throw running }
        if fresh {
            let written = expected.withCString { Darwin.write(owner, $0, expected.utf8.count) }
            guard written == expected.utf8.count else { throw changed }
        }
        func sameDirectory() -> Bool {
            var path = stat()
            return lstat(Paths.lock.path, &path) == 0 && path.st_dev == directory.st_dev && path.st_ino == directory.st_ino
        }
        func check() throws {
            var path = stat()
            guard sameDirectory(), fstatat(dir, "owner", &path, AT_SYMLINK_NOFOLLOW) == 0,
                  path.st_dev == marker.st_dev, path.st_ino == marker.st_ino, path.st_nlink == 1,
                  contents() == expected else { throw changed }
        }
        try check()
        var release = fresh
        defer {
            if release, (try? check()) != nil, unlinkat(dir, "owner", 0) == 0, sameDirectory() {
                rmdir(Paths.lock.path)
            }
        }
        var ancestor = Paths.home
        for component in Paths.data.pathComponents.dropFirst(Paths.home.pathComponents.count) {
            ancestor = ancestor / component
            guard !isLink(ancestor) else { throw changed }
        }
        let pending = try pendingRestore()
        if recoveryOnly && fresh && pending.isEmpty { return }
        guard !isGameRunning() else { throw running }
        try check()
        if !pending.isEmpty {
            guard isFolder(Paths.data), !isLink(Paths.data) else { throw changed }
            // A recovery itself can crash. Its owner PID need not be the staging PID.
            try recover(pending, check: check)
        }
        release = true
        try check()
        try body(check)
    }

    static let sessionNamePattern = "wine|wine64|wineserver|wineserver64|wine-preloader|wine64-preloader|victory[.]exe|game_scarlett_master[.]exe"
    static let sessionLinePattern = #"(^|[[:space:]/\\"])victory[.]exe"?[[:space:]]+run([[:space:]]|$)|(^|[[:space:]/\\"])game_scarlett_master[.]exe"?([[:space:]]|$)|/wine-cx/bin/wine(server)?(64)?"?([[:space:]]|$)"#

    static func probeBlocks(_ reason: Process.TerminationReason, _ status: Int32) -> Bool {
        reason != .exit || status != 1
    }

    // A path in an inspection command is not a running game. Check the executable
    // independently of argv and leave all ambiguous or failed probes blocked.
    static func isInspector(_ executable: String) -> Bool {
        executable == "/usr/bin/pgrep" || executable == "/usr/bin/stat"
    }

    nonisolated(unsafe) static var isGameRunning: () -> Bool = {
        func probe(_ tool: String, _ arguments: [String]) -> (Process, String)? {
            let look = Process(), pipe = Pipe()
            look.executableURL = URL(fileURLWithPath: tool)
            look.arguments = arguments
            look.standardOutput = pipe
            look.standardError = FileHandle.nullDevice
            guard (try? look.run()) != nil else { return nil }
            let bytes = pipe.fileHandleForReading.readDataToEndOfFile()
            look.waitUntilExit()
            guard let text = String(data: bytes, encoding: .utf8) else { return nil }
            return (look, text.trimmingCharacters(in: .newlines))
        }
        guard let (names, _) = probe("/usr/bin/pgrep", ["-ix", Saves.sessionNamePattern]),
              !Saves.probeBlocks(names.terminationReason, names.terminationStatus),
              let (lines, pids) = probe("/usr/bin/pgrep", ["-if", Saves.sessionLinePattern]) else { return true }
        if !Saves.probeBlocks(lines.terminationReason, lines.terminationStatus) { return false }
        guard lines.terminationReason == .exit, lines.terminationStatus == 0, !pids.isEmpty else { return true }
        for entry in pids.split(separator: "\n") {
            guard let pid = Int32(entry), pid > 0,
                  let (ps, name) = probe("/bin/ps", ["-p", String(pid), "-o", "comm="]),
                  ps.terminationReason == .exit, ps.terminationStatus == 0,
                  Saves.isInspector(name) else { return true }
        }
        return false
    }

    // MARK: Files

    private struct Entry: Equatable { var path: String; var bytes: Int64; var date: Date }

    private static func isFolder(_ url: URL) -> Bool {
        (try? files.attributesOfItem(atPath: url.path))?[.type] as? FileAttributeType == .typeDirectory
    }

    private static func isLink(_ url: URL) -> Bool {
        (try? files.attributesOfItem(atPath: url.path))?[.type] as? FileAttributeType == .typeSymbolicLink
    }

    private static func listParts() throws -> [Entry] {
        try parts.filter { files.fileExists(atPath: (Paths.data / $0).path) || isLink(Paths.data / $0) }.flatMap { part in
            try list(Paths.data / part).map { Entry(path: "\(part)/\($0.path)", bytes: $0.bytes, date: $0.date) }
        }
    }

    /// Every file under a folder, by its path from there. A link, or anything that is neither file nor folder, is refused: it
    /// could lead out of the folder.
    private static func list(_ root: URL) throws -> [Entry] {
        var found: [Entry] = []
        func walk(_ url: URL, _ path: String) throws {
            let facts = try files.attributesOfItem(atPath: url.path)
            switch facts[.type] as? FileAttributeType {
            case .typeDirectory:
                for name in try files.contentsOfDirectory(atPath: url.path).sorted() where name != ".DS_Store" {
                    try walk(url / name, path.isEmpty ? name : "\(path)/\(name)")
                }
            case .typeRegular:
                found.append(Entry(path: path, bytes: (facts[.size] as? NSNumber)?.int64Value ?? 0, date: facts[.modificationDate] as? Date ?? .distantPast))
            default:
                throw SaveError("The save folder holds a link (\(path.isEmpty ? root.lastPathComponent : path)). The launcher does not follow it.")
            }
        }
        try walk(root, "")
        return found
    }

    private static func manifest(_ folder: URL) throws -> Manifest {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        let manifest = try decoder.decode(Manifest.self, from: Data(contentsOf: folder / "backup.json"))
        // A path that leads out of the backup is no path of ours.
        guard manifest.version == 1, manifest.files.allSatisfy({ file in
            parts.contains { file.path.hasPrefix($0 + "/") } && !file.path.split(separator: "/", omittingEmptySubsequences: false).contains { $0 == ".." || $0.isEmpty }
        }) else { throw SaveError("This backup cannot be read.") }
        return manifest
    }

    private static func sum(_ file: URL) throws -> String {
        SHA256.hash(data: try Data(contentsOf: file, options: .mappedIfSafe)).map { String(format: "%02x", $0) }.joined()
    }

    /// Whether the saves are what a backup holds: names and sizes first, the content only then.
    private static func isSame(_ manifest: Manifest, _ now: [Entry]) -> Bool {
        let now = now.filter { $0.path.hasPrefix("saves/") }.sorted { $0.path < $1.path }, then = manifest.saves.sorted { $0.path < $1.path }
        guard now.map(\.path) == then.map(\.path), now.map(\.bytes) == then.map(\.bytes) else { return false }
        return then.allSatisfy { file in (try? sum(Paths.data / file.path)) == file.sha256 }
    }

    private static func tidy(_ note: String) -> String {
        String(note.split(whereSeparator: \.isWhitespace).joined(separator: " ").prefix(120))
    }

    private static func stamp(_ date: Date) -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd_HH.mm.ss"
        return format.string(from: date)
    }
}
