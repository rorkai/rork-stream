import AVFoundation
import UIKit

/// A view that shows decoded frames as they come, scaled to fit.
open class StreamVideoView: UIView {
    override open class var layerClass: AnyClass {
        AVSampleBufferDisplayLayer.self
    }

    /// The layer that draws the frames.
    public var displayLayer: AVSampleBufferDisplayLayer {
        unsafeDowncast(layer, to: AVSampleBufferDisplayLayer.self)
    }

    override public init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        displayLayer.videoGravity = .resizeAspect
    }

    @available(*, unavailable)
    public required init?(coder _: NSCoder) {
        fatalError("init(coder:) is not supported")
    }

    /// Shows a decoded frame. A renderer that failed is flushed first, so one bad frame does not
    /// stop the picture.
    ///
    /// - Parameter sampleBuffer: A frame from ``VideoDecoder``.
    public func enqueue(_ sampleBuffer: CMSampleBuffer) {
        let renderer = displayLayer.sampleBufferRenderer
        if renderer.status == .failed {
            renderer.flush()
        }
        renderer.enqueue(sampleBuffer)
    }

    /// The point in the video's pixels under a point in the view, or nil outside the picture.
    ///
    /// - Parameters:
    ///   - point: A point in the view's coordinates.
    ///   - videoSize: The video's size in pixels.
    /// - Returns: The pixel position, for touch messages that use the video's coordinates.
    public func videoPoint(for point: CGPoint, videoSize: CGSize) -> CGPoint? {
        guard videoSize.width > 0, videoSize.height > 0, bounds.width > 0, bounds.height > 0 else {
            return nil
        }
        let scale = min(bounds.width / videoSize.width, bounds.height / videoSize.height)
        let shown = CGSize(width: videoSize.width * scale, height: videoSize.height * scale)
        let origin = CGPoint(x: (bounds.width - shown.width) / 2, y: (bounds.height - shown.height) / 2)
        let x = (point.x - bounds.minX - origin.x) / scale
        let y = (point.y - bounds.minY - origin.y) / scale
        guard x >= 0, y >= 0, x < videoSize.width, y < videoSize.height else {
            return nil
        }
        return CGPoint(x: x, y: y)
    }
}
