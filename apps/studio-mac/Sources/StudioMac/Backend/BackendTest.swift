import AppKit
import Foundation

/// `--backendtest <dir>`: the Robodev project hooks and Backend mode through the app's model against the core's fake Robodev
/// server, a fake `gh`, and a private PostgreSQL cluster under `<dir>/data`. Never the real Robodev or Boards services.
@MainActor
struct BackendTest {
    let model: AppModel
    let dir: String
    let screenshot: String?
    nonisolated(unsafe) static var server: FakeRobodevServer?
    static let fixture: String = {
        var u = URL(fileURLWithPath: #filePath)
        for _ in 0..<6 { u.deleteLastPathComponent() }
        return u.path + "/crates/pyro-studio/tests/fixtures/robodev"
    }()

    static func sh(_ cwd: String, _ args: [String]) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        p.arguments = ["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"] + args
        p.currentDirectoryURL = URL(fileURLWithPath: cwd)
        p.standardOutput = FileHandle.nullDevice; p.standardError = FileHandle.nullDevice
        try? p.run(); p.waitUntilExit()
    }

    static let serverPy = """
    import json, os, sys
    from http.server import BaseHTTPRequestHandler, HTTPServer
    print("DATABASE_URL=" + os.environ.get("DATABASE_URL", "unset"), flush=True)
    class H(BaseHTTPRequestHandler):
        def _send(self, code=200):
            body = json.dumps({"ok": True, "path": self.path}).encode()
            self.send_response(code); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
            print("GET " + self.path + " " + str(code) if self.command == "GET" else self.command + " " + self.path + " " + str(code), flush=True)
        def do_GET(self): self._send()
        def do_POST(self):
            n = int(self.headers.get("Content-Length", 0)); self.rfile.read(n); self._send(201)
        def log_message(self, *a): pass
    HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
    """

    /// The repository (a clone of a bare origin, shaped like a Robodev project), the fake gh, the fake Robodev server.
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
            echo '{"number":7,"url":"https://github.com/acme/app/pull/7","title":"Pinned","state":"'"$(cat "$state")"'","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}]}' ;;
          "pr create") echo OPEN > "$state"; echo "https://github.com/acme/app/pull/7" ;;
          *) echo "unexpected: $*" >&2; exit 2 ;;
        esac
        """
        try? gh.write(toFile: dir + "/bin/gh", atomically: true, encoding: .utf8)
        chmod(dir + "/bin/gh", 0o755)
        setenv("PATH", dir + "/bin:" + (ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"), 1)
        let s = FakeRobodevServer.start()
        server = s
        sh(dir, ["init", "-q", "--bare", "-b", "main", "remote.git"])
        sh(dir, ["clone", "-q", "remote.git", "acme-app"])
        let repo = dir + "/acme-app"
        try? fm.copyItem(atPath: fixture + "/robodev", toPath: repo + "/robodev")
        try? fm.removeItem(atPath: repo + "/robodev/migrations/0001_add_notes_pinned.sql")
        try? "{ \"projectId\": \"prj_demo\", \"apiUrl\": \"\(s.url())\" }".write(toFile: repo + "/robodev/.robodev", atomically: true, encoding: .utf8)
        try? fm.createDirectory(atPath: repo + "/.github/workflows", withIntermediateDirectories: true)
        try? "name: robodev-preview\n".write(toFile: repo + "/.github/workflows/robodev-preview.yml", atomically: true, encoding: .utf8)
        try? serverPy.write(toFile: repo + "/server.py", atomically: true, encoding: .utf8)
        try? "{\"name\":\"acme\"}".write(toFile: repo + "/package.json", atomically: true, encoding: .utf8)
        sh(repo, ["add", "."]); sh(repo, ["commit", "-q", "-m", "init"]); sh(repo, ["push", "-q", "-u", "origin", "main"])
        setenv("PYRO_ROBODEV_TOKEN", s.token(), 1)
        setenv("PYRO_ROBODEV_URL", s.url(), 1)
        return repo
    }

    static func postgresProcesses(_ data: String) -> Int {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/ps")
        p.arguments = ["-axo", "command"]
        let pipe = Pipe()
        p.standardOutput = pipe
        try? p.run()
        let d = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return (String(data: d, encoding: .utf8) ?? "").split(separator: "\n").filter { $0.contains("postgres") && $0.contains(data) }.count
    }

    func run() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        let repo = dir + "/acme-app"
        guard let fake = Self.server else { print("backendtest: no fake server"); exit(3) }
        let bm = model.backendModel
        print("backendtest: fake Robodev at \(fake.url()) (never the real service), repo \(repo), postgres \(bm.postgres)")
        guard bm.postgres else { print("backendtest: no PostgreSQL binaries (initdb, pg_ctl, psql); nothing to test"); exit(2) }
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
        func snap(_ name: String, _ section: BackendSection? = nil) async {
            guard let d = screenshot else { return }
            model.tab = .backend
            if let section { bm.section = section }
            await snapshot(d + "/" + name + ".png")
        }
        var pid = "", a: Workspace?, b: Workspace?
        func dbURL(_ w: Workspace) -> String? {
            let lines = model.output[model.key(pid, w.id)] ?? []
            return lines.last(where: { $0.contains("DATABASE_URL=postgres://") }).flatMap { $0.components(separatedBy: "DATABASE_URL=").last }
        }
        func has(_ ws: String, _ table: String, _ column: String) -> Bool? {
            guard let s = try? bm.core.localSchema(projectKey: pid, workspace: ws) else { return nil }
            return J(text: s)["tables"].a.first { $0["name"].s == table }?["columns"].a.contains { $0["name"].s == column }
        }
        let devCommand = "python3 server.py {port}"

        await step("open the project: detected as a Robodev project") {
            let p = try await model.doOpenProject(folder: repo)
            pid = p.id
            _ = try await offMain { [core = model.core] in try core.setDevCommand(id: p.id, command: devCommand) }
            model.reloadProjects()
            await model.open(project: p.id)
            guard model.isRobodev(pid) else { return "not detected" }
            let j = bm.project
            guard j["layout"].s == "robodev", j["project_id"].s == "prj_demo", j["databases"][0]["tables"].a.map(\.s).sorted() == ["job_runs", "notes"] else { return "project \(j.text())" }
            return nil
        }
        await step("Start work on two workspaces: each its own database, DATABASE_URL in the dev server's environment") {
            a = try await model.doStart(StartWork(title: "Pinned notes", ticket: nil, parent: nil, carryBaseEdits: false, startDevServer: true))
            b = try await model.doStart(StartWork(title: "Tags", ticket: nil, parent: nil, carryBaseEdits: false, startDevServer: true))
            guard let a, let b else { return "no workspaces" }
            guard await wait(seconds: 40, { dbURL(a) != nil && dbURL(b) != nil }) else { return "env not echoed: A \(model.output[model.key(pid, a.id)] ?? []) B \(model.output[model.key(pid, b.id)] ?? [])" }
            guard let ua = dbURL(a), let ub = dbURL(b), ua != ub else { return "urls A \(dbURL(a) ?? "-") B \(dbURL(b) ?? "-")" }
            guard ua.hasSuffix("studio_\(pid.replacingOccurrences(of: "-", with: "_"))_\(a.id.replacingOccurrences(of: "-", with: "_"))") || ua.contains("studio_") else { return "url \(ua)" }
            guard has(a.id, "notes", "text") == true, has(b.id, "notes", "text") == true else { return "databases not built from base" }
            return nil
        }
        await step("schema lists the fixture's tables") {
            guard let a else { return "no A" }
            try await model.doSelect(a.id)
            await bm.refreshAll()
            let names = bm.schema["tables"].a.map { $0["name"].s }.sorted()
            return names == ["job_runs", "notes"] ? nil : "tables \(names): \(bm.error ?? "")"
        }
        await step("a pending migration applied in A leaves B and base untouched") {
            guard let a, let b else { return "no workspaces" }
            let fm = FileManager.default
            let dst = a.path! + "/robodev/migrations/0001_add_notes_pinned.sql"
            try fm.copyItem(atPath: Self.fixture + "/robodev/migrations/0001_add_notes_pinned.sql", toPath: dst)
            // Two tables with foreign keys, in this test's own copy only (the shared fixture is untouched).
            try """
            CREATE TABLE "tags" (
              "id" uuid PRIMARY KEY DEFAULT gen_random_uuid(),
              "name" text NOT NULL
            );
            CREATE TABLE "note_tags" (
              "note_id" uuid NOT NULL REFERENCES "notes" ("id") ON DELETE CASCADE,
              "tag_id" uuid NOT NULL REFERENCES "tags" ("id") ON DELETE CASCADE,
              PRIMARY KEY ("note_id", "tag_id")
            );
            """.write(toFile: a.path! + "/robodev/migrations/0002_add_tags.sql", atomically: true, encoding: .utf8)
            await bm.refreshAll()
            let pending = bm.migrations["rows"].a.filter { $0["status"].s == "pending" }.map { $0["name"].s }
            guard pending == ["0001_add_notes_pinned.sql", "0002_add_tags.sql"] else { return "pending \(pending): \(bm.migrations.text())" }
            await snap("schema-pending", .schema)
            bm.schemaView = 1
            await snap("schema-er", .schema)
            bm.schemaView = 0
            await bm.apply(through: nil, confirm: false)
            guard bm.error == nil else { return bm.error }
            await bm.refreshAll()
            bm.schemaView = 1
            await snap("schema-er-relations", .schema)
            bm.schemaView = 0
            guard has(a.id, "notes", "pinned") == true else { return "A has no pinned column: \(String(describing: has(a.id, "notes", "pinned")))" }
            guard has(b.id, "notes", "pinned") == false else { return "B changed" }
            guard has("main", "notes", "pinned") == false else { return "base changed (\(String(describing: has("main", "notes", "pinned"))))" }
            return bm.migrations["rows"].a.filter { $0["status"].s == "pending" }.isEmpty ? nil : "still pending"
        }
        await step("Park keeps A's database; Resume reattaches it") {
            guard var a else { return "no A" }
            let before = dbURL(a)
            try await model.doPark(a, .save)
            guard has(a.id, "notes", "pinned") == true else { return "park dropped the database" }
            guard let ws = model.list.first(where: { $0.id == a.id }) else { return "no A in list" }
            try await model.doResume(ws, devServer: true)
            a = model.list.first(where: { $0.id == a.id }) ?? a
            self.setA(a)
            guard await wait(seconds: 40, { (self.model.output[self.model.key(pid, a.id)] ?? []).filter { $0.contains("DATABASE_URL=postgres://") }.count >= 2 }) else { return "no second echo after resume" }
            return dbURL(a) == before ? nil : "url changed: \(before ?? "-") -> \(dbURL(a) ?? "-")"
        }
        await step("data on Local: insert, edit, delete, undo") {
            guard let a else { return "no A" }
            try await model.doSelect(a.id)
            bm.table = "notes"
            _ = await bm.edit(["op": "insert", "table": "notes", "values": ["text": "first", "pinned": true]])
            var row = bm.page["rows"][0]
            guard bm.page["total"].i == 1, row["text"].s == "first" else { return "insert: \(bm.page.text()) \(bm.error ?? "")" }
            _ = await bm.edit(["op": "update", "table": "notes", "row": bm.rowKey(row), "column": "text", "value": "edited"])
            row = bm.page["rows"][0]
            guard row["text"].s == "edited" else { return "edit: \(bm.page.text()) \(bm.error ?? "")" }
            await snap("data-edited", .data)
            _ = await bm.edit(["op": "delete", "table": "notes", "row": bm.rowKey(row)])
            guard bm.page["total"].i == 0, bm.undoDepth == 3 else { return "delete: total \(bm.page["total"].i) depth \(bm.undoDepth)" }
            await bm.undo()
            await bm.undo()
            guard bm.page["rows"][0]["text"].s == "first" else { return "undo: \(bm.page.text())" }
            await bm.undo()
            return bm.page["total"].i == 0 ? nil : "undo of insert left \(bm.page["total"].i)"
        }
        await step("a hosted environment refuses an edit with the read-only reason; the console is read-only on a preview") {
            guard let a, let base = try? bm.core.devServerEnv(projectKey: pid, workspace: "main").first?.value else { return "no base url" }
            fake.setConnection(envId: "prj_demo_staging", url: base)
            fake.addPreview(pullRequest: 9, status: "ready")
            fake.setConnection(envId: "prj_demo_pr9", url: base)
            _ = a
            await bm.loadEnvs()
            guard bm.envRows.map({ $0["name"].s }).contains("pr-9") else { return "envs \(bm.envRows.map { $0["name"].s })" }
            await bm.select(env: "staging")
            guard bm.readOnly, bm.readOnlyReason.contains("read-only") else { return "not read-only" }
            bm.table = "notes"
            let err = await bm.edit(["op": "insert", "table": "notes", "values": ["text": "x"]])
            guard let err, err.lowercased().contains("read-only") || err.lowercased().contains("read only") else { return "edit said: \(err ?? "nothing")" }
            await bm.select(env: "pr-9")
            bm.consoleSQL = "DELETE FROM notes"
            await bm.runSQL()
            guard let e2 = bm.error, e2.lowercased().contains("read") else { return "console said: \(bm.error ?? "nothing")" }
            bm.consoleSQL = "SELECT count(*) AS n FROM notes"
            await bm.runSQL()
            guard bm.console["rows"][0][0].s == "0" || !bm.console["rows"].a.isEmpty else { return "select failed: \(bm.error ?? "")" }
            await bm.select(env: "local")
            return nil
        }
        await step("the APIs catalogue lists the fixture's endpoints; Try it hits the local server") {
            await bm.loadAPIs()
            let paths = Set(bm.catalogue["endpoints"].a.map { $0["method"].s + " " + $0["path"].s })
            guard paths.isSuperset(of: ["GET /api/notes", "POST /api/notes", "GET /api/health"]) else { return "paths \(paths.sorted())" }
            await bm.tryIt(method: "GET", path: "/api/health", body: "")
            guard bm.tryResult["status"].i == 200 else { return "try: \(bm.tryResult.text()) \(bm.error ?? "")" }
            await bm.saveRequest(name: "health check", method: "GET", path: "/api/health", body: "")
            return bm.saved.a.contains { $0["name"].s == "health check" } ? nil : "saved \(bm.saved.text())"
        }
        await step("logs receive the dev server's lines") {
            guard let a else { return "no A" }
            bm.section = .logs
            guard await wait(seconds: 20, { _ = (try? self.bm_logs(bm, pid, a.id)); return (try? self.bm_logs(bm, pid, a.id))?.contains("GET /api/health 200") == true }) else { return "lines: \((try? bm_logs(bm, pid, a.id)) ?? "none")" }
            await bm.loadLogs()
            await snap("logs", .logs)
            return bm.logLines.contains { $0["message"].s.contains("/api/health") } ? nil : "model has \(bm.logLines.count) lines"
        }
        await step("an agent's backend.rollback parks for approval, then rebuilds from base") {
            guard let a else { return "no A" }
            let ai = model.assistant
            let box = AssistantTest.Box()
            let task = Task { () -> String in
                do { box.value = try await ai.perform("backend.rollback", ["project": pid, "workspace": a.id], actor: .agent(thread: "t-backend")); return "done" } catch { return "error: \(actionWords(error))" }
            }
            guard await wait(seconds: 20, { !ai.approvals.isEmpty }) else { return "no approval appeared" }
            try? await Task.sleep(nanoseconds: 500_000_000)
            guard box.value == nil else { return "ran before approval" }
            guard let ap = ai.approvals.first, ap.action == "backend.rollback", ap.destructive else { return "approval \(ai.approvals.first?.action ?? "none")" }
            guard has(a.id, "notes", "pinned") == true else { return "rolled back before approval" }
            ai.approve(ap)
            let r = await task.value
            guard r == "done" else { return r }
            return has(a.id, "notes", "pinned") == false ? nil : "approved but not rebuilt"
        }
        await step("backend.schema and backend.query read; backend.query refuses a write") {
            guard let a else { return "no A" }
            let s = J(text: try await model.assistant.perform("backend.schema", ["project": pid, "workspace": a.id]))
            guard s["tables"].a.count == 2 else { return "schema \(s.text())" }
            let q = J(text: try await model.assistant.perform("backend.query", ["project": pid, "workspace": a.id, "sql": "SELECT count(*) AS n FROM notes"]))
            guard q["rows"][0][0].s == "0" else { return "query \(q.text())" }
            do { _ = try await model.assistant.perform("backend.query", ["project": pid, "workspace": a.id, "sql": "DELETE FROM notes"]); return "a write ran" } catch { return actionWords(error).lowercased().contains("read-only") ? nil : actionWords(error) }
        }
        await step("Discard drops B's database") {
            guard let b else { return "no B" }
            try await model.doDiscard(b, confirm: true)
            return (try? bm.core.localSchema(projectKey: pid, workspace: b.id)) == nil ? nil : "B's database is still there"
        }
        await step("Share with the fake gh waits for pr-N; the preview URL shows in the model") {
            guard let a else { return "no A" }
            try "// pinned\n".write(toFile: a.path! + "/pinned.txt", atomically: true, encoding: .utf8)
            await model.reload(pid)
            let fresh = model.list.first(where: { $0.id == a.id }) ?? a
            _ = try await model.doSave(fresh, message: "Pinned notes")
            let w2 = model.list.first(where: { $0.id == a.id }) ?? a
            Task { try? await Task.sleep(nanoseconds: 4_000_000_000); fake.addPreview(pullRequest: 7, status: "ready") }
            let pr = try await model.doShare(w2, title: "Pinned notes", body: nil, draft: false)
            await model.settleHooks()
            guard pr.number == 7 else { return "PR \(pr.number)" }
            let r = bm.previews[a.id]
            guard let r, r["url"].s.contains("pr-7") else { return "preview \(bm.previews[a.id]?.text() ?? "none")" }
            guard fake.requests().contains(where: { $0.contains("/environments") }) else { return "no environment request" }
            bm.section = .environments
            await bm.loadEnvs()
            await snap("environments", .environments)
            return nil
        }
        await step("a read-only production view (screenshot)") {
            await bm.select(env: "production")
            guard bm.readOnly, bm.envClass == "production" else { return "class \(bm.envClass)" }
            await snap("production-readonly", .schema)
            await bm.select(env: "local")
            return nil
        }
        await step("Projects home: list Robodev projects, create asks first, an unlinked repo can be linked") {
            await bm.listProjects()
            guard bm.projectsList.map({ $0["name"].s }).sorted() == ["Acme", "Other"] else { return "projects \(bm.projectsList.map { $0["name"].s })" }
            let before = fake.requests().filter { $0.hasPrefix("POST /v1/projects") }.count
            _ = await bm.createProject(name: "Brand New", confirm: false)
            guard case .confirm(let c)? = model.dialog else { return "no confirmation dialog: \(bm.error ?? "")" }
            guard fake.requests().filter({ $0.hasPrefix("POST /v1/projects") }).count == before else { return "created before the answer" }
            await c.run()
            model.dialog = nil
            await bm.listProjects()
            guard bm.projectsList.contains(where: { $0["name"].s == "Brand New" }) else { return "not created: \(bm.error ?? "")" }
            // a plain repository (no link file) opened as a project, then linked to a Robodev project
            let plain = dir + "/plain"
            try? FileManager.default.createDirectory(atPath: plain, withIntermediateDirectories: true)
            Self.sh(plain, ["init", "-q", "-b", "main"]); try "x".write(toFile: plain + "/a.txt", atomically: true, encoding: .utf8)
            Self.sh(plain, ["add", "."]); Self.sh(plain, ["commit", "-q", "-m", "x"])
            let p2 = try await model.doOpenProject(folder: plain)
            await model.open(project: p2.id)
            guard !model.isRobodev(p2.id) else { return "plain repo detected as Robodev" }
            await snap("backend-not-robodev")
            await bm.link(projectId: "prj_demo", apiUrl: fake.url())
            guard model.isRobodev(p2.id) else { return "link did not take: \(bm.error ?? "")" }
            await bm.unlink()
            return model.isRobodev(p2.id) ? "unlink did not take" : nil
        }
        await step("no request left the machine for the real services") {
            let reqs = fake.requests()
            return reqs.allSatisfy { $0.contains("/v1/") } ? nil : "odd requests \(reqs)"
        }
        model.shutdown()
        try? await Task.sleep(nanoseconds: 1_500_000_000)
        let left = Self.postgresProcesses(dir + "/data")
        if left == 0 { print("PASS shutdown leaves no postgres process of the private cluster") } else { failures += 1; print("FAIL shutdown: \(left) postgres process(es) of \(dir)/data still running") }
        print(failures == 0 ? "backendtest: all steps passed" : "backendtest: \(failures) step(s) failed")
        exit(failures == 0 ? 0 : 1)
    }

    private func setA(_ w: Workspace) {}
    private func bm_logs(_ bm: BackendModel, _ pid: String, _ wid: String) throws -> String {
        try bm.core.logs(root: dir + "/acme-app", projectKey: pid, workspace: wid, env: "", queryJson: "{}")
    }

    @MainActor func snapshot(_ path: String) async {
        try? await Task.sleep(nanoseconds: 900_000_000)
        renderOffscreen(ShellRoot(model: model), size: CGSize(width: 1400, height: 860), to: path)
        print("  screenshot \(path)")
    }
}
