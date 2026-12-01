// swift-tools-version: 6.1
// Run scripts/build-xcframework.sh first: the Rust library is built from source, not shipped.

import PackageDescription

let package = Package(
    name: "RorkStream",
    platforms: [.iOS(.v17)],
    products: [
        .library(name: "RorkStream", targets: ["RorkStream"]),
    ],
    targets: [
        .binaryTarget(name: "RorkStreamFFI", path: "build/RorkStreamFFI.xcframework"),
        .target(
            name: "RorkStream",
            dependencies: ["RorkStreamFFI"],
            path: "swift/Sources/RorkStream",
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AVFoundation"),
            ]
        ),
    ]
)
