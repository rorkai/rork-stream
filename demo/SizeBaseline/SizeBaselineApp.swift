import SwiftUI

/// The same app as SizeProbe without the library, as the baseline for its size.
@main
struct SizeBaselineApp: App {
    var body: some Scene {
        WindowGroup {
            Text("baseline")
        }
    }
}
