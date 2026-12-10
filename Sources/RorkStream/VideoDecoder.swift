import CoreMedia
import Foundation
import VideoToolbox

/// Decodes H.264 and H.265 access units with VideoToolbox into sample buffers ready for display.
///
/// The decoder takes its parameter sets from the stream and makes a new decompression session
/// when they or the codec change, as after a resolution change. Decoded frames carry the
/// display-immediately attachment, so a display layer shows each one as soon as it is enqueued.
///
/// Frames come out in the order they arrive until the stream shows that it reorders pictures,
/// with a timestamp below the previous one. From then on VideoToolbox puts them in presentation
/// order, which holds frames back, so a stream without B-frames never pays for it.
///
/// When decoding falls more than ``maxBacklog`` frames behind, the decoder drops frames up to the
/// next key frame and calls `keyframeNeeded`, so the picture catches up instead of lagging. When
/// that key frame is an H.265 CRA picture or a BLA picture with leading pictures, it also drops
/// the RASL pictures among them, because they may refer to pictures before it (ITU-T H.265
/// sections 7.4.3.2 and 8.1.3). The parameter sets in a dropped frame still reach the decoder,
/// ahead of the next frame it decodes. While a parameter set it needs has not arrived, it calls
/// `keyframeNeeded` too, at most once a second.
public final class VideoDecoder: @unchecked Sendable {
    /// A decoded frame and how long decoding it took.
    public struct Frame: @unchecked Sendable {
        /// The decoded picture, ready for `AVSampleBufferDisplayLayer`.
        public let sampleBuffer: CMSampleBuffer
        /// The time from handing the access unit to VideoToolbox to getting the picture back.
        public let decodeDuration: Duration
        /// The access unit's ``AccessUnit/rotation``, the clockwise turn that shows the picture
        /// upright.
        public let rotation: VideoRotation
    }

    /// How many access units may wait for decoding before the decoder skips to a key frame.
    public static let maxBacklog = 8

    private static let h265RASLLeaders: Set<UInt8> = [16, 21]
    private static let h265RADL: ClosedRange<UInt8> = 6 ... 7
    private static let h265RASL: ClosedRange<UInt8> = 8 ... 9

    private static let startRequestInterval = Duration.seconds(1)
    private static let maxPendingParameterSets = 16 * 1024

    private enum Skip {
        case none
        case toKeyframe
        case leadingPictures
    }

    private let output: @Sendable (Frame) -> Void
    private let keyframeNeeded: @Sendable () -> Void
    private let queue = DispatchQueue(label: "video-decoder")
    private let lock = NSLock()
    private var backlog = 0
    private var skip = Skip.none
    private var pendingParameterSets: (codec: VideoCodec, annexB: Data)?

    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var codec = VideoCodec.h264
    private var vps = Data()
    private var sps = Data()
    private var pps = Data()
    private var lastRTPTime: UInt64?
    private var reorders = false
    private var lastStartRequest: ContinuousClock.Instant?

    /// Creates a decoder.
    ///
    /// - Parameters:
    ///   - output: Called on the decoder's queue with every decoded frame.
    ///   - keyframeNeeded: Called when the decoder starts dropping frames until the next key
    ///     frame or gets a key frame it cannot start from, as a cue to ask the sender for one.
    public init(
        output: @escaping @Sendable (Frame) -> Void,
        keyframeNeeded: @escaping @Sendable () -> Void = {},
    ) {
        self.output = output
        self.keyframeNeeded = keyframeNeeded
    }

    deinit {
        if let session {
            VTDecompressionSessionInvalidate(session)
        }
    }

    /// Decodes an access unit. Frames before the first parameter sets are skipped.
    ///
    /// - Parameter unit: The access unit.
    public func decode(_ unit: AccessUnit) {
        let (admitted, startedSkipping) = lock.withLock { admit(unit) }
        if startedSkipping {
            keyframeNeeded()
        }
        guard let admitted else { return }
        queue.async {
            self.decodeOnQueue(admitted)
            self.lock.withLock { self.backlog -= 1 }
        }
    }

    private func admit(_ unit: AccessUnit) -> (AccessUnit?, startedSkipping: Bool) {
        let (accepted, startedSkipping) = accepts(unit)
        guard accepted else {
            keepParameterSets(of: unit)
            return (nil, startedSkipping)
        }
        guard let pending = pendingParameterSets else { return (unit, false) }
        pendingParameterSets = nil
        guard pending.codec == unit.codec else { return (unit, false) }
        let joined = AccessUnit(
            codec: unit.codec,
            annexB: pending.annexB + unit.annexB,
            rtpTime: unit.rtpTime,
            isKeyframe: unit.isKeyframe,
            rotation: unit.rotation,
        )
        return (joined, false)
    }

    private func keepParameterSets(of unit: AccessUnit) {
        guard AnnexB.hasParameterSet(in: unit.annexB, codec: unit.codec) else { return }
        var kept = pendingParameterSets?.codec == unit.codec ? pendingParameterSets?.annexB ?? Data() : Data()
        for nal in AnnexB.nalUnits(in: unit.annexB) {
            switch ParameterSet(nal, codec: unit.codec) {
            case .video, .sequence, .picture: break
            case .delimiter, nil: continue
            }
            guard nal.count + 4 <= Self.maxPendingParameterSets else { continue }
            if kept.count + nal.count + 4 > Self.maxPendingParameterSets {
                kept = Data()
            }
            kept.append(contentsOf: [0, 0, 0, 1])
            kept.append(nal)
        }
        pendingParameterSets = (unit.codec, kept)
    }

    private func accepts(_ unit: AccessUnit) -> (accepted: Bool, startedSkipping: Bool) {
        switch skip {
        case .toKeyframe where unit.isKeyframe:
            let slice = unit.codec == .h265 ? AnnexB.firstSlice(in: unit.annexB, codec: .h265) : nil
            let leadsRASL = slice.map { Self.h265RASLLeaders.contains($0.type) } ?? false
            skip = leadsRASL ? .leadingPictures : .none
        case .toKeyframe:
            return (false, false)
        case .leadingPictures:
            switch AnnexB.firstSlice(in: unit.annexB, codec: unit.codec) {
            case let slice? where Self.h265RASL.contains(slice.type):
                return (false, false)
            case let slice? where Self.h265RADL.contains(slice.type):
                break
            case let slice? where slice.startsPicture:
                skip = .none
            default:
                break
            }
        case .none:
            break
        }
        if !unit.isKeyframe, backlog >= Self.maxBacklog {
            skip = .toKeyframe
            return (false, true)
        }
        backlog += 1
        return (true, false)
    }

    private func decodeOnQueue(_ unit: AccessUnit) {
        var changed = false
        if unit.codec != codec {
            endSession()
            codec = unit.codec
            vps = Data()
            sps = Data()
            pps = Data()
            lastRTPTime = nil
            reorders = false
            changed = true
        }
        var slices = Data()
        var newVPS: Data?
        var newSPS: Data?
        var newPPS: Data?
        for nal in AnnexB.nalUnits(in: unit.annexB) {
            switch ParameterSet(nal, codec: codec) {
            case .video: newVPS = nal
            case .sequence: newSPS = nal
            case .picture: newPPS = nal
            case .delimiter: continue
            case nil:
                var length = UInt32(nal.count).bigEndian
                slices.append(Data(bytes: &length, count: 4))
                slices.append(nal)
            }
        }
        if let newVPS, newVPS != vps {
            vps = newVPS
            changed = true
        }
        if let newSPS, newSPS != sps {
            sps = newSPS
            changed = true
        }
        if let newPPS, newPPS != pps {
            pps = newPPS
            changed = true
        }
        let complete = !sps.isEmpty && !pps.isEmpty && (codec == .h264 || !vps.isEmpty)
        if complete, changed || (session == nil && unit.isKeyframe) {
            makeSession()
        }
        if session == nil {
            requestStart()
        }
        if let lastRTPTime, unit.rtpTime < lastRTPTime {
            reorders = true
        }
        lastRTPTime = unit.rtpTime
        guard let session, let format, !slices.isEmpty,
              let sample = sampleBuffer(slices, format: format, rtpTime: unit.rtpTime)
        else {
            return
        }
        let started = ContinuousClock.now
        let output = output
        let rotation = unit.rotation
        VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sample,
            flags: reorders ? [._1xRealTimePlayback, ._EnableTemporalProcessing] : [._1xRealTimePlayback],
            infoFlagsOut: nil,
        ) { status, _, image, presentation, _ in
            guard status == noErr, let image,
                  let frame = Self.displayBuffer(image, presentation: presentation)
            else {
                return
            }
            output(Frame(sampleBuffer: frame, decodeDuration: ContinuousClock.now - started, rotation: rotation))
        }
    }

    private func requestStart() {
        let now = ContinuousClock.now
        if let lastStartRequest, now - lastStartRequest < Self.startRequestInterval {
            return
        }
        lastStartRequest = now
        keyframeNeeded()
    }

    private func endSession() {
        if let session {
            VTDecompressionSessionWaitForAsynchronousFrames(session)
            VTDecompressionSessionInvalidate(session)
            self.session = nil
        }
        format = nil
    }

    private func makeSession() {
        endSession()
        guard let description = formatDescription() else { return }
        let attributes: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any],
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        var created: VTDecompressionSession?
        let result = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: description,
            decoderSpecification: nil,
            imageBufferAttributes: attributes as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &created,
        )
        guard result == noErr, let created else { return }
        VTSessionSetProperty(created, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        session = created
        format = description
    }

    private func formatDescription() -> CMVideoFormatDescription? {
        let sets = codec == .h264 ? [sps, pps] : [vps, sps, pps]
        let copies = sets.map { set in
            let copy = UnsafeMutablePointer<UInt8>.allocate(capacity: set.count)
            set.copyBytes(to: copy, count: set.count)
            return UnsafePointer(copy)
        }
        defer { copies.forEach { $0.deallocate() } }
        let sizes = sets.map(\.count)
        var description: CMFormatDescription?
        let status = switch codec {
        case .h264:
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: kCFAllocatorDefault,
                parameterSetCount: sets.count,
                parameterSetPointers: copies,
                parameterSetSizes: sizes,
                nalUnitHeaderLength: 4,
                formatDescriptionOut: &description,
            )
        case .h265:
            CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                allocator: kCFAllocatorDefault,
                parameterSetCount: sets.count,
                parameterSetPointers: copies,
                parameterSetSizes: sizes,
                nalUnitHeaderLength: 4,
                extensions: nil,
                formatDescriptionOut: &description,
            )
        }
        return status == noErr ? description : nil
    }

    private func sampleBuffer(_ data: Data, format: CMVideoFormatDescription, rtpTime: UInt64) -> CMSampleBuffer? {
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: data.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: data.count,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block,
        ) == noErr, let block else {
            return nil
        }
        let copied = data.withUnsafeBytes { bytes in
            CMBlockBufferReplaceDataBytes(
                with: bytes.baseAddress!,
                blockBuffer: block,
                offsetIntoDestination: 0,
                dataLength: data.count,
            )
        }
        guard copied == noErr else { return nil }
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: CMTimeValue(clamping: rtpTime), timescale: 90000),
            decodeTimeStamp: .invalid,
        )
        var size = data.count
        var sample: CMSampleBuffer?
        let status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: block,
            formatDescription: format,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &size,
            sampleBufferOut: &sample,
        )
        return status == noErr ? sample : nil
    }

    private static func displayBuffer(_ image: CVImageBuffer, presentation: CMTime) -> CMSampleBuffer? {
        var format: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: image,
            formatDescriptionOut: &format,
        ) == noErr, let format else {
            return nil
        }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: presentation, decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: image,
            formatDescription: format,
            sampleTiming: &timing,
            sampleBufferOut: &sample,
        ) == noErr, let sample else {
            return nil
        }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0
        {
            let dictionary = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dictionary,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque(),
            )
        }
        return sample
    }
}

/// The name ``VideoDecoder`` had before it decoded H.265.
@available(*, deprecated, renamed: "VideoDecoder")
public typealias H264Decoder = VideoDecoder

/// The NAL units that set up decoding rather than carry a picture.
private enum ParameterSet {
    /// An H.265 video parameter set.
    case video
    /// A sequence parameter set.
    case sequence
    /// A picture parameter set.
    case picture
    /// An access unit delimiter, which the decoder skips.
    case delimiter

    /// Reads the NAL unit type from the first header byte (ITU-T H.264 section 7.3.1 and H.265
    /// section 7.3.1.2), or returns `nil` for a unit the decoder passes on.
    init?(_ nal: Data, codec: VideoCodec) {
        guard let header = nal.first else {
            self = .delimiter
            return
        }
        switch (codec, codec == .h264 ? header & 0x1F : (header >> 1) & 0x3F) {
        case (.h265, 32): self = .video
        case (.h264, 7), (.h265, 33): self = .sequence
        case (.h264, 8), (.h265, 34): self = .picture
        case (.h264, 9), (.h265, 35): self = .delimiter
        default: return nil
        }
    }
}

/// Splits an Annex B byte stream (ITU-T H.264 and H.265 Annex B) into NAL units.
enum AnnexB {
    /// The NAL unit type of the first slice in `stream` and whether that slice starts its
    /// picture, or `nil` when `stream` holds no slice. The flag is `first_mb_in_slice` being 0 in
    /// H.264 and `first_slice_segment_in_pic_flag` in H.265, the first bit after the NAL unit
    /// header in both (ITU-T H.264 section 7.3.3, H.265 section 7.3.6.1).
    static func firstSlice(in stream: Data, codec: VideoCodec) -> (type: UInt8, startsPicture: Bool)? {
        scan(stream, codec: codec) { type, isSlice, firstBit in
            isSlice ? (type, firstBit) : nil
        }
    }

    /// Whether `stream` holds a parameter set ahead of its first slice, where an access unit
    /// carries them.
    static func hasParameterSet(in stream: Data, codec: VideoCodec) -> Bool {
        let parameterSets: ClosedRange<UInt8> = codec == .h264 ? 7 ... 8 : 32 ... 34
        return scan(stream, codec: codec) { type, isSlice, _ in
            isSlice ? false : parameterSets.contains(type) ? true : nil
        } ?? false
    }

    /// Calls `visit` with each NAL unit's type, whether it is a slice and the first bit after its
    /// header, in order, until `visit` returns a value.
    private static func scan<Result>(
        _ stream: Data,
        codec: VideoCodec,
        _ visit: (UInt8, Bool, Bool) -> Result?,
    ) -> Result? {
        let headerLength = codec == .h264 ? 1 : 2
        return stream.withUnsafeBytes { bytes in
            var index = 0
            while index + 3 + headerLength < bytes.count {
                guard bytes[index] == 0, bytes[index + 1] == 0, bytes[index + 2] == 1 else {
                    index += 1
                    continue
                }
                let header = bytes[index + 3]
                let type = codec == .h264 ? header & 0x1F : (header >> 1) & 0x3F
                let isSlice = codec == .h264 ? (1 ... 5).contains(type) : type <= 31
                if let result = visit(type, isSlice, bytes[index + 3 + headerLength] & 0x80 != 0) {
                    return result
                }
                index += 3
            }
            return nil
        }
    }

    /// The NAL units in `stream`, without their start codes.
    static func nalUnits(in stream: Data) -> [Data] {
        let bytes = [UInt8](stream)
        var starts: [Int] = []
        var index = 0
        while index + 3 <= bytes.count {
            if bytes[index] == 0, bytes[index + 1] == 0, bytes[index + 2] == 1 {
                starts.append(index + 3)
                index += 3
            } else {
                index += 1
            }
        }
        var units: [Data] = []
        for (position, start) in starts.enumerated() {
            var end = position + 1 < starts.count ? starts[position + 1] - 3 : bytes.count
            while end > start, bytes[end - 1] == 0 {
                end -= 1
            }
            if end > start {
                units.append(Data(bytes[start ..< end]))
            }
        }
        return units
    }
}
