// SPDX-License-Identifier: GPL-3.0-or-later
// What was played: the logs of all builds, read for speed, length and crashes. The logs are only read.

import Foundation

struct Session: Identifiable, Codable {
    /// About five seconds in the world.
    struct Point: Hashable, Codable {
        /// Since the start of the session.
        var second: Double
        /// Frames a second that the game itself drew. Generated frames are not in it.
        var fps: Double
        /// What the graphics chip worked for one of them, in milliseconds.
        var gpu: Double
        /// Delivery counts belong to the last complete report since the previous summary.
        var delivery: Delivery?
    }

    struct Delivery: Hashable, Codable {
        var gaps: Int
        var unshown: Int, shown: Double
        /// Time between successive display timestamps, including generated frames. Absent on older builds.
        var longest: Double?
    }

    var log: URL
    var id: String { log.path }
    var start: Date
    var duration: TimeInterval
    /// The launcher's name of the build; empty when the log does not say.
    var build = ""
    /// The profile it was started with; empty when another launcher started it.
    var profile = ""
    var points: [Point] = []
    /// The middle value of all points: half of the time was faster.
    var typical: Double?
    /// The slowest half minute: the lowest average over 30 seconds in a row. One short stop does not count for more than it is.
    var slowest: Double?
    var crashed = false
    var gpuErrors = 0

    /// Where the slowest half minute is, in seconds since the start.
    var slowStretch: ClosedRange<Double>?
    /// The middle value of what reached the screen, generated frames included.
    var shown: Double?
    /// The first 12 digits of the build's manifest, from the log.
    var manifest = ""
    /// The settings that differed from the standard, a line each.
    var options: [String] = []

    /// Whether something was added to the log within the last minute.
    var isBeingWritten: Bool {
        guard let date = (try? FileManager.default.attributesOfItem(atPath: log.path))?[.modificationDate] as? Date else { return false }
        return abs(date.timeIntervalSinceNow) < 60
    }
}

enum Sessions {
    /// The newest sessions of all builds, newest first.
    static func recent(_ count: Int) async -> [Session] {
        await Task.detached(priority: .userInitiated) {
            let builds = Builds.find()
            let logs = files(builds.map(\.url)).prefix(count)
            var cache = Cache.read()
            var found: [Session] = []
            var changed = false
            for (offset, log) in logs.enumerated() {
                // Logs that grow or are new are read again, one after the other: the game may be running.
                let key = Cache.key(log)
                let session: Session?
                if let kept = cache.entries[log.path], kept.key == key {
                    session = kept.session
                } else {
                    session = autoreleasepool { read(log) }
                    if let session {
                        cache.entries[log.path] = Cache.Entry(key: key, session: session)
                        changed = true
                    }
                }
                if offset % 8 == 7 { await Task.yield() }
                if let session { found.append(session) }
            }
            if changed {
                let present = Set(logs.map(\.path))
                cache.entries = cache.entries.filter { present.contains($0.key) }
                cache.write()
            }
            return named(found, builds: builds, starts: StartRecord.all())
        }.value
    }

    /// The logs in the folders `runs` of these builds, newest first. A log that was copied along with a build counts once.
    static func files(_ builds: [URL]) -> [URL] {
        var seen = Set<String>()
        var logs: [URL] = []
        for build in builds {
            let runs = build / "runs"
            for name in (try? FileManager.default.contentsOfDirectory(atPath: runs.path)) ?? []
            where name.wholeMatch(of: #/[0-9]{8}_[0-9]{6}_.*_r7\.log/#) != nil && seen.insert(name).inserted {
                logs.append(runs / name)
            }
        }
        return logs.sorted { $0.lastPathComponent > $1.lastPathComponent }
    }

    /// Adds the names of build and profile, which are not kept: folders and profiles come and go.
    static func named(_ sessions: [Session], builds: [Build], starts: [StartRecord]) -> [Session] {
        sessions.map { session in
            var session = session
            session.build = Builds.title(manifest: session.manifest, among: builds)
            // The launcher notes a start before it checks the build, so its note is a little older than the log.
            if let start = starts.last(where: { $0.date <= session.start.addingTimeInterval(5) && session.start.timeIntervalSince($0.date) < 300 }) {
                session.profile = start.profile
                session.options = start.options
            }
            return session
        }
    }

    static func read(_ log: URL) -> Session? {
        guard let data = try? Data(contentsOf: log, options: .mappedIfSafe), !data.isEmpty else { return nil }
        let changed = (try? log.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
        return data.withUnsafeBytes { parse($0, log: log, changed: changed) }
    }

    // MARK: Reading a log

    /// `changed`: when the file was last written, for a log without a time in its last lines.
    static func parse(_ bytes: UnsafeRawBufferPointer, log: URL, changed: Date?) -> Session? {
        guard let base = bytes.baseAddress, bytes.count > 0 else { return nil }
        let text = Text(base: base.assumingMemoryBound(to: UInt8.self), count: bytes.count)
        let head = text.plain(0..<min(text.count, 8192), limit: 8192)
        guard let start = startDate(head, log) else { return nil }
        var session = Session(log: log, start: start, duration: 0)
        if let found = head.firstMatch(of: #/SHA-256 ([0-9a-f]{64})/#) { session.manifest = String(found.1.prefix(12)) }

        // About every five seconds the layer writes how many of the title's own frames it drew (fps), and the bridge what
        // reached the screen, generated frames included (visible_fps, without a time of its own).
        let summaries = text.places("metal frame summary")
        let deliveries = text.places("victory_metal: delivery ")
        var shown: [Double] = []
        var delivery = 0
        for place in summaries {
            let whole = text.line(place)
            // The last line of a log can be cut off inside a number.
            guard text.base[whole.upperBound - 1] == 10 else { continue }
            let line = text.plain(whole, limit: 2000)
            let deliveryBefore = delivery
            while delivery < deliveries.count, deliveries[delivery] < place { delivery += 1 }
            guard let time = stamp(line), let fps = number(" fps=", line), let gpu = number(" gpu_ms=", line) else { continue }
            if let count = count(" gpu_errors=", line) { session.gpuErrors = max(session.gpuErrors, count) }
            // Menus and loading screens cost the graphics chip next to nothing; the world never took under 20 ms.
            guard gpu >= 20, fps > 0 else { continue }
            // A corrected wall clock can run backwards. The chart searches
            // ordered samples and a slow stretch requires an ascending range.
            let second = time - start.timeIntervalSince1970
            guard second >= 0, second > (session.points.last?.second ?? -1) else { continue }
            var point = Session.Point(second: second, fps: fps, gpu: gpu)
            if delivery > deliveryBefore {
                let record = text.plain(text.line(deliveries[delivery - 1]), limit: 400)
                if let all = number(" visible_fps ", record) {
                    shown.append(all)
                    if let gaps = count(" gaps90 ", record), let unshown = count(" unshown ", record) {
                        let longest = number(" longest_ms ", record).flatMap { $0 > 0 ? $0 : nil }
                        point.delivery = .init(gaps: gaps, unshown: unshown, shown: all, longest: longest)
                    }
                }
            }
            session.points.append(point)
        }
        session.typical = median(session.points.map(\.fps))
        session.shown = median(shown)
        if let slow = slowest(session.points) {
            session.slowest = slow.average
            session.slowStretch = slow.stretch
        }
        // "first-chance exception" lines are normal: the title handles those itself.
        session.crashed = !text.places("VIctory: unhandled exception", most: 1).isEmpty
        let end = lastStamp(text).map { Date(timeIntervalSince1970: $0) } ?? changed ?? start
        session.duration = max(session.points.last?.second ?? 0, end.timeIntervalSince(start))
        return session
    }

    static func median(_ values: [Double]) -> Double? {
        let sorted = values.sorted()
        guard let middle = sorted.dropFirst(sorted.count / 2).first else { return nil }
        return sorted.count % 2 == 1 ? middle : (middle + sorted[sorted.count / 2 - 1]) / 2
    }

    /// The lowest average over half a minute without a gap. nil when the world was not up that long.
    static func slowest(_ points: [Session.Point]) -> (average: Double, stretch: ClosedRange<Double>)? {
        var best: (average: Double, stretch: ClosedRange<Double>)?
        for first in points.indices {
            var last = first
            while last + 1 < points.count, points[last + 1].second - points[last].second <= gap, points[last + 1].second - points[first].second <= 27 {
                last += 1
            }
            // Six values of five seconds each; five when one came late.
            guard last - first >= 4 else { continue }
            let average = points[first...last].map(\.fps).reduce(0, +) / Double(last - first + 1)
            if best == nil || average < best!.average { best = (average, points[first].second...points[last].second) }
        }
        return best
    }

    /// Longer than this between two values: a loading screen or a menu lies between them.
    static let gap = 12.0

    /// The points in stretches without a gap, so that a chart draws no line through a loading screen.
    static func stretches(_ points: [Session.Point]) -> [[Session.Point]] {
        var parts: [[Session.Point]] = []
        for point in points {
            if let last = parts.last?.last, point.second - last.second <= gap { parts[parts.count - 1].append(point) } else { parts.append([point]) }
        }
        return parts
    }

    /// "forjavi-play: started 2026-12-22 19:50:13 -0800", else the time in the file's name, which is local.
    private static func startDate(_ head: String, _ log: URL) -> Date? {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        if let found = head.firstMatch(of: #/started ([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9:]{8} [-+][0-9]{4})/#) {
            format.dateFormat = "yyyy-MM-dd HH:mm:ss Z"
            if let date = format.date(from: String(found.1)) { return date }
        }
        format.dateFormat = "yyyyMMdd_HHmmss"
        return format.date(from: String(log.lastPathComponent.prefix(15)))
    }

    /// The time a line of the layer begins with, in UTC: 2026-12-23T03:52:05.099321Z.
    private static func stamp(_ line: String) -> Double? {
        let digits = Array(line.utf8.prefix(27))
        func value(_ range: Range<Int>) -> Int? {
            guard range.upperBound <= digits.count else { return nil }
            var sum = 0
            for digit in digits[range] {
                guard digit >= 48, digit <= 57 else { return nil }
                sum = sum * 10 + Int(digit - 48)
            }
            return sum
        }
        guard digits.count > 19, digits[4] == 45, digits[7] == 45, digits[10] == 84, digits[13] == 58, digits[16] == 58,
            let year = value(0..<4), let month = value(5..<7), let day = value(8..<10),
            let hour = value(11..<13), let minute = value(14..<16), let second = value(17..<19)
        else { return nil }
        var parts = tm()
        parts.tm_year = Int32(year - 1900)
        parts.tm_mon = Int32(month - 1)
        parts.tm_mday = Int32(day)
        parts.tm_hour = Int32(hour)
        parts.tm_min = Int32(minute)
        parts.tm_sec = Int32(second)
        return Double(timegm(&parts)) + Double(value(20..<26) ?? 0) / 1e6
    }

    /// The last time in the log. The bridge's lines carry none, so a few lines may follow it.
    private static func lastStamp(_ text: Text) -> Double? {
        var end = text.count
        for _ in 0..<400 where end > 0 {
            let line = text.line(end - 1)
            if let time = stamp(text.plain(line, limit: 60)) { return time }
            end = line.lowerBound
        }
        return nil
    }

    /// The number after a name.
    private static func number(_ name: String, _ line: String) -> Double? {
        guard let range = line.range(of: name) else { return nil }
        let field = line[range.upperBound...].prefix { !$0.isWhitespace }
        // The chart converts rate labels to Int. Even a finite exponent
        // can overflow those labels or the scale above the highest rate.
        guard let value = Double(field), value.isFinite, value >= 0, value <= Double(UInt32.max) else { return nil }
        return value
    }

    /// Only whole counters can be added to other reports.
    private static func count(_ name: String, _ line: String) -> Int? {
        guard let value = number(name, line) else { return nil }
        return Int(exactly: value)
    }

    /// The log's bytes, searched in place: a log has up to 40 MB.
    struct Text {
        let base: UnsafePointer<UInt8>
        let count: Int

        /// Where these letters are, in order.
        func places(_ needle: String, most: Int = .max) -> [Int] {
            var found: [Int] = []
            let needle = Array(needle.utf8)
            var from = 0
            while from < count, found.count < most, let hit = memmem(base + from, count - from, needle, needle.count) {
                let place = UnsafePointer(hit.assumingMemoryBound(to: UInt8.self)) - base
                found.append(place)
                from = place + needle.count
            }
            return found
        }

        /// The line around a place, its line feed included.
        func line(_ place: Int) -> Range<Int> {
            var first = place
            while first > 0, base[first - 1] != 10 { first -= 1 }
            let end = memchr(base + place, 10, count - place).map { UnsafePointer($0.assumingMemoryBound(to: UInt8.self)) - base + 1 } ?? count
            return first..<end
        }

        /// The letters without the colour codes, at most `limit`.
        func plain(_ range: Range<Int>, limit: Int) -> String {
            var letters: [UInt8] = []
            letters.reserveCapacity(min(limit, range.count))
            var at = range.lowerBound
            while at < range.upperBound, letters.count < limit {
                if base[at] == 27 {
                    // ESC [ … m
                    at += 1
                    while at < range.upperBound, base[at] != 109, base[at] != 10 { at += 1 }
                    if at < range.upperBound, base[at] == 109 { at += 1 }
                    continue
                }
                letters.append(base[at])
                at += 1
            }
            return String(decoding: letters, as: UTF8.self)
        }
    }

    // MARK: What was read before

    /// Reading all logs takes a moment, and an ended one does not change.
    private struct Cache: Codable {
        struct Entry: Codable {
            var key: String
            var session: Session
        }
        /// Raised when a session is read in another way.
        var version = Cache.current
        var entries: [String: Entry] = [:]
        static let current = 2
        static var file: URL { Paths.support / "sessions.json" }

        /// Size and date: a log only grows.
        static func key(_ log: URL) -> String {
            let values = try? log.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
            return "\(values?.fileSize ?? 0) \(values?.contentModificationDate?.timeIntervalSince1970 ?? 0)"
        }

        static func read() -> Cache {
            guard let data = try? Data(contentsOf: file), let cache = try? JSONDecoder().decode(Cache.self, from: data), cache.version == current else { return Cache() }
            return cache
        }

        func write() {
            try? FileManager.default.createDirectory(at: Paths.support, withIntermediateDirectories: true)
            try? JSONEncoder().encode(self).write(to: Cache.file, options: .atomic)
        }
    }
}
