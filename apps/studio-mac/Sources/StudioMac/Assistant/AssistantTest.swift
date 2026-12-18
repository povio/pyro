import AppKit
import Foundation

/// `--assistanttest <repo>`: the assistant's round through the app's model with a stand-in `claude` (never a real
/// provider): a thread streams into the model, an agent's destructive action waits for Approve, the Swift host answers
/// `get_selection`, and a two-variant ask makes two child workspaces of which one is kept and one discarded.
/// The repo has an `origin`. `--screenshot <dir>` also saves the spotlight and the finished thread.
@MainActor
struct AssistantTest {
    let model: AppModel
    let repo: String
    let screenshot: String?

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        print("assistanttest: starting on \(repo)")
        let claude = Self.prepareEnvironment()

        var failures = 0
        func step(_ name: String, _ body: () async throws -> String?) async {
            do {
                if let p = try await body() { failures += 1; print("FAIL \(name): \(p)") } else { print("PASS \(name)") }
            } catch { failures += 1; print("FAIL \(name): \(actionWords(error))") }
        }
        func wait(seconds: Double = 60, _ cond: () -> Bool) async -> Bool {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if cond() { return true }; try? await Task.sleep(nanoseconds: 150_000_000) }
            return false
        }
        let ai = model.assistant
        var pid = "", wid = "", wsPath = ""
        var thread = ""

        await step("open project, start work and the dev server") {
            let p = try await model.doOpenProject(folder: repo)
            pid = p.id
            _ = try await offMain { [core = model.core] in try core.setDevCommand(id: p.id, command: "python3 -m http.server {port} --bind 127.0.0.1") }
            model.reloadProjects()
            await model.open(project: p.id)
            let w = try await model.doStart(StartWork(title: "Assistant test", ticket: nil, parent: nil, carryBaseEdits: false, startDevServer: true))
            wid = w.id
            wsPath = w.path ?? ""
            try "<!doctype html><title>t</title><h1 id=\"title\">Hello</h1><p>body</p>".write(toFile: wsPath + "/index.html", atomically: true, encoding: .utf8)
            _ = try await model.doSave(w, message: "page")
            let up = await wait { model.current?.devServer.status == .running }
            guard up, let d = Optional(await wait(seconds: 30) { model.design != nil }), d else { return "dev server \(String(describing: model.current?.devServer.status)); canvas \(model.design != nil)" }
            // The race this removes: the dev server (python http.server) is up before the test writes index.html, so
            // the canvas could load the directory listing (an <h1> without the id) and the selection steps later found
            // that page. Load the page again now that the file is there, and wait for it to be the one on show.
            guard let d = model.design else { return "no canvas" }
            d.reload(url: d.url)
            guard await wait(seconds: 60, { d.status == d.url && !d.slots.isEmpty }) else { return "the canvas did not finish loading: \(d.status)" }
            return nil
        }
        await step("providers are detected without running a model") {
            await ai.detect()
            guard ai.status(.claudeCode)?.path == claude else { print("assistanttest: ABORT the app is not using the stand-in claude (\(ai.status(.claudeCode)?.path ?? "none")); no ask was made"); exit(3) }
            guard ai.providers.count == 2 else { return "providers: \(ai.providers.map(\.detail))" }
            print("  " + ai.providers.map { String($0.detail.prefix(80)) }.joined(separator: " | "))
            return nil
        }
        await step("a thread's events arrive in the model") {
            let t = try await ai.askHere(provider: .claudeCode, text: "EDIT the heading")
            thread = t.id
            guard await wait({ ai.thread(thread)?.status == .idle && (ai.thread(thread)?.messages.count ?? 0) > 2 }) else { return "status \(String(describing: ai.thread(thread)?.status)) messages \(ai.thread(thread)?.messages.count ?? -1)" }
            let info = ai.thread(thread)!
            let html = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
            guard info.messages.contains(where: { $0.role == .assistant }), info.messages.contains(where: { $0.role == .tool }) else { return "no assistant or tool messages" }
            guard info.messages.contains(where: { $0.editedPath == "index.html" }) else { return "no file edit link" }
            guard info.costUsd > 0 else { return "no cost reported" }
            return html.contains("Hello Studio") ? nil : "index.html: \(html)"
        }
        await step("an agent's destructive action parks until Approve") {
            let box = Box()
            let task = Task { () -> String in
                do { box.value = try await ai.perform("discard_changes", ["confirm": true], actor: .agent(thread: thread)); return "done" } catch { return "error: \(actionWords(error))" }
            }
            guard await wait(seconds: 20, { !ai.approvals.isEmpty }) else { return "no approval appeared" }
            try? await Task.sleep(nanoseconds: 600_000_000)
            if box.value != nil { return "the action ran before approval" }
            guard let a = ai.approvals.first, a.action == "discard_changes" else { return "approval for \(ai.approvals.first?.action ?? "none")" }
            if let shot = screenshot { MessageRow.expandForTest = true; await snap(ai, shot + "/thread-approval.png"); MessageRow.expandForTest = false }
            ai.approve(a)
            let r = await task.value
            guard r == "done" else { return r }
            let html = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
            return html.contains("Hello Studio") ? "approved, but the edit was not discarded" : (ai.approvals.isEmpty ? nil : "approval still listed")
        }
        await step("the Swift host answers select_element and get_selection") {
            guard await wait(seconds: 30, { (model.design?.slots.count ?? 0) > 0 }) else { return "no canvas frames" }
            let sel = try await ai.perform("select_element", ["selector": "h1"], actor: .agent(thread: thread))
            let got = try await ai.perform("get_selection", [:], actor: .agent(thread: thread))
            guard let o = (try? JSONSerialization.jsonObject(with: Data(got.utf8))) as? [String: Any] else { return "answer: \(got)" }
            guard o["selected"] as? Bool == true, o["tag"] as? String == "h1", o["id"] as? String == "title" else { return "selection: \(got) (select said \(sel))" }
            print("  get_selection -> \(got)")
            let shot = try await ai.perform("screenshot_frame", [:], actor: .user)
            print("  screenshot_frame -> \(shot)")
            let undone = try await ai.perform("undo", [:], actor: .user)
            return undone.contains("ok") ? nil : "undo: \(undone)"
        }
        await step("Save with an edit that cannot be written opens the sheet with the refusal; the spotlight opens") {
            let intents = "[{\"type\":\"set_style\",\"target\":{\"path\":[1,0],\"tag\":\"h1\",\"id\":\"ghost-heading\",\"classes\":[\"not-in-any-file\"],\"data_src\":null,\"source\":null,\"text\":\"A heading no file contains\"},\"property\":\"padding\",\"value\":\"24px\"}]"
            let r = try await ai.perform("apply_edit_intents", ["intents": try JSONSerialization.jsonObject(with: Data(intents.utf8))], actor: .agent(thread: thread))
            guard await wait(seconds: 10, { model.pendingEdits > 0 }) else { return "no pending edit after apply_edit_intents: \(r)" }
            guard let w = model.current else { return "no workspace" }
            await model.save(w)
            guard case .saveEdits = model.dialog else { return "no Save sheet; dialog \(String(describing: model.dialog))" }
            try? await Task.sleep(nanoseconds: 600_000_000)
            if let shot = screenshot { await snap(ai, shot + "/save-sheet.png") }
            if let shot = screenshot, let d = model.design {
                model.dialog = nil
                renderOffscreen(ChangesList(model: d).padding(10), size: CGSize(width: 420, height: 460), to: shot + "/changes-refused.png")
                print("screenshot: \(shot)/changes-refused.png")
                model.dialog = .saveEdits(w)
            }
            model.dialog = nil
            Spotlight.testQuery = "save"
            ai.spotlight = true
            try? await Task.sleep(nanoseconds: 600_000_000)
            if let shot = screenshot { await snap(ai, shot + "/spotlight.png") }
            ai.spotlight = false
            Spotlight.testQuery = ""
            model.design?.editClearAll()
            return nil
        }
        await step("ask_as_variant n=2 makes two child workspaces") {
            if let w = model.ws(wid, in: pid) { _ = try await model.doSave(w, message: "keep going") }
            let runs = try await ai.askVariants(provider: .claudeCode, text: "EDIT as a variant", n: 2)
            guard runs.count == 2 else { return "runs: \(runs.count)" }
            await model.reload(pid)
            let kids = model.list.filter { $0.kind == .variant && $0.parent == wid }
            guard kids.count == 2 else { return "children: \(kids.count)" }
            guard await wait({ runs.allSatisfy { ai.thread($0.thread)?.status == .idle && (ai.thread($0.thread)?.messages.count ?? 0) > 2 } }) else { return "variant threads: \(runs.map { String(describing: ai.thread($0.thread)?.status) })" }
            // Design shows a row of frames per variant, each served by that variant's own dev server.
            guard let d = model.design else { return "no canvas" }
            guard await wait(seconds: 90, { d.variantRows.count == 2 && d.variantRows.allSatisfy { $0.slots.count == 3 } }) else { return "variant rows: \(d.variantRows.count); servers \(kids.map { String(describing: model.ws($0.id, in: pid)?.devServer.status) })" }
            let urls = Set(d.variantRows.map(\.url) + [d.url])
            guard urls.count == 3 else { return "the rows do not have their own servers: \(urls)" }
            guard await wait(seconds: 60, { d.variantRows.flatMap(\.slots).allSatisfy { d.lastSurface[$0.id] != nil } }) else { return "variant frames have no pixels" }
            guard d.allSlots.count == d.slots.count + 6, Set(d.variantSlots.map(\.y)).count == 2 else { return "rows are not laid out below the parent" }
            if let shot = screenshot { model.tab = .design; d.canvas?.fitAll(); await snap(ai, shot + "/variants.png") }
            return nil
        }
        await step("Keep one variant, discard the other") {
            let kids = model.list.filter { $0.kind == .variant && $0.parent == wid }
            guard kids.count == 2 else { return "children: \(kids.count)" }
            let d = model.design
            await ai.discard(kids[1])
            await model.reload(pid)
            guard await wait(seconds: 30, { d?.variantRows.count == 1 && d?.variantRows.first?.id == kids[0].id }) else { return "after Discard the rows are \(d?.variantRows.map(\.title) ?? [])" }
            await ai.keep(kids[0])
            await model.reload(pid)
            guard await wait(seconds: 30, { d?.variantRows.isEmpty == true }) else { return "after Keep the rows are \(d?.variantRows.map(\.title) ?? [])" }
            let left = model.list.filter { $0.kind == .variant && $0.parent == wid }
            guard left.isEmpty else { return "variants left: \(left.map(\.title))" }
            let html = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
            return html.contains("Hello Studio") ? nil : "the kept variant's change is not in the parent: \(html)"
        }
        // Two variants edit the same line differently: the second Keep ends in a conflict and the conflict dialog opens.
        // `abort` gives the update up (the parent is as it was); otherwise the person picks and Continue finishes it.
        func conflictRound(_ label: String, abort: Bool) async throws -> String? {
            guard let parent = model.ws(wid, in: pid) else { return "no parent" }
            _ = try await model.doSave(parent, message: "before \(label)")
            let runs = try await ai.askVariants(provider: .claudeCode, text: "make a variant (\(label))", n: 2)
            await model.reload(pid)
            let kids = model.list.filter { $0.kind == .variant && $0.parent == wid }
            guard kids.count == 2, runs.count == 2 else { return "children: \(kids.count)" }
            guard await wait({ runs.allSatisfy { ai.thread($0.thread)?.status == .idle } }) else { return "variant threads still running" }
            for (i, k) in kids.enumerated() {
                try "<!doctype html><title>t</title><h1 id=\"title\">\(label) \(i + 1)</h1>\n".write(toFile: (k.path ?? "") + "/index.html", atomically: true, encoding: .utf8)
                _ = try await model.doSave(k, message: "\(label) \(i + 1)")
            }
            await ai.keep(kids[0])
            await model.reload(pid)
            guard model.dialog == nil else { return "the first Keep opened a dialog: \(String(describing: model.dialog))" }
            let mid = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
            guard mid.contains("\(label) 1") else { return "the first Keep did not land: \(mid)" }
            await ai.keep(kids[1])
            guard case .conflicts(let cw, let list, _)? = model.dialog, cw.id == wid, !list.isEmpty else { return "no conflict dialog after the second Keep: \(String(describing: model.dialog)) \(model.alert?.message ?? "")" }
            guard model.ws(wid, in: pid)?.conflicts.isEmpty == false else { return "the parent shows no conflicts" }
            if let shot = screenshot, !abort { await snap(ai, shot + "/conflict-dialog.png") }
            if abort {
                try await model.doAbort(cw)
                model.dialog = nil
                let text = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
                guard model.ws(wid, in: pid)?.conflicts.isEmpty == true, text.contains("\(label) 1"), !text.contains("<<<<<<<") else { return "after abort: conflicts \(model.ws(wid, in: pid)?.conflicts.count ?? -1), file \(text)" }
            } else {
                let r = try await model.doResolve(cw, list.map { ($0.path, Resolution.keepMine) })
                model.dialog = nil
                await model.reload(pid)
                let text = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
                guard r.outcome != .conflicts, model.ws(wid, in: pid)?.conflicts.isEmpty == true, !text.contains("<<<<<<<") else { return "after Continue: outcome \(r.outcome), file \(text)" }
            }
            // The variants that did not finish are cleaned up either way.
            for k in model.list.filter({ $0.kind == .variant && $0.parent == wid }) { await ai.discard(k) }
            await model.reload(pid)
            return nil
        }
        await step("a Keep that ends in a conflict opens the conflict dialog and Continue finishes it") { try await conflictRound("conflict-finish", abort: false) }
        await step("a Keep that ends in a conflict can be given up with Abort") { try await conflictRound("conflict-abort", abort: true) }
        await step("the action log has the user's and the agent's actions") {
            let log = ai.core.actionLog(limit: 100)
            let agent = log.filter { if case .agent = $0.actor { return true }; return false }.count
            let user = log.filter { $0.actor == .user }.count
            return agent >= 3 && user >= 1 ? nil : "agent \(agent), user \(user)"
        }
        print(failures == 0 ? "assistanttest: PASS" : "assistanttest: FAIL (\(failures))")
        model.shutdown()
        exit(failures == 0 ? 0 : 1)
    }

    /// Writes the stand-in `claude` and points the app at it. Must run before the app's model exists (its views read the assistant).
    static func prepareEnvironment() -> String {
        // The stand-in: replays the recorded stream of a real run (and makes the edit when asked to EDIT).
        let dir = NSTemporaryDirectory() + "assistanttest-\(getpid())"
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let fixture = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../../../../crates/pyro-studio/tests/fixtures/claude-edit-stream.jsonl").standardized.path
        let script = """
        #!/bin/sh
        prompt="$(cat)"
        case "$prompt" in
          *EDIT*) printf '<h1>Hello Studio</h1>\\n' > index.html ;;
        esac
        sed "s#/private/tmp/cc-probe#$PWD#g" "\(fixture)"
        """
        let claude = dir + "/claude"
        try? script.write(toFile: claude, atomically: true, encoding: .utf8)
        chmod(claude, 0o755)
        setenv("PYRO_STUDIO_CLAUDE", claude, 1)
        setenv("PYRO_STUDIO_MCP", FileManager.default.fileExists(atPath: URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent().appendingPathComponent("studio-mcp").path) ? URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent().appendingPathComponent("studio-mcp").path : "studio-mcp", 1)
        return claude
    }

    final class Box: @unchecked Sendable { var value: String? }

    private func snap(_ ai: AssistantModel, _ path: String) async {
        try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
        if model.dialog == nil { ai.panelOpen = true; if let t = ai.threads.first { ai.openThread = t.id } }
        try? await Task.sleep(nanoseconds: 1_000_000_000)
        renderShell(model, to: path)
    }
}
