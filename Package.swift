// swift-tools-version: 6.1

import Foundation
import PackageDescription

/// The release this manifest belongs to and the checksum of its prebuilt CRorkStream.xcframework.
/// Both are empty on branches. scripts/release.sh fills them in the commit it tags.
let release = (version: "0.2.1", checksum: "24a1bd7b69a6f4ca557c4cce4a9d791b3710b03c91b83ebdfeefe97fe0e2a415")

/// The xcframework that scripts/build-xcframework.sh writes in a checkout.
let localFFI = "build/CRorkStream.xcframework"

/// A checkout that built the library links it. A release resolved by URL downloads the asset
/// that scripts/release.sh uploaded for it.
let ffi: Target =
    if release.version.isEmpty || FileManager.default.fileExists(atPath: "\(Context.packageDirectory)/\(localFFI)") {
        .binaryTarget(name: "CRorkStream", path: localFFI)
    } else {
        .binaryTarget(
            name: "CRorkStream",
            url: "https://github.com/rorkai/rork-stream/releases/download/\(release.version)/CRorkStream.xcframework.zip",
            checksum: release.checksum
        )
    }

let package = Package(
    name: "RorkStream",
    platforms: [.iOS(.v17)],
    products: [
        .library(name: "RorkStream", targets: ["RorkStream"]),
    ],
    targets: [
        ffi,
        .target(
            name: "RorkStream",
            dependencies: ["CRorkStream"],
            path: "swift/Sources/RorkStream",
            resources: [.copy("PrivacyInfo.xcprivacy")],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AVFoundation"),
            ]
        ),
    ]
)
