import RorkStreamKit
import SwiftUI

/// The video, the numbers, and a connect button.
struct ContentView: View {
    @State private var model = StreamModel()
    @State private var address = "http://127.0.0.1:8189/offer"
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
                    Button(model.isRunning ? "Stop" : "Connect") {
                        if model.isRunning {
                            model.disconnect()
                        } else if let url = URL(string: address) {
                            Task { await model.connect(to: url, loopback: loopback) }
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
        \(status)  \(Int(model.videoSize.width))x\(Int(model.videoSize.height))
        first frame \(firstFrame)  \(String(format: "%.1f", metrics.framesPerSecond)) fps
        decode \(String(format: "%.2f", metrics.averageDecodeMilliseconds)) ms  echo p50 \(echo) (\(metrics.echoes.count)/\(metrics.touchesSent))
        """
    }

    private func runUnattended() async {
        let arguments = UserDefaults.standard
        guard let target = arguments.string(forKey: "autoconnect"), let url = URL(string: target) else { return }
        await model.connect(to: url, loopback: true)
        let reportAfter = arguments.double(forKey: "report-after")
        let deadline = ContinuousClock.now + .seconds(reportAfter > 0 ? reportAfter : 10)
        while ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(100))
            if arguments.bool(forKey: "autotouch"), model.videoSize != .zero {
                model.sendTouch(phase: 2, at: CGPoint(x: model.videoSize.width / 2, y: model.videoSize.height / 2))
            }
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

    override func touchesBegan(_ touches: Set<UITouch>, with _: UIEvent?) {
        send(touches, phase: 0)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with _: UIEvent?) {
        send(touches, phase: 2)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with _: UIEvent?) {
        send(touches, phase: 1)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with _: UIEvent?) {
        send(touches, phase: 1)
    }

    private func send(_ touches: Set<UITouch>, phase: UInt8) {
        guard let model, let touch = touches.first,
              let point = videoPoint(for: touch.location(in: self), videoSize: model.videoSize)
        else {
            return
        }
        model.sendTouch(phase: phase, at: point)
    }
}
