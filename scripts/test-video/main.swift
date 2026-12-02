import AppKit
import SwiftUI

// Writes the sample scene as raw BGRA frames to standard output.
// Arguments: frames per second, seconds, width and height in pixels.
let arguments = CommandLine.arguments.dropFirst().compactMap(Double.init)
guard arguments.count == 4 else {
    FileHandle.standardError.write(Data("usage: test-video <fps> <seconds> <width> <height>\n".utf8))
    exit(2)
}
let (fps, seconds, width, height) = (arguments[0], arguments[1], Int(arguments[2]), Int(arguments[3]))
let scale = 2.0
let output = FileHandle.standardOutput
var pixels = [UInt8](repeating: 0, count: width * height * 4)

MainActor.assumeIsolated {
    for frame in 0 ..< Int(fps * seconds) {
        let scene = SampleScene(time: Double(frame) / fps)
            .frame(width: Double(width) / scale, height: Double(height) / scale)
        let renderer = ImageRenderer(content: scene)
        renderer.scale = scale
        guard let image = renderer.cgImage else { exit(1) }
        pixels.withUnsafeMutableBytes { buffer in
            let context = CGContext(
                data: buffer.baseAddress,
                width: width,
                height: height,
                bitsPerComponent: 8,
                bytesPerRow: width * 4,
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
            )!
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        output.write(Data(pixels))
    }
}
