// swift-tools-version: 6.1

import Foundation
import PackageDescription

/// The release this manifest belongs to and the checksum of its prebuilt CRorkStream.xcframework.
/// Both are empty on branches. scripts/release.sh fills them in the commit it tags.
let release = (version: "0.4.0", checksum: "9ec72f701b6de36cf1ef5375b0a781be216afecb6771f49c3e75e742fe891d10")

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
