import AppKit
import SwiftUI

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        // Run from a terminal, without a bundle: still a regular app with a window and a menu.
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
    /// The fork server ends with the app (it also watches the app's pid, so a crash leaves nothing behind).
    func applicationWillTerminate(_ notification: Notification) { AppShutdown.run() }
}

/// What the command line asks for. `StudioMac <url>` and `--selftest` are the phase-1 spike (one canvas on one
/// URL); `--shelltest <repo>` drives the shell without clicks; no arguments is the app.
struct Launch {
    var spike = false
    var shelltest: String?
    var assistanttest: String?
    var boardstest: String?
    var backendtest: String?
    var tourtest: String?
    var localbuildtest: String?
    var threadstest: String?
    var dataDir: String?
    var screenshot: String?

    init(_ args: [String]) {
        var positional = false
        var i = 1
        while i < args.count {
            let a = args[i]
            switch a {
            case "--selftest", "--inspecttest", "--edittest": spike = true
            case "--writetest", "--statestest", "--structuretest", "--flowstest", "--inputtest", "--e2etest", "--demotest": spike = true; i += 1
            case "--assistanttest": assistanttest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--boardstest": boardstest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--backendtest": backendtest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--localbuildtest": localbuildtest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--threadstest": threadstest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--tourtest": tourtest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--shelltest": shelltest = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--data-dir": dataDir = i + 1 < args.count ? args[i + 1] : nil; i += 1
            case "--screenshot": screenshot = i + 1 < args.count ? args[i + 1] : nil; i += 1
            default: if !a.hasPrefix("-") { positional = true }
            }
            i += 1
        }
        if positional { spike = true }
    }
}

@main
struct StudioApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate
    private let launch = Launch(CommandLine.arguments)

    var body: some Scene {
        WindowGroup(launch.spike ? "Pyro Studio: engine spike" : "Pyro Studio") {
            if launch.spike { SpikeRoot() } else { ShellHost(launch: launch) }
        }
        // No title bar row of its own: the top bar sits beside the traffic lights (the window drags by it).
        .windowStyle(.hiddenTitleBar)
        .commands { StructureCommands() }
    }
}

/// The phase-1 window, as it was.
struct SpikeRoot: View {
    @StateObject private var model = StudioModel(arguments: CommandLine.arguments)
    var body: some View {
        DesignWorkbench(studio: model).frame(minWidth: 1300, minHeight: 760).ignoresSafeArea(.container, edges: .top)
    }
}

struct ShellHost: View {
    let launch: Launch
    @StateObject private var model: AppModel

    init(launch: Launch) {
        self.launch = launch
        // The scripted modes never read the saved Boards sign-in: no Boards call can reach the real service from a test.
        if launch.shelltest != nil || launch.tourtest != nil || launch.localbuildtest != nil || launch.assistanttest != nil || launch.backendtest != nil { setenv("PYRO_STUDIO_NO_BOARDS", "1", 1) }
        if launch.localbuildtest != nil { _ = AssistantTest.prepareEnvironment() }
        // Agent threads exist in every mode; a scripted mode never reaches a real agent (threadstest has its own scenario).
        if launch.threadstest != nil { setenv("PYRO_STUDIO_NO_BOARDS", "1", 1); _ = AssistantTest.prepareEnvironment(); ThreadsTest.prepare() }
        else if launch.shelltest != nil || launch.tourtest != nil || launch.localbuildtest != nil || launch.assistanttest != nil || launch.backendtest != nil || launch.boardstest != nil { ThreadsTest.noRealAgents() }
        if launch.shelltest != nil { ShellTest.prepareGh() }
        if launch.assistanttest != nil { _ = AssistantTest.prepareEnvironment() }
        if let d = launch.boardstest { _ = AssistantTest.prepareEnvironment(); _ = BoardsTest.prepare(dir: d) }
        if let d = launch.backendtest { _ = BackendTest.prepare(dir: d) }
        let app = AppModel(dataDir: launch.dataDir ?? launch.boardstest.map { $0 + "/data" } ?? launch.backendtest.map { $0 + "/data" })
        _model = StateObject(wrappedValue: app)
        AppShutdown.hooks.append { MainActor.assumeIsolated { app.design?.states.shutdown() } }
    }

    var body: some View {
        ShellRoot(model: model)
            .task {
                if let repo = launch.assistanttest { await AssistantTest(model: model, repo: repo, screenshot: launch.screenshot).run() }
                if let d = launch.boardstest { await BoardsTest(model: model, dir: d, screenshot: launch.screenshot).run() }
                if let d = launch.backendtest { await BackendTest(model: model, dir: d, screenshot: launch.screenshot).run() }
                if let repo = launch.threadstest { await ThreadsTest(model: model, repo: repo, shots: launch.screenshot).run() }
                if let repo = launch.localbuildtest { await LocalBuildTest(model: model, repo: repo, shots: launch.screenshot).run() }
                if let repo = launch.tourtest { await TourTest(model: model, repo: repo, shots: launch.screenshot ?? shotPath("tour")).run() }
                if let repo = launch.shelltest { await ShellTest(model: model, repo: repo, screenshot: launch.screenshot).run() }
            }
    }
}

/// What runs when the app quits.
enum AppShutdown {
    nonisolated(unsafe) static var hooks: [() -> Void] = []
    static func run() { hooks.forEach { $0() } }
}
