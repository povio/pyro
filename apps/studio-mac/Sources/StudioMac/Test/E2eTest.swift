import AppKit
import SwiftUI

/// Renders a SwiftUI view offscreen to a PNG (used when the screen is locked and a window capture would be black).
@MainActor
func renderOffscreen(_ view: some View, size: CGSize, to path: String, settle: Double = 0.4) {
    try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
    let host = NSHostingView(rootView: view.frame(width: size.width, height: size.height, alignment: .top).background(T.canvas).preferredColorScheme(.dark))
    host.frame = CGRect(origin: .zero, size: size)
    let win = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
    win.contentView = host
    host.layoutSubtreeIfNeeded()
    RunLoop.current.run(until: Date().addingTimeInterval(settle))
    host.layoutSubtreeIfNeeded()
    guard let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return }
    host.cacheDisplay(in: host.bounds, to: rep)
    if let png = rep.representation(using: .png, properties: [:]) { try? png.write(to: URL(fileURLWithPath: path)) }
}

/// The page `--e2etest` serves: the button says Add until `renamed` is set.
enum E2eTestServer {
    nonisolated(unsafe) static var renamed = false
    nonisolated(unsafe) static var labelOverride: String?
    static func page() -> String {
        let label = labelOverride ?? (renamed ? "Create" : "Add")
        return """
        <!doctype html><meta charset=utf-8><title>Pandas</title>
        <style>body{font:16px sans-serif;margin:16px;background:#fff;color:#111}li{padding:4px 8px;margin:2px;background:#cfc;list-style:none}button{padding:8px 16px;background:#ddd;border:0}dialog{padding:24px;background:#ffe}</style>
        <h1>Pandas</h1><ul id=list></ul>
        <p><button id=add>\(label)</button> <a href="/about">About</a></p>
        <dialog id=dlg><form id=f><label>Name <input id=name></label> <button type=submit>Save</button></form></dialog>
        <script>
        fetch('/api/items').then(r=>r.json()).then(items=>{document.getElementById('list').innerHTML=items.map(i=>'<li>'+i.name+'</li>').join('')});
        document.getElementById('add').addEventListener('click',()=>document.getElementById('dlg').showModal());
        document.getElementById('f').addEventListener('submit',(e)=>{e.preventDefault();const name=document.getElementById('name').value;
        fetch('/api/items',{method:'POST',body:name}).then(()=>{const li=document.createElement('li');li.textContent=name;document.getElementById('list').appendChild(li);document.getElementById('dlg').close();});});
        </script>
        """
    }
    static func start() -> String {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        var yes: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0
        _ = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) } }
        listen(fd, 64)
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        _ = withUnsafeMutablePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &len) } }
        let port = Int(UInt16(bigEndian: addr.sin_port))
        Thread.detachNewThread {
            while true {
                let c = accept(fd, nil, nil)
                if c < 0 { continue }
                Thread.detachNewThread {
                    var buf = [UInt8](repeating: 0, count: 4096)
                    let n = read(c, &buf, buf.count)
                    let req = String(decoding: buf[0..<max(0, n)], as: UTF8.self)
                    let parts = req.split(separator: " ")
                    let method = parts.first.map(String.init) ?? "GET", path = parts.dropFirst().first.map(String.init) ?? "/"
                    let isApi = path.hasPrefix("/api/items")
                    let body = isApi ? (method == "POST" ? "{}" : #"[{"name":"Panda"},{"name":"Red panda"}]"#) : (path.hasPrefix("/about") ? "<!doctype html><title>About</title><h1>About the pandas</h1><a href=\"/\">Home</a>" : page())
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: \(isApi ? "application/json" : "text/html; charset=utf-8")\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n"
                    let out = Array((head + body).utf8)
                    _ = out.withUnsafeBufferPointer { write(c, $0.baseAddress, $0.count) }
                    close(c)
                }
            }
        }
        return "http://127.0.0.1:\(port)/"
    }
}

func shell(_ dir: String, _ args: [String]) -> String {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/bin/git")
    p.arguments = ["-C", dir, "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false"] + args
    let out = Pipe()
    p.standardOutput = out; p.standardError = Pipe()
    try? p.run()
    let data = out.fileHandleForReading.readDataToEndOfFile()
    p.waitUntilExit()
    return String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
}

/// A stand-in `claude`: replies with the recorded answers by a word in the prompt. Never the real one.
func writeFakeClaude(in dir: String, answers: [(match: String, text: String)], fallback: String) -> String {
    try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
    func reply(_ text: String) -> String {
        let esc = String(decoding: (try? JSONSerialization.data(withJSONObject: [text], options: [])) ?? Data(), as: UTF8.self).dropFirst().dropLast()
        return "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"S1\",\"model\":\"fake\"}\n{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"text\",\"text\":\(esc)}]}}\n{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\",\"total_cost_usd\":0.001,\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\n"
    }
    var script = "#!/bin/sh\nprompt=\"$(cat)\"\necho \"PROMPT: $prompt\" >> \"\(dir)/calls.log\"\ncase \"$prompt\" in\n"
    for (i, a) in answers.enumerated() {
        try? reply(a.text).write(toFile: "\(dir)/reply\(i).jsonl", atomically: true, encoding: .utf8)
        script += "  *\"\(a.match)\"*) cat \"\(dir)/reply\(i).jsonl\" ;;\n"
    }
    try? reply(fallback).write(toFile: "\(dir)/replyfb.jsonl", atomically: true, encoding: .utf8)
    script += "  *) cat \"\(dir)/replyfb.jsonl\" ;;\nesac\n"
    let path = dir + "/claude"
    try? script.write(toFile: path, atomically: true, encoding: .utf8)
    chmod(path, 0o755)
    return path
}

/// `--e2etest <app-dir>`: plans in plain words on the fixture app through the model the UI uses.
final class E2eTestRun: StatesTestRun {
    var e: E2eModel!
    override init(model: StudioModel, dir: String) { super.init(model: model, dir: dir); prefix = "e2etest" }

    func sync<T: Sendable>(_ f: @escaping @MainActor () async -> T) -> T {
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var out: T?
        Task { @MainActor in out = await f(); sem.signal() }
        sem.wait()
        return out!
    }

    func ref(_ run: String, _ size: String) -> RecordingRef { RecordingRef(run: run, plan: "shop/add-a-panda", size: size) }

    override func run() {
        setvbuf(stdout, nil, _IOLBF, 0)
        guard waitUI(20, { c.core != nil }) else { step("States object for the worktree", false, "none"); exit(1) }
        let shots = ProcessInfo.processInfo.environment["E2E_SHOTS"] ?? (ProcessInfo.processInfo.environment["STUDIO_SHOTS"].map { $0 + "/e2etest" } ?? "/tmp/e2etest-shots")
        try? FileManager.default.createDirectory(atPath: shots, withIntermediateDirectories: true)
        // The fixture is a git repository on a feature branch.
        _ = shell(dir, ["init", "-q", "-b", "main"])
        _ = shell(dir, ["checkout", "-q", "-b", "feature/add-panda"])
        try? "<button id=add>Add</button>\n".write(toFile: dir + "/app.html", atomically: true, encoding: .utf8)
        _ = shell(dir, ["add", "app.html"]); _ = shell(dir, ["commit", "-q", "-m", "The app"])
        let head = shell(dir, ["rev-parse", "HEAD"])
        step("fixture repository on feature/add-panda", !head.isEmpty, head)

        // A State and its frame on the canvas: names resolve against this page.
        let home = make("Home", base: nil) { d in d.set(["route"], "/") }
        _ = waitUI(10) { c.stored(home)["route"] != nil }
        ui { c.addPage(name: "E2E"); c.addRow(home) }
        let framed = waitUI(60) { c.frame(showing: home) != nil && c.firstPixels[c.frame(showing: home)!] != nil }
        step("a frame of State Home on the canvas", framed)
        ui { e = E2eModel(worktree: dir, dataDir: dir + "-data"); e.studio = model; e.setDevURL(model.url) }

        // 1. A plan from typed sentences, live-compiled against the frame.
        let sentences = ["See Red panda", "Click Add", "Fill Bamboo into Name", "Click Save", "See Bamboo"]
        let created: Plan? = sync { await self.e.create(folder: "Shop", title: "Add a panda", description: "Adds a panda through the dialog and checks the list.", start: .state(id: home), tags: ["smoke"], sentences: sentences) }
        step("plan created from typed sentences", created?.id == "shop/add-a-panda" && ui { e.steps.count } == 5, created?.id ?? "nil")
        step("without a page every name is a guess", ui { e.steps.allSatisfy(\.unresolved) })
        ui { e.selectedStep = 1 }
        sync { await self.e.recompile() }
        let st = ui { e.steps }
        step("live compile against the State frame: all steps resolved, in sync", st.allSatisfy { !$0.unresolved && !$0.needsAi && $0.state == .inSync }, st.map { $0.code.first ?? "" }.joined(separator: " | "))
        step("Click Add compiles to the button's role locator", st[safe: 1]?.code == ["await page.getByRole('button', { name: 'Add' }).click();"], "\(st[safe: 1]?.code ?? [])")
        // Edit a sentence: recompiled live.
        sync { await self.e.edit(step: 4, sentence: "See Red panda") }
        step("editing a sentence recompiles its code", ui { e.steps[4].code.joined().contains("Red panda") }, ui { e.steps[4].code.joined() })
        sync { await self.e.edit(step: 4, sentence: "See Bamboo") }
        // Library: status never run.
        step("library lists the plan, never run", ui { e.entries.count == 1 && e.statusWords("shop/add-a-panda").text == "never run" })
        ui { renderOffscreen(TestMode(m: self.e), size: CGSize(width: 1380, height: 820), to: shots + "/plan-view.png") }
        print("screenshot: \(shots)/plan-view.png")

        // 2. Run in two sizes.
        ui { e.sizes = ["390x844@2", "1280x800"] }
        let rec: RunRecord? = sync { await self.e.run(.all) }
        let results = rec?.results ?? []
        step("run in two sizes: both pass, recorded", results.count == 2 && results.allSatisfy { $0.passed && $0.recorded }, results.map { "\($0.size) \($0.passed) \($0.error ?? "")" }.joined(separator: "; "))
        let appURL = ui { model.url }.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        if let s = rec?.stamp {
            step("run stamp: branch, commit, not dirty, target, sizes, version", s.branch == "feature/add-panda" && s.commit == head && !s.dirty && s.target.url.trimmingCharacters(in: CharacterSet(charactersIn: "/")) == appURL && s.sizes == ["390x844@2", "1280x800"] && !s.pyroVersion.isEmpty, "\(s.branch) \(s.commit.prefix(9)) dirty=\(s.dirty) \(s.target.url) \(s.sizes) v\(s.pyroVersion)")
        } else { step("run stamp", false, "no record") }
        let live = waitUI(10) { e.jobs.count == 2 && e.jobs.allSatisfy { $0.steps.count >= 5 && $0.result != nil } }
        step("live progress events arrived per job (a StepDone per step, then a result)", live, "\(ui { e.jobs.map { "\($0.size): \($0.steps.count) steps" } })")
        step("status after a passing run is passing", ui { e.statusWords("shop/add-a-panda").text == "passing" })

        // 3. Scrub.
        let rid = rec!.stamp.id
        sync { await self.e.openRecording(self.ref(rid, "390x844@2")) }
        let sc = ui { e.scrub }
        step("filmstrip: one capture per step plus the start", sc?.film.count == 6 && sc!.film.allSatisfy { $0.capturePath.map { FileManager.default.fileExists(atPath: $0) } ?? false }, "\(sc?.film.count ?? 0) frames")
        // The page's own GET /api/items happens in the State's set-up; a plan that starts from a State runs from a fork of its
        // profile, so that load is not part of this recording (the run's own calls are: the POST is checked next).
        step("timeline has the run's own network calls", sc?.timeline.network.contains { $0.url.hasSuffix("/api/items") && $0.status == 200 } == true, "\(sc?.timeline.network.map { "\($0.method) \($0.url)" } ?? [])")
        sync { await self.e.go(to: 2) }
        let d2 = ui { e.scrub?.detail }
        step("step 2: locator box and snapshot", d2?.record.bbox.map { $0.width > 10 } == true && d2?.snapshotUrl != nil, d2?.record.locator ?? "")
        sync { await self.e.go(to: 4) }
        step("step 4 (Save) has the POST", ui { e.scrub?.detail?.network.contains { $0.method == "POST" } } == true)
        step("Open snapshot has a file URL to replay without the app", ui { e.openSnapshot()?.hasPrefix("file://") } == true)

        // 4. Rename the button: the run fails, the diagnosis says why, Update test fixes it.
        E2eTestServer.renamed = true
        try? "<button id=add>Create</button>\n".write(toFile: dir + "/app.html", atomically: true, encoding: .utf8)
        _ = shell(dir, ["commit", "-q", "-am", "Say Create on the button"])
        // What HMR or Save would do in the app: the States rebuild against the changed app (a plan that starts from a State
        // runs from a fork of its profile, which would otherwise be the old page).
        ui { self.model.states.appChanged() }
        let bad: RunRecord? = sync { await self.e.run(.plan(id: "shop/add-a-panda")) }
        step("after the rename the run fails at step 2 in both sizes", bad?.results.allSatisfy { !$0.passed && $0.failedStep == 2 } == true, bad?.results.map { "\($0.failedStep ?? 0)" }.joined(separator: ",") ?? "")
        sync { await self.e.openRecording(self.ref(bad!.stamp.id, "390x844@2")) }
        let dg = ui { e.scrub?.diagnosis }
        step("diagnosis names the rename and the commit", dg?.kind == .renamed && dg!.summary.contains("\"Add\"") && dg!.summary.contains("\"Create\"") && dg?.commit?.subject == "Say Create on the button", dg?.summary ?? "none")
        step("the scrubber opened on the failed step", ui { e.scrub?.index } == 2)
        ui { renderOffscreen(TestMode(m: self.e), size: CGSize(width: 1380, height: 820), to: shots + "/scrub-failed.png") }
        print("screenshot: \(shots)/scrub-failed.png")
        ui { e.showPatch() }
        step("Update test shows the patch", ui { e.patch?.newSentence } == "Click Create", ui { e.patch?.newCode.joined() } ?? "")
        ui { renderOffscreen(TestMode(m: self.e), size: CGSize(width: 1380, height: 820), to: shots + "/scrub-failed-patch.png") }
        print("screenshot: \(shots)/scrub-failed-patch.png")
        ui { e.showSnapshot() }
        _ = waitUI(8) { e.snapshotFrame != nil && c.firstPixels[e.snapshotFrame!] != nil }
        Thread.sleep(forTimeInterval: 0.5)
        ui { renderOffscreen(TestMode(m: self.e), size: CGSize(width: 1380, height: 820), to: shots + "/scrub-snapshot.png") }
        print("screenshot: \(shots)/scrub-snapshot.png")
        ui { e.closeSnapshot() }
        step("Fix the app instead hands over the evidence", ui { e.fixAppAsk() }?.contains("Click Add") == true)
        sync { await self.e.applyPatch(thenRerun: true) }
        step("Update test applied and re-run: passes", ui { e.statusWords("shop/add-a-panda").text == "passing" && e.plan?.steps[1].sentence == "Click Create" }, ui { e.statusWords("shop/add-a-panda").text })

        // 5. Mark flaky.
        ui { e.setFlaky(reason: "the list loads late", retries: 2) }
        step("Mark flaky: tag, retries, status flaky", ui { e.plan?.flaky?.retries == 2 && e.plan!.tags.contains("flaky") && e.statusWords("shop/add-a-panda").text.hasPrefix("flaky") }, ui { e.statusWords("shop/add-a-panda").text })

        // 6. Draft with AI through the assistant machinery, with a fake claude.
        let draft = #"{"title":"Add a bamboo","description":"From the criteria.","start":{"kind":"state","value":"home","profile":null},"tags":["smoke"],"steps":[{"sentence":"Click Create","expect":[]},{"sentence":"Fill Bamboo into Name","expect":["See Bamboo"]},{"sentence":"Make everything shiny","expect":[]}]}"#
        let fixed = #"{"title":"Add a bamboo","description":"From the criteria.","start":{"kind":"state","value":"home","profile":null},"tags":["smoke"],"steps":[{"sentence":"Click Create","expect":[]},{"sentence":"Fill Bamboo into Name","expect":["See Bamboo"]},{"sentence":"Click Save","expect":[]}]}"#
        let claude = writeFakeClaude(in: dir + "-fake", answers: [("previous answer had problems", fixed)], fallback: draft)
        let work = Workspaces(dataDir: dir + "-wsdata")
        let proj = try? work.openProject(folder: dir)
        let wsId = proj.flatMap { p in (try? work.listWorkspaces(project: p.id))?.first?.id }
        let mcp = ProcessInfo.processInfo.environment["PYRO_STUDIO_MCP"] ?? (ProcessInfo.processInfo.environment["PYRO_STUDIO_LIB"] ?? "/Users/xban1x/Povio/pyro-studio-spike/target/test-fast") + "/studio-mcp"
        let ai = Assistant(workspaces: work, host: nil, mcpBinary: mcp, claudePath: claude, codexPath: "/nonexistent/codex")
        step("assistant over the fixture workspace (fake claude)", proj != nil && wsId != nil, wsId ?? "no workspace")
        if let p = proj, let w = wsId {
            ui { e.core.setDrafter(drafter: AssistantDrafter(ai: ai, project: p.id, workspace: w)) }
            let drafted: Plan? = sync { await self.e.draft(.criteria(text: "As a user I can add a bamboo: a dialog opens, I type a name and it is listed."), folder: "shop") }
            step("draft with AI: plan created, repaired once, all steps compile", drafted?.id == "shop/add-a-bamboo" && ui { e.steps.count } == 3 && ui { e.steps[2].sentence } == "Click Save" && ui { e.draftIssues.isEmpty }, "\(drafted?.id ?? "nil")")
            let calls = (try? String(contentsOfFile: dir + "-fake/calls.log", encoding: .utf8)) ?? ""
            step("the assistant was asked twice (draft, then repair), criteria in the prompt", calls.components(separatedBy: "PROMPT:").count - 1 == 2 && calls.contains("add a bamboo"))
        }

        // 7. The files Test writes are unsaved changes of the workspace.
        let status = shell(dir, ["status", "--porcelain", "--untracked-files=all"])
        step("tests/e2e files show as unsaved changes", status.contains("tests/e2e/shop/add-a-panda.plan.md") && status.contains("tests/e2e/shop/add-a-panda.spec.ts"), status.split(separator: "\n").prefix(6).joined(separator: ", "))
        step("Cmd K context names the plan and step", ui { e.contextText?.contains("shop/add-a-bamboo") } == true, ui { e.contextText ?? "" })

        print(failures == 0 ? "e2etest: ALL PASS" : "e2etest: \(failures) FAILED")
        fflush(stdout)
        let ok = failures == 0; DispatchQueue.main.async { self.model.states.shutdown(); exit(ok ? 0 : 1) }
    }
}

extension StatesTestRun {
    /// Runs on the main thread, where the models live.
    func ui<T>(_ f: @MainActor () -> T) -> T { DispatchQueue.main.sync { MainActor.assumeIsolated(f) } }
    func waitUI(_ seconds: Double, _ cond: @MainActor () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end { if ui(cond) { return true }; Thread.sleep(forTimeInterval: 0.05) }
        return ui(cond)
    }
}
