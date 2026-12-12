import AppKit
import Foundation

/// `--boardstest <dir>`: Boards, Overview and Build through the app's model against the core's fake Boards server, a fake
/// `gh` and the stand-in `claude` (never the real services or CLIs). The folder is made here: a bare remote and a clone.
@MainActor
struct BoardsTest {
    let model: AppModel
    let dir: String
    let screenshot: String?
    nonisolated(unsafe) static var server: FakeBoardsServer?

    static func sh(_ cwd: String, _ args: [String]) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        p.arguments = ["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"] + args
        p.currentDirectoryURL = URL(fileURLWithPath: cwd)
        p.standardOutput = FileHandle.nullDevice; p.standardError = FileHandle.nullDevice
        try? p.run(); p.waitUntilExit()
    }

    /// Before the model exists: the fake Boards, the fake gh on PATH, the repository.
    static func prepare(dir: String) -> String {
        let fm = FileManager.default
        try? fm.removeItem(atPath: dir)
        try? fm.createDirectory(atPath: dir + "/bin", withIntermediateDirectories: true)
        let gh = """
        #!/bin/sh
        state="$(dirname "$0")/pr-state"
        case "$1 $2" in
          "pr view")
            if [ ! -f "$state" ]; then echo 'no pull requests found' >&2; exit 1; fi
            echo '{"number":7,"url":"https://github.com/acme/app/pull/7","title":"Pricing","state":"'"$(cat "$state")"'","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}]}' ;;
          "pr create") echo OPEN > "$state"; echo "https://github.com/acme/app/pull/7" ;;
          *) echo "unexpected: $*" >&2; exit 2 ;;
        esac
        """
        try? gh.write(toFile: dir + "/bin/gh", atomically: true, encoding: .utf8)
        chmod(dir + "/bin/gh", 0o755)
        setenv("PATH", dir + "/bin:" + (ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"), 1)
        sh(dir, ["init", "-q", "--bare", "-b", "main", "remote.git"])
        sh(dir, ["clone", "-q", "remote.git", "acme-app"])
        let repo = dir + "/acme-app"
        try? "<!doctype html><title>Acme</title><h1>Acme</h1>".write(toFile: repo + "/index.html", atomically: true, encoding: .utf8)
        try? "{\"name\":\"acme\"}".write(toFile: repo + "/package.json", atomically: true, encoding: .utf8)
        sh(repo, ["add", "."]); sh(repo, ["commit", "-q", "-m", "init"]); sh(repo, ["push", "-q", "-u", "origin", "main"])
        let s = FakeBoardsServer.start()
        server = s
        setenv("PYRO_BOARDS_URL", s.url(), 1)
        setenv("PYRO_BOARDS_TOKEN", s.token(), 1)
        return repo
    }

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        let repo = dir + "/acme-app"
        guard let fake = Self.server else { print("boardstest: no fake server"); exit(3) }
        print("boardstest: fake Boards at \(fake.url()) (never the real service), repo \(repo)")
        var failures = 0
        func step(_ name: String, _ body: () async throws -> String?) async {
            do { if let p = try await body() { failures += 1; print("FAIL \(name): \(p)") } else { print("PASS \(name)") } }
            catch { failures += 1; print("FAIL \(name): \(boardsWords(error))") }
        }
        func wait(seconds: Double = 30, _ cond: () -> Bool) async -> Bool {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if cond() { return true }; try? await Task.sleep(nanoseconds: 150_000_000) }
            return cond()
        }
        let b = model.boards
        var pid = ""
        var wsPath = ""
        func writes(_ s: String) -> Bool { fake.writes().contains { $0.contains(s) } }
        func snap(_ name: String, _ tab: StudioTab) async {
            guard let dir = screenshot else { return }
            model.tab = tab
            await snapshot(dir + "/" + name + ".png")
        }

        await step("PKCE and the sign-in URL (no network)") {
            guard BoardsOAuth.challenge(for: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk") == "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM" else { return "RFC 7636 vector differs" }
            let (v, c) = BoardsOAuth.pkce()
            guard v.count >= 43, c == BoardsOAuth.challenge(for: v), !v.contains("="), !v.contains("+") else { return "verifier \(v)" }
            let e = BoardsOAuth.endpoints()
            let u = BoardsOAuth.authorizeURL(e, clientId: "client-1", challenge: c, state: "st")
            let q = URLComponents(url: u, resolvingAgainstBaseURL: false)?.queryItems ?? []
            func val(_ n: String) -> String? { q.first { $0.name == n }?.value }
            guard u.host == "boards.povio.dev", val("code_challenge_method") == "S256", val("code_challenge") == c, val("scope") == "boards:read boards:write", val("redirect_uri") == BoardsOAuth.redirect, val("response_type") == "code", val("state") == "st" else { return "url \(u)" }
            guard BoardsOAuth.parseCallback(URL(string: "pyro-studio://oauth/callback?code=abc&state=st")!, expectedState: "st") == "abc", BoardsOAuth.parseCallback(URL(string: "pyro-studio://oauth/callback?code=abc&state=other")!, expectedState: "st") == nil else { return "callback parsing" }
            let body = String(data: BoardsOAuth.tokenRequest(e, clientId: "c", code: "a b", verifier: v).httpBody ?? Data(), encoding: .utf8) ?? ""
            return body.contains("grant_type=authorization_code") && body.contains("code=a%20b") && body.contains("code_verifier=\(v)") ? nil : body
        }
        await step("open project, link the board") {
            let p = try await model.doOpenProject(folder: repo)
            pid = p.id
            _ = try await offMain { [core = model.core] in try core.setDevCommand(id: p.id, command: "python3 -m http.server {port} --bind 127.0.0.1") }
            model.reloadProjects()
            await model.open(project: p.id)
            b.attachIfNeeded()
            b.me(fake.meJson())
            await b.load()
            guard !b.boardList.isEmpty else { return "no boards listed: \(b.error ?? "")" }
            await b.linkBoard(b.boardList[0])
            return b.isLinked && b.link["key"].s == "PYRO" ? nil : "link \(b.link.text()) \(b.error ?? "")"
        }
        await step("Overview lists the cards with workspace state") {
            await b.reload()
            let cards = b.overview["cards"].a
            guard cards.count == 5 else { return "\(cards.count) cards: \(b.error ?? "")" }
            guard cards.allSatisfy({ !$0["workspace"].exists }) else { return "a card has a workspace already" }
            guard b.overview["groups"].a.map({ $0["name"].s }).contains("In progress") else { return "groups \(b.overview["groups"].a.map { $0["name"].s })" }
            return nil
        }
        await step("Start work sheet: the ticket picker searches the linked board's cards by key and title") {
            let cards = b.overview["cards"].a
            let byKey = StartWorkDialog.ticketMatches(cards, "PYRO-2").map { $0["key"].s }
            guard byKey.first == "PYRO-2" else { return "by key: \(byKey)" }
            let t = cards.first!["title"].s
            let byTitle = StartWorkDialog.ticketMatches(cards, String(t.prefix(5)).lowercased()).map { $0["key"].s }
            guard byTitle.contains(cards.first!["key"].s) else { return "by title: \(byTitle)" }
            guard StartWorkDialog.ticketMatches(cards, "zzzz-no-such").isEmpty, StartWorkDialog.ticketMatches(cards, "").count == min(6, cards.count) else { return "empty/none cases" }
            if let dir = screenshot { renderOffscreen(StartWorkDialog(model: model, carryBase: false, ticket: "PYRO"), size: CGSize(width: 560, height: 600), to: dir + "/start-work-linked.png") }
            return nil
        }
        await step("saying no to the consent question is remembered: moves off, not asked again, the switch turns them on") {
            await b.startWork(card: "PYRO-2")
            guard case .confirm(let c)? = model.dialog, let no = c.onCancel else { return "no consent question with a way to decline: \(String(describing: model.dialog))" }
            await no()
            model.dialog = nil
            guard !b.movesEnabled else { return "moves are still on after no" }
            guard fake.columnOf(card: "PYRO-2") == "c-todo" else { return "the card moved after no" }
            guard let w = b.workspace(of: "PYRO-2") else { return "no workspace for PYRO-2" }
            _ = await model.moveCard("share", w)
            guard model.dialog == nil else { return "asked again after no" }
            b.setMoves(project: b.project ?? "", on: true)
            guard b.movesEnabled, b.moveConfig(project: b.project ?? "")?.config["consent"] as? Bool != true else { return "the switch did not turn moves on without consent" }
            try await model.doDiscard(w, confirm: true)
            await model.settleHooks()
            return nil
        }
        await step("Start work on a card asks first, then moves it, assigns it, links the branch, and offers Undo") {
            await b.startWork(card: "PYRO-1")
            guard case .confirm(let c)? = model.dialog, c.message.contains("Studio will move cards on") else { return "no consent question: \(String(describing: model.dialog)) \(model.alert?.message ?? "")" }
            if fake.columnOf(card: "PYRO-1") != "c-todo" { return "the card moved before the answer" }
            await c.run()
            model.dialog = nil
            await b.reload()
            guard fake.columnOf(card: "PYRO-1") == "c-doing" else { return "column \(fake.columnOf(card: "PYRO-1"))" }
            let card = J(text: fake.cardJson(card: "PYRO-1"))
            guard card["assignees"].a.contains(where: { $0["name"].s == "Ana Novak" }) else { return "not assigned: \(card.text())" }
            guard card["branch"].s.hasPrefix("studio/"), card["customFields"]["Branch"].s.hasPrefix("studio/") else { return "branch not linked: \(card.text())" }
            guard model.toastAction?.label == "Undo", model.toast?.contains("moved") == true else { return "toast \(model.toast ?? "none")" }
            wsPath = b.workspace(of: "PYRO-1")?.path ?? ""
            return wsPath.isEmpty ? "no workspace path" : nil
        }
        await step("a Robodev plan lands in Waiting for you and Approve plan answers it") {
            fake.agentPostsPlan(card: "PYRO-1", plan: "1. Add the annual toggle to the pricing page\n2. Show 20% off")
            await b.reload()
            guard b.overview["waiting"].a.contains(where: { $0["kind"].s == "plan_approval" && $0["card"].s == "PYRO-1" }) else { return "waiting: \(b.overview["waiting"].text())" }
            await snap("overview-waiting", .overview)
            await b.open(card: "PYRO-1")
            await snap("build-chat-plan", .build)
            guard b.timeline.contains(where: { $0["kind"].s == "plan" }) else { return "no plan in the timeline" }
            await b.agent("approve_plan")
            await b.reload()
            return b.overview["waiting"].a.contains(where: { $0["kind"].s == "plan_approval" }) ? "still waiting; writes \(fake.writes())" : nil
        }
        await step("Save and Share: card in review, PR linked, events in order") {
            try? FileManager.default.createDirectory(atPath: wsPath + "/src", withIntermediateDirectories: true)
            try "export const Pricing = () => 'annual toggle'\n".write(toFile: wsPath + "/src/Pricing.tsx", atomically: true, encoding: .utf8)
            try? FileManager.default.createDirectory(atPath: wsPath + "/app/pricing", withIntermediateDirectories: true)
            try "export default function Page() { return null }\n".write(toFile: wsPath + "/app/pricing/page.tsx", atomically: true, encoding: .utf8)
            try "export const Footer = () => 'links'\n".write(toFile: wsPath + "/src/Footer.tsx", atomically: true, encoding: .utf8)
            await model.reload(pid)
            guard let w = model.current else { return "no workspace" }
            _ = try await model.doSave(w, message: "Pricing and footer")
            guard let w2 = model.current else { return "no workspace" }
            let pr = try await model.doShare(w2, title: "Pricing", body: nil, draft: false)
            await model.settleHooks()
            await b.reload()
            guard fake.columnOf(card: "PYRO-1") == "c-review" else { return "column \(fake.columnOf(card: "PYRO-1")); PR #\(pr.number)" }
            guard fake.cardJson(card: "PYRO-1").contains("pull/7") else { return "PR not linked: \(fake.cardJson(card: "PYRO-1"))" }
            await b.loadItem("PYRO-1")
            guard b.items.filter({ $0["key"].s == "PYRO-1" }).count == 1, b.local["rows"].a.filter({ $0["key"].s == "PYRO-1" }).count == 1 else { return "PYRO-1 is not exactly one work item row: \(b.items.map { $0["key"].s })" }
            let kinds = b.timeline.filter { $0["source"].s == "studio" }.map { $0["kind"].s }
            guard let s = kinds.firstIndex(of: "saved"), let h = kinds.firstIndex(of: "shared"), s < h else { return "events \(kinds)" }
            return nil
        }
        await step("a card comment and a local-agent message join the timeline") {
            await b.send(to: ["to": "comment"], text: "Ready for review")
            guard writes("create_comment") else { return "no comment write: \(fake.writes())" }
            let t = try await model.assistant.askHere(provider: .claudeCode, text: "EDIT the heading")
            guard await wait(seconds: 60, { model.assistant.thread(t.id)?.status == .idle && (model.assistant.thread(t.id)?.messages.count ?? 0) > 2 }) else { return "thread did not finish" }
            await b.send(to: ["to": "local", "thread": t.id], text: "and the footer too")
            guard await wait(seconds: 60, { model.assistant.thread(t.id)?.status == .idle }) else { return "second message did not finish" }
            await b.loadItem("PYRO-1")
            let sources = Set(b.timeline.map { $0["source"].s })
            return sources.isSuperset(of: ["comment", "local", "robodev", "studio"]) ? nil : "sources \(sources)"
        }
        await step("brief edit, then a sync conflict resolved with Mine") {
            guard b.brief.exists else { return "no brief" }
            var md = b.briefMarkdown
            md += "\n## Out of scope\n- Gift cards\n"
            await b.saveBrief(md)
            fake.teammateEditsDescription(card: "PYRO-1", html: "<p>A teammate rewrote this.</p>")
            await b.reload()
            let r = await b.syncBrief()
            guard r == "conflict", b.syncConflict != nil else { return "outcome \(r)" }
            await b.resolveBrief("mine")
            return fake.cardJson(card: "PYRO-1").contains("Gift cards") ? nil : "card: \(fake.cardJson(card: "PYRO-1"))"
        }
        await step("a plan with one table gives the SQL preview") {
            let plan: [String: Any] = [
                "card": "PYRO-1", "status": "draft",
                "changes": [["id": "c1", "kind": "component", "target": "src/Pricing.tsx", "description": "Annual toggle", "status": "planned", "commits": [], "states": [], "criteria": [], "effects": []]],
                "database": ["dialect": "postgres", "tables": [["name": "prices", "action": "create", "columns": [["name": "id", "ty": "uuid", "action": "create", "nullable": false, "primary_key": true, "unique": false], ["name": "annual_cents", "ty": "int", "action": "create", "nullable": true, "primary_key": false, "unique": false]]]]],
                "screens": [],
            ]
            await b.savePlan(plan)
            guard b.plan.exists, b.sql.contains("CREATE TABLE"), b.sql.contains("annual_cents") else { return "sql: \(b.sql) \(b.error ?? "")" }
            b.tab = .plan
            b.planSection = 1
            await snap("build-plan-sql", .build)
            return nil
        }
        await step("Compare shows one built change and one drift entry") {
            b.tab = .compare
            await b.loadItem("PYRO-1")
            let v = b.compare["verdicts"].a
            guard v.count == 1, v[0]["detected"].s == "built" else { return "verdicts \(b.compare.text())" }
            guard b.compare["extra"].a.contains(where: { $0["path"].s.contains("Footer") }) else { return "extra \(b.compare["extra"].text())" }
            // The sidebar rows come from `reload()` (the 5 s timer or a board change): ask for a fresh one instead of reading whichever the last was.
            await b.reload()
            let side = b.items.first { $0["key"].s == "PYRO-1" }
            guard let planned = side?["plan"], planned[0].i == b.compare["done"].i, planned[1].i == b.compare["total"].i, b.planProgress["PYRO-1"]?.0 == b.compare["done"].i else { return "sidebar plan \(side?["plan"].text() ?? "none") disagrees with Compare \(b.compare["done"].i) of \(b.compare["total"].i)" }
            await snap("build-compare-drift", .build)
            b.tab = .map
            await b.loadItem("PYRO-1")
            await snap("build-map", .build)
            return b.map["nodes"].a.isEmpty ? "map has no nodes (no routes in this repo): \(b.map.text())" : nil
        }
        await step("Park puts the card back in To do") {
            guard let w = b.workspace(of: "PYRO-1") else { return "no workspace" }
            try await model.doPark(w, .save)
            await model.settleHooks()
            return fake.columnOf(card: "PYRO-1") == "c-todo" ? nil : "column \(fake.columnOf(card: "PYRO-1"))"
        }
        await step("with moves off, Discard does not touch the card") {
            guard let w = b.workspace(of: "PYRO-1") else { return "no workspace" }
            try await model.doResume(w, devServer: false)
            await model.settleHooks()
            guard fake.columnOf(card: "PYRO-1") == "c-doing" else { return "resume left it in \(fake.columnOf(card: "PYRO-1"))" }
            _ = try await model.assistant.perform("boards.set_moves_enabled", ["board": "PYRO", "enabled": false])
            guard let fresh = b.workspace(of: "PYRO-1") else { return "no workspace after resume" }
            try await model.doDiscard(fresh, confirm: true)
            await model.settleHooks()
            return fake.columnOf(card: "PYRO-1") == "c-doing" ? nil : "the card moved to \(fake.columnOf(card: "PYRO-1"))"
        }
        await step("offline: the server goes away, the model shows the offline banner state") {
            fake.stop()
            await b.reload()
            return !b.online ? nil : "still online; error \(b.error ?? "none"), message \(b.offlineMessage ?? "none")"
        }
        print(failures == 0 ? "boardstest: all steps passed" : "boardstest: \(failures) step(s) failed")
        exit(failures == 0 ? 0 : 1)
    }

    @MainActor func snapshot(_ path: String) async {
        try? FileManager.default.createDirectory(atPath: (path as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
        try? await Task.sleep(nanoseconds: 700_000_000)
        guard let win = NSApp.windows.first(where: { $0.isVisible }), let view = win.contentView else { return }
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
        view.cacheDisplay(in: view.bounds, to: rep)
        if let data = rep.representation(using: .png, properties: [:]) { try? data.write(to: URL(fileURLWithPath: path)); print("  screenshot \(path) (offscreen cacheDisplay)") }
    }
}
