// swift-tools-version: 6.2
import PackageDescription

// Swift bridge to the shared Rust core (ADR 0006 decision 3, MRK-20).
// Run build-core-xcframework.sh first: it creates the binary target below.
let package = Package(
    name: "MarkrightCoreBridge",
    platforms: [.macOS(.v14), .iOS(.v26)],
    products: [
        .library(name: "MarkrightCore", targets: ["MarkrightCore"]),
        .library(name: "MarkrightLivePreview", targets: ["MarkrightLivePreview"])
    ],
    targets: [
        .binaryTarget(name: "MarkrightCoreFFI", path: "build/MarkrightCoreFFI.xcframework"),
        .target(name: "MarkrightCore", dependencies: ["MarkrightCoreFFI"]),
        .target(name: "MarkrightLivePreview", dependencies: ["MarkrightCore"]),
        .testTarget(name: "MarkrightCoreTests", dependencies: ["MarkrightCore"]),
        .testTarget(name: "MarkrightLivePreviewTests", dependencies: ["MarkrightLivePreview"])
    ],
    swiftLanguageModes: [.v6]
)
