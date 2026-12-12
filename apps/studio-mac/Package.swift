// swift-tools-version:5.9
import Foundation
import PackageDescription

// The Rust core (crates/pyro-studio), built by ./build.sh into the workspace's target folder.
let here = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let lib = ProcessInfo.processInfo.environment["PYRO_STUDIO_LIB"]
    ?? here.appendingPathComponent("../../target/test-fast").standardized.path

// SwiftUI's @State is a macro. The command line tools do not carry its plugin; Xcode does, so point there when it is installed.
let swiftUIPlugins = "/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/usr/lib/swift/host/plugins"
let pluginFlags: [String] = FileManager.default.fileExists(atPath: swiftUIPlugins + "/libSwiftUIMacros.dylib") ? ["-plugin-path", swiftUIPlugins] : []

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
            swiftSettings: pluginFlags.isEmpty ? [] : [.unsafeFlags(pluginFlags)],
            linkerSettings: [.unsafeFlags(["-L", lib, "-lpyro_studio", "-Xlinker", "-rpath", "-Xlinker", lib, "-Xlinker", "-sectcreate", "-Xlinker", "__TEXT", "-Xlinker", "__info_plist", "-Xlinker", here.appendingPathComponent("Info.plist").path])]
        ),
    ]
)
