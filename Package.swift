// swift-tools-version: 6.0
// Run scripts/build-xcframework.sh first: the Rust library is built from source, not shipped.

import PackageDescription

let package = Package(
    name: "RorkStreamKit",
    platforms: [.iOS(.v17)],
    products: [
        .library(name: "RorkStreamKit", targets: ["RorkStreamKit"]),
    ],
    targets: [
        .binaryTarget(name: "RorkStreamFFI", path: "build/RorkStreamFFI.xcframework"),
        .target(
            name: "RorkStreamKit",
            dependencies: ["RorkStreamFFI"],
            path: "swift/Sources/RorkStreamKit",
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AVFoundation"),
            ]
        ),
    ]
)
