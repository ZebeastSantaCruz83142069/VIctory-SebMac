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

    var body: some View {
        GeometryReader { space in
            if let art = Self.illustration {
                let width = min(space.size.width * 0.64, space.size.height * 2.1)
                Image(nsImage: art)
                    .resizable()
                    .scaledToFill()
                    .frame(width: width, height: space.size.height, alignment: .trailing)
                    .clipped()
                    .saturation(0.25)
                    .opacity(0.64)
                    .mask {
                        LinearGradient(stops: [
                            .init(color: .clear, location: 0),
                            .init(color: .black.opacity(0.18), location: 0.25),
                            .init(color: .black, location: 0.62),
                        ], startPoint: .leading, endPoint: .trailing)
                    }
                    .frame(width: space.size.width, alignment: .trailing)
            }
        }
        .accessibilityHidden(true)
        .allowsHitTesting(false)
    }
}
