import AppKit
import Foundation
import SwiftUI

/// `--localbuildtest <repo> [--data-dir d] [--screenshot dir]`: Build and Overview with no Boards at all (the saved sign-in is
/// never read), through the app's model with the stand-in `claude`. A workspace is a work item; its brief, plan and Compare come
/// from `.pyro-studio/work/<key>/`; an agent's destructive action waits in "Waiting for you" until Approve; Overview rows say
/// unsaved and ahead. Renders Build and Overview offscreen into the screenshot folder.
@MainActor
struct LocalBuildTest {
    let model: AppModel
    let repo: String
    let shots: String?

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        print("localbuildtest: starting on \(repo) (no Boards)")
        var failures = 0
        func step(_ name: String, _ body: () async throws -> String?) async {
            do { if let p = try await body() { failures += 1; print("FAIL \(name): \(p)") } else { print("PASS \(name)") } }
            catch { failures += 1; print("FAIL \(name): \(boardsWords(error))") }
        }
        func wait(seconds: Double = 60, _ cond: () -> Bool) async -> Bool {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if cond() { return true }; try? await Task.sleep(nanoseconds: 150_000_000) }
            return cond()
        }
        func shot(_ name: String, _ tab: StudioTab, width: CGFloat = 1280) {
            guard let dir = shots else { return }
            try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
            model.tab = tab
            let panel = ai.panelOpen; ai.panelOpen = false
            defer { ai.panelOpen = panel }
            renderOffscreen(ShellRoot(model: model), size: CGSize(width: width, height: 800), to: "\(dir)/\(name)-\(Int(width)).png")
            print("  render \(dir)/\(name)-\(Int(width)).png")
        }
        let b = model.boards
        let ai = model.assistant
        var pid = "", key = "", wsPath = ""

        await step("no Boards: signed out, nothing linked, and Overview and Build still open") {
            let p = try await model.doOpenProject(folder: repo)
            pid = p.id
            _ = try await offMain { [core = model.core] in try core.setDevCommand(id: p.id, command: "python3 -m http.server {port} --bind 127.0.0.1") }
            model.reloadProjects()
            await model.open(project: p.id)
            b.attachIfNeeded()
            await b.load()
            guard !b.signedIn, !b.isLinked else { return "signedIn \(b.signedIn), linked \(b.isLinked)" }
            guard b.items.isEmpty, b.local["rows"].a.isEmpty else { return "items before any work: \(b.items.count)" }
            shot("local-overview-empty", .overview)
            return nil
        }
        await step("Build lists a workspace as a work item (key = workspace id, no card)") {
            let w = try await model.doStart(StartWork(title: "Local pricing", ticket: nil, parent: nil, carryBaseEdits: false, startDevServer: false))
            wsPath = w.path ?? ""
            await model.reload(pid)
            await b.load()
            guard b.items.count == 1, let it = b.items.first else { return "items \(b.items.count)" }
            key = it["key"].s
            guard it["workspace"].s == w.id, key == w.id, it["card"].exists, !it["card"].b else { return "item \(it.text())" }
            await b.open(card: key)
            guard b.selected == key, b.workspace(of: key)?.id == w.id, !b.hasCard(key) else { return "selected \(b.selected ?? "none")" }
            return nil
        }
        await step("a brief is saved and reloaded from .pyro-studio/work/<KEY>/brief.md") {
            await b.saveBrief("# Local pricing\n\n## Problem\nPrices are hard to find.\n\n## Acceptance criteria\n- [x] Toggle exists\n- [ ] Shows 20% off\n")
            let file = "\(wsPath)/.pyro-studio/work/\(key.uppercased())/brief.md"
            guard FileManager.default.fileExists(atPath: file) else { return "no file at \(file)" }
            b.brief = J(nil)
            await b.loadItem(key)
            guard b.brief["brief"]["problem"].s.contains("hard to find"), b.brief["brief"]["criteria"].a.count == 2, b.brief["brief"]["criteria"][0]["done"].b else { return "brief \(b.brief.text())" }
            let sync = await b.syncBrief()
            guard sync.isEmpty else { return "Sync with a card must not run without one: \(sync)" }
            b.tab = .brief
            shot("local-build-brief", .build)
            return nil
        }
        await step("a plan with one change and one table gives the SQL preview") {
            let plan: [String: Any] = [
                "card": key, "status": "draft",
                "changes": [["id": "c1", "kind": "component", "target": "src/Pricing.tsx", "description": "Annual toggle", "status": "planned", "commits": [], "states": [], "criteria": [], "effects": []]],
                "database": ["dialect": "postgres", "tables": [["name": "prices", "action": "create", "columns": [["name": "id", "ty": "uuid", "action": "create", "nullable": false, "primary_key": true, "unique": false], ["name": "annual_cents", "ty": "int", "action": "create", "nullable": true, "primary_key": false, "unique": false]]]]],
                "screens": [],
            ]
            await b.savePlan(plan)
            guard b.plan.exists, b.sql.contains("CREATE TABLE"), b.sql.contains("annual_cents") else { return "sql: \(b.sql) \(b.error ?? "")" }
            b.tab = .plan; b.planSection = 1
            shot("local-build-plan-sql", .build)
            return nil
        }
        await step("Compare shows the planned change built and a commit that is not in the plan as drift") {
            try? FileManager.default.createDirectory(atPath: wsPath + "/src", withIntermediateDirectories: true)
            try "export const Pricing = () => 'annual toggle'\n".write(toFile: wsPath + "/src/Pricing.tsx", atomically: true, encoding: .utf8)
            try "export const Footer = () => 'links'\n".write(toFile: wsPath + "/src/Footer.tsx", atomically: true, encoding: .utf8)
            await model.reload(pid)
            guard let w = b.workspace(of: key) else { return "no workspace" }
            _ = try await model.doSave(w, message: "Pricing and footer")
            b.tab = .compare
            await b.loadItem(key)
            let v = b.compare["verdicts"].a
            guard v.count == 1, v[0]["detected"].s == "built" else { return "verdicts \(b.compare.text()) \(b.error ?? "")" }
            guard b.compare["extra"].a.contains(where: { $0["path"].s.contains("Footer") }) else { return "extra \(b.compare["extra"].text())" }
            let side = b.items.first { $0["key"].s == key }
            guard let planned = side?["plan"], planned[0].i == b.compare["done"].i, planned[1].i == b.compare["total"].i, b.planProgress[key]?.0 == b.compare["done"].i else { return "sidebar plan \(side?["plan"].text() ?? "none") disagrees with Compare \(b.compare["done"].i) of \(b.compare["total"].i)" }
            shot("local-build-compare", .build)
            return nil
        }
        await step("Chat: a local agent's messages join the timeline, and the recipients are the local agent only") {
            let t = try await ai.askHere(provider: .claudeCode, text: "EDIT the heading")
            guard await wait({ ai.thread(t.id)?.status == .idle && (ai.thread(t.id)?.messages.count ?? 0) > 2 }) else { return "thread status \(String(describing: ai.thread(t.id)?.status))" }
            await b.loadItem(key)
            let sources = Set(b.timeline.map { $0["source"].s })
            guard sources.contains("local") else { return "sources \(sources)" }
            guard !b.hasCard(key), b.threads.contains(where: { $0["kind"].s == "local" }) else { return "threads \(b.threads.map { $0.text() })" }
            b.tab = .chat
            shot("local-build-chat", .build)
            return nil
        }
        await step("an agent's destructive action appears in Waiting for you; Overview rows say unsaved and ahead; Approve releases it") {
            guard let thread = ai.threads.first?.id else { return "no thread" }
            let box = AssistantTest.Box()
            let task = Task { () -> String in
                do { box.value = try await ai.perform("discard_changes", ["confirm": true], actor: .agent(thread: thread)); return "done" } catch { return "error: \(actionWords(error))" }
            }
            guard await wait(seconds: 20, { !ai.approvals.isEmpty }) else { return "no approval appeared" }
            await b.loadLocal()
            let w = b.local["waiting"].a
            guard let item = w.first(where: { $0["kind"].s == "agent_approval" }), item["approval"].exists else { return "waiting \(b.local["waiting"].text())" }
            let row = b.local["rows"].a.first { $0["key"].s == key } ?? J(nil)
            guard row["state"]["unsaved_files"].i >= 1, row["state"]["ahead"].i >= 1 else { return "row \(row.text())" }
            shot("local-overview-waiting", .overview)
            if let a = ai.approvals.first { ai.approve(a) }
            let r = await task.value
            guard r == "done" else { return r }
            await b.loadLocal()
            let left = b.local["waiting"].a.contains { $0["kind"].s == "agent_approval" }
            guard !left else { return "still waiting" }
            let html = (try? String(contentsOfFile: wsPath + "/index.html", encoding: .utf8)) ?? ""
            return html.contains("Hello Studio") ? "approved, but the edit was not discarded" : nil
        }
        await step("a ticket workspace files under the card's folder key, so a card later joins the same row") {
            let w = try await model.doStart(StartWork(title: "Ticketed", ticket: "ACME-9", parent: nil, carryBaseEdits: false, startDevServer: false))
            await model.reload(pid)
            await b.loadLocal()
            let rows = b.items.filter { $0["workspace"].s == w.id }
            guard rows.count == 1, rows[0]["key"].s == "ACME-9" else { return "rows \(rows.map { $0.text() })" }
            await b.open(card: "ACME-9")
            await b.saveBrief("# Ticketed\n")
            let file = "\(w.path ?? "")/.pyro-studio/work/ACME-9/brief.md"
            guard FileManager.default.fileExists(atPath: file) else { return "no \(file)" }
            shot("local-build-two-items", .build)
            return nil
        }
        await step("Build > Map: clicking a screen opens Design at that route; the Live frames navigate and the States keep the server's address") {
            guard let w = b.workspace(of: key) else { return "no workspace" }
            await model.select(w)
            _ = try await offMain { [core = model.core, pid] in try core.startDevServer(project: pid, workspace: w.id) }
            guard await wait(seconds: 40, { model.current?.devServer.status == .running && model.design != nil }), let base = model.current?.devServer.url else { return "no dev server or canvas" }
            try? FileManager.default.createDirectory(atPath: wsPath + "/pricing", withIntermediateDirectories: true)
            try "<!doctype html><title>Pricing</title><h1>Pricing page</h1>".write(toFile: wsPath + "/pricing/index.html", atomically: true, encoding: .utf8)
            model.tab = .build
            let node = J(["id": "/pricing/", "label": "/pricing/", "kind": "route"])
            guard let went = model.openMapNode(node) else { return "no address" }
            guard model.tab == .design, went == (base.hasSuffix("/") ? String(base.dropLast()) : base) + "/pricing/" else { return "tab \(model.tab), went to \(went)" }
            guard let d = model.design, let live = d.slots.last, let studio = d.studio else { return "no Live frame" }
            let ok = await wait(seconds: 30) { ((try? studio.eval(frame: live.id, source: "location.pathname")) ?? "").contains("/pricing/") }
            let at = (try? studio.eval(frame: live.id, source: "location.pathname")) ?? "?"
            guard ok, d.url == went else { return "frame is at \(at), design url \(d.url)" }
            if let dir = shots { renderOffscreen(ShellRoot(model: model), size: CGSize(width: 1280, height: 800), to: "\(dir)/local-map-opened-1280.png"); print("  render \(dir)/local-map-opened-1280.png") }
            return nil
        }
        print(failures == 0 ? "localbuildtest: all steps passed" : "localbuildtest: \(failures) step(s) failed")
        model.shutdown()
        exit(failures == 0 ? 0 : 1)
    }
}
