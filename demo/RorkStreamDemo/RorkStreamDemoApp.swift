import SwiftUI

/// Shows a stream from a stream server such as rork-stream-dev-server.
///
/// Launch arguments for unattended runs: `-connect <offer URL>` connects at launch,
/// `-touches YES` sends a touch every 100 ms once connected, and `-report-after <seconds>`
/// prints the metrics as a `METRICS {...}` line after that long.
@main
struct RorkStreamDemoApp: App {
    var body: some Scene {
        WindowGroup {
            ContentView()
        }
    }
}
