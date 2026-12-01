import SwiftUI

/// The same app as RorkStreamSizeLinked without the library, to measure what the library adds.
@main
struct RorkStreamSizeEmptyApp: App {
    var body: some Scene {
        WindowGroup {
            Text("empty")
        }
    }
}
