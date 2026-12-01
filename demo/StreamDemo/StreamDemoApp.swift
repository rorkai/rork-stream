import SwiftUI

/// Shows a stream from a test sender.
///
/// Launch arguments for unattended runs: `-autoconnect <offer URL>` connects at launch,
/// `-autotouch` sends a touch every 100 ms once connected, and `-report-after <seconds>`
/// prints the metrics as a `METRICS {...}` line after that long.
@main
struct StreamDemoApp: App {
    var body: some Scene {
        WindowGroup {
            ContentView()
        }
    }
}
