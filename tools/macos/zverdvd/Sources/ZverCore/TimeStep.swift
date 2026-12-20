import Foundation

/// The game-time slow-down slider: VICTORY_TIME_STEP_MAX, the longest step of game time a frame counts.
/// While a frame is shorter than the step, game time runs with the clock; a longer frame counts only the step,
/// so game time runs at min(1, step × fps) of the clock.
public enum TimeStep {
    /// The title's own longest step (crates/victory-loader/src/time_step.rs STOCK).
    public static let console = 1.0 / 15.0

    public struct Stop: Identifiable, Hashable, Sendable {
        public let id: String
        public let seconds: Double
        /// Whether it can be chosen.
        public let available: Bool
        /// Whether the launcher passes it: "as on the console" is the default and is not passed (no launcher
        /// sets the switch since 12 December 2026), so the command stays as the measured runs have it.
        public let passed: Bool
    }

    /// "As on the console" (1/15 s, the title's own limit) is the default: nothing is passed. The loader takes
    /// values over 1/15 s; the launchers set none (play-main-mac.sh set 0.25 until 12 December 2026).
    public static let stops: [Stop] = [
        Stop(id: "console", seconds: console, available: true, passed: false),
        Stop(id: "0.1", seconds: 0.1, available: true, passed: true),
        Stop(id: "0.2", seconds: 0.2, available: true, passed: true),
        Stop(id: "0.25", seconds: 0.25, available: true, passed: true),
    ]

    public static let defaultID = "console"

    public static func stop(_ id: String) -> Stop { stops.first { $0.id == id } ?? stops[0] }

    /// The share of the clock game time runs at with `step` seconds at `fps` frames a second.
    public static func speed(step: Double, fps: Double) -> Double {
        guard fps > 0 else { return 1 }
        return min(1, step * fps)
    }

    /// The frame rate under which game time slows down with `step`.
    public static func slowsBelow(step: Double) -> Double { 1 / step }

    /// The value for the environment, or nil when nothing is passed.
    public static func envValue(_ id: String) -> String? {
        let s = stop(id)
        guard s.available, s.passed else { return nil }
        return EnvNumber.string(s.seconds)
    }
}
