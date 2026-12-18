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


    nonisolated(unsafe) static var ghDir = ""
    /// Before the model exists (the core reads PATH once): a fake `gh` that records what it is asked, never the real service.
    static func prepareGh() {
        let bin = NSTemporaryDirectory() + "shelltest-gh-\(getpid())"
        try? FileManager.default.createDirectory(atPath: bin, withIntermediateDirectories: true)
        let gh = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.log\"\ncase \"$1 $2\" in\n  \"pr view\") if [ -f \"$0.state\" ]; then echo '{\"number\":7,\"url\":\"https://github.com/acme/app/pull/7\",\"title\":\"t\",\"state\":\"OPEN\",\"isDraft\":false,\"reviewDecision\":\"\",\"statusCheckRollup\":[]}'; else echo 'no pull requests found' >&2; exit 1; fi ;;\n  \"pr create\") echo OPEN > \"$0.state\"; printf '%s\\n' \"$@\" > \"$0.args\"; echo https://github.com/acme/app/pull/7 ;;\n  *) echo \"unexpected: $*\" >&2; exit 2 ;;\nesac\n"
        try? gh.write(toFile: bin + "/gh", atomically: true, encoding: .utf8)
        chmod(bin + "/gh", 0o755)
        setenv("PATH", bin + ":" + (ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"), 1)
        ghDir = bin
    }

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
            if let w2 = model.current, let shot = screenshot {
                renderOffscreen(DevPopover(model: model, ws: w2).padding(8), size: CGSize(width: 460, height: 400), to: shot + "/dev-popover.png")
            }
            return body.contains("Hello from the shell test") ? nil : "\(url) did not serve the file"
        }
        await step("design canvas loads the workspace's server") {
            guard await wait("canvas", seconds: 20, { model.design != nil }), let d = model.design else { return "no canvas model" }
            guard await wait("loaded", seconds: 30, { d.status == d.url }) else { return "canvas status: \(d.status)" }
            if let shot = screenshot {
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                model.drawerOpen = true
                try? await Task.sleep(nanoseconds: 800_000_000)
                renderShell(model, to: shot + "/design-with-drawer.png", size: CGSize(width: 1500, height: 860))
                model.drawerOpen = false
            }
            return d.url == model.current?.devServer.url ? nil : "canvas on \(d.url)"
        }
        await step("Share with before/after captures puts the text summary in the pull request; attaching images pushes the review branch to the local origin") {
            let bin = Self.ghDir
            guard let d = model.design, let w = model.ws(wid, in: pid), let frame = d.slots.last?.id, let engine = d.studio else { return "no canvas" }
            guard let hit = engine.hitTest(frame: frame, x: 20, y: 30) else { return "nothing at 20,30" }
            d.selection = hit; d.selectedPaths = [hit.path]; d.refreshSelection()
            d.editStyle("background-color", "rgb(200, 30, 30)", coalesce: false)
            guard await wait("an edit pending", seconds: 10, { model.pendingEdits > 0 }) else { return "no pending edit" }
            let off = await model.shareBody(w, text: "Why: test", includeCaptures: false, attachImages: false)
            guard off == "Why: test" else { return "captures off still changed the body: \(off)" }
            let body = await model.shareBody(w, text: "Why: test", includeCaptures: true, attachImages: false)
            guard body.hasPrefix("Why: test\n\n"), body.count > 40, !body.contains("raw.githubusercontent") else { return "text summary missing or has images: \(body)" }
            print("  review section: " + body.split(separator: "\n").prefix(3).joined(separator: " | "))
            // Attaching images pushes `pyro-studio-review` to the origin (a local bare repository here).
            let withImages = await model.shareBody(w, text: "", includeCaptures: true, attachImages: true)
            let remote = try await offMain { () -> String in
                let p = Process(); p.executableURL = URL(fileURLWithPath: "/usr/bin/git"); p.arguments = ["-C", w.path ?? "", "ls-remote", "--heads", "origin", "pyro-studio-review"]
                let pipe = Pipe(); p.standardOutput = pipe; try p.run(); p.waitUntilExit()
                return String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            }
            guard remote.contains("pyro-studio-review") else { return "the review branch was not pushed to origin (body: \(withImages.prefix(120)))" }
            // And the whole path: Share sends the summary as the pull request's description.
            if let now = model.ws(wid, in: pid), !now.changedFiles.isEmpty { _ = try await model.doSave(now, message: nil) }
            if let shot = screenshot { model.dialog = .share(w); try? await Task.sleep(nanoseconds: 500_000_000); renderShell(model, to: shot + "/share-sheet.png"); model.dialog = nil }
            let pr: PullRequest
            do { pr = try await model.doShare(w, title: "Shell share", body: body, draft: false) } catch { return "\(error); gh calls: " + ((try? String(contentsOfFile: bin + "/gh.log", encoding: .utf8)) ?? "none") }
            let args = (try? String(contentsOfFile: bin + "/gh.args", encoding: .utf8)) ?? ""
            model.design?.editClearAll()
            if pr.number != 7 { print("  gh calls: " + ((try? String(contentsOfFile: bin + "/gh.log", encoding: .utf8)) ?? "")) }
            return pr.number == 7 && args.contains("Why: test") && args.contains(String(body.split(separator: "\n").last ?? "")) ? nil : "gh got: \(args.prefix(300))"
        }
        await step("Start work sheet: the parent picker offers non-base workspaces and a variant is made of the chosen one") {
            await model.reload(pid)
            let choices = StartWorkDialog.parentChoices(model.list)
            guard choices.contains(where: { $0.id == wid }), !choices.contains(where: { $0.kind == .base }) else { return "choices \(choices.map(\.id))" }
            let v = try await model.doStart(StartWork(title: "Shell variant", ticket: nil, parent: wid, carryBaseEdits: false, startDevServer: false))
            await model.reload(pid)
            guard v.kind == .variant, v.parent == wid else { return "variant \(v.kind) parent \(v.parent ?? "none")" }
            guard StartWorkDialog.parentChoices(model.list).contains(where: { $0.id == v.id }) else { return "a variant is not offered as a parent" }
            if let shot = screenshot {
                renderOffscreen(Switcher(model: model, close: {}).padding(8), size: CGSize(width: 460, height: 420), to: shot + "/switcher-variant.png")
                model.dialog = .conflicts(v, [Conflict(path: "src/pricing.tsx", kind: .bothChanged, description: "Both main and this workspace changed src/pricing.tsx in the same place.", places: 2), Conflict(path: "public/logo.svg", kind: .deletedByThem, description: "main deleted public/logo.svg and this workspace changed it.", places: 0)], fromBase: true)
                renderShell(model, to: shot + "/conflict-two-files.png")
            }
            model.dialog = .startWork(carryBase: false)
            renderOffscreen(StartWorkDialog(model: model, carryBase: false, title: "Try a bolder hero", parent: wid), size: CGSize(width: 560, height: 560), to: "\(screenshot ?? NSTemporaryDirectory())/start-work-sheet.png")
            model.dialog = nil
            if let fresh = model.ws(v.id, in: pid) { try await model.doDiscard(fresh, confirm: true) }
            if let back = model.list.first(where: { $0.id == wid }) { await model.select(back) }
            return nil
        }
        await step("park refuses unsaved changes (Ask)") {
            try "<h1>edited again</h1>".write(toFile: wsPath + "/index.html", atomically: true, encoding: .utf8)
            await model.reload(pid)
            guard let w = model.current else { return "no workspace" }
            if let shot = screenshot { model.dialog = .unsavedPark(w, count: 1); try? await Task.sleep(nanoseconds: 400_000_000); renderShell(model, to: shot + "/unsaved-park.png"); model.dialog = nil }
            do { try await model.doPark(w, .ask); return "park went through with unsaved changes" }
            catch WorkspaceError.UnsavedChanges(_, let n) { return n >= 1 ? nil : "count \(n)" }
        }
        await step("park with Save") {
            guard let w = model.current else { return "no workspace" }
            try await model.doPark(w, .save)
            let now = model.ws(wid, in: pid)
            if let shot = screenshot { renderOffscreen(Switcher(model: model, close: {}).padding(8), size: CGSize(width: 460, height: 420), to: shot + "/switcher-parked.png") }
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
