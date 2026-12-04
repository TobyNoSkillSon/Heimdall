// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "workscreen",
    platforms: [.macOS(.v14)],
    targets: [
        .target(name: "CPrivate", path: "Sources/CPrivate",
                linkerSettings: [.unsafeFlags(["-F/System/Library/PrivateFrameworks", "-framework", "SkyLight"])]),
        .target(name: "VScreenCore", path: "Sources/VScreenCore"),
        .target(name: "VScreenMac", dependencies: ["VScreenCore", "CPrivate"], path: "Sources/VScreenMac"),
        .executableTarget(name: "heimdall-workscreen", dependencies: ["VScreenMac", "VScreenCore"], path: "Sources/heimdall-workscreen"),
        .executableTarget(name: "heimdall-workscreen-displays", dependencies: ["VScreenMac", "VScreenCore"], path: "Sources/heimdall-workscreen-displays"),
        // The watcher links nothing that talks to the window server.
        .executableTarget(name: "heimdall-workscreen-watch", path: "Sources/heimdall-workscreen-watch"),
        .testTarget(name: "VScreenCoreTests", dependencies: ["VScreenCore"], path: "Tests/VScreenCoreTests"),
    ]
)
