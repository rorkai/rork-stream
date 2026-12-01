import RorkStreamKit
import SwiftUI

/// A minimal app that reaches every part of the library, so the linker keeps all of it.
@main
struct SizeProbeApp: App {
    var body: some Scene {
        WindowGroup {
            Text(Self.probe())
        }
    }

    private static func probe() -> String {
        let session = StreamSession(interfaces: .loopback)
        try? session.addVideo()
        try? session.addAudio()
        let channel = try? session.addChannel(label: "input", ordered: false, maxRetransmits: 0)
        let offer = (try? session.createOffer()) ?? ""
        try? session.applyAnswer(offer)
        try? session.start(delegate: Probe())
        if let channel {
            try? session.send(Data(), on: channel)
        }
        try? session.requestKeyframe()
        session.stop()
        let decoder = H264Decoder { _ in }
        decoder.decode(AccessUnit(annexB: Data(), rtpTime: 0, isKeyframe: true))
        _ = StreamVideoView(frame: .zero)
        return "probe"
    }
}

private final class Probe: StreamSessionDelegate, @unchecked Sendable {
    func session(_: StreamSession, didChange _: StreamSession.State) {}
    func session(_: StreamSession, didReceive _: AccessUnit) {}
    func session(_: StreamSession, didOpen _: StreamSession.Channel) {}
    func session(_: StreamSession, didClose _: StreamSession.Channel) {}
    func session(_: StreamSession, didReceive _: Data, on _: StreamSession.Channel, binary _: Bool) {}
}
