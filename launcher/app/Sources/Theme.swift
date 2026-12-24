// SPDX-License-Identifier: GPL-3.0-or-later
// Colours and the few pieces every page is made of. Use colour for selections, changes and status.

import SwiftUI

extension Color {
    init(hex: UInt32) {
        self.init(.sRGB, red: Double(hex >> 16 & 255) / 255, green: Double(hex >> 8 & 255) / 255, blue: Double(hex & 255) / 255)
    }
}

enum Theme {
    static let ground = Color(hex: 0x111214)
    static let sidebar = Color(hex: 0x17181B)
    static let panel = Color(hex: 0x1C1D21)
    static let raised = Color(hex: 0x2B2D32)
    static let line = Color.white.opacity(0.075)
    static let text = Color(hex: 0xF3F4F6)
    static let dim = Color(hex: 0xC3C5CB)
    static let faint = Color(hex: 0xA3A6B1)
    static let selection = Color(hex: 0xD6DAE3)
    static let edge = Color(hex: 0x878C99)
    static let accent = Color(hex: 0xA9C7F7)
    static let good = Color(hex: 0x8AD9B0)
    static let warn = Color(hex: 0xEBC488)
    static let bad = Color(hex: 0xFF9997)
    static let radius: CGFloat = 13
    static let gap: CGFloat = 16

    static func motion(_ reduceMotion: Bool) -> Animation? {
        reduceMotion ? nil : .easeOut(duration: 0.14)
    }
}

/// Small headings shared by the navigation and setting groups.
struct SectionTitle: View {
    let text: String
    var body: some View {
        Text(text)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(Theme.faint)
            .accessibilityAddTraits(.isHeader)
    }
}

/// The frame of a page: heading, one line of explanation, and the content in a scroll view.
struct PageFrame<Content: View, Actions: View>: View {
    let title: String
    let about: String
    @ViewBuilder var actions: Actions
    @ViewBuilder var content: Content

    init(_ title: String, _ about: String, @ViewBuilder actions: () -> Actions, @ViewBuilder content: () -> Content) {
        self.title = title
        self.about = about
        self.actions = actions()
        self.content = content()
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 22) {
                HStack(alignment: .center) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(title).font(.system(size: 28, weight: .semibold))
                            .tracking(-0.7).foregroundStyle(Theme.text).accessibilityAddTraits(.isHeader)
                        Text(about).font(.system(size: 14)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 20)
                    actions.fixedSize(horizontal: true, vertical: false)
                }
                content
            }
            .padding(.horizontal, 36)
            // The page begins at the window's upper edge, beside its three buttons.
            .padding(.top, 40)
            .padding(.bottom, 36)
            .frame(maxWidth: 1060, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .top)
        }
        .scrollBounceBehavior(.basedOnSize)
    }
}

extension PageFrame where Actions == EmptyView {
    init(_ title: String, _ about: String, @ViewBuilder content: () -> Content) {
        self.init(title, about, actions: { EmptyView() }, content: content)
    }
}

/// A panel with an optional heading.
struct Card<Content: View>: View {
    var title: String?
    @ViewBuilder var content: Content

    init(_ title: String? = nil, @ViewBuilder content: () -> Content) {
        self.title = title
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let title {
                SectionTitle(text: title).padding(.leading, 3)
            }
            VStack(alignment: .leading, spacing: 0) { content }
                .frame(maxWidth: .infinity, alignment: .leading)
                .clipShape(RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
                .background(Theme.panel, in: RoundedRectangle(cornerRadius: Theme.radius, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).strokeBorder(Theme.line))
        }
    }
}

/// The thin line between two rows of a card.
struct RowLine: View {
    var inset: CGFloat = 20
    var body: some View { Rectangle().fill(Theme.line).frame(height: 1).padding(.leading, inset) }
}

/// The sign of a menu with more to do, as high as the words on the buttons beside it.
struct MoreSign: View {
    var body: some View { Image(systemName: "ellipsis").frame(height: 16) }
}

/// A short label with a sign, so that its meaning never hangs on the colour alone.
struct Tag: View {
    enum Tone { case plain, changed, good, warn, bad }
    let text: String
    var symbol: String?
    var tone = Tone.plain

    var colour: Color {
        switch tone {
        case .plain: Theme.faint
        case .changed: Theme.accent
        case .good: Theme.good
        case .warn: Theme.warn
        case .bad: Theme.bad
        }
    }

    var body: some View {
        HStack(spacing: 5) {
            if let symbol { Image(systemName: symbol).font(.system(size: 10, weight: .semibold)).foregroundStyle(colour) }
            Text(text).font(.system(size: 11, weight: .semibold)).foregroundStyle(tone == .plain ? Theme.dim : colour)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(colour.opacity(0.10), in: Capsule(style: .circular))
    }
}

/// One figure with its name.
struct Figure: View {
    let value: String
    let label: String
    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(value).font(.system(size: 22, weight: .semibold)).monospacedDigit().foregroundStyle(Theme.text)
            Text(label).font(.system(size: 12)).foregroundStyle(Theme.faint)
        }
    }
}

struct PrimaryButton: ButtonStyle {
    var large = false
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: large ? 10 : 8, style: .continuous)
        configuration.label
            .font(.system(size: large ? 15 : 13, weight: .semibold))
            .foregroundStyle(enabled ? Theme.ground : Theme.faint)
            .padding(.horizontal, large ? 22 : 15)
            .frame(minWidth: large ? 130 : 0, minHeight: large ? 44 : 33)
            .background(enabled ? Theme.text : Theme.raised, in: shape)
            .contentShape(shape)
            .modifier(PressFeedback(pressed: configuration.isPressed))
    }
}

struct QuietButton: ButtonStyle {
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: 8, style: .continuous)
        configuration.label
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(enabled ? Theme.text : Theme.faint)
            .padding(.horizontal, 14)
            .frame(minHeight: 33)
            .background(Theme.raised, in: shape)
            .overlay(shape.strokeBorder(Theme.line))
            .contentShape(shape)
            .modifier(PressFeedback(pressed: configuration.isPressed))
    }
}

struct PressFeedback: ViewModifier {
    let pressed: Bool
    @State private var over = false
    @Environment(\.isEnabled) private var enabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content
            .brightness(enabled ? (pressed ? -0.05 : over ? 0.07 : 0) : 0)
            .scaleEffect(!reduceMotion && pressed ? 0.985 : 1)
            .onHover { over = $0 }
            .animation(Theme.motion(reduceMotion), value: over)
            .animation(Theme.motion(reduceMotion), value: pressed)
    }
}

/// A link in a status bar. Its hit area extends beyond the text without moving adjacent labels.
struct InlineButton: ButtonStyle {
    @State private var over = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .foregroundStyle(over ? Theme.text : Theme.dim)
            .padding(.horizontal, 8).frame(minHeight: 32)
            .background(Color.white.opacity(configuration.isPressed ? 0.09 : over ? 0.055 : 0),
                        in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            .contentShape(Rectangle())
            .padding(.horizontal, -8)
            .onHover { over = $0 }
            .animation(Theme.motion(reduceMotion), value: over)
    }
}

/// The hover highlight follows the hit area, including empty space in the row.
struct RowButton: ButtonStyle {
    @State private var over = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .contentShape(Rectangle())
            .background(Color.white.opacity(configuration.isPressed ? 0.09 : over ? 0.045 : 0))
            .onHover { over = $0 }
            .animation(Theme.motion(reduceMotion), value: over)
    }
}
