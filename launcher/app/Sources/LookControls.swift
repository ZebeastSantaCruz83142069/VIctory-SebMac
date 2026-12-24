// SPDX-License-Identifier: GPL-3.0-or-later
// The three controls of a setting. Neutral while a setting is as tested, blue once the player changes it; the
// tested value stays marked, so the way back is always visible.

import SwiftUI

struct LookSwitch: ToggleStyle {
    var changed = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        let on = configuration.isOn
        Button { configuration.isOn.toggle() } label: {
            HStack(spacing: 10) {
                Text(on ? "On" : "Off").font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.dim)
                Capsule(style: .circular)
                    .fill(on ? (changed ? Theme.accent : Theme.selection) : Theme.ground)
                    .overlay(Capsule(style: .circular).strokeBorder(changed ? Theme.accent : on ? .clear : Theme.edge, lineWidth: 1.5))
                    .frame(width: 44, height: 25)
                    .overlay {
                        Circle().fill(on ? Theme.ground : changed ? Theme.accent : Theme.dim)
                            .frame(width: 17, height: 17)
                            .offset(x: on ? 9.5 : -9.5)
                    }
                    .animation(Theme.motion(reduceMotion), value: on)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        // One element with its name: a stand-in switch would give the name as a text beside it.
        .accessibilityElement(children: .ignore)
        .accessibilityLabel { _ in configuration.label }
        .accessibilityValue(on ? "On" : "Off")
        .accessibilityAddTraits(.isToggle)
        .accessibilityAction { configuration.isOn.toggle() }
    }
}

/// A few short choices side by side.
struct LookSegments: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let title: String
    let options: [Option]
    let value: String
    let standard: String
    let choose: (String) -> Void

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options, id: \.value) { option in
                let chosen = option.value == value
                Button { choose(option.value) } label: {
                    Text(option.label)
                        .font(.system(size: 13, weight: chosen ? .semibold : .medium))
                        .foregroundStyle(chosen ? (value == standard ? Theme.ground : Theme.ground) : Theme.dim)
                        .lineLimit(1)
                        .fixedSize()
                        .padding(.horizontal, 13)
                        .frame(minWidth: 48, minHeight: 27)
                        .background(chosen ? (value == standard ? Theme.selection : Theme.accent) : .clear, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .overlay(alignment: .bottom) {
                            if option.value == standard, !chosen { StandardDot().padding(.bottom, 1) }
                        }
                        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                }
                .buttonStyle(.plain)
                .help(option.value == standard ? "The tested value" : "")
                .accessibilityLabel(option.label)
                .accessibilityAddTraits(chosen ? [.isSelected] : [])
            }
        }
        .animation(Theme.motion(reduceMotion), value: value)
        .padding(3)
        .background(Theme.ground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.edge.opacity(0.8)))
        .accessibilityElement(children: .contain)
        .accessibilityLabel(title)
    }
}

/// Marks the tested value where it is not the chosen one.
struct StandardDot: View {
    var body: some View { Circle().fill(Theme.text).frame(width: 4, height: 4).accessibilityHidden(true) }
}

/// Longer or many choices, in a menu.
struct LookMenu: View {
    let title: String
    /// The present value in words. It can be one that the choices no longer offer.
    let shown: String
    let options: [Option]
    let value: String
    /// The tested value; nil for a choice that is no setting of the game.
    var standard: String?
    let choose: (String) -> Void

    var body: some View {
        Menu {
            ForEach(options, id: \.value) { option in
                Toggle(isOn: Binding(get: { option.value == value }, set: { _ in choose(option.value) })) {
                    Text(option.value == standard ? "\(option.label)  (tested standard)" : option.label)
                    if !option.note.isEmpty { Text(option.note) }
                }
            }
        } label: {
            LookMenuLabel(text: shown, changed: standard != nil && value != standard)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .accessibilityLabel(title)
        .accessibilityValue(shown)
    }
}

struct LookMenuLabel: View {
    let text: String
    var changed = false

    var body: some View {
        HStack(spacing: 10) {
            if changed { Circle().fill(Theme.accent).frame(width: 7, height: 7) }
            Text(text).font(.system(size: 13, weight: .medium)).foregroundStyle(Theme.text).lineLimit(1)
            Image(systemName: "chevron.up.chevron.down").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.dim)
        }
        .padding(.horizontal, 14)
        .frame(minHeight: 33)
        .background(Theme.ground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(changed ? Theme.accent : Theme.edge.opacity(0.8)))
        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
    }
}

/// A value on a line: the tick is the tested value, and the coloured part is how far the player moved away from it.
struct LookSlider: View {
    let title: String
    let range: ClosedRange<Double>
    let step: Double
    let unit: String
    let standard: String
    let value: String
    let choose: (String) -> Void
    /// The value under the finger. It is handed on once, when the drag ends: every hand-over is written to the disk.
    @State private var dragged: String?
    @FocusState private var focused: Bool

    private var shown: String { dragged ?? value }

    private func part(_ text: String) -> CGFloat {
        let number = min(max(Double(text) ?? range.lowerBound, range.lowerBound), range.upperBound)
        return CGFloat((number - range.lowerBound) / (range.upperBound - range.lowerBound))
    }

    private func move(_ steps: Double) {
        let now = Double(shown) ?? range.lowerBound
        choose(LookNumber.snap(now + steps * step, range, step, standard, away: steps))
    }

    var body: some View {
        VStack(alignment: .trailing, spacing: 5) {
            Text(LookNumber.text(shown, unit))
                .font(.system(size: 14, weight: .semibold)).monospacedDigit()
                .foregroundStyle(Theme.text)
            GeometryReader { space in
                let knob: CGFloat = 18, width = space.size.width - knob
                let at = knob / 2 + width * part(shown), tick = knob / 2 + width * part(standard)
                ZStack(alignment: .leading) {
                    Capsule(style: .circular).fill(Theme.edge.opacity(0.55)).frame(height: 4)
                    if shown != standard {
                        Rectangle().fill(Theme.accent).frame(width: abs(at - tick), height: 4).offset(x: min(at, tick))
                    }
                    RoundedRectangle(cornerRadius: 1).fill(Theme.text).frame(width: 2, height: 14).offset(x: tick - 1)
                    Circle()
                        .fill(shown == standard ? Theme.selection : Theme.accent)
                        .overlay(Circle().strokeBorder(Theme.panel, lineWidth: 2))
                        .frame(width: knob, height: knob)
                        .offset(x: at - knob / 2)
                }
                .frame(maxHeight: .infinity)
                .contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 0)
                    .onChanged { drag in
                        let part = Double((drag.location.x - knob / 2) / max(width, 1))
                        dragged = LookNumber.snap(range.lowerBound + part * (range.upperBound - range.lowerBound), range, step, standard)
                    }
                    .onEnded { _ in
                        if let dragged { choose(dragged) }
                        dragged = nil
                    })
            }
            .frame(height: 22)
            HStack {
                Text(LookNumber.text(LookNumber.plain(range.lowerBound, step), unit))
                Spacer()
                Text(LookNumber.text(LookNumber.plain(range.upperBound, step), unit))
            }
            .font(.system(size: 11)).monospacedDigit().foregroundStyle(Theme.faint)
        }
        .focusable(interactions: .edit)
        .focused($focused)
        .onKeyPress(.leftArrow) { move(-1); return .handled }
        .onKeyPress(.rightArrow) { move(1); return .handled }
        .accessibilityRepresentation {
            Slider(value: Binding(get: { Double(shown) ?? range.lowerBound }, set: { choose(LookNumber.snap($0, range, step, standard)) }), in: range, step: step)
                .accessibilityLabel(title)
                .accessibilityValue(LookNumber.text(shown, unit))
        }
    }
}

/// Numbers of a slider: written as the setting's own values are, and shown for reading.
enum LookNumber {
    static func plain(_ value: Double, _ step: Double) -> String {
        var decimals = 0, scaled = step
        while decimals < 4, abs(scaled - scaled.rounded()) > 1e-6 { scaled *= 10; decimals += 1 }
        return String(format: "%.\(decimals)f", value)
    }

    /// The nearest step, or the tested value when that is nearer: it need not lie on a step. `away`: a move by keys, which
    /// must not stay where it is.
    static func snap(_ value: Double, _ range: ClosedRange<Double>, _ step: Double, _ standard: String, away: Double = 0) -> String {
        let inside = min(max(value, range.lowerBound), range.upperBound)
        let grid = min(max(range.lowerBound + ((inside - range.lowerBound) / step).rounded() * step, range.lowerBound), range.upperBound)
        guard let tested = Double(standard) else { return plain(grid, step) }
        if abs(tested - grid) < step * 1e-3 { return standard }
        if away == 0, abs(tested - inside) < abs(grid - inside) { return standard }
        return plain(grid, step)
    }

    static func text(_ value: String, _ unit: String) -> String {
        guard let number = Double(value) else { return value }
        var text = number.formatted(.number.precision(.fractionLength(0...4)).locale(Locale(identifier: "en_US_POSIX")).grouping(.never))
        if text == "-0" { text = "0" }
        guard let first = unit.first else { return text }
        return first.isLetter ? "\(text) \(unit)" : text + unit
    }
}
