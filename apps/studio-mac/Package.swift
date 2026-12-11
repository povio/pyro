// swift-tools-version:5.9
import Foundation
import PackageDescription

// The Rust core (crates/pyro-studio), built by ./build.sh into the workspace's target folder.
let here = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let lib = ProcessInfo.processInfo.environment["PYRO_STUDIO_LIB"]
    ?? here.appendingPathComponent("../../target/test-fast").standardized.path

let package = Package(
    name: "StudioMac",
    platforms: [.macOS(.v14)],
    targets: [
        // The C header UniFFI generates for the core.
        .target(name: "pyro_studioFFI", path: "Sources/pyro_studioFFI"),
        .executableTarget(
            name: "StudioMac",
            dependencies: ["pyro_studioFFI"],
            path: "Sources/StudioMac",
            linkerSettings: [.unsafeFlags(["-L", lib, "-lpyro_studio", "-Xlinker", "-rpath", "-Xlinker", lib])]
        ),
    ]
)
