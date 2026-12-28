// SPDX-License-Identifier: GPL-3.0-or-later
// Past sessions: how long, how fast, how they ended.

import Charts
import SwiftUI

struct SessionsPage: View {
    @Environment(AppModel.self) private var app
    @State private var chosen: String?
    @State private var looked = false

    private var session: Session? { app.sessions.first { $0.id == chosen } ?? app.sessions.first }

    var body: some View {
        VStack(alignment: .leading, spacing: 22) {
            VStack(alignment: .leading, spacing: 6) {
                Text("Sessions").font(.system(size: 28, weight: .semibold)).tracking(-0.7)
                    .accessibilityAddTraits(.isHeader)
                Text("Review play time, frame rates and how each session ended.")
                    .font(.system(size: 14)).foregroundStyle(Theme.dim)
            }
            if let session {
                HStack(alignment: .top, spacing: 22) {
                    ScrollView {
                        list(session)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                    .frame(width: 222)
                    GeometryReader { area in
                        ScrollView {
                            SessionDetail(session: session, running: app.isRunning(session),
                                          chartHeight: min(270, max(170, area.size.height - 310)))
                                .padding(.bottom, 10)
                        }
                        .scrollBounceBehavior(.basedOnSize)
                        .id(session.id)
                    }
                }
            } else {
                Card {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(looked ? "No sessions yet" : "Reading the logs…").font(.system(size: 15, weight: .semibold)).foregroundStyle(Theme.text)
                        Text("After you play, select a session here to review its performance.")
                            .font(.system(size: 13)).foregroundStyle(Theme.dim)
                    }
                    .padding(18)
                }
            }
        }
        .padding(.horizontal, 36).padding(.top, 40).padding(.bottom, 20)
        .frame(maxWidth: 1060, maxHeight: .infinity, alignment: .topLeading)
        .onAppear {
            chosen = LookState.shared.sessionID
            LookState.shared.sessionID = nil
        }
        // Again when a game has ended while this page was open.
        .task(id: app.runner.isBusy) {
            app.sessions = await Sessions.recent(40)
            looked = true
        }
    }

    private func list(_ current: Session) -> some View {
        Card {
            LazyVStack(alignment: .leading, spacing: 2) {
                ForEach(app.sessions) { session in
                    Button { chosen = session.id } label: { row(session, session.id == current.id) }
                        .buttonStyle(RowButton())
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .accessibilityAddTraits(session.id == current.id ? .isSelected : [])
                }
            }
            .padding(6)
        }
    }

    private func row(_ session: Session, _ current: Bool) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Text(session.start.formatted(.dateTime.weekday(.abbreviated).day().month(.abbreviated).hour().minute()))
                    .font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.text)
                Spacer(minLength: 0)
                if app.isRunning(session) {
                    Image(systemName: "play.fill").font(.system(size: 10)).foregroundStyle(Theme.good)
                        .accessibilityLabel("Running")
                } else if session.crashed {
                    Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 11)).foregroundStyle(Theme.bad)
                        .accessibilityLabel("Crashed").help("This session ended with a crash")
                }
            }
            Text(SessionText.short(session)).font(.system(size: 12)).monospacedDigit().foregroundStyle(Theme.dim)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(current ? Theme.accent.opacity(0.13) : .clear, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .contentShape(Rectangle())
    }
}

/// One session: figures, the line over time, and what it was started with.
struct SessionDetail: View {
    let session: Session
    var running = false
    let chartHeight: CGFloat
    @State private var copied = false
    @State private var copyCount = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 8) {
                Text(session.start.formatted(.dateTime.weekday(.wide).day().month(.wide).hour().minute()))
                    .font(.system(size: 19, weight: .semibold)).foregroundStyle(Theme.text)
                HStack(spacing: 6) {
                    if running { Tag(text: "Running now", symbol: "play.fill", tone: .good) }
                    if session.crashed { Tag(text: "Crashed", symbol: "exclamationmark.triangle.fill", tone: .bad) }
                    if session.gpuErrors > 0 { Tag(text: "\(session.gpuErrors) graphics errors", symbol: "exclamationmark.triangle.fill", tone: .warn) }
                    if !session.profile.isEmpty { Tag(text: session.profile, symbol: "person.crop.rectangle").lineLimit(1).help(session.profile) }
                    if !session.build.isEmpty { Tag(text: session.build, symbol: "shippingbox").lineLimit(1).help(session.build) }
                }
            }
            HStack(alignment: .top, spacing: 12) {
                if session.typical != nil {
                    Figure(value: SessionText.rate(session.typical), label: "Real FPS")
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .help("Median frame rate rendered by the game, excluding generated frames.")
                }
                if session.slowest != nil {
                    Figure(value: SessionText.rate(session.slowest), label: "Slowest 30 s")
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .help("The lowest average over 30 seconds in a row")
                }
                if session.shown != nil {
                    Figure(value: SessionText.rate(session.shown), label: "Displayed FPS")
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .help("Includes generated frames. Hiding the window may lower the displayed rate.")
                }
                Figure(value: SessionText.length(session.duration), label: "Play time")
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            if let pacing = SessionText.pacing(session) {
                Label(pacing, systemImage: "waveform.path.ecg")
                    .font(.system(size: 12)).monospacedDigit().foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                    .help("Time between displayed frames, including generated frames. A hidden window can interrupt display timestamps. Times are approximate.")
            }
            if session.points.count > 1 {
                Card("Real FPS over time") {
                    VStack(alignment: .leading, spacing: 10) {
                        SessionChart(session: session).frame(height: chartHeight)
                        if SessionChart.hasHoles(session.points) {
                            Text("Gaps indicate a menu, a loading screen or a hidden window.").font(.system(size: 11)).foregroundStyle(Theme.faint)
                        }
                    }
                    .padding(.horizontal, 16).padding(.top, 14).padding(.bottom, 12)
                    Rectangle().fill(Theme.line).frame(height: 1)
                    SessionTable(session: session)
                }
            } else {
                Card {
                    Text("This session ended before the game recorded enough frames for a chart.")
                        .font(.system(size: 13)).foregroundStyle(Theme.dim).padding(18)
                }
            }
            if !session.options.isEmpty {
                Card("Started with these changes") {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(session.options, id: \.self) { Text($0).font(.system(size: 12)).foregroundStyle(Theme.dim).textSelection(.enabled) }
                    }
                    .padding(16)
                }
            }
            HStack(spacing: 10) {
                Button("Show log") { NSWorkspace.shared.activateFileViewerSelecting([session.log]) }
                Button(copied ? "Copied" : "Copy report") {
                    NSPasteboard.general.clearContents()
                    copied = NSPasteboard.general.setString(SessionText.report(session), forType: .string)
                    copyCount += 1
                }
            }
            .buttonStyle(QuietButton())
            .task(id: copyCount) {
                guard copied else { return }
                try? await Task.sleep(for: .seconds(2))
                if !Task.isCancelled { copied = false }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Real frames a second over the session. One line, so it needs no legend: the heading names it.
struct SessionChart: View {
    let session: Session
    /// Only update the chart when the pointer reaches another sample.
    @State private var near: Session.Point?

    static let ink = Theme.accent

    var body: some View {
        let parts = Self.thinned(session.points)
        let top = max(20, (session.points.map(\.fps).max() ?? 0) * 1.12)
        let end = max(session.points.last?.second ?? 0, 60) / 60
        Chart {
            if let slow = session.slowStretch, let average = session.slowest {
                // Half a minute of a long evening would be thinner than a hair.
                let middle = (slow.lowerBound + slow.upperBound) / 120, half = max((slow.upperBound - slow.lowerBound) / 120, end * 0.004)
                RectangleMark(xStart: .value("From", max(0, middle - half)), xEnd: .value("To", min(end, middle + half)), yStart: .value("Least", 0), yEnd: .value("Most", top))
                    .foregroundStyle(Color.white.opacity(0.07))
                    .annotation(position: .top, alignment: .center, spacing: 4, overflowResolution: .init(x: .fit(to: .chart), y: .disabled)) {
                        Text("Slowest 30 s · \(SessionText.rate(average)) FPS").font(.system(size: 11)).foregroundStyle(Theme.dim)
                    }
            }
            ForEach(parts.indices, id: \.self) { index in
                // A line needs two points; one alone is a dot.
                if parts[index].count == 1, let point = parts[index].first {
                    PointMark(x: .value("Minute", point.second / 60), y: .value("Real frames a second", point.fps)).symbolSize(12).foregroundStyle(Self.ink)
                }
                ForEach(parts[index], id: \.self) { point in
                    AreaMark(x: .value("Minute", point.second / 60), y: .value("Real frames a second", point.fps), series: .value("Part", index), stacking: .unstacked)
                        .foregroundStyle(Self.ink.opacity(0.1))
                    LineMark(x: .value("Minute", point.second / 60), y: .value("Real frames a second", point.fps), series: .value("Part", index))
                        .foregroundStyle(Self.ink)
                        .lineStyle(StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
                }
            }
            if let near {
                RuleMark(x: .value("Minute", near.second / 60)).foregroundStyle(Theme.faint).lineStyle(StrokeStyle(lineWidth: 1))
                PointMark(x: .value("Minute", near.second / 60), y: .value("Real frames a second", near.fps)).symbolSize(170).foregroundStyle(Theme.panel)
                PointMark(x: .value("Minute", near.second / 60), y: .value("Real frames a second", near.fps)).symbolSize(64).foregroundStyle(Self.ink)
                    .annotation(position: .overlay, alignment: .center, overflowResolution: .init(x: .fit(to: .chart), y: .fit(to: .chart))) {
                        reading(near).offset(y: near.fps > top * 0.5 ? 44 : -44)
                    }
            }
        }
        .chartXScale(domain: 0...end)
        .chartYScale(domain: 0...top)
        .chartXAxis {
            AxisMarks(values: Self.minutes(end)) { value in
                AxisValueLabel(anchor: .top, collisionResolution: .disabled) {
                    if let minute = value.as(Double.self) { Text(SessionText.minute(minute)).font(.system(size: 11)).monospacedDigit().foregroundStyle(Theme.faint) }
                }
            }
        }
        .chartYAxis {
            AxisMarks(position: .leading, values: .automatic(desiredCount: 4)) { value in
                AxisGridLine(stroke: StrokeStyle(lineWidth: 1)).foregroundStyle(Theme.line)
                AxisValueLabel { if let rate = value.as(Double.self) { Text("\(Int(rate))").font(.system(size: 11)).monospacedDigit().foregroundStyle(Theme.faint) } }
            }
        }
        .chartOverlay { proxy in
            GeometryReader { geometry in
                Rectangle().fill(.clear).contentShape(Rectangle())
                    .onContinuousHover { phase in
                        guard case .active(let place) = phase, let plot = proxy.plotFrame,
                              geometry[plot].contains(place),
                              let minute = proxy.value(atX: place.x - geometry[plot].minX, as: Double.self)
                        else { near = nil; return }
                        let point = Self.sample(at: minute * 60, in: session.points)
                        if point != near { near = point }
                    }
            }
        }
        // Room for the label of the slow stretch, which stands above the plot.
        .padding(.top, session.slowStretch == nil ? 0 : 14)
        .accessibilityLabel("Real frames a second over the session")
        .accessibilityValue(SessionText.spoken(session))
    }

    private func reading(_ point: Session.Point) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("\(SessionText.rate(point.fps)) FPS").font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.text)
            if let reading = point.delivery {
                Text("\(SessionText.rate(reading.shown)) displayed FPS").font(.system(size: 11)).foregroundStyle(Theme.dim)
                if let longest = reading.longest {
                    Text("Longest gap \(SessionText.rate(longest)) ms").font(.system(size: 11)).foregroundStyle(Theme.dim)
                }
            }
            Text("\(SessionText.clock(point.second)) into the session").font(.system(size: 11)).foregroundStyle(Theme.dim)
        }
        .monospacedDigit()
        .fixedSize()
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(Theme.raised, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.line))
    }

    /// Find the closest real sample, leaving the middle of loading and menu gaps empty.
    static func sample(at second: Double, in points: [Session.Point]) -> Session.Point? {
        var low = 0, high = points.count
        while low < high {
            let middle = (low + high) / 2
            if points[middle].second < second { low = middle + 1 } else { high = middle }
        }
        let candidates = points[max(0, low - 1)..<min(points.count, low + 1)]
        guard let nearest = candidates.min(by: { abs($0.second - second) < abs($1.second - second) }),
              abs(nearest.second - second) <= Sessions.gap / 2 else { return nil }
        return nearest
    }

    /// Whole minutes for the axis, at most eight.
    static func minutes(_ end: Double) -> [Double] {
        let step = [1, 2, 5, 10, 15, 20, 30, 60, 120, 240].first { end / $0 <= 7 }
            ?? max(480, (end / 7).rounded(.up))
        return Array(stride(from: 0, through: end, by: step))
    }

    /// Use the same gap threshold as the chart.
    static func hasHoles(_ points: [Session.Point]) -> Bool {
        zip(points, points.dropFirst()).contains { $1.second - $0.second > Sessions.gap }
    }

    /// The parts of the line, a long session averaged down to what fits the width.
    static func thinned(_ points: [Session.Point], most: Int = 260) -> [[Session.Point]] {
        let step = max(1, Int((Double(points.count) / Double(most)).rounded(.up)))
        return Sessions.stretches(points).map { part in
            stride(from: 0, to: part.count, by: step).map { first in
                let some = part[first..<min(first + step, part.count)], count = Double(some.count)
                return Session.Point(second: some.map(\.second).reduce(0, +) / count, fps: some.map(\.fps).reduce(0, +) / count, gpu: some.map(\.gpu).reduce(0, +) / count)
            }
        }
    }
}

/// The chart's numbers as text, a row for each part of the session.
struct SessionTable: View {
    let session: Session
    @State var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { open.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 10, weight: .semibold)).frame(width: 12)
                    Text(open ? "Hide data table" : "View data table").font(.system(size: 12, weight: .medium))
                    Spacer()
                }
                .foregroundStyle(Theme.dim)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if open {
                Grid(alignment: .trailing, horizontalSpacing: 32, verticalSpacing: 6) {
                    GridRow {
                        Text("Minutes").gridColumnAlignment(.leading)
                        Text("Real FPS")
                        Text("Slowest 5 s")
                        Text("Graphics chip a frame")
                    }
                    .foregroundStyle(Theme.faint)
                    ForEach(Self.rows(session.points), id: \.0) { row in
                        GridRow {
                            Text(row.0)
                            Text(SessionText.rate(row.1))
                            Text(SessionText.rate(row.2))
                            Text("\(row.3.formatted(.number.precision(.fractionLength(0)))) ms")
                        }
                        .foregroundStyle(Theme.dim)
                    }
                }
                .font(.system(size: 12))
                .monospacedDigit()
                .padding(.horizontal, 16)
                .padding(.bottom, 14)
            }
        }
    }

    /// Name, average, least and graphics time for at most twelve equal parts of whole minutes.
    static func rows(_ points: [Session.Point]) -> [(String, Double, Double, Double)] {
        guard let last = points.last?.second else { return [] }
        let minutes = max(1, Int((last / 60 / 12).rounded(.up)))
        return Dictionary(grouping: points) { Int($0.second / 60) / minutes }.sorted { $0.key < $1.key }.map { key, some in
            let count = Double(some.count), from = key * minutes
            return ("\(from) to \(from + minutes)", some.map(\.fps).reduce(0, +) / count, some.map(\.fps).min() ?? 0, some.map(\.gpu).reduce(0, +) / count)
        }
    }
}

/// Figures in words.
enum SessionText {
    static func rate(_ value: Double?) -> String { value.map { $0.formatted(.number.precision(.fractionLength(1))) } ?? "–" }

    static func length(_ time: TimeInterval) -> String {
        if time < 60 { return "\(Int(time)) s" }
        let minutes = Int((time / 60).rounded())
        return minutes < 60 ? "\(minutes) min" : "\(minutes / 60) h \(minutes % 60) min"
    }

    static func minute(_ value: Double) -> String {
        if value == 0 { return "0" }
        return value >= 60 && value.truncatingRemainder(dividingBy: 60) == 0 ? "\(Int(value) / 60) h" : "\(Int(value)) min"
    }

    static func clock(_ second: Double) -> String {
        let all = Int(second), rest = String(format: "%02d:%02d", all / 60 % 60, all % 60)
        return all >= 3600 ? "\(all / 3600):\(rest)" : rest
    }

    static func short(_ session: Session) -> String {
        "\(length(session.duration)), " + (session.typical.map { "\(rate($0)) FPS" } ?? "No gameplay samples")
    }

    /// Count only windows that have both a delivery report and a world sample.
    /// The bridge and the renderer report independently, so the time is approximate.
    static func pacing(_ session: Session) -> String? {
        var samples = 0, gaps = 0, missing = 0, visible = 0
        var peak: (ms: Double, second: Double)?
        for point in session.points {
            guard let reading = point.delivery else { continue }
            samples += 1
            gaps += reading.gaps
            missing += reading.unshown
            if reading.shown > 0 { visible += 1 }
            if let ms = reading.longest, ms > (peak?.ms ?? 0) { peak = (ms, point.second) }
        }
        guard samples > 0 else { return nil }
        var parts: [String] = []
        if visible > 0 {
            let count = gaps == 1 ? "1 gap" : "\(gaps) gaps"
            parts.append("\(count) ≥90 ms in \(samples) \(samples == 1 ? "sample" : "samples")")
            if let peak { parts.append("Longest \(rate(peak.ms)) ms near \(clock(peak.second))") }
        }
        if visible < samples {
            let dark = samples - visible
            parts.append("\(dark) \(dark == 1 ? "sample" : "samples") without displayed frames")
        }
        if missing > 0 {
            parts.append("\(missing) missing \(missing == 1 ? "timestamp" : "timestamps")")
        }
        return parts.joined(separator: " · ")
    }

    static func spoken(_ session: Session) -> String {
        "Typical \(rate(session.typical)), slowest half minute \(rate(session.slowest)), length \(length(session.duration))"
            + (pacing(session).map { ". \($0)" } ?? "")
    }

    /// For a message to somebody else: figures, build and settings. No folder names, so no user name.
    static func report(_ session: Session) -> String {
        var lines = [
            "VIctory-SebMac R7, session of \(session.start.formatted(.dateTime.day().month(.wide).year().hour().minute())), \(length(session.duration))",
            "Real frames a second: typical \(rate(session.typical)), slowest half minute \(rate(session.slowest))",
        ]
        if let shown = session.shown { lines.append("Shown with generated frames: \(rate(shown)) a second") }
        if let pacing = pacing(session) { lines.append(pacing) }
        if let gpu = Sessions.median(session.points.map(\.gpu)) { lines.append("Graphics chip: \(rate(gpu)) ms a frame") }
        if !session.manifest.isEmpty { lines.append("Build: \(session.build) (\(session.manifest))") }
        if !session.profile.isEmpty { lines.append("Profile: \(session.profile)") }
        lines.append(session.crashed ? "Ended with a crash" : "No crash in the log")
        if session.gpuErrors > 0 { lines.append("Graphics errors: \(session.gpuErrors)") }
        if !session.options.isEmpty { lines.append("Changed settings:\n" + session.options.map { "  \($0)" }.joined(separator: "\n")) }
        let home = Paths.home.path, user = NSUserName()
        return lines.joined(separator: "\n").replacingOccurrences(of: home, with: "~").replacingOccurrences(of: "/Users/\(user)", with: "~") + "\n"
    }
}
