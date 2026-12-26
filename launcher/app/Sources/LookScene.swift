// SPDX-License-Identifier: GPL-3.0-or-later
// The Play panel is the only place in the launcher with artwork.

import SwiftUI

struct Causeway: View {
    // Loose resources in a swiftc bundle do not have an asset catalogue.
    static let illustration: NSImage? = {
        #if CHECKS
        let file = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent() / "Resources/Causeway.jpg"
        #else
        let file = Bundle.main.bundleURL / "Contents/Resources/Causeway.jpg"
        #endif
        return NSImage(contentsOf: file)
    }()

    /// Keep the full title and status readable even on a light background at minimum window width.
    static let shade = Color(hex: 0x120A1C)
    static let shading: [(at: CGFloat, strength: Double)] = [(0, 0.92), (0.46, 0.84), (0.57, 0.36), (0.70, 0)]

    var body: some View {
        GeometryReader { space in
            if let art = Self.illustration, art.size.height > 0 {
                // The picture always keeps its full height. A narrow panel cuts its left edge, a wide one lets it fade into the card.
                let width = min(space.size.width, space.size.height * art.size.width / art.size.height)
                Image(nsImage: art)
                    .resizable()
                    .interpolation(.high)
                    .scaledToFill()
                    .frame(width: width, height: space.size.height, alignment: .trailing)
                    .clipped()
                    .mask {
                        LinearGradient(colors: [width < space.size.width ? .clear : .black, .black], startPoint: .leading, endPoint: UnitPoint(x: 0.24, y: 0.5))
                    }
                    .frame(width: space.size.width, alignment: .trailing)
                    .overlay {
                        LinearGradient(stops: Self.shading.map { .init(color: Self.shade.opacity($0.strength), location: $0.at) }, startPoint: .leading, endPoint: .trailing)
                    }
            }
        }
        .accessibilityHidden(true)
        .allowsHitTesting(false)
    }
}
