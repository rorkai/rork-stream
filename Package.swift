// swift-tools-version: 6.1

import Foundation
import PackageDescription

/// The release this manifest belongs to and the checksum of its prebuilt CRorkStream.xcframework.
/// Both are empty on branches. scripts/release.sh fills them in the commit it tags.
let release = (version: "0.5.1", checksum: "751391ed72ede9438fc6a6bd61ae70367d7bb0f6f5a94fe6f1be75f66f379a3c")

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
            path: "ios/RorkStream",
            resources: [.copy("PrivacyInfo.xcprivacy")],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AVFoundation"),
            ]
        ),
    ]
)
