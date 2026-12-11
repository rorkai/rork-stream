import Foundation
import CRorkStream

/// A receive-only WebRTC session that offers, applies the answer and receives H.265 or H.264
/// video and data channel messages.
///
/// Add the media sections and data channels in the order the remote side expects, create the
/// offer, send it over your own signaling, apply the answer and start. The delegate is called on
/// the session's own thread.
public final class StreamSession: @unchecked Sendable {
    /// Which local addresses the session gathers host candidates on.
    public enum Interfaces: Sendable {
        /// Every non-loopback, non-link-local address.
        case all
        /// Only 127.0.0.1, for a sender on the same machine or the simulator's host.
        case loopback
    }

    /// Where the session is in its life.
    public enum State: Int32, Sendable {
        /// ICE is sending connectivity checks.
        case checking = 1
        /// A candidate pair works and DTLS is under way.
        case iceConnected = 2
        /// DTLS is done, so media and data channels flow.
        case connected = 3
        /// The selected pair stopped answering. ICE keeps checking and may recover.
        case disconnected = 4
        /// The session ended.
        case closed = 5
        /// No path to the peer is left, with no direct path and every relay failed. `closed`
        /// follows.
        case failed = 6
    }

    /// The way media reaches the session.
    public enum Path: Int32, Sendable {
        /// Straight from the peer.
        case direct = 1
        /// Through a TURN server reached over UDP.
        case relayUDP = 2
        /// Through a TURN server reached over TCP.
        case relayTCP = 3
        /// Through a TURN server reached over TLS.
        case relayTLS = 4
    }

    /// A data channel, identified by the order it was added in.
    public struct Channel: Hashable, Sendable {
        /// The channel's index among the session's channels.
        public let index: Int32
    }

    /// An error from the library, with its message.
    public struct Failure: Error, CustomStringConvertible, Sendable {
        /// The library's negative error code.
        public let code: Int32
        /// What went wrong.
        public let description: String
    }

    private let handle: OpaquePointer
    private let relayOnly: Bool

    /// Creates a session that has not offered anything yet.
    ///
    /// - Parameters:
    ///   - interfaces: The local addresses to gather host candidates on.
    ///   - relayOnly: Whether to use only candidates relayed by the TURN servers added with
    ///     ``addICEServer(url:username:credential:)``, as after the direct path failed.
    ///   - offersH265: Whether the video section offers H.265 ahead of H.264. The order states a
    ///     preference, and the sender's answer picks the format, so read it from each access
    ///     unit's ``AccessUnit/codec``. Without it the section offers H.264 alone. An H.265 picture
    ///     with any NAL unit after a fragmented one, such as a second slice or a suffix SEI, arrives
    ///     in parts, so turn it on for senders that end each picture with its only slice, as
    ///     libwebrtc does with VideoToolbox.
    public init(interfaces: Interfaces = .all, relayOnly: Bool = false, offersH265: Bool = false) {
        let value = interfaces == .loopback ? RORK_STREAM_INTERFACES_LOOPBACK : RORK_STREAM_INTERFACES_ALL
        handle = rork_stream_session_new(Int32(value), relayOnly, offersH265)
        self.relayOnly = relayOnly
    }

    deinit {
        stop()
        rork_stream_session_free(handle)
    }

    /// Adds a TURN or STUN server, as from an `RTCIceServer` entry.
    ///
    /// Once the session starts, it allocates a relayed candidate on each `turn:` and `turns:`
    /// server and races it against the direct path. A `turns:` server's certificate is checked
    /// against the system's trusted roots.
    ///
    /// - Parameters:
    ///   - url: A `turn:`, `turns:` or `stun:` URL.
    ///   - username: The credential's user name, if the server needs one.
    ///   - credential: The credential's password, if the server needs one.
    /// - Throws: ``Failure`` when the library refuses the server.
    public func addICEServer(url: String, username: String? = nil, credential: String? = nil) throws {
        try call { rork_stream_session_add_ice_server(handle, url, username, credential) }
    }

    /// Adds the receive-only video section, which offers H.265 ahead of H.264 when the session
    /// was created with `offersH265`.
    ///
    /// - Throws: ``Failure`` after the offer or when the session already has video.
    public func addVideo() throws {
        try call { rork_stream_session_add_video(handle) }
    }

    /// Adds a receive-only Opus audio section, whose packets are not passed on.
    ///
    /// - Throws: ``Failure`` after the offer.
    public func addAudio() throws {
        try call { rork_stream_session_add_audio(handle) }
    }

    /// Adds a data channel.
    ///
    /// With `negotiatedID` the channel is not announced. It runs on that SCTP stream, and the
    /// peer sets up the same channel on its own, as `negotiated: true` does in a browser.
    ///
    /// - Parameters:
    ///   - label: The channel's label, as the remote side knows it. A negotiated channel never
    ///     sends it.
    ///   - ordered: Whether messages arrive in the order they were sent.
    ///   - maxRetransmits: How often a message is resent before it is dropped, or nil for a
    ///     reliable channel.
    ///   - negotiatedID: The SCTP stream both sides agreed on, from 0 to 65534, or nil to
    ///     announce the channel. It has to be below the number of streams the peer allows, which
    ///     the session cannot check. A channel above it opens, but the peer drops what is sent
    ///     on it.
    /// - Returns: The channel, to send on and to match in delegate calls.
    /// - Throws: ``Failure`` after the offer, or when another channel has the same stream.
    public func addChannel(
        label: String,
        ordered: Bool = true,
        maxRetransmits: UInt16? = nil,
        negotiatedID: UInt16? = nil,
    ) throws -> Channel {
        let retransmits = maxRetransmits.map(Int32.init) ?? -1
        let index = try call {
            if let negotiatedID {
                rork_stream_session_add_negotiated_channel(handle, label, Int32(negotiatedID), ordered, retransmits)
            } else {
                rork_stream_session_add_channel(handle, label, ordered, retransmits)
            }
        }
        return Channel(index: index)
    }

    /// Binds the sockets and returns the offer with the host candidates. Relayed candidates come
    /// after the start, through the delegate's `session(_:didGather:mid:)`.
    ///
    /// - Returns: The SDP offer.
    /// - Throws: ``Failure`` when no local address works or the session already offered.
    public func createOffer() throws -> String {
        var pointer: UnsafeMutablePointer<CChar>?
        try call { rork_stream_session_create_offer(handle, &pointer) }
        guard let pointer else { throw Failure(code: RORK_STREAM_ERR_SDP, description: "no offer") }
        defer { rork_stream_string_free(pointer) }
        return String(cString: pointer)
    }

    /// Returns an offer that restarts ICE on the running session, for after the network
    /// changed or the path failed. Media keeps flowing on the old path until the answer goes to
    /// ``applyAnswer(_:)``, and the session then gathers its addresses and relays again.
    ///
    /// It blocks while the session's thread makes the offer, so call it off the delegate's
    /// callbacks. Calling it again before the answer returns the same offer, so a late answer
    /// still fits.
    ///
    /// - Parameter relayOnly: Whether the new path uses only TURN servers. Without it the session
    ///   keeps the choice it was created with.
    /// - Returns: The SDP offer, with no candidates in it.
    /// - Throws: ``Failure`` when the session is not running.
    public func restartICE(relayOnly: Bool? = nil) throws -> String {
        var pointer: UnsafeMutablePointer<CChar>?
        let relayOnly = relayOnly ?? self.relayOnly
        try call { rork_stream_session_restart_ice(handle, relayOnly, &pointer) }
        guard let pointer else { throw Failure(code: RORK_STREAM_ERR_SDP, description: "no offer") }
        defer { rork_stream_string_free(pointer) }
        return String(cString: pointer)
    }

    /// Applies the remote side's answer to the first offer or to the one from
    /// ``restartICE(relayOnly:)``.
    ///
    /// - Parameter sdp: The SDP answer.
    /// - Throws: ``Failure`` when the answer does not parse or does not fit the offer.
    public func applyAnswer(_ sdp: String) throws {
        try call { rork_stream_session_apply_answer(handle, sdp) }
    }

    /// Adds a candidate the peer trickled, at any time after the offer, before or after
    /// ``start(delegate:)``.
    ///
    /// A candidate that comes before its answer is kept until the answer is applied, and one
    /// whose answer an ICE restart replaced is dropped.
    ///
    /// - Parameters:
    ///   - candidate: The candidate's `a=candidate` line, or the line's value as an
    ///     `RTCIceCandidate`'s `candidate` holds it. An empty one ends the peer's candidates.
    ///   - usernameFragment: The ICE username fragment of the answer the candidate belongs to,
    ///     as an `RTCIceCandidate`'s `usernameFragment` holds it. Without it, the candidate
    ///     belongs to the answer its line names, or else to the answer the session waits for, or
    ///     the latest one.
    /// - Throws: ``Failure`` when the candidate does not parse or gives a host name as its
    ///   address, which the session does not resolve, before the offer, or after the session
    ///   stopped.
    public func addRemoteCandidate(_ candidate: String, usernameFragment: String? = nil) throws {
        try call { rork_stream_session_add_remote_candidate(handle, candidate, usernameFragment) }
    }

    /// Starts the session. The delegate is held strongly until the session's thread is done with it.
    ///
    /// - Parameter delegate: The receiver of state changes, video and channel messages.
    /// - Throws: ``Failure`` before an answer or when the session already started.
    public func start(delegate: any StreamSessionDelegate) throws {
        let box = Unmanaged.passRetained(CallbackBox(session: self, delegate: delegate))
        var callbacks = RorkStreamCallbacks()
        callbacks.context = box.toOpaque()
        callbacks.on_state = { context, state in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session, let state = State(rawValue: state) else { return }
            box.delegate.session(session, didChange: state)
        }
        callbacks.on_video = { context, codec, data, length, rtpTime, keyframe, rotation in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session, let data else { return }
            let unit = AccessUnit(
                codec: codec == RORK_STREAM_CODEC_H265 ? .h265 : .h264,
                annexB: Data(bytes: data, count: length),
                rtpTime: rtpTime,
                isKeyframe: keyframe,
                rotation: VideoRotation(rawValue: Int(rotation)) ?? .upright,
            )
            box.delegate.session(session, didReceive: unit)
        }
        callbacks.on_channel_open = { context, channel in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session else { return }
            box.delegate.session(session, didOpen: Channel(index: channel))
        }
        callbacks.on_channel_close = { context, channel in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session else { return }
            box.delegate.session(session, didClose: Channel(index: channel))
        }
        callbacks.on_channel_data = { context, channel, data, length, binary in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session else { return }
            let bytes = data.map { Data(bytes: $0, count: length) } ?? Data()
            box.delegate.session(session, didReceive: bytes, on: Channel(index: channel), binary: binary)
        }
        callbacks.on_path = { context, path in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session, let path = Path(rawValue: path) else { return }
            box.delegate.session(session, didChange: path)
        }
        callbacks.on_local_candidate = { context, candidate, mid in
            let box = Unmanaged<CallbackBox>.fromOpaque(context!).takeUnretainedValue()
            guard let session = box.session, let candidate, let mid else { return }
            box.delegate.session(session, didGather: String(cString: candidate), mid: String(cString: mid))
        }
        callbacks.on_release = { context in
            Unmanaged<CallbackBox>.fromOpaque(context!).release()
        }
        try call { rork_stream_session_start(handle, callbacks) }
    }

    /// Queues a message on a data channel. A message that finds the channel closed or its
    /// buffer full is dropped.
    ///
    /// - Parameters:
    ///   - data: The message.
    ///   - channel: The channel to send on.
    ///   - binary: Whether to send it as binary rather than text.
    /// - Throws: ``Failure`` when the session is not running.
    public func send(_ data: Data, on channel: Channel, binary: Bool = true) throws {
        try call {
            data.withUnsafeBytes { buffer in
                rork_stream_session_send(
                    handle,
                    channel.index,
                    buffer.bindMemory(to: UInt8.self).baseAddress,
                    buffer.count,
                    binary,
                )
            }
        }
    }

    /// Asks the sender for a key frame with a picture loss indication.
    ///
    /// - Throws: ``Failure`` when the session is not running.
    public func requestKeyframe() throws {
        try call { rork_stream_session_request_keyframe(handle) }
    }

    /// Ends the session. The delegate gets ``State/closed`` last. Called from anywhere else, it
    /// waits for the session's thread. Called from a delegate method, it returns at once and the
    /// remaining callbacks follow after that method returns.
    public func stop() {
        rork_stream_session_stop(handle)
    }

    @discardableResult
    private func call(_ body: () -> Int32) throws -> Int32 {
        // The library keeps the last error per thread, so the read below sees this call's.
        let result = body()
        guard result >= 0 else {
            let message = rork_stream_session_last_error(handle).map { String(cString: $0) } ?? ""
            throw Failure(code: result, description: message)
        }
        return result
    }
}

/// One access unit as it arrived.
public struct AccessUnit: Sendable {
    /// The coding format the answer chose.
    public let codec: VideoCodec
    /// The NAL units, each after a four-byte start code.
    public let annexB: Data
    /// The RTP timestamp on the 90 kHz clock, extended so it never wraps.
    public let rtpTime: UInt64
    /// Whether the access unit holds a picture that decoding can start from, an IDR picture in
    /// H.264 and an IRAP picture in H.265. When the session resumes at an H.265 CRA or BLA picture
    /// it drops the RASL pictures that lead it, because they may refer to pictures before it.
    public let isKeyframe: Bool
    /// How far to turn the picture clockwise to show it upright. The sender sets it with the
    /// video orientation header extension and need not repeat it, so it is the last value the
    /// sender gave for the RTP stream, and ``VideoRotation/upright`` until it gives one.
    public let rotation: VideoRotation

    /// Creates an access unit, as for feeding ``VideoDecoder`` from another source.
    ///
    /// - Parameters:
    ///   - codec: The coding format of the NAL units.
    ///   - annexB: The NAL units, each after a start code.
    ///   - rtpTime: The timestamp on the 90 kHz clock.
    ///   - isKeyframe: Whether decoding can start from it.
    ///   - rotation: The clockwise turn that shows the picture upright.
    public init(
        codec: VideoCodec = .h264,
        annexB: Data,
        rtpTime: UInt64,
        isKeyframe: Bool,
        rotation: VideoRotation = .upright,
    ) {
        self.codec = codec
        self.annexB = annexB
        self.rtpTime = rtpTime
        self.isKeyframe = isKeyframe
        self.rotation = rotation
    }
}

/// A video coding format the session offers.
public enum VideoCodec: Sendable {
    /// H.264, ITU-T H.264.
    case h264
    /// H.265, also called HEVC, ITU-T H.265.
    case h265
}

/// How far to turn a picture clockwise to show it upright, with the degrees as the raw value.
public enum VideoRotation: Int, Sendable {
    /// The picture is upright as sent.
    case upright = 0
    /// A quarter turn clockwise.
    case clockwise90 = 90
    /// A half turn.
    case clockwise180 = 180
    /// Three quarter turns clockwise, which is a quarter turn counterclockwise.
    case clockwise270 = 270
}

/// Receives what a running ``StreamSession`` produces, on the session's thread.
public protocol StreamSessionDelegate: AnyObject, Sendable {
    /// The session moved to a new state.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - state: Its new state.
    func session(_ session: StreamSession, didChange state: StreamSession.State)

    /// A complete access unit arrived. After a gap the session withholds frames until the next
    /// key frame, so each one decodes.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - accessUnit: The access unit.
    func session(_ session: StreamSession, didReceive accessUnit: AccessUnit)

    /// A data channel opened.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - channel: The channel.
    func session(_ session: StreamSession, didOpen channel: StreamSession.Channel)

    /// A data channel closed.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - channel: The channel.
    func session(_ session: StreamSession, didClose channel: StreamSession.Channel)

    /// A message arrived on a data channel.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - data: The message.
    ///   - channel: The channel it came on.
    ///   - binary: Whether it was sent as binary rather than text.
    func session(_ session: StreamSession, didReceive data: Data, on channel: StreamSession.Channel, binary: Bool)

    /// Media started to arrive over a path, at first and after each change of path.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - path: The path media now takes.
    func session(_ session: StreamSession, didChange path: StreamSession.Path)

    /// The session gathered a candidate that no offer carries, a relayed one or a host one bound
    /// at an ICE restart, for signaling that trickles candidates to the peer.
    ///
    /// A peer that answers checks from any address, as an ICE lite one does, does not need it.
    ///
    /// - Parameters:
    ///   - session: The session.
    ///   - candidate: The value of the candidate's `a=candidate` line, as an `RTCIceCandidate`'s
    ///     `candidate` holds it. Its `ufrag` names the offer it belongs to.
    ///   - mid: The media section of the bundled transport, the first one the answer's `BUNDLE`
    ///     group names, as an `RTCIceCandidate`'s `sdpMid` holds it.
    func session(_ session: StreamSession, didGather candidate: String, mid: String)
}

public extension StreamSessionDelegate {
    /// Ignores the path, for a delegate that does not show it.
    func session(_: StreamSession, didChange _: StreamSession.Path) {}

    /// Ignores the candidate, for a peer that learns candidates from its checks.
    func session(_: StreamSession, didGather _: String, mid _: String) {}
}

private final class CallbackBox {
    weak var session: StreamSession?
    let delegate: any StreamSessionDelegate

    init(session: StreamSession, delegate: any StreamSessionDelegate) {
        self.session = session
        self.delegate = delegate
    }
}
