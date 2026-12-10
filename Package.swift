// swift-tools-version: 6.1

import Foundation
import PackageDescription

/// The release this manifest belongs to and the checksum of its prebuilt CRorkStream.xcframework.
/// Both are empty on branches. scripts/release.sh fills them in the commit it tags.
let release = (version: "0.5.0", checksum: "0e5d6b2b6abbe35a4c5a06f3d5d1084b7a0582e0bfe1efea1627a51ca809d8d8")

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
            resources: [.copy("PrivacyInfo.xcprivacy")],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AVFoundation"),
            ]
        ),
    ]
)
