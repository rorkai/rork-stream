import CoreMedia
import Foundation
import Network
import Observation
import RorkStream

/// Connects to a stream server, shows its video and measures the session.
///
/// Signaling is one `POST` of the offer that answers `201` with the SDP answer and the session's
/// URL in `Location`. When the network changes or the session reports `disconnected`, the model
/// restarts ICE with a `PATCH` of a new offer to that URL, which answers `200`. Touches go out
/// on the `input` channel as `seq u32 | sent ms u32 | phase u8 | x u16 | y u16`, all big-endian,
/// and the server echoes them, which gives the round trip.
@MainActor
@Observable
final class StreamModel {
    /// What the screen shows about the connection.
    enum Status: Equatable {
        case idle
        case connecting
        case state(StreamSession.State)
        case failed(String)
    }

    private(set) var status = Status.idle
    private(set) var metrics = Metrics()
    private(set) var videoSize = CGSize.zero

    /// The view frames go to. The view sets it when it appears.
    weak var videoView: StreamVideoView?

    // Each connect or disconnect starts a new attempt, and anything an older attempt reports
    // afterwards is ignored.
    private var attempt = 0
    private var session: StreamSession?
    private var input: StreamSession.Channel?
    private var inputOpen = false
    private var receiver: Receiver?
    private var sessionURL: URL?
    private var relayOnly = false
    private var monitor: NWPathMonitor?
    private var network: NWPath?
    private var restarting = false
    private var restartAgain = false
    private var lastRestart: ContinuousClock.Instant?
    private var started = ContinuousClock.now
    private var sequence: UInt32 = 0
    private var outstanding: [UInt32: UInt32] = [:]
    private let epoch = ContinuousClock.now

    /// Whether a session runs or is being set up.
    var isActive: Bool {
        session != nil || status == .connecting
    }

    /// Offers, posts the offer to `url`, applies the answer and starts the session.
    ///
    /// - Parameters:
    ///   - url: The server's offer endpoint.
    ///   - loopback: Whether to gather only the loopback address.
    ///   - tapped: When the user asked to connect, which the timings count from.
    func connect(to url: URL, loopback: Bool, relay: Relay? = nil, tapped: ContinuousClock.Instant = .now) async {
        disconnect()
        let id = attempt
        metrics = Metrics()
        status = .connecting
        started = tapped
        let session = StreamSession(interfaces: loopback ? .loopback : .all, relayOnly: relay?.only ?? false)
        do {
            if let relay {
                try session.addICEServer(url: relay.url, username: relay.username, credential: relay.credential)
            }
            try session.addVideo()
            try session.addAudio()
            let input = try session.addChannel(label: "input", ordered: false, maxRetransmits: 0)
            let offer = try session.createOffer()
            var request = URLRequest(url: url)
            request.httpMethod = "POST"
            request.setValue("application/sdp", forHTTPHeaderField: "Content-Type")
            request.httpBody = Data(offer.utf8)
            let posted = ContinuousClock.now
            let (body, response) = try await URLSession.shared.data(for: request)
            guard id == attempt else { return }
            guard let response = response as? HTTPURLResponse, response.statusCode == 201 else {
                throw URLError(.badServerResponse)
            }
            let location = response.value(forHTTPHeaderField: "Location").flatMap {
                URL(string: $0, relativeTo: response.url ?? url)
            }
            metrics.exchange = ContinuousClock.now - posted
            try session.applyAnswer(String(decoding: body, as: UTF8.self))
            let receiver = Receiver(model: self, session: session, attempt: id)
            try session.start(delegate: receiver)
            self.receiver = receiver
            self.session = session
            self.input = input
            sessionURL = location?.absoluteURL
            relayOnly = relay?.only ?? false
            watchNetwork(attempt: id)
        } catch {
            guard id == attempt else { return }
            status = .failed(String(describing: error))
        }
    }

    /// Stops the session, or abandons the one being set up.
    func disconnect() {
        attempt += 1
        monitor?.cancel()
        monitor = nil
        network = nil
        restarting = false
        restartAgain = false
        lastRestart = nil
        sessionURL = nil
        session?.stop()
        session = nil
        receiver = nil
        input = nil
        inputOpen = false
        outstanding = [:]
        if status != .idle, !isFailed {
            status = .idle
        }
    }

    /// Restarts ICE whenever the device's network changes, such as from Wi-Fi to cellular.
    private func watchNetwork(attempt id: Int) {
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            Task { @MainActor in self?.networkChanged(to: path, attempt: id) }
        }
        monitor.start(queue: .main)
        self.monitor = monitor
    }

    private func networkChanged(to path: NWPath, attempt id: Int) {
        guard id == attempt else { return }
        let previous = network
        network = path
        guard let previous, previous != path, path.status == .satisfied else { return }
        restartICE(because: "network changed", attempt: id)
    }

    /// Sends a new offer that restarts ICE and applies the answer, trying three times with a
    /// growing pause when the request fails. A restart asked for while one runs follows it.
    private func restartICE(because reason: String, attempt id: Int) {
        guard id == attempt, let session, let sessionURL else { return }
        guard !restarting else {
            restartAgain = true
            return
        }
        restarting = true
        metrics.restarts += 1
        print("RESTART \(reason)")
        Task {
            var restarted = false
            for pause in [Duration.zero, .milliseconds(500), .seconds(2)] {
                try? await Task.sleep(for: pause)
                guard id == attempt else { return }
                do {
                    try await restartOnce(session, at: sessionURL, attempt: id)
                    guard id == attempt else { return }
                    lastRestart = .now
                    restarted = true
                    break
                } catch RestartError.sessionGone {
                    print("RESTART failed: the server has no such session")
                    break
                } catch {
                    guard id == attempt else { return }
                    print("RESTART failed: \(error)")
                }
            }
            guard id == attempt else { return }
            restarting = false
            if !restarted, status == .state(.disconnected) {
                status = .failed("could not restart the connection")
                return
            }
            if restartAgain {
                restartAgain = false
                restartICE(because: "change during a restart", attempt: id)
            }
        }
    }

    private enum RestartError: Error {
        case sessionGone
    }

    /// One `PATCH` of the restart offer. Every try sends the same offer until an answer applies.
    private func restartOnce(_ session: StreamSession, at url: URL, attempt id: Int) async throws {
        let offer = try session.restartICE(relayOnly: relayOnly)
        var request = URLRequest(url: url)
        request.httpMethod = "PATCH"
        request.setValue("application/sdp", forHTTPHeaderField: "Content-Type")
        request.httpBody = Data(offer.utf8)
        let (body, response) = try await URLSession.shared.data(for: request)
        guard id == attempt else { return }
        switch (response as? HTTPURLResponse)?.statusCode {
        case 200: try session.applyAnswer(String(decoding: body, as: UTF8.self))
        case 404: throw RestartError.sessionGone
        default: throw URLError(.badServerResponse)
        }
    }

    private var isFailed: Bool {
        if case .failed = status { true } else { false }
    }

    /// Sends a touch at a point in the video's pixels once the input channel is open.
    ///
    /// - Parameters:
    ///   - phase: 0 for down, 1 for up, 2 for a move.
    ///   - point: The point in video pixels.
    func sendTouch(phase: UInt8, at point: CGPoint) {
        guard let session, let input, inputOpen else { return }
        sequence &+= 1
        let sent = nowMilliseconds()
        var message = Data()
        message.appendBigEndian(sequence)
        message.appendBigEndian(sent)
        message.append(phase)
        message.appendBigEndian(UInt16(clamping: Int(point.x)))
        message.appendBigEndian(UInt16(clamping: Int(point.y)))
        guard (try? session.send(message, on: input)) != nil else { return }
        outstanding[sequence] = sent
        metrics.touchesSent += 1
    }

    fileprivate func changed(_ path: StreamSession.Path, attempt id: Int) {
        guard id == attempt else { return }
        metrics.path = path
    }

    fileprivate func changed(_ state: StreamSession.State, attempt id: Int) {
        guard id == attempt else { return }
        status = .state(state)
        // ICE can report the old path as disconnected just after a restart, before the new
        // checks finish, and restarting again then would only start the checks over.
        // When the window ends the session is checked again, because it reports a state only
        // when the state changes.
        let left = lastRestart.map { .seconds(2) - (ContinuousClock.now - $0) } ?? .zero
        if state == .disconnected, left <= .zero {
            restartICE(because: "disconnected", attempt: id)
        } else if state == .disconnected {
            Task {
                try? await Task.sleep(for: left)
                guard id == attempt, status == .state(.disconnected) else { return }
                restartICE(because: "still disconnected", attempt: id)
            }
        }
        if state == .connected, metrics.connectedAfter == nil {
            metrics.connectedAfter = ContinuousClock.now - started
        }
    }

    fileprivate func opened(_ channel: StreamSession.Channel, attempt id: Int) {
        guard id == attempt, channel == input else { return }
        inputOpen = true
    }

    fileprivate func show(_ frame: VideoDecoder.Frame, attempt id: Int) {
        guard id == attempt, let videoView else { return }
        if let format = CMSampleBufferGetFormatDescription(frame.sampleBuffer) {
            let dimensions = CMVideoFormatDescriptionGetDimensions(format)
            let size = CGSize(width: Int(dimensions.width), height: Int(dimensions.height))
            if size != videoSize {
                videoSize = size
            }
        }
        videoView.enqueue(frame.sampleBuffer)
        if metrics.firstFrameAfter == nil {
            metrics.firstFrameAfter = ContinuousClock.now - started
        }
        metrics.record(decode: frame.decodeDuration)
    }

    fileprivate func received(_ data: Data, on channel: StreamSession.Channel, binary: Bool, attempt id: Int) {
        guard id == attempt, channel == input, binary, data.count >= 8,
              let sent = outstanding.removeValue(forKey: data.readBigEndianUInt32(at: 0))
        else {
            return
        }
        metrics.record(echo: Int(nowMilliseconds() &- sent))
    }

    private func nowMilliseconds() -> UInt32 {
        let elapsed = ContinuousClock.now - epoch
        return UInt32(truncatingIfNeeded: elapsed.components.seconds * 1000 + elapsed.components.attoseconds / 1_000_000_000_000_000)
    }
}

/// A TURN server to connect through.
struct Relay {
    let url: String
    let username: String?
    let credential: String?
    /// Whether to use only the relay, never the direct path.
    let only: Bool
}

/// What the demo measures in one session.
struct Metrics {
    /// The HTTP request that carries the offer and brings back the answer.
    var exchange: Duration?
    var connectedAfter: Duration?
    var firstFrameAfter: Duration?
    var frames = 0
    var decodeTotal = Duration.zero
    var touchesSent = 0
    var echoes: [Int] = []
    var firstFrameClock: ContinuousClock.Instant?
    /// The path media took last.
    var path: StreamSession.Path?
    var lastFrameClock: ContinuousClock.Instant?
    var longestGap = Duration.zero
    var restarts = 0

    mutating func record(decode: Duration) {
        let now = ContinuousClock.now
        if firstFrameClock == nil {
            firstFrameClock = now
        }
        if let last = lastFrameClock {
            longestGap = max(longestGap, now - last)
        }
        lastFrameClock = now
        frames += 1
        decodeTotal += decode
    }

    mutating func record(echo milliseconds: Int) {
        echoes.append(milliseconds)
    }

    var framesPerSecond: Double {
        guard let first = firstFrameClock, let last = lastFrameClock, frames > 1 else { return 0 }
        let seconds = Double((last - first).components.attoseconds) / 1e18 + Double((last - first).components.seconds)
        return seconds > 0 ? Double(frames - 1) / seconds : 0
    }

    var averageDecodeMilliseconds: Double {
        frames > 0 ? milliseconds(decodeTotal) / Double(frames) : 0
    }

    func echoPercentile(_ fraction: Double) -> Int? {
        guard !echoes.isEmpty else { return nil }
        let sorted = echoes.sorted()
        return sorted[min(sorted.count - 1, Int(Double(sorted.count) * fraction))]
    }

    /// One line of JSON for logs and scripts.
    var json: String {
        func ms(_ duration: Duration?) -> String {
            duration.map { String(format: "%.1f", milliseconds($0)) } ?? "null"
        }
        return """
        {"exchangeMs":\(ms(exchange)),"connectedMs":\(ms(connectedAfter)),"firstFrameMs":\(ms(firstFrameAfter)),\
        "frames":\(frames),"fps":\(String(format: "%.1f", framesPerSecond)),\
        "decodeMs":\(String(format: "%.2f", averageDecodeMilliseconds)),"touches":\(touchesSent),\
        "echoes":\(echoes.count),"echoP50Ms":\(echoPercentile(0.5).map(String.init) ?? "null"),\
        "echoP95Ms":\(echoPercentile(0.95).map(String.init) ?? "null"),\
        "path":\(path.map { "\"\($0)\"" } ?? "null"),"restarts":\(restarts),\
        "longestGapMs":\(ms(frames > 1 ? longestGap : nil))}
        """
    }
}

func milliseconds(_ duration: Duration) -> Double {
    Double(duration.components.seconds) * 1000 + Double(duration.components.attoseconds) / 1e15
}

/// Forwards the session's callbacks: video to the decoder, the rest to the model on the main
/// actor, tagged with the attempt they belong to.
private final class Receiver: StreamSessionDelegate, @unchecked Sendable {
    private weak var model: StreamModel?
    private let decoder: VideoDecoder
    private let attempt: Int

    @MainActor
    init(model: StreamModel, session: StreamSession, attempt: Int) {
        self.model = model
        self.attempt = attempt
        decoder = VideoDecoder(
            output: { [weak model] frame in
                Task { @MainActor in model?.show(frame, attempt: attempt) }
            },
            keyframeNeeded: { [weak session] in
                try? session?.requestKeyframe()
            },
        )
    }

    func session(_: StreamSession, didChange state: StreamSession.State) {
        Task { @MainActor [weak model, attempt] in model?.changed(state, attempt: attempt) }
    }

    func session(_: StreamSession, didChange path: StreamSession.Path) {
        Task { @MainActor [weak model, attempt] in model?.changed(path, attempt: attempt) }
    }

    func session(_: StreamSession, didReceive accessUnit: AccessUnit) {
        decoder.decode(accessUnit)
    }

    func session(_: StreamSession, didOpen channel: StreamSession.Channel) {
        Task { @MainActor [weak model, attempt] in model?.opened(channel, attempt: attempt) }
    }

    func session(_: StreamSession, didClose _: StreamSession.Channel) {}

    func session(_: StreamSession, didReceive data: Data, on channel: StreamSession.Channel, binary: Bool) {
        Task { @MainActor [weak model, attempt] in
            model?.received(data, on: channel, binary: binary, attempt: attempt)
        }
    }
}

extension Data {
    mutating func appendBigEndian(_ value: some FixedWidthInteger) {
        var big = value.bigEndian
        Swift.withUnsafeBytes(of: &big) { append(contentsOf: $0) }
    }

    func readBigEndianUInt32(at offset: Int) -> UInt32 {
        self[startIndex + offset ..< startIndex + offset + 4].reduce(0) { $0 << 8 | UInt32($1) }
    }
}
