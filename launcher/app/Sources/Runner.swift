// SPDX-License-Identifier: GPL-3.0-or-later
// Starts and stops the game through Resources/start.sh, and knows whether one runs. The script and the game belong to
// themselves: they are in a process group of their own and write to files, so closing the launcher does not touch them.

import AppKit
import Darwin
import Foundation
import Observation

@MainActor @Observable
final class Runner {
    enum State: Equatable {
        case idle
        /// Getting ready; the text says with what.
        case starting(String)
        /// The game's shaders are translated before it starts, and then Metal builds pipelines of them: how many are done, and
        /// how many there are. 0: not known yet.
        case preparing(Step, done: Int, total: Int)
        case running(since: Date)
        case stopping
        /// The last start did not work; the text says why, in plain words.
        case failed(String)
        /// A game runs that this launcher did not start.
        case elsewhere
    }

    enum Step: Equatable { case shaders, pipelines }

    var state = State.idle
    /// The log of the game that runs or ran last.
    var log: URL?
    /// The game itself ended the last start, with a crash or an error. Only then can other settings help: a full disk or a
    /// damaged build says what it needs.
    var gameFailed = false
    /// What the last start had to leave out or could not do, a sentence each.
    var notes: [String] = []
    /// Called when a game this launcher started has ended.
    @ObservationIgnored var whenEnded: () -> Void = {}

    var isBusy: Bool {
        switch state {
        case .idle, .failed: false
        default: true
        }
    }

    /// A start of ours, kept on the disk so that a launcher opened later finds the game again.
    private struct Launch: Codable, Sendable {
        var pid: Int32
        var date: Date
        var build: String
        var hide: Bool
        /// How many settings it had changed. Missing in the note of an older launcher.
        var changed: Int?
        var ticket: UUID?
        var identity: Identity?
        var launcherPID: pid_t?
    }

    @ObservationIgnored private var launch: Launch?
    @ObservationIgnored private var startedHere = false
    @ObservationIgnored private var fileEvents: DispatchSourceFileSystemObject?
    @ObservationIgnored private var exitEvent: DispatchSourceProcess?
    @ObservationIgnored private var activation: NSObjectProtocol?
    /// How far the script's output has been read, and what it said.
    @ObservationIgnored private var transcript: FileHandle?
    @ObservationIgnored private var offset: UInt64 = 0
    @ObservationIgnored private var problem: String?
    @ObservationIgnored private var ended: Int32?
    @ObservationIgnored private var cancelled = false
    @ObservationIgnored private var stopAsked = false
    @ObservationIgnored private var skipAsked = false
    @ObservationIgnored private var didHide = false

    // Older launchers truncate run/output.txt and trust run/start.json for Stop.
    private static var folder: URL { Paths.support / "run-v017" }
    private static var record: URL { folder / "start.json" }
    private static var output: URL { folder / "output.txt" }

    /// The script and the program it calls back. The checks put their own here.
    @ObservationIgnored var script = Bundle.main.resourceURL.map { $0 / "start.sh" }
    @ObservationIgnored var program = Bundle.main.executableURL

    // MARK: Start

    func play(_ profile: Profile, build: Build, preferences: Preferences) {
        // A competing Play must not attach to an existing session.
        guard !isBusy else { return }
        guard let script, let program else { state = .failed("The launcher's start script is missing."); return }
        notes = []
        log = nil
        gameFailed = false
        stopAsked = false
        state = .starting("Getting ready")
        let environment = Runner.environment(preferences, program: program)
        let folder = Runner.folder
        Task {
            let claim: Claim
            do {
                claim = try await Task.detached {
                    Saves.finishInterrupted()
                    return try Runner.reserve(script, build.url, folder, environment, dry: false)
                }.value
            } catch {
                state = stopAsked ? .idle : .failed(error.localizedDescription)
                return
            }
            if stopAsked { await Task.detached { claim.cancel() }.value; state = .idle; return }
            if preferences.backupBeforePlay {
                state = .starting("Backing up your saves")
                let keep = preferences.keepBackups
                let failure = await Task.detached { () -> String? in
                    do { try claim.check(); try Saves.backUp(note: "Before playing", automatic: true, keep: keep); return nil } catch { return error.localizedDescription }
                }.value
                if let failure { notes.append("Your saves could not be backed up before this start: \(failure)") }
            }
            if stopAsked { await Task.detached { claim.cancel() }.value; state = .idle; return }
            do { try begin(profile, build, preferences, claim) } catch {
                await Task.detached { claim.cancel() }.value
                state = .failed("The game could not be started: \(error.localizedDescription)")
            }
        }
    }

    private func begin(_ profile: Profile, _ build: Build, _ preferences: Preferences, _ claim: Claim) throws {
        try claim.check()
        let files = try Runner.write(profile, build: build, to: Runner.folder)
        notes += files.notes
        let changed = files.lines.isEmpty ? 0 : profile.changes
        let next = Launch(pid: claim.pid, date: claim.started, build: build.url.path,
                          hide: preferences.hideWhilePlaying, changed: changed, ticket: claim.ticket,
                          identity: claim.identity, launcherPID: getpid())
        try Data().write(to: Runner.output, options: .atomic)
        let output = try FileHandle(forReadingFrom: Runner.output)
        try JSONEncoder().encode(next).write(to: Runner.record, options: .atomic)
        try? StartRecord(date: Date(), profile: profile.name, build: build.name, options: files.lines).add()
        try claim.proceed()
        follow(next, output: output, child: true)
    }

    private struct AdmissionError: LocalizedError {
        let errorDescription: String?
        init(_ reason: String) { errorDescription = reason }
    }

    // Closing the reply before GO cancels the start. Only the shell owns wine.lock.
    private struct Claim: Sendable {
        let pid: pid_t
        let started: Date
        let ticket: UUID
        let reply: FileHandle
        let identity: Identity

        func check() throws {
            guard Runner.identify(pid, ticket) == identity else { throw AdmissionError("The session owner changed.") }
        }

        func proceed() throws {
            try check()
            try reply.write(contentsOf: Data("GO\n".utf8))
            try? reply.close()
        }

        func cancel() {
            try? reply.close()
            Runner.collectRefusal(pid)
        }
    }

    // The shell reports a refusal before its EXIT trap gives up the launch
    // lock. Let it finish before returning to Play. All callers are detached.
    // An unresponsive helper keeps its own lock. Never unlink or signal it.
    nonisolated private static func collectRefusal(_ pid: pid_t) {
        let done = DispatchGroup()
        DispatchQueue.global(qos: .userInitiated).async(group: done) { _ = reap(pid) }
        _ = done.wait(timeout: .now() + 2)
    }

    nonisolated private static func reap(_ pid: pid_t) -> Bool {
        var status: Int32 = 0
        var result: pid_t
        repeat { result = waitpid(pid, &status, 0) } while result < 0 && errno == EINTR
        return result == pid && status == 0
    }

    private struct Identity: Codable, Equatable, Sendable {
        let directory, owner, control: String
        let birth: UInt64
    }

    nonisolated private static func key(_ info: stat) -> String { "\(info.st_dev):\(info.st_ino)" }

    nonisolated private static func identify(_ pid: pid_t, _ ticket: UUID) -> Identity? {
        let marker = Paths.lock / "owner"
        let control = Paths.lock / "request-\(ticket.uuidString)"
        var dir = stat(), owner = stat(), request = stat(), process = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard pid > 1, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &process, size) == size,
              process.pbi_uid == getuid(), process.pbi_status != SZOMB,
              lstat(Paths.lock.path, &dir) == 0, dir.st_mode & S_IFMT == S_IFDIR,
              lstat(marker.path, &owner) == 0, owner.st_mode & S_IFMT == S_IFREG, owner.st_nlink == 1,
              lstat(control.path, &request) == 0, request.st_mode & S_IFMT == S_IFREG, request.st_nlink == 1,
              (try? Data(contentsOf: marker)) == Data("\(pid) game \(ticket.uuidString)\n".utf8) else { return nil }
        return Identity(directory: key(dir), owner: key(owner), control: key(request),
                        birth: UInt64(process.pbi_start_tvsec) * 1_000_000 + UInt64(process.pbi_start_tvusec))
    }

    /// A writer can split READY across writes or have another process inherit
    /// stdout. Read one bounded line with a single monotonic deadline.
    nonisolated static func admissionLine(_ pipe: FileHandle, milliseconds: Int32 = 15_000) throws -> String {
        let failed = AdmissionError("The launch script did not confirm admission.")
        guard milliseconds > 0 else { throw failed }
        let end = DispatchTime.now().uptimeNanoseconds + UInt64(milliseconds) * 1_000_000
        let fd = pipe.fileDescriptor
        var line = [UInt8]()
        while line.count < 512 {
            let now = DispatchTime.now().uptimeNanoseconds
            guard now < end else { throw failed }
            var status = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            let result = poll(&status, 1, Int32((end - now + 999_999) / 1_000_000))
            if result < 0 && errno == EINTR { continue }
            guard result == 1, status.revents & Int16(POLLIN | POLLHUP) != 0 else { throw failed }
            var bytes = [UInt8](repeating: 0, count: 512 - line.count)
            let count = bytes.withUnsafeMutableBytes { Darwin.read(fd, $0.baseAddress!, $0.count) }
            if count < 0 && errno == EINTR { continue }
            guard count > 0 else { throw failed }
            line.append(contentsOf: bytes.prefix(count))
            if let newline = line.firstIndex(of: 10) {
                guard newline == line.count - 1, !line.contains(0),
                      let message = String(bytes: line, encoding: .utf8) else { throw failed }
                return message
            }
        }
        throw failed
    }

    nonisolated private static func reserve(_ script: URL, _ build: URL, _ base: URL,
                                            _ environment: [String: String], dry: Bool) throws -> Claim {
        let ticket = UUID()
        let folder = dry ? base / "try-\(ticket.uuidString)" : base
        var env = environment
        env["VL_TICKET"] = ticket.uuidString
        let ready = Pipe(), go = Pipe()
        let reply = go.fileHandleForWriting
        guard fcntl(reply.fileDescriptor, F_SETNOSIGPIPE, 1) == 0 else {
            throw AdmissionError("The launcher could not prepare a private start.")
        }
        // A pre-protocol script must reject the argument count before it can run.
        let args = ["/bin/sh", script.path, "--launcher-v1"] + (dry ? ["--dry-run"] : [])
            + [build.path, (folder / "options.txt").path, (folder / "game-settings.txt").path]
        let pid = try spawn(args, environment: env, input: go.fileHandleForReading.fileDescriptor,
                            output: ready.fileHandleForWriting.fileDescriptor)
        do {
            try go.fileHandleForReading.close()
            try ready.fileHandleForWriting.close()
            let message = try admissionLine(ready.fileHandleForReading)
            guard let identity = identify(pid, ticket),
                  message == "READY \(ticket.uuidString) \(identity.directory) \(identity.owner) \(identity.control)\n" else {
                let reason = message.split(separator: "\n").first { $0.hasPrefix("PROBLEM ") }
                throw AdmissionError(reason.map { String($0.dropFirst(8)) } ?? "The launcher could not reserve this session.")
            }
            guard try Saves.pendingRestore().isEmpty else {
                throw AdmissionError("An interrupted restore needs attention. Reopen the launcher before playing.")
            }
            let started = Date(timeIntervalSince1970: Double(identity.birth) / 1_000_000)
            return Claim(pid: pid, started: started, ticket: ticket, reply: reply, identity: identity)
        } catch {
            try? reply.close()
            // Close both directions before collecting a child that may still be writing.
            try? ready.fileHandleForReading.close()
            collectRefusal(pid)
            throw error
        }
    }

    /// The options and the game's settings for one start, as files for start.sh.
    nonisolated private static func write(_ profile: Profile, build: Build, to folder: URL) throws -> (options: URL, game: URL, lines: [String], notes: [String]) {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let result = Compose.run(profile, for: build)
        let options = Compose.optionsFile(result), game = Compose.gameFile(result)
        try Data(options.utf8).write(to: folder / "options.txt", options: .atomic)
        try Data(game.utf8).write(to: folder / "game-settings.txt", options: .atomic)
        let lines = (options + game).split(separator: "\n").map(String.init)
        return (folder / "options.txt", folder / "game-settings.txt", lines, result.notes)
    }

    /// Nothing of the launcher's own surroundings reaches the game.
    private static func environment(_ preferences: Preferences, program: URL) -> [String: String] {
        let own = ProcessInfo.processInfo.environment
        var e = [
            "HOME": Paths.home.path, "USER": NSUserName(), "LOGNAME": NSUserName(), "LANG": "en_US.UTF-8",
            "TMPDIR": own["TMPDIR"] ?? NSTemporaryDirectory(), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "VL_APP": program.path,
        ]
        if !preferences.gameFolder.isEmpty { e["VL_GAME_DIR"] = preferences.gameFolder }
        if !preferences.tablesFile.isEmpty { e["VL_BCPACK_TABLES"] = preferences.tablesFile }
        return e
    }

    /// The two anonymous pipes exist only for admission. The script disconnects
    /// both before starting anything that should outlive the launcher.
    nonisolated private static func spawn(_ arguments: [String], environment: [String: String], input: Int32, output: Int32) throws -> pid_t {
        var actions: posix_spawn_file_actions_t?
        var attributes: posix_spawnattr_t?
        func checked(_ code: Int32) throws {
            if code != 0 { throw NSError(domain: NSPOSIXErrorDomain, code: Int(code)) }
        }
        try checked(posix_spawn_file_actions_init(&actions))
        defer { posix_spawn_file_actions_destroy(&actions) }
        try checked(posix_spawnattr_init(&attributes))
        defer { posix_spawnattr_destroy(&attributes) }
        guard input > 2, output > 2 else { throw AdmissionError("The launcher needs private start channels.") }
        try checked(posix_spawn_file_actions_adddup2(&actions, input, 0))
        try checked(posix_spawn_file_actions_adddup2(&actions, output, 1))
        try checked(posix_spawn_file_actions_adddup2(&actions, output, 2))
        try checked(posix_spawn_file_actions_addclose(&actions, input))
        try checked(posix_spawn_file_actions_addclose(&actions, output))
        var all = sigset_t(), none = sigset_t()
        sigfillset(&all)
        sigemptyset(&none)
        try checked(posix_spawnattr_setsigdefault(&attributes, &all))
        try checked(posix_spawnattr_setsigmask(&attributes, &none))
        try checked(posix_spawnattr_setpgroup(&attributes, 0))
        try checked(posix_spawnattr_setflags(
            &attributes, Int16(POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK)))
        var argv = arguments.map { strdup($0) } + [nil]
        var envp = environment.map { strdup("\($0.key)=\($0.value)") } + [nil]
        defer { (argv + envp).forEach { free($0) } }
        guard !argv.dropLast().contains(nil), !envp.dropLast().contains(nil) else { throw AdmissionError("The launch arguments could not be prepared.") }
        var pid: pid_t = 0
        let error = posix_spawn(&pid, arguments[0], &actions, &attributes, &argv, &envp)
        guard error == 0 else { throw NSError(domain: NSPOSIXErrorDomain, code: Int(error)) }
        return pid
    }

    // MARK: While it runs

    /// Follows the script by events alone: a line it writes, and its end. While the game plays nothing happens here.
    private func follow(_ new: Launch, output: FileHandle, child: Bool = false) {
        exitEvent?.cancel()
        transcript = output
        startedHere = child
        launch = new
        offset = 0
        problem = nil
        ended = nil
        cancelled = false
        skipAsked = false
        didHide = false
        let file = dup(output.fileDescriptor)
        if file >= 0 {
            let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: file, eventMask: [.write, .extend], queue: .main)
            source.setEventHandler { [weak self] in MainActor.assumeIsolated { self?.look() } }
            source.setCancelHandler { close(file) }
            source.resume()
            fileEvents = source
        }
        let source = DispatchSource.makeProcessSource(identifier: new.pid, eventMask: .exit, queue: .main)
        source.setEventHandler { [weak self] in MainActor.assumeIsolated { self?.finish(new, child: child) } }
        source.resume()
        exitEvent = source
        look()
        // It may have ended before anybody listened.
        if !Runner.lives(new.pid, since: new.date) { finish(new, child: child) }
    }

    /// Reads what the script has written since the last look, whole lines only.
    private func look() {
        guard let launch, let handle = transcript else { return }
        try? handle.seek(toOffset: offset)
        guard let data = try? handle.readToEnd(), let end = data.lastIndex(of: 10) else { return }
        offset += UInt64(end - data.startIndex + 1)
        for line in String(decoding: data[...end], as: UTF8.self).split(separator: "\n") {
            let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
            guard parts.count == 2 else { continue }
            switch parts[0] {
            case "PROBLEM": problem = parts[1]
            case "NOTE": notes.append(parts[1])
            case "STATE": step(parts[1], launch)
            default: break
            }
        }
    }

    private func step(_ text: String, _ launch: Launch) {
        let parts = text.split(separator: " ", maxSplits: 1).map(String.init)
        let rest = parts.count == 2 ? parts[1] : ""
        switch parts.first {
        case "playing":
            log = URL(fileURLWithPath: rest)
            // Asked to stop while the game was on its way up.
            if !stopAsked { state = .running(since: launch.date) }
            if launch.hide { hideWhenTheGameShows(launch) }
        case "ended": ended = Int32(rest)
        case "cancelled": cancelled = true
        case "verify", "prepare", "start": if !stopAsked { state = .starting(rest) }
        case "shaders", "pipelines":
            let count = rest.split(separator: " ").compactMap { Int($0) }
            if !stopAsked && !skipAsked && count.count == 2 {
                state = .preparing(parts[0] == "shaders" ? .shaders : .pipelines, done: min(count[0], count[1]), total: count[1])
            }
        default: break
        }
    }

    private func finish(_ event: Launch, child: Bool) {
        guard let launch, launch.pid == event.pid, launch.ticket == event.ticket, launch.date == event.date else { return }
        // A failed process probe is not an exit, and a second observer must
        // never reap the first Runner's child, even in the same app.
        var code: Int32?
        if child {
            var status: Int32 = 0, result: pid_t
            repeat { result = waitpid(event.pid, &status, WNOHANG) } while result < 0 && errno == EINTR
            if result == 0 { return }
            if result == event.pid && status & 0x7f == 0 { code = status >> 8 & 0xff }
        }
        look()
        fileEvents?.cancel()
        exitEvent?.cancel()
        fileEvents = nil
        exitEvent = nil
        self.launch = nil
        // An observer may finish after another launch has already replaced start.json.
        // Only the next admitted writer replaces it. Never unlink by pathname here.
        state = outcome(ended ?? code, changed: launch.changed ?? 0)
        transcript = nil
        stopAsked = false
        comeBack()
        whenEnded()
    }

    /// What the player is told when it is over.
    private func outcome(_ status: Int32?, changed: Int) -> State {
        gameFailed = false
        if stopAsked || cancelled || status == 130 { return .idle }
        if let problem { return .failed(problem) }
        let code = status.map { " (code \($0))" } ?? ""
        guard let log else {
            gameFailed = true
            // The script's own words come last: they may be long, and the page shows five lines.
            return .failed("The game did not start\(code). " + (changed > 0 ? Runner.suspect(changed) + " " : "") + lastLine())
        }
        let crashed = Runner.crashed(log)
        guard crashed || status ?? 0 != 0 else { return .idle }
        gameFailed = true
        // The log has a speed only for the world, not for menus and loading screens. The game sets most of its graphics up
        // before that, so a setting it cannot take ends it there.
        if Sessions.read(log)?.points.isEmpty ?? true {
            let what = crashed ? "The game stopped while it was loading." : status == 70 ? "Rosetta reported an error while the game was loading." : "The game closed with an error while it was loading\(code)."
            return .failed("\(what) \(changed > 0 ? Runner.suspect(changed) : Runner.again)")
        }
        if crashed { return .failed("The game crashed. Check the session log for details. A crash record is available only if you enabled it.") }
        return .failed(status == 70 ? "Rosetta reported an error. The session's log has the details." : "The game closed with an error\(code). The session's log has the details.")
    }

    /// For a game that did not get as far as its world, with changed settings.
    nonisolated static func suspect(_ changed: Int) -> String {
        // A hard space: the number stays with its word at the end of a line.
        (changed == 1 ? "1\u{A0}setting is changed, and that may be the reason." : "\(changed)\u{A0}settings are changed, and one of them may be the reason.")
            + " Start once with the tested settings to find out; your profile stays as it is."
    }

    nonisolated static let again = "Start it again. If it still fails, verify the files in Builds and check the log in Sessions."

    private func lastLine() -> String {
        guard let transcript else { return "" }
        try? transcript.seek(toOffset: 0)
        let text = String(decoding: (try? transcript.readToEnd()) ?? Data(), as: UTF8.self)
        return text.split(separator: "\n").last { !$0.hasPrefix("STATE") }.map(String.init) ?? ""
    }

    /// Every crash so far left this mark near the end of the log, and no session that ended normally has it.
    private static func crashed(_ log: URL) -> Bool {
        guard let handle = try? FileHandle(forReadingFrom: log), let size = try? handle.seekToEnd() else { return false }
        defer { try? handle.close() }
        try? handle.seek(toOffset: size > 1 << 20 ? size - 1 << 20 : 0)
        guard let tail = try? handle.readToEnd() else { return false }
        return tail.range(of: Data("unhandled exception".utf8)) != nil
    }

    // MARK: Stop

    /// Ask the owning script to stop. The page confirms the potential loss of unsaved progress first.
    func stop() {
        guard let launch else {
            // Still backing up the saves: nothing runs yet.
            if case .starting = state { stopAsked = true; state = .stopping }
            return
        }
        guard !stopAsked else { return }
        guard request("stop", for: launch) else {
            notes.append("The session owner could not be confirmed. Nothing was stopped.")
            return
        }
        stopAsked = true
        state = .stopping
    }

    /// Starts the game without the shaders that are left. It translates them while it plays, or the next start does.
    func skipShaders() {
        guard let launch, case .preparing = state else { return }
        guard request("skip", for: launch) else { return }
        skipAsked = true
        state = .starting("Starting without the rest of the shaders")
    }

    /// A reopened launcher can only request a change from the same session.
    /// No PID signals or prefix-wide stop from a launcher holding an old record.
    private func request(_ command: String, for launch: Launch) -> Bool {
        guard let ticket = launch.ticket, let identity = launch.identity, let origin = launch.launcherPID,
              origin > 1, startedHere || (kill(origin, 0) == -1 && errno == ESRCH),
              Runner.identify(launch.pid, ticket) == identity else { return false }
        let file = Paths.lock / "request-\(ticket.uuidString)"
        let fd = open(file.path, O_WRONLY | O_APPEND | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return false }
        defer { close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_nlink == 1,
              Runner.key(info) == identity.control, Runner.identify(launch.pid, ticket) == identity else { return false }
        let line = command + "\n"
        return line.withCString { Darwin.write(fd, $0, line.utf8.count) == line.utf8.count }
    }

    // MARK: Is one running?

    /// Looks whether a game runs. Cheap; called when the window comes to the front.
    func refresh() {
        if launch != nil { return }
        if case .starting = state { return }
        if state == .stopping { return }
        let owner = Runner.lockOwner()
        if let owner, owner > 1, let mine = Runner.ownLaunch(owner),
           Runner.lives(mine.pid, since: mine.date),
           let output = try? FileHandle(forReadingFrom: mine.ticket == nil ? Paths.support / "run/output.txt" : Runner.output),
           Runner.matches(mine) {
            state = .starting("Starting the game")
            follow(mine, output: output)
            return
        }
        // The launcher itself holds the lock while it puts saves back: that is no game.
        if let owner, owner > 1, owner != getpid(), kill(owner, 0) == 0 {
            state = .elsewhere
            tellWhenOver(owner)
        } else if state == .elsewhere {
            state = .idle
        }
    }

    /// Play becomes possible again by itself when the other session has ended.
    private func tellWhenOver(_ owner: pid_t) {
        guard exitEvent == nil else { return }
        let source = DispatchSource.makeProcessSource(identifier: owner, eventMask: .exit, queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                guard self?.launch == nil else { return }
                self?.exitEvent?.cancel()
                self?.exitEvent = nil
                self?.refresh()
            }
        }
        source.resume()
        exitEvent = source
    }

    private static func ownLaunch(_ owner: pid_t) -> Launch? {
        for file in [record, Paths.support / "run/start.json"] {
            if let bytes = try? Data(contentsOf: file),
               let item = try? JSONDecoder().decode(Launch.self, from: bytes),
               item.pid == owner, (item.ticket != nil) == (file == record), matches(item) { return item }
        }
        return nil
    }

    private static func matches(_ launch: Launch) -> Bool {
        if let ticket = launch.ticket {
            guard let identity = launch.identity else { return false }
            return identify(launch.pid, ticket) == identity
        }
        return (try? Data(contentsOf: Paths.lock / "owner")) == Data("\(launch.pid) game\n".utf8)
    }

    private static func lockOwner() -> pid_t? {
        let owner = Paths.lock / "owner"
        var info = stat()
        guard lstat(Paths.lock.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              lstat(owner.path, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_nlink == 1 else { return nil }
        guard let text = try? String(contentsOf: owner, encoding: .utf8),
              !text.hasSuffix(" launcher-restore\n") else { return nil }
        return text.split(separator: " ").first.flatMap { pid_t($0) }
    }

    /// When a process of this user began; nil when there is none with that number.
    private static func began(_ pid: pid_t) -> Date? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard pid > 1, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size, info.pbi_status != SZOMB else { return nil }
        return Date(timeIntervalSince1970: Double(info.pbi_start_tvsec))
    }

    /// Whether that very process still runs: numbers are used again, so the time it began must fit too.
    private static func lives(_ pid: pid_t, since date: Date) -> Bool {
        began(pid).map { abs($0.timeIntervalSince(date)) < 10 } ?? false
    }

    // MARK: The window

    /// The launcher leaves the screen when the game's own window comes to the front, not before: until then the player
    /// sees that something happens.
    private func hideWhenTheGameShows(_ launch: Launch) {
        guard let app = NSApp, activation == nil else { return }
        let wine = launch.build + "/target/wine-cx/"
        if NSWorkspace.shared.frontmostApplication?.executableURL?.path.hasPrefix(wine) ?? false { didHide = true; app.hide(nil); return }
        activation = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] n in
            let front = n.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            guard front?.executableURL?.path.hasPrefix(wine) ?? false else { return }
            MainActor.assumeIsolated { self?.didHide = true; self?.forgetActivation(); app.hide(nil) }
        }
    }

    private func forgetActivation() {
        if let activation { NSWorkspace.shared.notificationCenter.removeObserver(activation) }
        activation = nil
    }

    /// Back on the screen after the game, without taking the keyboard from what the player does now.
    private func comeBack() {
        forgetActivation()
        if didHide { NSApp?.unhideWithoutActivation() }
        didHide = false
    }

    // MARK: Try it out

    /// What a start would do, without starting anything.
    func dryRun(_ profile: Profile, build: Build, preferences: Preferences) async -> (ok: Bool, text: String) {
        guard let script, let program else { return (false, "The launcher's start script is missing.") }
        guard !isBusy else { return (false, "Another VIctory session is busy.") }
        let base = Runner.folder
        let environment = Runner.environment(preferences, program: program)
        return await Task.detached {
            do {
                let claim = try Runner.reserve(script, build.url, base, environment, dry: true)
                var started = false
                defer { if !started { claim.cancel() } }
                let folder = base / "try-\(claim.ticket.uuidString)"
                try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                guard mkdir(folder.path, 0o700) == 0 else { throw AdmissionError("The preview folder could not be created.") }
                var original = stat()
                guard lstat(folder.path, &original) == 0, original.st_mode & S_IFMT == S_IFDIR else { throw CocoaError(.fileReadUnknown) }
                defer {
                    var now = stat()
                    if lstat(folder.path, &now) == 0, Runner.key(now) == Runner.key(original) {
                        for file in ["options.txt", "game-settings.txt", "output.txt"] { unlink((folder / file).path) }
                        rmdir(folder.path)
                    }
                }
                try claim.check()
                _ = try Runner.write(profile, build: build, to: folder)
                let output = folder / "output.txt"
                try Data().write(to: output, options: .withoutOverwriting)
                try claim.proceed()
                started = true
                let ok = Runner.reap(claim.pid)
                return (ok, try String(contentsOf: output, encoding: .utf8))
            } catch { return (false, error.localizedDescription) }
        }.value
    }
}

extension Profile {
    /// How many settings differ from the tested ones, the player's own lines included.
    var changes: Int { Catalogue.all.count { values[$0.id] ?? $0.standard != $0.standard } + extra.count }

    /// For a single start with the settings the build was tested with. The player's own profile stays the one in use; the
    /// list of sessions shows this name.
    static var testedOnce: Profile { Profile(name: "Tested settings, once") }
}
