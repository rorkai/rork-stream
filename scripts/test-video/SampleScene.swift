import SwiftUI

/// A phone screen that moves on its own: a list scrolls down and back while two shapes cross
/// it, so every frame differs from the last. It is a function of time, so each frame renders
/// the same way every run.
struct SampleScene: View {
    /// Seconds since the scene started.
    let time: TimeInterval

    var body: some View {
        GeometryReader { geometry in
            ZStack(alignment: .topLeading) {
                Color(white: 0.96)
                RowList()
                    .offset(y: -scrollOffset)
                MovingShapes(time: time, size: geometry.size)
                Text(String(format: "%05.2f s", time))
                    .font(.system(size: 18, weight: .semibold, design: .monospaced))
                    .foregroundStyle(.white)
                    .padding(8)
                    .background(.black.opacity(0.7), in: .rect(cornerRadius: 8))
                    .padding(16)
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
        .clipped()
    }

    // Down and back over eight seconds, easing at both ends.
    private var scrollOffset: CGFloat {
        (1 - cos(time * .pi / 4)) / 2 * RowList.rowHeight * 24
    }
}

private struct RowList: View {
    static let rowHeight: CGFloat = 72

    var body: some View {
        VStack(spacing: 0) {
            ForEach(0 ..< 40, id: \.self) { index in
                HStack(spacing: 14) {
                    RoundedRectangle(cornerRadius: 10)
                        .fill(Color(hue: Double(index % 12) / 12, saturation: 0.55, brightness: 0.9))
                        .frame(width: 44, height: 44)
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Row \(index + 1)")
                            .font(.system(size: 17, weight: .semibold))
                            .foregroundStyle(.black)
                        Text("Sample text")
                            .font(.system(size: 15))
                            .foregroundStyle(.gray)
                    }
                    Spacer()
                    Capsule()
                        .fill(.gray.opacity(0.3))
                        .frame(width: 60, height: 8)
                }
                .padding(.horizontal, 20)
                .frame(height: Self.rowHeight)
                .background(.white)
                .overlay(alignment: .bottom) {
                    Rectangle().fill(.gray.opacity(0.2)).frame(height: 1).padding(.leading, 78)
                }
            }
        }
    }
}

private struct MovingShapes: View {
    let time: TimeInterval
    let size: CGSize

    var body: some View {
        let x = (0.5 + 0.38 * sin(time * 1.3)) * size.width
        let y = (0.5 + 0.40 * sin(time * 0.9 + 1)) * size.height
        Circle()
            .fill(.orange.opacity(0.85))
            .frame(width: 90, height: 90)
            .position(x: x, y: y)
        RoundedRectangle(cornerRadius: 12)
            .fill(.blue.opacity(0.8))
            .frame(width: 70, height: 70)
            .rotationEffect(.radians(time * 2))
            .position(x: size.width - x, y: size.height * (0.25 + 0.15 * cos(time * 1.7)))
    }
}
