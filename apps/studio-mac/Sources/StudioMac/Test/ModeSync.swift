import Foundation

extension AppModel {
    /// Test and Demo mode follow the current workspace: their models are made when it has a canvas, and made again
    /// when another workspace becomes current.
    func syncModes() {
        guard let w = current, let wpath = w.path, let design else { return }
        let base = (ProcessInfo.processInfo.environment["PYRO_STUDIO_DATA"] ?? NSHomeDirectory() + "/Library/Application Support/Pyro Studio") + "/modes/\(w.project)/\(w.id)"
        let url = design.url
        if testMode?.worktree != wpath {
            let e = E2eModel(worktree: wpath, dataDir: base + "/e2e")
            e.studio = design; e.app = self
            testMode = e
            demoMode?.closeStage()
            let d = DemoModel(worktree: wpath, dataDir: base + "/demos")
            d.app = self
            d.attach(studio: design)
            demoMode = d
        }
        testMode?.setDevURL(url)
        demoMode?.core.setAppUrl(url: url)
        syncPreview()
    }

    /// The PR preview target of Test mode: the preview environment Backend's Share made for this workspace's pull request.
    /// (The Boards card carries no preview link of its own: its `preview_url` is the dev server's.)
    func syncPreview() {
        guard let w = current, let t = testMode else { return }
        let url = backendModel.previews[w.id]?["url"].opt
        if t.previewURL != url { t.setPreviewURL(url) }
    }
}

/// Where a test mode writes its pictures: `$STUDIO_SHOTS` (run-tests.sh gives every run its own folder), else `/tmp`.
func shotPath(_ name: String) -> String {
    let dir = ProcessInfo.processInfo.environment["STUDIO_SHOTS"] ?? "/tmp"
    try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
    return dir + "/" + name
}

/// Offscreen picture of what a person would see: the open dialog (sheets do not render offscreen, so the dialog is drawn
/// on its own, centred), otherwise the whole window.
@MainActor
func renderShell(_ model: AppModel, to path: String, size: CGSize = CGSize(width: 1500, height: 860)) {
    if let d = model.dialog {
        renderOffscreen(DialogHost(model: model, dialog: d).foregroundStyle(T.ink).frame(maxWidth: .infinity, maxHeight: .infinity), size: CGSize(width: 760, height: 760), to: path)
    } else {
        renderOffscreen(ShellRoot(model: model), size: size, to: path)
    }
    print("screenshot: \(path)")
}
