// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "tpdvm",
    platforms: [.macOS(.v14)],
    dependencies: [
        .package(url: "https://github.com/apple/swift-argument-parser", from: "1.5.0"),
    ],
    targets: [
        .target(name: "TPDWire"),
        .executableTarget(
            name: "tpdvm",
            dependencies: [
                "TPDWire",
                .product(name: "ArgumentParser", package: "swift-argument-parser"),
            ]
        ),
        .executableTarget(name: "tpd-guestd", dependencies: ["TPDWire"]),
        .testTarget(name: "TPDWireTests", dependencies: ["TPDWire"]),
        .target(name: "IOMFB"),
        .executableTarget(name: "probe-iomfb", dependencies: ["IOMFB"]),
        .executableTarget(name: "probe-metal", dependencies: ["IOMFB"]),
    ],
    swiftLanguageModes: [.v5]
)
