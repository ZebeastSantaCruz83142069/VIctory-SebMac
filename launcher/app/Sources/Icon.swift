// SPDX-License-Identifier: GPL-3.0-or-later
// The Dock icon keeps the original colours. A small, flat mark identifies the sidebar.

import SwiftUI

struct AppMark: View {
    var body: some View {
        GeometryReader { space in
            let side = min(space.size.width, space.size.height)
            // Apple's icon grid leaves 100 points of air on each side at 1024.
            let tile = side * 824 / 1024
            let shape = RoundedRectangle(cornerRadius: tile * 0.225, style: .continuous)
            shape.fill(LinearGradient(colors: [Color(hex: 0x332257), Color(hex: 0x190F2E), Color(hex: 0x100D20)],
                                      startPoint: .topLeading, endPoint: .bottomTrailing))
                .overlay {
                    VIMark()
                        .frame(width: tile * 0.87, height: tile * 0.68)
                        .shadow(color: Color(hex: 0xFF78AA).opacity(0.42), radius: tile * 0.08, y: tile * 0.03)
                }
                .clipShape(shape)
                .overlay(shape.strokeBorder(.white.opacity(0.18), lineWidth: max(0.5, tile / 380)))
                .frame(width: tile, height: tile)
                .shadow(color: .black.opacity(side < 64 ? 0 : 0.28), radius: side * 0.012, y: side * 0.01)
                .position(x: space.size.width / 2, y: space.size.height / 2)
        }
        .accessibilityHidden(true)
    }
}

struct VIMark: View {
    var monochrome = false

    var body: some View {
        Canvas { context, size in
            let scale = min(size.width / 136, size.height / 106)
            context.translateBy(x: (size.width - 136 * scale) / 2, y: (size.height - 106 * scale) / 2)
            context.scaleBy(x: scale, y: scale)
            let compact = size.width < 50
            let letters = Path { path in
                path.addLines([
                    CGPoint(x: 4, y: 4), CGPoint(x: 36, y: 4), CGPoint(x: 50, y: 55),
                    CGPoint(x: 64, y: 4), CGPoint(x: 96, y: 4), CGPoint(x: 67, y: 100),
                    CGPoint(x: 33, y: 100),
                ])
                path.closeSubpath()
                path.addRect(CGRect(x: compact ? 105 : 103, y: 4, width: compact ? 27 : 29, height: 96))
            }
            if monochrome {
                context.fill(letters, with: .color(Theme.text))
                return
            }
            let edge = StrokeStyle(lineWidth: compact ? 7 : 6, lineJoin: .round)
            context.stroke(letters.offsetBy(dx: 0, dy: 2), with: .color(Color(hex: 0xEB628D)), style: edge)
            context.stroke(letters, with: .color(Color(hex: 0xFFF6E5)), style: edge)
            context.fill(letters, with: .linearGradient(Gradient(colors: [
                Color(hex: 0x9A65FF), Color(hex: 0xF050C2), Color(hex: 0xFF7775),
                Color(hex: 0xFFB258), Color(hex: 0xFFF3AA),
            ]), startPoint: .zero, endPoint: CGPoint(x: 0, y: 100)))
            guard size.width >= 26 else { return }
            context.clip(to: letters)
            context.fill(Path(ellipseIn: CGRect(x: 51, y: 57, width: 25, height: 25)), with: .color(Color(hex: 0xFFF9CC)))
            var grove = Path()
            if !compact {
                Self.palm(&grove, x: 65, y: 72, base: 56, span: 16)
                Self.palm(&grove, x: 75, y: 79, base: 71, span: 12)
            }
            Self.palm(&grove, x: 24, y: 43, base: 44, span: 27)
            Self.palm(&grove, x: 114, y: 31, base: 129, span: 32)
            context.fill(grove, with: .linearGradient(
                Gradient(colors: [Color(hex: 0x792680), Color(hex: 0xAD245E), Color(hex: 0x421453)]),
                startPoint: .zero, endPoint: CGPoint(x: 0, y: 103)))
        }
        .accessibilityHidden(true)
    }

    /// Tapered trunks and swept leaves, clipped to the letter faces.
    private static func palm(_ grove: inout Path, x: CGFloat, y: CGFloat, base: CGFloat, span: CGFloat) {
        let crown = CGPoint(x: x, y: y)
        let bend = (base + x) / 2
        grove.move(to: CGPoint(x: base - span * 0.1, y: 105))
        grove.addQuadCurve(to: crown, control: CGPoint(x: bend + 3, y: y + 9))
        grove.addQuadCurve(to: CGPoint(x: base + span * 0.1, y: 105), control: CGPoint(x: bend + 6, y: y + 9))
        grove.closeSubpath()
        for (dx, dy, arch) in [(-0.35, 0.79, 0.34), (-0.92, 0.41, 0.35), (-1, -0.26, 0.34),
                               (-0.57, -0.72, 0.2), (0.24, -0.78, 0.26), (0.91, -0.4, 0.32),
                               (1, 0.24, 0.39), (0.68, 0.65, 0.26), (0.18, 0.63, 0.1)] as [(CGFloat, CGFloat, CGFloat)] {
            func point(_ t: CGFloat, _ offset: CGFloat) -> CGPoint {
                CGPoint(x: x + span * (dx * t - dy * offset), y: y + span * (dy * t - arch * 4 * t * (1 - t) + dx * offset))
            }
            grove.move(to: crown)
            grove.addQuadCurve(to: point(1, 0), control: point(0.5, -0.05).applying(.init(translationX: 0, y: -arch * span)))
            // Individual leaflets keep the palms recognisable at title size.
            let sign: CGFloat = dx > 0 ? 1 : -1
            for i in (1...12).reversed() {
                let t = CGFloat(i) / 13
                let depth = sign * (1 - t) * 0.25
                grove.addLine(to: point(t, 0))
                grove.addLine(to: point(t + 0.075, depth))
            }
            grove.closeSubpath()
        }
    }
}
