// swift-tools-version: 6.1

import Foundation
import PackageDescription

/// The release this manifest belongs to and the checksum of its prebuilt RorkStreamFFI.xcframework.
/// Both are empty on branches. scripts/release.sh fills them in the commit it tags.
let release = (version: "0.2.0", checksum: "a290ff814c2f0580cad91d4c1a916834f5e57b55e0561c188edd1f061af1c186")

/// The xcframework that scripts/build-xcframework.sh writes in a checkout.
let localFFI = "build/RorkStreamFFI.xcframework"

/// A checkout that built the library links it. A release resolved by URL downloads the asset
/// that scripts/release.sh uploaded for it.
let ffi: Target =
    if release.version.isEmpty || FileManager.default.fileExists(atPath: "\(Context.packageDirectory)/\(localFFI)") {
        .binaryTarget(name: "RorkStreamFFI", path: localFFI)
    } else {
        .binaryTarget(
            name: "RorkStreamFFI",
            url: "https://github.com/rorkai/rork-stream/releases/download/\(release.version)/RorkStreamFFI.xcframework.zip",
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
            dependencies: ["RorkStreamFFI"],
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
