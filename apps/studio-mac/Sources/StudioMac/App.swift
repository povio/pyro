import AppKit
import SwiftUI

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        // Run from a terminal, without a bundle: still a regular app with a window and a menu.
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@main
struct StudioApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate
    @StateObject private var model = StudioModel(arguments: CommandLine.arguments)

    var body: some Scene {
        WindowGroup("Pyro Studio: engine spike") {
            HStack(spacing: 0) {
                CanvasView(model: model)
                Divider()
                Panel(model: model).frame(width: 300)
            }
            .frame(minWidth: 1100, minHeight: 700)
        }
    }
}
