import ProjectDescription

/// Settings every target shares. The library is built for Apple silicon simulators only.
let settings: SettingsDictionary = [
    "SWIFT_VERSION": "6.0",
    "MARKETING_VERSION": "0.1",
    "CURRENT_PROJECT_VERSION": "1",
    "EXCLUDED_ARCHS[sdk=iphonesimulator*]": "x86_64",
]

/// The Info.plist keys every app shares.
let appInfo: [String: Plist.Value] = [
    "UILaunchScreen": [:],
    "UISupportedInterfaceOrientations": ["UIInterfaceOrientationPortrait"],
]

func app(_ name: String, info: [String: Plist.Value] = [:], dependencies: [TargetDependency]) -> Target {
    .target(
        name: name,
        destinations: [.iPhone],
        product: .app,
        bundleId: "dev.rorkstream.\(name)",
        deploymentTargets: .iOS("17.0"),
        infoPlist: .extendingDefault(with: appInfo.merging(info) { $1 }),
        sources: ["\(name)/**"],
        dependencies: dependencies,
        settings: .settings(base: settings)
    )
}

let project = Project(
    name: "RorkStreamDemo",
    packages: [.package(path: "..")],
    targets: [
        app(
            "RorkStreamDemo",
            info: [
                "NSAppTransportSecurity": ["NSAllowsLocalNetworking": true],
                "NSLocalNetworkUsageDescription": "The demo connects to a stream server on your network.",
            ],
            dependencies: [.package(product: "RorkStream")]
        ),
        // The two size apps differ in what they call, so their executables measure what an app
        // that uses the whole package adds to a Release build.
        app("RorkStreamSizeLinked", dependencies: [.package(product: "RorkStream")]),
        app("RorkStreamSizeEmpty", dependencies: []),
        // Drives Settings while scripts/record-test-video.sh records the screen. It runs from the
        // demo app's test host and never touches the demo itself.
        .target(
            name: "RorkStreamSettingsTour",
            destinations: [.iPhone],
            product: .uiTests,
            bundleId: "dev.rorkstream.RorkStreamSettingsTour",
            deploymentTargets: .iOS("17.0"),
            infoPlist: .default,
            sources: ["RorkStreamSettingsTour/**"],
            dependencies: [.target(name: "RorkStreamDemo")],
            settings: .settings(base: settings)
        ),
    ]
)
