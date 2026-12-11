import AppKit
import Foundation

/// `--shelltest <repo>`: the shell's whole round through `AppModel`, without clicks. The repo has an `origin`.
@MainActor
struct ShellTest {
    let model: AppModel
    let repo: String
    let screenshot: String?
    private var failed = 0

    init(model: AppModel, repo: String, screenshot: String?) { self.model = model; self.repo = repo; self.screenshot = screenshot }

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        print("shelltest: starting on \(repo)")
        var failures = 0
        func step(_ name: String, _ body: () async throws -> String?) async {
            do {
                if let problem = try await body() { failures += 1; print("FAIL \(name): \(problem)") } else { print("PASS \(name)") }
            } catch { failures += 1; print("FAIL \(name): \(words(error))") }
        }
        func wait(_ what: String, seconds: Double = 60, _ cond: () -> Bool) async -> Bool {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if cond() { return true }; try? await Task.sleep(nanoseconds: 200_000_000) }
            return false
        }
        var pid = ""
        var wid = ""
        var wsPath = ""

        await step("open project") {
            let p = try await model.doOpenProject(folder: repo)
            pid = p.id
            _ = try await offMain { [core = model.core] in try core.setDevCommand(id: p.id, command: "python3 -m http.server {port} --bind 127.0.0.1") }
            model.reloadProjects()
            await model.open(project: p.id)
            guard model.projectId == pid, model.current?.kind == .base else { return "no base workspace after open (current: \(String(describing: model.current?.id)))" }
            return model.project?.github == nil && model.project?.baseBranch.isEmpty == true ? "no base branch" : nil
        }
        await step("start work") {
            let w = try await model.doStart(StartWork(title: "Shell test", ticket: "SHELL-1", parent: nil, carryBaseEdits: false, startDevServer: false))
            wid = w.id
            wsPath = w.path ?? ""
            guard model.current?.id == wid else { return "new workspace is not current" }
            return w.branch.hasPrefix("studio/") ? nil : "branch \(w.branch)"
        }
        await step("edit a file shows as unsaved") {
            try "<!doctype html><title>Shell test</title><h1 style=\"font-family:sans-serif\">Hello from the shell test</h1><button>Go</button>".write(toFile: wsPath + "/index.html", atomically: true, encoding: .utf8)
            await model.reload(pid)
            return model.current?.changedFiles.contains { $0.path == "index.html" } == true ? nil : "changed files: \(model.current?.changedFiles.map(\.path) ?? [])"
        }
        await step("save commits and pushes") {
            guard let w = model.current else { return "no workspace" }
            let r = try await model.doSave(w, message: nil)
            let now = model.current
            if r.push != .pushed { return "push: \(r.push) \(r.pushMessage ?? "")" }
            return now?.changedFiles.isEmpty == true && now?.published == true ? nil : "unsaved \(now?.changedFiles.count ?? -1), published \(String(describing: now?.published))"
        }
        await step("start dev server, wait Running") {
            guard let w = model.current else { return "no workspace" }
            _ = try await model.doDev(w, .start)
            let ok = await wait("running") { model.current?.devServer.status == .running }
            guard ok, let url = model.current?.devServer.url else { return "status \(String(describing: model.current?.devServer.status)) \(model.current?.devServer.message ?? "")" }
            let body = try await offMain { try String(contentsOf: URL(string: url)!, encoding: .utf8) }
            return body.contains("Hello from the shell test") ? nil : "\(url) did not serve the file"
        }
        await step("design canvas loads the workspace's server") {
            guard await wait("canvas", seconds: 20, { model.design != nil }), let d = model.design else { return "no canvas model" }
            guard await wait("loaded", seconds: 30, { d.status == d.url }) else { return "canvas status: \(d.status)" }
            if let shot = screenshot {
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                NSApp.windows.first?.makeKeyAndOrderFront(nil)
                model.drawerOpen = true
                try? await Task.sleep(nanoseconds: 800_000_000)
                if let n = NSApp.windows.first(where: { $0.isVisible })?.windowNumber { _ = shell("/usr/sbin/screencapture", ["-x", "-o", "-l", String(n), shot]) }
                print("screenshot: \(shot)")
                model.drawerOpen = false
            }
            return d.url == model.current?.devServer.url ? nil : "canvas on \(d.url)"
        }
        await step("park refuses unsaved changes (Ask)") {
            try "<h1>edited again</h1>".write(toFile: wsPath + "/index.html", atomically: true, encoding: .utf8)
            await model.reload(pid)
            guard let w = model.current else { return "no workspace" }
            do { try await model.doPark(w, .ask); return "park went through with unsaved changes" }
            catch WorkspaceError.UnsavedChanges(_, let n) { return n >= 1 ? nil : "count \(n)" }
        }
        await step("park with Save") {
            guard let w = model.current else { return "no workspace" }
            try await model.doPark(w, .save)
            let now = model.ws(wid, in: pid)
            return now?.status == .parked && now?.devServer.status == .stopped ? nil : "status \(String(describing: now?.status)), server \(String(describing: now?.devServer.status))"
        }
        await step("resume") {
            guard let w = model.ws(wid, in: pid) else { return "gone" }
            try await model.doResume(w, devServer: true)
            let ok = await wait("running again") { model.ws(wid, in: pid)?.devServer.status == .running }
            let now = model.ws(wid, in: pid)
            guard now?.status == .active else { return "status \(String(describing: now?.status))" }
            let text = try String(contentsOfFile: (now?.path ?? "") + "/index.html", encoding: .utf8)
            if !text.contains("edited again") { return "the saved edit is gone after resume" }
            return ok ? nil : "dev server \(String(describing: now?.devServer.status)) \(now?.devServer.message ?? "")"
        }
        await step("discard needs confirmation only when work would be lost") {
            guard let w = model.ws(wid, in: pid) else { return "gone" }
            try "<h1>never saved</h1>".write(toFile: (w.path ?? "") + "/new.txt", atomically: true, encoding: .utf8)
            await model.reload(pid)
            do { try await model.doDiscard(w, confirm: false); return "discard went through with an unsaved file" } catch WorkspaceError.ConfirmationNeeded {}
            try await model.doDiscard(w, confirm: true)
            let gone = model.ws(wid, in: pid) == nil
            return gone && !FileManager.default.fileExists(atPath: w.path ?? "") ? nil : "workspace still there"
        }
        print(failures == 0 ? "shelltest: PASS" : "shelltest: FAIL (\(failures))")
        model.shutdown()
        exit(failures == 0 ? 0 : 1)
    }

    private func shell(_ tool: String, _ args: [String]) -> Int32 {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        try? p.run()
        p.waitUntilExit()
        return p.terminationStatus
    }
}
