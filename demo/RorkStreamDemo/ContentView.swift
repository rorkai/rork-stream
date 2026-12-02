import RorkStream
import SwiftUI

/// The video, the numbers, and a connect button.
struct ContentView: View {
    @State private var model = StreamModel()
    @State private var address = "http://127.0.0.1:8080/offer"
    @State private var loopback = true

    var body: some View {
        ZStack(alignment: .bottom) {
            VideoView(model: model)
                .ignoresSafeArea()
            VStack(alignment: .leading, spacing: 8) {
                Text(summary)
                    .font(.caption.monospaced())
                    .foregroundStyle(.white)
                    .padding(8)
                    .background(.black.opacity(0.6), in: .rect(cornerRadius: 8))
                HStack {
                    TextField("Offer URL", text: $address)
                        .textFieldStyle(.roundedBorder)
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                    Toggle("Loopback", isOn: $loopback)
                        .labelsHidden()
                    Button(model.isActive ? "Stop" : "Connect") {
                        if model.isActive {
                            model.disconnect()
                        } else if let url = URL(string: address) {
                            let tapped = ContinuousClock.now
                            Task { await model.connect(to: url, loopback: loopback, tapped: tapped) }
                        }
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
            .padding()
        }
        .task { await runUnattended() }
    }

    private var summary: String {
        let metrics = model.metrics
        let status = switch model.status {
        case .idle: "idle"
        case .connecting: "connecting"
        case let .state(state): "\(state)"
        case let .failed(message): "failed: \(message)"
        }
        let firstFrame = metrics.firstFrameAfter.map { String(format: "%.0f ms", milliseconds($0)) } ?? "-"
        let echo = metrics.echoPercentile(0.5).map { "\($0) ms" } ?? "-"
        return """
        \(status)  \(Int(model.videoSize.width))x\(Int(model.videoSize.height))  \(metrics.path.map { "\($0)" } ?? "")
        first frame \(firstFrame)  \(String(format: "%.1f", metrics.framesPerSecond)) fps
        decode \(String(format: "%.2f", metrics.averageDecodeMilliseconds)) ms  echo p50 \(echo) (\(metrics.echoes.count)/\(metrics.touchesSent))
        """
    }

    private func runUnattended() async {
        let arguments = UserDefaults.standard
        guard let target = arguments.string(forKey: "connect"), let url = URL(string: target) else { return }
        // The loopback interface only reaches a server on this machine, or on the Mac that runs
        // the simulator.
        let local = ["127.0.0.1", "localhost"].contains(url.host() ?? "")
        let relay = arguments.string(forKey: "turn").map {
            Relay(
                url: $0,
                username: arguments.string(forKey: "turn-username"),
                credential: arguments.string(forKey: "turn-credential"),
                only: arguments.bool(forKey: "relay-only"),
            )
        }
        await model.connect(to: url, loopback: local && relay == nil, relay: relay)
        let reportAfter = arguments.double(forKey: "report-after")
        let deadline = ContinuousClock.now + .seconds(reportAfter > 0 ? reportAfter : 10)
        let lastTouch = deadline - .milliseconds(500)
        do {
            while ContinuousClock.now < lastTouch {
                try await Task.sleep(for: .milliseconds(100))
                if arguments.bool(forKey: "touches"), model.videoSize != .zero {
                    model.sendTouch(phase: 2, at: CGPoint(x: model.videoSize.width / 2, y: model.videoSize.height / 2))
                }
            }
            try await Task.sleep(until: deadline)
        } catch {
            return
        }
        print("METRICS \(model.metrics.json)")
        fflush(stdout)
    }
}

/// The stream's video view, which also turns touches into messages in video pixels.
private struct VideoView: UIViewRepresentable {
    let model: StreamModel

    func makeUIView(context _: Context) -> TouchVideoView {
        let view = TouchVideoView(frame: .zero)
        view.model = model
        model.videoView = view
        return view
    }

    func updateUIView(_: TouchVideoView, context _: Context) {}
}

private final class TouchVideoView: StreamVideoView {
    weak var model: StreamModel?

    // A touch that starts on the picture is followed to its end, and its later points stay on
    // the last position inside the picture, so the server always gets a down and an up.
    private var tracking: UITouch?
    private var lastPoint = CGPoint.zero

    override func touchesBegan(_ touches: Set<UITouch>, with _: UIEvent?) {
        guard tracking == nil, let model, let touch = touches.first,
              let point = videoPoint(for: touch.location(in: self), videoSize: model.videoSize)
        else {
            return
        }
        tracking = touch
        lastPoint = point
        model.sendTouch(phase: 0, at: point)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with _: UIEvent?) {
        follow(touches, phase: 2)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with _: UIEvent?) {
        follow(touches, phase: 1)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with _: UIEvent?) {
        follow(touches, phase: 1)
    }

    private func follow(_ touches: Set<UITouch>, phase: UInt8) {
        guard let model, let tracking, touches.contains(tracking) else { return }
        if let point = videoPoint(for: tracking.location(in: self), videoSize: model.videoSize) {
            lastPoint = point
        }
        model.sendTouch(phase: phase, at: lastPoint)
        if phase == 1 {
            self.tracking = nil
        }
    }
}
