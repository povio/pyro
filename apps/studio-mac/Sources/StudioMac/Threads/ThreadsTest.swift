import AppKit
import Foundation
import SwiftUI

/// `--threadstest <repo> --data-dir <dir> --screenshot <dir>`: agent threads end to end through the app's model with the scripted
/// fake provider (no real agent is ever started: the mode stops at once when the fake is not in effect). It creates threads, streams
/// text, answers approvals and questions, queues, interrupts, shows a turn's diff and rolls it back, restarts the model on the same
/// data folder, times a 2,000-item thread, and renders the screens offscreen.
@MainActor
struct ThreadsTest {
    let model: AppModel
    let repo: String
    let shots: String?

    // MARK: The scenario

    /// The turns, in the order the steps below start runs (the fake hands them out by the order runs start).
    static func scenario() -> [String: Any] {
        func text(_ chunks: [String]) -> [String: Any] { ["step": "text", "chunks": chunks] }
        let hello: [[String: Any]] = [
            ["step": "reasoning", "chunks": ["Let me look ", "at the page."]],
            text(["I will **update** the heading with `h1`.\n\n", "```html\n<h1>Hello</h1>\n```\n\n", "- first\n", "- second\n"]),
            ["step": "tool", "name": "Read", "input": "index.html", "output": "<h1>Hello</h1>"],
            ["step": "file_change", "path": "index.html", "summary": "--- a/index.html\n+++ b/index.html\n@@ -1 +1 @@\n-<h1>Hello</h1>\n+<h1>Hello Studio</h1>\n"],
            ["step": "plan", "chunks": ["- [x] Read the page\n", "- [ ] Change the heading\n", "- [ ] Check the result"]],
            ["step": "subagent", "name": "explore", "steps": [text(["Checking styles."]), ["step": "tool", "name": "Grep", "input": "h1", "output": "1 match"]]],
            ["step": "notice", "text": "Careful: the heading is shared."],
            ["step": "finish", "input_tokens": 1200, "output_tokens": 340, "cost_usd": 0.0123],
        ]
        let stream: [[String: Any]] = [text((0..<3000).map { "w\($0) " }), ["step": "finish", "input_tokens": 5, "output_tokens": 6]]
        let command: [[String: Any]] = [text(["I need to list the files."]), ["step": "request", "request": ["type": "command_approval", "command": "ls -la src/"]], text(["Listed."]), ["step": "finish", "input_tokens": 3, "output_tokens": 4]]
        let questions: [[String: Any]] = [
            ["step": "request", "request": ["type": "user_question", "questions": [
                ["id": "q1", "header": "Library", "question": "Which library should I use?", "options": [["label": "A", "description": "The small one"], ["label": "B", "description": "The popular one"]]],
                ["id": "q2", "header": "Sizes", "question": "Which sizes do you need?", "multi_select": true, "options": [["label": "X"], ["label": "Y"], ["label": "Z"]]],
            ]]],
            text(["Thanks, going with that."]), ["step": "finish", "input_tokens": 1, "output_tokens": 2],
        ]
        let permission: [[String: Any]] = [text(["Asking first."]), ["step": "request", "request": ["type": "permission", "what": "Read files outside this workspace"]], text(["Allowed."]), ["step": "finish", "input_tokens": 1, "output_tokens": 1]]
        let drain1: [[String: Any]] = [text(["drain one"]), ["step": "finish"]]
        let drain2: [[String: Any]] = [text(["drain two"]), ["step": "finish"]]
        let interruptMe: [[String: Any]] = [text(["About to run something slow."]), ["step": "request", "request": ["type": "command_approval", "command": "sleep 100"]], text(["never shown"]), ["step": "finish"]]
        let write: [[String: Any]] = [["step": "write_file", "path": "a.txt", "content": "alpha\nbeta\n"], ["step": "finish", "input_tokens": 2, "output_tokens": 2]]
        var big: [[String: Any]] = []
        for i in 0..<700 {
            big.append(["step": "tool", "name": "Read", "input": "src/file-\(i).ts", "output": "export const v\(i) = \(i)"])
            big.append(text(["Step \(i) is **done**. ", "On to the next."]))
            big.append(["step": "file_change", "path": "src/file-\(i).ts", "summary": "@@ -1 +1 @@\n-const v = \(i)\n+const v = \(i + 1)\n"])
        }
        big.append(["step": "finish", "input_tokens": 9, "output_tokens": 9])
        let story = (0..<150).map { "Line \($0) of the story. " + ($0 % 5 == 4 ? "\n\n" : "") }
        let slowA: [[String: Any]] = [["step": "text", "chunks": story, "delay_ms": 25], ["step": "finish", "input_tokens": 1, "output_tokens": 1]]
        let slowB: [[String: Any]] = [["step": "write_file", "path": "slow.txt", "content": "slow\n"], ["step": "text", "chunks": story, "delay_ms": 25], ["step": "finish"]]
        let models: [[String: Any]] = [["id": "gemini-x", "name": "Gemini X"], ["id": "gemini-y", "name": "Gemini Y"]]
        let titleA: [[String: Any]] = [["step": "session_info", "models": models, "current_model": "gemini-y"], ["step": "session_info", "title": "Pricing page draft"], text(["Drafted."]), ["step": "finish"]]
        let titleB: [[String: Any]] = [["step": "session_info", "title": "Agent title that must lose"], text(["Again."]), ["step": "finish"]]
        let again: [[String: Any]] = [text(["ok again"]), ["step": "finish", "input_tokens": 1, "output_tokens": 1]]
        return ["turns": [hello, stream, command, questions, permission, drain1, drain2, interruptMe, write, big, stream, slowA, slowB, titleA, titleB, again], "repeat_last": true, "start_failures": [["message": "not signed in"]]]
    }

    /// Writes the scenario and points the core at it. Runs before anything makes a `Threads` object.
    @discardableResult
    static func prepare() -> String {
        let dir = NSTemporaryDirectory() + "threadstest-\(getpid())"
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let path = dir + "/scenario.json"
        let data = (try? JSONSerialization.data(withJSONObject: scenario())) ?? Data()
        try? data.write(to: URL(fileURLWithPath: path))
        setenv("PYRO_STUDIO_FAKE_THREADS", path, 1)
        return path
    }

    /// Every other scripted mode: threads exist in the app there too, so they get an empty scripted fake, and no real agent can be reached.
    static func noRealAgents() {
        guard getenv("PYRO_STUDIO_FAKE_THREADS") == nil else { return }
        let dir = NSTemporaryDirectory() + "threads-empty-\(getpid())"
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let path = dir + "/scenario.json"
        try? #"{"turns":[]}"#.write(toFile: path, atomically: true, encoding: .utf8)
        setenv("PYRO_STUDIO_FAKE_THREADS", path, 1)
    }

    /// The offscreen render of `renderOffscreen`, keeping the bitmap so a test can read pixels.
    static func render(_ view: some View, size: CGSize, to path: String, settle: Double) -> NSBitmapImageRep? {
        let host = NSHostingView(rootView: view.frame(width: size.width, height: size.height, alignment: .top).background(T.canvas).preferredColorScheme(.dark))
        host.frame = CGRect(origin: .zero, size: size)
        let win = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        win.contentView = host
        host.layoutSubtreeIfNeeded()
        RunLoop.current.run(until: Date().addingTimeInterval(settle))
        host.layoutSubtreeIfNeeded()
        guard let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return nil }
        host.cacheDisplay(in: host.bounds, to: rep)
        if let png = rep.representation(using: .png, properties: [:]) { try? png.write(to: URL(fileURLWithPath: path)) }
        return rep
    }

    /// How many pixels inside `rect` (in points) are light, like text on the dark canvas.
    static func textPixels(_ rep: NSBitmapImageRep, in rect: CGRect, points: CGSize) -> Int {
        let sx = CGFloat(rep.pixelsWide) / points.width, sy = CGFloat(rep.pixelsHigh) / points.height
        let x0 = max(0, Int(rect.minX * sx)), x1 = min(rep.pixelsWide, Int(rect.maxX * sx))
        let y0 = max(0, Int(rect.minY * sy)), y1 = min(rep.pixelsHigh, Int(rect.maxY * sy))
        guard x1 > x0, y1 > y0 else { return 0 }
        guard let data = rep.bitmapData else { return 0 }
        let spp = rep.samplesPerPixel, bpr = rep.bytesPerRow
        guard spp >= 3, rep.bitsPerSample == 8 else { return 0 }
        var n = 0
        for y in y0..<y1 {
            let row = data + y * bpr
            for x in x0..<x1 {
                let p = row + x * spp
                if 0.2126 * Double(p[0]) + 0.7152 * Double(p[1]) + 0.0722 * Double(p[2]) > 0.45 * 255 { n += 1 }
            }
        }
        return n
    }

    // MARK: The run

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        print("threadstest: starting on \(repo)")
        // First of all: no real agent may be reachable. A real one would make this mode a way to start `claude` by accident.
        guard model.threads.core != nil, model.threads.usingFake else {
            print("FAIL threadstest: the scripted fake provider is not in effect (PYRO_STUDIO_FAKE_THREADS), so a real agent could be reached. Stopping before anything is created.")
            exit(2)
        }
        var failures = 0
        func step(_ name: String, _ body: () async throws -> String?) async {
            do { if let p = try await body() { failures += 1; print("FAIL \(name): \(p)") } else { print("PASS \(name)") } }
            catch { failures += 1; print("FAIL \(name): \(threadsWords(error))") }
        }
        func wait(_ cond: () -> Bool) async -> Bool { await wait(20, cond) }
        func wait(_ seconds: Double, _ cond: () -> Bool) async -> Bool {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if cond() { return true }; try? await Task.sleep(nanoseconds: 15_000_000) }
            return cond()
        }
        func pct(_ xs: [Double], _ p: Double) -> Double { xs.isEmpty ? 0 : xs.sorted()[min(xs.count - 1, Int(Double(xs.count) * p))] }
        let t = model.threads
        let b = model.boards
        var pid = "", wid = "", wsPath = "", key = "", ws: Workspace?
        var a = "", big = ""
        func store(_ id: String) -> ThreadStore { t.store(id) }
        func items(_ s: ThreadStore, _ type: ItemType) -> [TItem] {
            if type == .assistant {
                // A top-level assistant message has a row per block, not one of its own.
                var seen = Set<String>()
                return s.rows.compactMap { if case .block(let bl) = $0, seen.insert(bl.owner).inserted { s.item(bl.owner) } else { nil } }
            }
            return s.rows.compactMap { if case .item(let i) = $0, i.type == type { i } else { nil } }
        }
        func footers(_ s: ThreadStore) -> [TRun] { s.rows.compactMap { if case .footer(let r) = $0 { r } else { nil } } }
        func idle(_ s: ThreadStore, runs: Int, seconds: Double = 20) async -> Bool { await wait(seconds) { s.status == "idle" && s.runs.count >= runs && !s.queue.contains { _ in true } } }
        var blank: [String] = []
        /// Renders the Build screen offscreen at both sizes. With `transcript`, the transcript's own rectangle must hold text-coloured pixels.
        func shot(_ name: String, thread: String? = nil, tab: StudioTab = .build, transcript: Bool = true) {
            guard let dir = shots else { return }
            try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
            model.tab = tab
            if tab == .build { b.selected = key; b.tab = .chat; if let thread { t.selected = thread } }
            model.assistant.panelOpen = false
            for (w, h) in [(1440.0, 900.0), (1280.0, 800.0)] {
                TranscriptProbe.frame = nil
                let path = "\(dir)/\(name)-\(Int(w)).png"
                let rep = ThreadsTest.render(ShellRoot(model: model), size: CGSize(width: w, height: h), to: path, settle: 1.5)
                guard transcript, tab == .build else { continue }
                guard let rep, let f = TranscriptProbe.frame else { blank.append("\(name)-\(Int(w)): no transcript was drawn"); continue }
                let ink = ThreadsTest.textPixels(rep, in: f, points: CGSize(width: w, height: h))
                if ink < 150 { blank.append("\(name)-\(Int(w)): the transcript region (\(Int(f.width))x\(Int(f.height))) has \(ink) text-coloured pixels, it is blank") }
            }
            print("  render \(dir)/\(name)-1440.png and -1280.png")
        }

        await step("providers are listed with models, efforts and modes in plain words") {
            let p = t.providers
            guard p.map(\.id) == ["claude_code", "codex", "antigravity"], p.allSatisfy(\.installed) else { return "providers \(p.map(\.id)) installed \(p.map(\.installed))" }
            guard p[0].models.count == 4, p[0].efforts == ["low", "medium", "high"], p[0].modes.count == 4, p[2].efforts.isEmpty, p[2].modes == ["approval_required", "auto"] else { return "details \(p)" }
            guard modeWords("approval_required").name == "Ask before everything", modeWords("auto_accept_edits").name == "Accept edits", modeWords("auto").name == "Auto", modeWords("full_access").name == "Full access", modeWords("full_access").note.contains("without asking") else { return "mode words" }
            return nil
        }
        await step("open the project, start work, and Build lists it") {
            let p = try await model.doOpenProject(folder: repo)
            pid = p.id
            model.reloadProjects()
            await model.open(project: p.id)
            let w = try await model.doStart(StartWork(title: "Threads test", ticket: nil, parent: nil, carryBaseEdits: false, startDevServer: false))
            wid = w.id; wsPath = w.path ?? ""; ws = w
            await model.reload(pid)
            await b.load()
            guard let it = b.items.first(where: { $0["workspace"].s == wid }) else { return "no work item: \(b.items.map { $0.text() })" }
            key = it["key"].s
            await b.open(card: key)
            model.assistant.panelOpen = false
            return b.selected == key ? nil : "selected \(b.selected ?? "none")"
        }
        await step("create a thread: it joins the list under its workspace and is selected") {
            guard let w = ws else { return "no workspace" }
            guard let id = await t.create(workspace: w, provider: "claude_code", model: "sonnet", effort: "high", mode: "approval_required") else { return "create failed: \(t.lastError ?? "")" }
            a = id
            guard await wait({ t.summary(id) != nil }) else { return "not in the list" }
            let s = t.summary(id)!
            guard s.workspace == "\(pid)/\(wid)", t.threads(in: s.workspace).contains(where: { $0.id == id }), t.selected == id, s.mode == "approval_required", s.model == "sonnet" else { return "summary \(s)" }
            guard await wait({ store(id).loaded }), store(id).provider == "claude_code", store(id).title == "New thread" else { return "store \(store(id).title)" }
            return nil
        }
        await step("a session that cannot start shows its reason in plain words, and the next send recovers") {
            let s = store(a)
            _ = t.send(a, "hello")
            guard await wait({ s.status == "failed" }) else { return "status \(s.status)" }
            let err = items(s, .error).map(\.text)
            guard err.count == 1, err[0].contains("not signed in") else { return "errors \(err)" }
            guard footers(s).count == 1, footers(s)[0].status == "failed" else { return "footers \(footers(s).count)" }
            guard await wait({ t.summary(a)?.status == "failed" }) else { return "the list says \(t.summary(a)?.status ?? "nothing")" }
            shot("failed-start", thread: a)
            return nil
        }
        await step("send: reasoning, markdown, tool, file change, plan, subagent and notice appear; the run ends with tokens and cost") {
            let s = store(a)
            _ = t.send(a, "hello again")
            guard await idle(s, runs: 2) else { return "status \(s.status) rows \(s.rows.count)" }
            guard s.runs.last?.status == "completed" else { return "run \(String(describing: s.runs.last?.status))" }
            guard items(s, .reasoning).count == 1, items(s, .reasoning)[0].text == "Let me look at the page.", items(s, .reasoning)[0].done else { return "reasoning" }
            let say = items(s, .assistant)
            guard say.count == 1, say[0].done, say[0].text.contains("```html"), say[0].text.contains("- second") else { return "assistant \(say.map(\.text))" }
            let md = parseMarkdown(say[0].text)
            guard md.contains(where: { if case .code(_, let l, let c) = $0 { l == "html" && c.contains("<h1>Hello</h1>") } else { false } }),
                  md.contains(where: { if case .bullet = $0 { true } else { false } }), md.contains(where: { if case .paragraph = $0 { true } else { false } }) else { return "markdown blocks \(md.count)" }
            let open = parseMarkdown("text\n```swift\nlet x = 1")
            guard open.count == 2, case .code(_, "swift", "let x = 1") = open[1] else { return "an unfinished fence must still be a code block" }
            guard let tool = items(s, .tool).first, tool.name == "Read", tool.input == "index.html", tool.status == "completed", tool.output.contains("Hello") else { return "tool" }
            guard let file = items(s, .file).first, file.path == "index.html", file.changeCounts == (1, 1) else { return "file change \(String(describing: items(s, .file).first?.changeCounts))" }
            guard let plan = items(s, .plan).first, plan.done, plan.text.contains("- [x] Read the page") else { return "plan" }
            guard let sub = items(s, .subagent).first, sub.name == "explore", sub.children.count == 2, sub.status == "completed" else { return "subagent \(items(s, .subagent).first?.children.count ?? -1)" }
            guard items(s, .notice).first?.text == "Careful: the heading is shared." else { return "notice" }
            guard let u = footers(s).last?.usage, u["input_tokens"].i == 1200, u["output_tokens"].i == 340, let c = u["cost_usd"].v as? Double, abs(c - 0.0123) < 1e-9 else { return "usage \(String(describing: footers(s).last?.usage?.text()))" }
            guard t.summary(a)?.title == "hello", t.summary(a)?.preview.contains("heading") == true else { return "summary \(String(describing: t.summary(a)))" }
            shot("transcript", thread: a)
            return nil
        }
        await step("streamed text grows across several batches and ends done") {
            let s = store(a)
            let before = t.applyMillis.count, runs = s.runs.count
            _ = t.send(a, "stream")
            var sizes = Set<Int>()
            let end = Date().addingTimeInterval(20)
            while Date() < end {
                if let last = items(s, .assistant).last, s.runs.count > runs { sizes.insert(last.text.count) }
                if s.status == "idle", s.runs.count == runs + 1, s.runs.last?.status == "completed" { break }
                try? await Task.sleep(nanoseconds: 1_000_000)
            }
            guard let last = items(s, .assistant).last, last.done else { return "not done" }
            let want = (0..<3000).map { "w\($0) " }.joined()
            guard last.text == want else { return "text \(last.text.count) chars, expected \(want.count)" }
            let batches = t.applyMillis.count - before
            guard batches >= 3 else { return "only \(batches) batches reached the store" }
            guard sizes.count >= 2 else { return "the text was never seen part-way (sizes \(sizes))" }
            print("  streamed 3000 chunks in \(batches) batches; sampled \(sizes.count) distinct lengths mid-run")
            // A 3,000-word message is rows, not one text layout; and the bottom of it is what the transcript shows.
            let msg = s.rows.compactMap { r -> TBlock? in if case .block(let bl) = r, bl.owner == last.id { bl } else { nil } }
            guard msg.count >= 5, msg.allSatisfy({ $0.text.count <= 1300 }) else { return "the message is \(msg.count) rows, longest \(msg.map { $0.text.count }.max() ?? 0) chars" }
            guard msg.map(\.text).joined(separator: "").replacingOccurrences(of: " ", with: "").hasPrefix("w0w1w2") else { return "the rows do not hold the text in order" }
            shot("long-message", thread: a)
            return nil
        }
        await step("a command approval: the card, the list badge, the waiting entry, Overview, then Accept finishes the run") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "run it")
            guard await wait({ !s.pending.isEmpty }) else { return "no request, status \(s.status)" }
            guard s.pending.count == 1, s.pending[0].request["type"].s == "command_approval", s.pending[0].request["command"].s == "ls -la src/", s.status == "waiting_for_user" else { return "pending \(s.pending.count) status \(s.status)" }
            guard let req = items(s, .request).last, req.response == nil, requestSummary(req.request) == "Run: ls -la src/" else { return "no request row" }
            guard await wait({ t.summary(a)?.pending == 1 && t.pendingCount == 1 && t.waiting.count == 1 }) else { return "list badge \(t.summary(a)?.pending ?? -1), waiting \(t.waiting.count)" }
            let w = t.waiting[0]
            guard w["thread"].s == a, w["project"].s == pid, w["summary"].s == "Run: ls -la src/" else { return "waiting entry \(w.text())" }
            shot("approval", thread: a)
            shot("overview-waiting", tab: .overview)
            model.tab = .design
            await t.open(thread: a)
            guard model.tab == .build, t.selected == a, b.selected == key else { return "open from waiting: tab \(model.tab) selected \(t.selected ?? "none")" }
            t.respond(a, request: s.pending[0].id, decision: "accept")
            guard await idle(s, runs: runs + 1) else { return "did not finish, status \(s.status)" }
            guard items(s, .request).last?.response?["decision"].s == "accept", s.runs.last?.status == "completed", t.pendingCount == 0 else { return "response \(String(describing: items(s, .request).last?.response?.text()))" }
            guard requestRecord(items(s, .request).last?.response, auto: false).text == "Accepted" else { return "record words" }
            guard await wait({ t.waiting.isEmpty }) else { return "waiting entries linger" }
            return nil
        }
        await step("a card with two questions (one single, one multiple choice): answers go back together and the run completes") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "ask me")
            guard await wait({ !s.pending.isEmpty }) else { return "no question" }
            let qs = s.pending[0].request["questions"].a
            guard qs.count == 2, qs[0]["options"].a.count == 2, qs[1]["multi_select"].b, qs[1]["options"].a.count == 3 else { return "questions \(s.pending[0].request.text())" }
            shot("question", thread: a)
            t.respond(a, request: s.pending[0].id, decision: "accept", answers: ["q1": ["A"], "q2": ["X", "Z"]])
            guard await idle(s, runs: runs + 1) else { return "did not finish, status \(s.status)" }
            let resp = items(s, .request).last?.response
            guard resp?["type"].s == "answers", resp?["answers"]["q1"][0].s == "A", resp?["answers"]["q2"].a.map(\.s) == ["X", "Z"] else { return "response \(String(describing: resp?.text()))" }
            guard requestRecord(resp, auto: false).text == "Answered: A · X, Z" else { return "record words: \(requestRecord(resp, auto: false).text)" }
            return nil
        }
        await step("messages sent during a run queue up, can be reordered and removed, and then run in order") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "first")
            guard await wait({ !s.pending.isEmpty }) else { return "the first run did not ask" }
            let m1 = t.send(a, "q1")!, m2 = t.send(a, "q2")!, m3 = t.send(a, "q3")!
            guard await wait({ s.queue.count == 3 }), s.queue.map(\.text) == ["q1", "q2", "q3"], t.summary(a)?.queued == 3 else { return "queue \(s.queue.map(\.text))" }
            t.queueReorder(a, [m3, m1, m2])
            guard await wait({ s.queue.map(\.text) == ["q3", "q1", "q2"] }) else { return "reorder \(s.queue.map(\.text))" }
            t.queueRemove(a, m2)
            guard await wait({ s.queue.map(\.text) == ["q3", "q1"] }) else { return "remove \(s.queue.map(\.text))" }
            shot("queue", thread: a)
            t.respond(a, request: s.pending[0].id, decision: "accept_for_session")
            guard await wait(30, { s.runs.count == runs + 3 && s.status == "idle" && s.queue.isEmpty }) else { return "runs \(s.runs.count - runs) of 3, queue \(s.queue.map(\.text)), status \(s.status)" }
            let users = items(s, .user).map(\.text)
            guard Array(users.suffix(3)) == ["first", "q3", "q1"] else { return "order \(users.suffix(4))" }
            guard s.runs.suffix(3).allSatisfy({ $0.status == "completed" }) else { return "run statuses" }
            return nil
        }
        await step("Stop interrupts the run: it reads as stopped and the thread is idle") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "slow")
            guard await wait({ !s.pending.isEmpty }), s.running else { return "no pending request" }
            t.interrupt(a)
            guard await wait({ s.status == "idle" && s.runs.count == runs + 1 }) else { return "status \(s.status)" }
            guard s.runs.last?.status == "interrupted", s.pending.isEmpty, footers(s).last?.status == "interrupted" else { return "run \(String(describing: s.runs.last?.status)) pending \(s.pending.count)" }
            guard await wait({ t.pendingCount == 0 }) else { return "badge stays" }
            return nil
        }
        await step("View changes shows the file a run wrote, and Roll back removes it and the run") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "write a file")
            guard await idle(s, runs: runs + 1) else { return "status \(s.status)" }
            guard let run = s.runs.last, run.checkpoint != nil, FileManager.default.fileExists(atPath: wsPath + "/a.txt") else { return "no checkpoint or file" }
            let diff = await t.turnDiff(a, run: run.id)
            guard diff.contains("+++ b/a.txt"), diff.contains("+alpha") else { return "diff: \(diff)" }
            if let dir = shots { renderOffscreen(TDiffSheet(title: "What this run changed", diff: diff, loading: false) {}, size: CGSize(width: 760, height: 520), to: "\(dir)/diff-sheet-1440.png"); renderOffscreen(TDiffSheet(title: "What this run changed", diff: diff, loading: false) {}, size: CGSize(width: 760, height: 520), to: "\(dir)/diff-sheet-1280.png"); print("  render \(dir)/diff-sheet-1440.png and -1280.png") }
            t.rollback(a, run: run.id)
            guard await wait({ s.runs.count == runs && !FileManager.default.fileExists(atPath: wsPath + "/a.txt") }) else { return "runs \(s.runs.count) file \(FileManager.default.fileExists(atPath: wsPath + "/a.txt"))" }
            guard !s.rows.contains(where: { if case .item(let i) = $0 { i.run == run.id } else { false } }), !footers(s).contains(where: { $0.id == run.id }) else { return "rolled-back rows remain" }
            return nil
        }
        await step("a 2,000-item thread streams in, then a text delta lands in a few milliseconds") {
            guard let w = ws else { return "no workspace" }
            guard let id = await t.create(workspace: w, provider: "codex", model: nil, effort: nil, mode: "auto") else { return "create failed" }
            big = id
            let s = store(id)
            t.applyMillis.removeAll()
            let t0 = Date()
            _ = t.send(id, "make many")
            guard await wait(60, { s.status == "idle" && s.runs.count == 1 && s.itemCount >= 2100 }) else { return "items \(s.itemCount) status \(s.status)" }
            let fill = t.applyMillis
            print("  2,100 items arrived in \(fill.count) batches over \(Int(Date().timeIntervalSince(t0) * 1000)) ms; main-thread apply per batch p50 \(String(format: "%.2f", pct(fill, 0.5))) ms, p95 \(String(format: "%.2f", pct(fill, 0.95))) ms, max \(String(format: "%.2f", fill.max() ?? 0)) ms")
            // A delta onto the full thread.
            t.applyMillis.removeAll()
            _ = t.send(id, "now stream")
            guard await wait(30, { s.runs.count == 2 && s.status == "idle" }) else { return "delta run status \(s.status)" }
            let d = t.applyMillis
            print("  delta run on 2,100 items: \(d.count) batches, main-thread apply p50 \(String(format: "%.2f", pct(d, 0.5))) ms, p95 \(String(format: "%.2f", pct(d, 0.95))) ms, max \(String(format: "%.2f", d.max() ?? 0)) ms")
            guard pct(d, 0.95) < 16 else { return "p95 apply \(pct(d, 0.95)) ms is over a frame" }
            // A fresh subscription: the whole snapshot at once.
            t.forget(id)
            t.applyMillis.removeAll()
            let s2 = store(id)
            guard await wait(20, { s2.loaded && s2.itemCount >= 2100 }) else { return "snapshot items \(s2.itemCount)" }
            print("  snapshot of 2,100 items applied on the main thread in \(String(format: "%.1f", t.applyMillis.first ?? 0)) ms")
            // Render it: the stack is lazy, so the cost is the visible rows.
            let r0 = Date()
            shot("big-thread", thread: id)
            print("  two offscreen renders of the big thread took \(Int(Date().timeIntervalSince(r0) * 1000)) ms")
            return nil
        }
        await step("a store takes 1,000 single-delta batches on 2,000 items in well under a frame each") {
            let st = ThreadStore(id: "synthetic")
            var items: [[String: Any]] = [["id": "u", "run": "run-1", "body": ["type": "user_message", "text": "go", "steer": false]]]
            for i in 0..<2000 { items.append(["id": "i\(i)", "run": "run-1", "body": ["type": "assistant_text", "text": "paragraph \(i) " + String(repeating: "lorem ", count: 20), "done": i < 1999]]) }
            let snap: [String: Any] = ["title": "x", "last_seq": 10, "items": items, "runs": [["id": "run-1", "message_id": "u", "status": "running"]]]
            let t0 = DispatchTime.now().uptimeNanoseconds
            st.load(snapshot: J(snap))
            let loadMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6
            var times: [Double] = []
            for n in 0..<1000 {
                let ev = J(["seq": 11 + n, "at": 1, "event": ["type": "item_delta", "item": "i1999", "text": "more words "]])
                let a0 = DispatchTime.now().uptimeNanoseconds
                guard st.apply(events: [ev]) else { return "apply refused at \(n)" }
                times.append(Double(DispatchTime.now().uptimeNanoseconds - a0) / 1e6)
            }
            guard case .block(let last)? = st.rows.last, last.text.hasSuffix("more words ") else { return "delta lost" }
            // A hole in the sequence makes the store ask for a fresh snapshot instead of guessing.
            guard !st.apply(events: [J(["seq": 5000, "at": 1, "event": ["type": "renamed", "title": "late"]])]) else { return "a hole must be refused" }
            guard st.apply(events: [J(["seq": 1011, "at": 1, "event": ["type": "renamed", "title": "next"]])]), st.title == "next" else { return "the next event must be taken" }
            print("  synthetic: snapshot of 2,000 items \(String(format: "%.1f", loadMs)) ms; one delta p50 \(String(format: "%.3f", pct(times, 0.5))) ms, p95 \(String(format: "%.3f", pct(times, 0.95))) ms")
            return pct(times, 0.95) < 2 ? nil : "p95 \(pct(times, 0.95)) ms"
        }
        await step("a half-written reply renders mid-stream, Stop ends it while it runs, and the transcript is not blank") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "tell a story")
            guard await wait({ (items(s, .assistant).last?.text.count ?? 0) > 150 && s.running }) else { return "no text part-way, status \(s.status)" }
            let live = items(s, .assistant).last!
            guard !live.done, s.status == "running" else { return "the message is not live" }
            shot("midstream", thread: a)
            guard s.running, !live.done, live.text.count < 150 * 26 else { return "the story ended before the render" }
            t.interrupt(a)
            guard await wait({ s.status == "idle" && s.runs.count == runs + 1 }) else { return "Stop did not end the run: \(s.status)" }
            guard s.runs.last?.status == "interrupted", footers(s).last?.status == "interrupted" else { return "run \(String(describing: s.runs.last?.status))" }
            guard live.text.count < 150 * 26 else { return "the whole text arrived" }
            guard s.rows.contains(where: { if case .block(let bl) = $0 { bl.owner == live.id } else { false } }) else { return "the interrupted message lost its rows" }
            return nil
        }
        await step("a rollback is refused while the run goes on (and said so in words)") {
            let s = store(a)
            let runs = s.runs.count
            _ = t.send(a, "write and go on")
            guard await wait({ s.running && s.runs.last?.checkpoint != nil && (items(s, .assistant).last?.text.count ?? 0) > 20 }) else { return "not running with a saved point: \(s.status)" }
            let run = s.runs.last!.id
            model.alert = nil; t.lastError = nil
            t.rollback(a, run: run)
            guard let e = t.lastError, e.contains("Stop the run") else { return "the refusal said: \(t.lastError ?? "nothing")" }
            model.alert = nil
            guard s.running, FileManager.default.fileExists(atPath: wsPath + "/slow.txt") else { return "the run or its file is gone" }
            t.interrupt(a)
            guard await wait({ s.status == "idle" && s.runs.count == runs + 1 }) else { return "status \(s.status)" }
            return nil
        }
        await step("run footers offer View changes and Roll back only when they mean something") {
            let f = RunFooter.offers
            guard f(true, true, true, false) == (true, true) else { return "changed latest run" }
            guard f(true, false, true, false) == (false, false) else { return "unchanged latest run" }
            guard f(true, false, false, false) == (false, true) else { return "unchanged earlier run" }
            guard f(true, false, false, true) == (false, false), f(false, nil, true, true) == (false, false), f(true, nil, true, false) == (false, false) else { return "failed or unknown run" }
            let s = store(a)
            guard let failed = s.runs.first, failed.status == "failed" else { return "no failed first run" }
            let d = await t.turnDiff(a, run: failed.id)
            guard d.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return "the failed start changed files: \(d.prefix(80))" }
            return nil
        }
        await step("an agent's model list refreshes the pickers, and its title applies until the person renames the thread") {
            guard let w = ws else { return "no workspace" }
            guard t.provider("antigravity")?.models.count == 1 else { return "the list was not the fixed one at first: \(String(describing: t.provider("antigravity")?.models.count))" }
            guard let id = await t.create(workspace: w, provider: "antigravity", model: nil, effort: nil, mode: "auto") else { return "create failed" }
            let s = store(id)
            _ = t.send(id, "make a pricing page")
            guard await wait({ t.provider("antigravity")?.models.map(\.name) == ["Default", "Gemini X", "Gemini Y"] }) else { return "pickers still show \(t.provider("antigravity")?.models.map(\.name) ?? [])" }
            guard t.provider("claude_code")?.models.count == 4 else { return "another agent's list changed" }
            guard await wait({ s.title == "Pricing page draft" && t.summary(id)?.title == "Pricing page draft" }) else { return "title \(s.title) / list \(t.summary(id)?.title ?? "none")" }
            guard await idle(s, runs: 1) else { return "status \(s.status)" }
            t.rename(id, "My own name")
            guard await wait({ s.title == "My own name" }) else { return "rename" }
            _ = t.send(id, "again")
            guard await idle(s, runs: 2) else { return "second run \(s.status)" }
            guard s.title == "My own name", t.summary(id)?.title == "My own name" else { return "the agent's title overwrote the person's: \(s.title)" }
            t.forget(id)
            let again = store(id)
            guard await wait({ again.loaded }), again.title == "My own name" else { return "after a fresh snapshot: \(again.title)" }
            t.delete(id)
            return nil
        }
        await step("Shift+Enter puts the line break at the caret, replaces a selection, and Enter sends") {
            let tv = ComposerNSTextView(frame: NSRect(x: 0, y: 0, width: 300, height: 60))
            var sent = 0
            tv.onSend = { sent += 1 }
            func key(_ flags: NSEvent.ModifierFlags) -> NSEvent { NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0, context: nil, characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: 36)! }
            tv.string = "hello world"; tv.setSelectedRange(NSRange(location: 5, length: 0))
            tv.keyDown(with: key(.shift))
            guard tv.string == "hello\n world", tv.selectedRange().location == 6 else { return "caret break: \(tv.string.debugDescription) at \(tv.selectedRange())" }
            tv.string = "hello world"; tv.setSelectedRange(NSRange(location: 0, length: 5))
            tv.keyDown(with: key(.shift))
            guard tv.string == "\n world" else { return "selection: \(tv.string.debugDescription)" }
            guard sent == 0 else { return "shift+enter sent" }
            tv.keyDown(with: key([]))
            guard sent == 1, tv.string == "\n world" else { return "enter: sent \(sent) text \(tv.string.debugDescription)" }
            return nil
        }
        await step("three messages sent at once all run, in order") {
            let s = store(a)
            let runs = s.runs.count
            for m in ["r1", "r2", "r3"] { _ = t.send(a, m) }
            guard await wait(30, { s.runs.count == runs + 3 && s.status == "idle" && s.queue.isEmpty }) else { return "runs \(s.runs.count - runs) of 3, status \(s.status)" }
            let users = items(s, .user).map(\.text)
            guard Array(users.suffix(3)) == ["r1", "r2", "r3"], s.runs.suffix(3).allSatisfy({ $0.status == "completed" }) else { return "order \(users.suffix(4))" }
            return nil
        }
        await step("rename, archive, restore and delete update the list") {
            guard let w = ws else { return "no workspace" }
            guard let d = await t.create(workspace: w, provider: "antigravity", model: nil, effort: nil, mode: "auto", title: "Scratch ideas") else { return "create failed" }
            guard await wait({ t.summary(d)?.title == "Scratch ideas" }) else { return "title \(t.summary(d)?.title ?? "none")" }
            t.rename(d, "Pricing page")
            guard await wait({ t.summary(d)?.title == "Pricing page" }) else { return "rename" }
            t.archive(d, true)
            guard await wait({ t.summary(d)?.archived == true }) else { return "archive" }
            guard t.threads(in: "\(pid)/\(wid)").first(where: { $0.id == d })?.archived == true else { return "not in the archived group" }
            t.archive(d, false)
            guard await wait({ t.summary(d)?.archived == false }) else { return "restore" }
            t.selected = nil; t.creating = true
            shot("new-thread", transcript: false)
            t.creating = false
            t.delete(d)
            guard await wait({ t.summary(d) == nil }), !t.all.contains(where: { $0.id == d }) else { return "delete" }
            return nil
        }
        await step("the thread list and transcript come back when the app model is opened again on the same data folder") {
            let rows = store(a).rows.count, title = store(a).title, count = t.threads(in: "\(pid)/\(wid)").count
            guard rows > 10, count >= 2 else { return "nothing to compare: rows \(rows), threads \(count)" }
            t.close()
            try? await Task.sleep(nanoseconds: 400_000_000)
            let dir = (CommandLine.arguments.firstIndex(of: "--data-dir")).flatMap { $0 + 1 < CommandLine.arguments.count ? CommandLine.arguments[$0 + 1] : nil }
            let m2 = AppModel(dataDir: dir)
            guard let _ = try? await m2.doOpenProject(folder: repo) else { return "could not open the project again" }
            let t2 = m2.threads
            guard t2.usingFake, await wait({ t2.threads(in: "\(pid)/\(wid)").count == count }) else { return "list has \(t2.threads(in: "\(pid)/\(wid)").count) of \(count)" }
            let s2 = t2.store(a)
            guard await wait({ s2.loaded }), s2.rows.count == rows, s2.title == title else { return "transcript rows \(s2.rows.count) of \(rows), title \(s2.title)" }
            guard let big2 = Optional(t2.store(big)), await wait(20, { big2.loaded && big2.itemCount >= 2100 }) else { return "the big thread did not come back" }
            t2.close()
            return nil
        }
        await step("every transcript render shows text (none is blank)") {
            blank.isEmpty ? nil : blank.joined(separator: "; ")
        }
        print(failures == 0 ? "threadstest: all steps passed" : "threadstest: \(failures) step(s) failed")
        model.shutdown()
        exit(failures == 0 ? 0 : 1)
    }
}
