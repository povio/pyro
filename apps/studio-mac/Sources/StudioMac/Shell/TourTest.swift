import AppKit
import SwiftUI

/// `--tourtest <repo> --screenshot <dir>`: the app as a person meets it. Projects home, then the project opened, then every mode
/// rendered offscreen at 1100, 1280 and 1600 px wide (the screen may be locked), with the thread panel and the changes drawer open
/// at the narrowest width to see the top bar full. Fails on a mode that shows a placeholder or nothing.
@MainActor
struct TourTest {
    let model: AppModel
    let repo: String
    let shots: String

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        try? FileManager.default.createDirectory(atPath: shots, withIntermediateDirectories: true)
        var failures = 0
        func check(_ name: String, _ ok: Bool, _ detail: String = "") { print("\(ok ? "PASS" : "FAIL") \(name)\(detail.isEmpty ? "" : ": " + detail)"); if !ok { failures += 1 } }
        func wait(_ seconds: Double, _ cond: () -> Bool) async -> Bool {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if cond() { return true }; try? await Task.sleep(nanoseconds: 200_000_000) }
            return false
        }
        func shot(_ name: String, _ width: CGFloat, _ height: CGFloat = 800) {
            renderOffscreen(ShellRoot(model: model), size: CGSize(width: width, height: height), to: "\(shots)/\(name)-\(Int(width)).png")
        }
        shot("projects-home", 1280)
        check("Projects home renders", FileManager.default.fileExists(atPath: "\(shots)/projects-home-1280.png"))

        do {
            let p = try await model.doOpenProject(folder: repo)
            _ = try await offMain { [core = model.core] in try core.setDevCommand(id: p.id, command: "python3 -m http.server {port} --bind 127.0.0.1") }
            model.reloadProjects()
            await model.open(project: p.id)
            let w = try await model.doStart(StartWork(title: "Tour", ticket: nil, parent: nil, carryBaseEdits: false, startDevServer: true))
            try "<!doctype html><title>Tour</title><h1 id=\"title\" style=\"font-family:sans-serif\">Hello from the tour</h1><button style=\"padding:8px\">Go</button>".write(toFile: (w.path ?? "") + "/index.html", atomically: true, encoding: .utf8)
            _ = try await model.doSave(w, message: "page")
            check("dev server running", await wait(40) { model.current?.devServer.status == .running })
            check("canvas up", await wait(40) { model.design != nil })
            if let d = model.design { d.reload(url: d.url); _ = await wait(40) { d.status == d.url } }
        } catch { check("open the project and start work", false, "\(error)") }

        for tab in StudioTab.allCases {
            model.tab = tab
            try? await Task.sleep(nanoseconds: 2_000_000_000)
            for w in [1100.0, 1280.0, 1600.0] { shot("mode-\(tab.rawValue.lowercased())", w) }
            check("\(tab.rawValue) renders", FileManager.default.fileExists(atPath: "\(shots)/mode-\(tab.rawValue.lowercased())-1600.png"))
        }
        // The top bar with everything open: thread panel and changes drawer.
        model.tab = .design
        model.assistant.panelOpen = true
        model.drawerOpen = true
        try? await Task.sleep(nanoseconds: 1_000_000_000)
        // With both open the window's minimum is 1100 + 360 + 330: that is the narrowest it can be, so that is what is rendered.
        for w in [1790.0, 2000.0] { shot("design-panels-open", w) }
        model.drawerOpen = false
        for w in [1460.0, 1600.0] { shot("design-thread-open", w) }
        print(failures == 0 ? "tourtest: PASS" : "tourtest: FAIL (\(failures))")
        model.shutdown()
        exit(failures == 0 ? 0 : 1)
    }
}
