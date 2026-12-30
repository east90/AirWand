// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "G9N9NBridge",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "g9n9n-bridge", targets: ["G9N9NBridge"])
    ],
    targets: [
        .executableTarget(
            name: "G9N9NBridge",
            linkerSettings: [
                .linkedFramework("CoreBluetooth"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("AppKit"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreAudio"),
                .linkedFramework("AudioToolbox"),
                .unsafeFlags([
                    "-Xlinker", "-sectcreate",
                    "-Xlinker", "__TEXT",
                    "-Xlinker", "__info_plist",
                    "-Xlinker", "config/Info.plist"
                ])
            ]
        )
    ]
)
