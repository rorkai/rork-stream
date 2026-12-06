import CoreMedia
import Foundation
import VideoToolbox

/// Decodes H.264 access units with VideoToolbox into sample buffers ready for display.
///
/// The decoder takes its parameter sets from the stream and makes a new decompression session
/// when they change, as after a resolution change. Decoded frames carry the display-immediately
/// attachment, so a display layer shows each one as soon as it is enqueued.
///
/// Frames come out in the order they arrive until the stream shows that it reorders pictures,
/// with a timestamp below the previous one. From then on VideoToolbox puts them in presentation
/// order, which holds frames back, so a stream without B-frames never pays for it.
///
/// When decoding falls more than ``maxBacklog`` frames behind, the decoder drops frames up to the
/// next key frame and calls `keyframeNeeded`, so the picture catches up instead of lagging.
public final class H264Decoder: @unchecked Sendable {
    /// A decoded frame and how long decoding it took.
    public struct Frame: @unchecked Sendable {
        /// The decoded picture, ready for `AVSampleBufferDisplayLayer`.
        public let sampleBuffer: CMSampleBuffer
        /// The time from handing the access unit to VideoToolbox to getting the picture back.
        public let decodeDuration: Duration
        /// The access unit's ``AccessUnit/rotation``, the clockwise turn in degrees that shows
        /// the picture upright.
        public let rotation: Int
    }

    /// How many access units may wait for decoding before the decoder skips to a key frame.
    public static let maxBacklog = 8

    private let output: @Sendable (Frame) -> Void
    private let keyframeNeeded: @Sendable () -> Void
    private let queue = DispatchQueue(label: "h264-decoder")
    private let lock = NSLock()
    private var backlog = 0
    private var skipping = false

    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var sps = Data()
    private var pps = Data()
    private var lastRTPTime: UInt64?
    private var reorders = false

    /// Creates a decoder.
    ///
    /// - Parameters:
    ///   - output: Called on the decoder's queue with every decoded frame.
    ///   - keyframeNeeded: Called when the decoder starts dropping frames until the next key
    ///     frame, as a cue to ask the sender for one.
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
        let (accepted, startedSkipping) = lock.withLock {
            let wasSkipping = skipping
            if unit.isKeyframe {
                skipping = false
            } else if skipping || backlog >= Self.maxBacklog {
                skipping = true
            }
            if !skipping {
                backlog += 1
            }
            return (!skipping, skipping && !wasSkipping)
        }
        if startedSkipping {
            keyframeNeeded()
        }
        guard accepted else { return }
        queue.async {
            self.decodeOnQueue(unit)
            self.lock.withLock { self.backlog -= 1 }
        }
    }

    private func decodeOnQueue(_ unit: AccessUnit) {
        var slices = Data()
        var newSPS: Data?
        var newPPS: Data?
        for nal in AnnexB.nalUnits(in: unit.annexB) {
            switch nal.first.map({ $0 & 0x1F }) {
            case 7: newSPS = nal
            case 8: newPPS = nal
            case 9, nil: continue
            default:
                var length = UInt32(nal.count).bigEndian
                slices.append(Data(bytes: &length, count: 4))
                slices.append(nal)
            }
        }
        var changed = false
        if let newSPS, newSPS != sps {
            sps = newSPS
            changed = true
        }
        if let newPPS, newPPS != pps {
            pps = newPPS
            changed = true
        }
        if !sps.isEmpty, !pps.isEmpty, changed || (session == nil && unit.isKeyframe) {
            makeSession()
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

    private func makeSession() {
        if let session {
            VTDecompressionSessionWaitForAsynchronousFrames(session)
            VTDecompressionSessionInvalidate(session)
            self.session = nil
        }
        format = nil
        var description: CMFormatDescription?
        let status = sps.withUnsafeBytes { spsBytes in
            pps.withUnsafeBytes { ppsBytes in
                let pointers = [
                    spsBytes.bindMemory(to: UInt8.self).baseAddress!,
                    ppsBytes.bindMemory(to: UInt8.self).baseAddress!,
                ]
                let sizes = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &description,
                )
            }
        }
        guard status == noErr, let description else { return }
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

/// Splits an Annex B byte stream (ITU-T H.264 Annex B) into NAL units.
enum AnnexB {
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
