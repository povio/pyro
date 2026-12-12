import Foundation
import SwiftUI

enum BackendSection: String, CaseIterable, Identifiable {
    case schema = "Schema", data = "Data", apis = "APIs", environments = "Environments", logs = "Logs", settings = "Settings"
    var id: String { rawValue }
    var icon: String {
        switch self {
        case .schema: "square.stack.3d.up"
        case .data: "tablecells"
        case .apis: "arrow.left.arrow.right"
        case .environments: "server.rack"
        case .logs: "text.alignleft"
        case .settings: "gearshape"
        }
    }
}

/// What the workspace and the project look like to the Backend core.
struct BackendCtx {
    var root: String, pid: String, wid: String, dir: String, baseId: String, baseDir: String
    var branch: String
    var devURL: String?
}

/// Backend mode: the Robodev project of the open workspace, its local database and its hosted environments.
@MainActor
final class BackendModel: ObservableObject {
    weak var app: AppModel?
    let core: Backend
    let tokens: RobodevTokenStore
    /// The Robodev API of a project that has no `apiUrl` in its link file (tests point it at the fake).
    var apiURL: String? = ProcessInfo.processInfo.environment["PYRO_ROBODEV_URL"]
    private var events: BackendHear?

    @Published var signedIn = false
    @Published var postgres = true
    @Published var showToken = false
    @Published var section: BackendSection = .schema
    @Published var env = "local"
    @Published var envRows: [J] = []
    @Published var error: String?
    @Published var loading = 0

    // schema
    @Published var schema = J(nil)
    @Published var migrations = J(nil)
    @Published var drift = J(nil)
    @Published var comparison = J(nil)
    @Published var compareWith = ""
    @Published var generated: (name: String, sql: String)?
    @Published var schemaView = 0
    @Published var sqlOf: String?
    @Published var applyNote: String?
    // data
    @Published var table = ""
    @Published var page = J(nil)
    @Published var sort: (String, Bool)?
    @Published var filterColumn = ""
    @Published var filterValue = ""
    @Published var offset = 0
    @Published var undoDepth = 0
    @Published var dataNote: String?
    @Published var console = J(nil)
    @Published var consoleSQL = "SELECT * FROM notes LIMIT 10"
    // apis
    @Published var catalogue = J(nil)
    @Published var saved = J(nil)
    @Published var tryResult = J(nil)
    // logs
    @Published var logLines: [J] = []
    @Published var logLevel = ""
    @Published var logFunction = ""
    @Published var logText = ""
    @Published var following = false
    // settings, previews
    @Published var secrets = J(nil)
    @Published var backups = J(nil)
    @Published var previews: [String: J] = [:]
    @Published var shareProgress: String?
    @Published var projectsList: [J] = []

    init(app: AppModel, token: String? = nil) {
        self.app = app
        app.backendStarted = true
        let t = RobodevTokenStore(fixed: token ?? ProcessInfo.processInfo.environment["PYRO_ROBODEV_TOKEN"])
        tokens = t
        core = Backend(dataDir: app.core.dataDir())
        core.setTokenProvider(provider: t)
        let h = BackendHear(self)
        events = h
        core.setListener(listener: h)
        signedIn = t.signedIn
        postgres = J(text: core.status())["postgres"].b
    }

    private var attached = false
    /// Puts `backend.*` on the assistant's action bus.
    func attach() {
        guard !attached, let app else { return }
        attached = true
        core.attach(assistant: app.assistant.core, workspaces: app.core)
    }

    // MARK: Context

    var ctx: BackendCtx? {
        guard let app, let pid = app.projectId, let p = app.project, let w = app.current else { return nil }
        let base = app.list.first(where: { $0.kind == .base })
        return BackendCtx(root: p.path, pid: pid, wid: w.id, dir: w.path ?? p.path, baseId: base?.id ?? w.id, baseDir: base?.path ?? p.path, branch: w.branch, devURL: w.devServer.status == .running ? w.devServer.url : nil)
    }

    var isRobodev: Bool { app.map { $0.projectId.map($0.isRobodev) ?? false } ?? false }
    var project: J { ctx.map { J(text: core.detectProject(root: $0.root)) } ?? J(nil) }
    var isLocal: Bool { env == "local" }
    var envRow: J { envRows.first { $0["name"].s == env } ?? J(nil) }
    /// Staging, production and previews: Studio reads them and never writes.
    var readOnly: Bool { !isLocal }
    var envClass: String { isLocal ? "local" : envRow["class"].s }
    var readOnlyReason: String {
        switch envClass {
        case "production": "Production is read-only in Studio. Change it by merging a pull request."
        case "staging": "Staging is read-only in Studio. Change it by merging a pull request."
        case "preview": "Previews are read-only in Studio. Push to the branch and the pull request updates it."
        default: "This environment is read-only in Studio."
        }
    }
    var wordsOfError: String? { error }

    func fail(_ e: Error) { error = boardsWords(e) }

    /// Runs a core call off the main thread; errors become `error`.
    func run<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async -> T? {
        loading += 1
        defer { loading -= 1 }
        do { let r = try await offMain(work); error = nil; return r } catch { fail(error); return nil }
    }

    // MARK: Loading

    func refreshAll() async {
        guard let c = ctx, isRobodev else { return }
        attach()
        signedIn = tokens.signedIn
        await loadEnvs()
        await loadSchema()
        if section == .data { await loadPage() }
        if section == .apis { await loadAPIs() }
        if section == .logs { await loadLogs() }
        if section == .settings { await loadSettings() }
        _ = c
    }

    func loadEnvs() async {
        guard let c = ctx else { return }
        let core = core
        let rows = await offMain2 { try core.environments(root: c.root, localUrl: c.devURL, localBranch: c.branch) }
        if let rows {
            envRows = J(text: rows).a
        } else {
            envRows = [J(["id": "local", "name": "local", "class": "local", "url": c.devURL ?? "", "branch": c.branch, "read_only": false])]
            if env != "local", !envRows.contains(where: { $0["name"].s == env }) { env = "local" }
        }
    }

    /// Like `run` without touching `error`: for the loads that may fail quietly (signed out).
    func offMain2<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async -> T? {
        do { return try await offMain(work) } catch { if signedIn { fail(error) }; return nil }
    }

    func select(env name: String) async {
        env = name
        error = nil
        generated = nil
        comparison = J(nil)
        await loadSchema()
        if section == .data { page = J(nil); await loadPage() }
        if section == .logs { await loadLogs() }
        if section == .settings { await loadSettings() }
    }

    func loadSchema() async {
        guard let c = ctx else { return }
        let core = core, env = env
        if env == "local" {
            if let s = await run({ try core.localSchema(projectKey: c.pid, workspace: c.wid) }) { schema = J(text: s) }
            if let m = await run({ try core.migrationStatus(workspaceDir: c.dir, projectKey: c.pid, workspace: c.wid) }) { migrations = J(text: m) } else { migrations = J(nil) }
            if let d = await offMain2({ try core.drift(workspaceDir: c.dir, projectKey: c.pid, workspace: c.wid) }) { drift = J(text: d) } else { drift = J(nil) }
        } else {
            migrations = J(nil); drift = J(nil)
            if let s = await run({ try core.envSchema(root: c.root, env: env) }) { schema = J(text: s) } else { schema = J(nil) }
        }
        if table.isEmpty || !schema["tables"].a.contains(where: { $0["name"].s == table }) { table = schema["tables"][0]["name"].s }
    }

    // MARK: Migrations

    func apply(through: String?, confirm: Bool) async {
        guard let c = ctx else { return }
        let core = core
        do {
            let r = try await offMain { try core.applyMigrations(workspaceDir: c.dir, projectKey: c.pid, workspace: c.wid, through: through, confirm: confirm) }
            let j = J(text: r)
            applyNote = j["failed"].exists ? "Stopped at \(j["failed"][0].s): \(j["failed"][1].s)" : "Applied \(j["applied"].a.count) \(j["applied"].a.count == 1 ? "file" : "files") to this workspace's database only."
            error = nil
        } catch {
            if boardsCode(error) == "ConfirmationNeeded" {
                app?.dialog = .confirm(Confirm(title: "These migrations lose data", message: boardsWords(error), label: "Apply anyway", destructive: true) { [weak self] in await self?.apply(through: through, confirm: true) })
            } else { fail(error) }
        }
        await loadSchema()
        undoDepth = 0
    }

    func askRollback() {
        app?.dialog = .confirm(Confirm(title: "Roll back this workspace's database?", message: "Rollback rebuilds this workspace's database from base and applies the branch's migrations again. Rows you added here are lost. Other workspaces are not touched.", label: "Rebuild from base", destructive: true) { [weak self] in await self?.rollback(keep: nil) })
    }

    func rollback(keep: String?) async {
        guard let c = ctx else { return }
        let core = core
        _ = await run { try core.rollback(workspaceDir: c.dir, projectKey: c.pid, workspace: c.wid, baseWorkspace: c.baseId, keepThrough: keep, confirm: true) }
        applyNote = "Rebuilt from base. The branch's migrations are pending again."
        await loadSchema()
    }

    func compare(with other: String) async {
        guard let c = ctx else { return }
        compareWith = other
        let core = core, here = env
        if let r = await run({ try core.compareSchemas(root: c.root, projectKey: c.pid, workspace: c.wid, from: other, to: here) }) { comparison = J(text: r) }
    }

    func generateMigration(against: String) async {
        guard let c = ctx else { return }
        let core = core
        if let path = await run({ try core.generateMigration(root: c.root, projectKey: c.pid, workspace: c.wid, against: against, slug: "schema-changes") }) {
            let text = (try? String(contentsOfFile: path, encoding: .utf8)) ?? ""
            generated = (URL(fileURLWithPath: path).lastPathComponent, text)
            await app?.reload(c.pid)
            await loadSchema()
        }
    }

    // MARK: Data

    func request() -> [String: Any] {
        var r: [String: Any] = ["table": table, "offset": offset, "limit": 50, "filters": [] as [Any]]
        if let s = sort { r["sort"] = [s.0, s.1] }
        if !filterColumn.isEmpty, !filterValue.isEmpty { r["filters"] = [["column": filterColumn, "op": "contains", "value": filterValue]] }
        return r
    }

    func loadPage() async {
        guard let c = ctx, !table.isEmpty else { return }
        let core = core, at = env, req = jsonText(request())
        if let p = await run({ try core.dataPage(root: c.root, projectKey: c.pid, workspace: c.wid, at: at, requestJson: req) }) { page = J(text: p) }
        undoDepth = Int(core.dataUndoDepth(projectKey: c.pid, workspace: c.wid))
    }

    func edit(_ e: [String: Any]) async -> String? {
        guard let c = ctx else { return nil }
        let core = core, at = env, text = jsonText(e)
        let r = await run { try core.dataEdit(root: c.root, projectKey: c.pid, workspace: c.wid, at: at, editJson: text) }
        if let r { dataNote = J(text: r)["summary"].s }
        let failure = error
        await loadPage()
        if failure != nil { error = failure }
        return failure
    }

    func undo() async {
        guard let c = ctx else { return }
        let core = core
        if let r = await run({ try core.dataUndo(projectKey: c.pid, workspace: c.wid) }) { dataNote = r }
        await loadPage()
    }

    func rowKey(_ row: J) -> [String: Any] {
        var k: [String: Any] = [:]
        for t in schema["tables"].a where t["name"].s == table {
            let pk = t["primary_key"].a.map(\.s)
            for c in (pk.isEmpty ? t["columns"].a.map { $0["name"].s } : pk) { k[c] = row[c].raw }
        }
        return k
    }

    func export(csv: Bool) async -> String? {
        guard let c = ctx else { return nil }
        let core = core, at = env, req = jsonText(request())
        return await run { try core.dataExport(root: c.root, projectKey: c.pid, workspace: c.wid, at: at, requestJson: req, csv: csv) }
    }

    /// Plain SQL; on Local, an update or delete without WHERE asks first.
    func runSQL(confirmed: Bool = false) async {
        guard let c = ctx else { return }
        let sql = consoleSQL
        let lower = sql.lowercased()
        if isLocal, !confirmed, (lower.contains("update ") || lower.contains("delete from")), !lower.contains(" where ") {
            app?.dialog = .confirm(Confirm(title: "No WHERE", message: "This statement changes every row of the table in this workspace's database. Run it anyway?", label: "Run it", destructive: true) { [weak self] in await self?.runSQL(confirmed: true) })
            return
        }
        let core = core, at = env
        if let r = await run({ try core.sqlConsole(root: c.root, projectKey: c.pid, workspace: c.wid, at: at, sql: sql) }) { console = J(text: r) }
        else { console = J(nil) }
        if isLocal { await loadSchema(); await loadPage() }
    }

    // MARK: APIs

    func loadAPIs() async {
        guard let c = ctx else { return }
        let core = core
        if let r = await run({ try core.apiCatalogue(root: c.root) }) { catalogue = J(text: r) }
        if let r = await run({ try core.savedRequests(root: c.dir) }) { saved = J(text: r) }
    }

    func tryIt(method: String, path: String, body: String) async {
        guard let c = ctx else { return }
        guard let url = c.devURL else { error = "Start this workspace's dev server in Design first; Try it talks to the local server only."; return }
        let core = core
        let b: String? = body.trimmingCharacters(in: .whitespaces).isEmpty ? nil : body
        if let r = await run({ try core.tryIt(baseUrl: url, method: method, path: path, bodyJson: b) }) { tryResult = J(text: r) }
    }

    func saveRequest(name: String, method: String, path: String, body: String) async {
        guard let c = ctx else { return }
        var o: [String: Any] = ["name": name, "method": method, "path": path]
        if let d = body.data(using: .utf8), let j = try? JSONSerialization.jsonObject(with: d) { o["body"] = j }
        let core = core, text = jsonText(o)
        _ = await run { try core.saveRequest(root: c.dir, requestJson: text) }
        await loadAPIs()
    }

    func deleteRequest(_ name: String) async {
        guard let c = ctx else { return }
        let core = core
        _ = await run { try core.deleteRequest(root: c.dir, name: name) }
        await loadAPIs()
    }

    // MARK: Logs

    func logQuery() -> String {
        var q: [String: Any] = ["limit": 500]
        if !logLevel.isEmpty { q["min_level"] = logLevel }
        if !logFunction.isEmpty { q["function"] = logFunction }
        if !logText.isEmpty { q["text"] = logText }
        return jsonText(q)
    }

    func loadLogs() async {
        guard let c = ctx else { return }
        let core = core, e = isLocal ? "" : env, q = logQuery()
        if let r = await run({ try core.logs(root: c.root, projectKey: c.pid, workspace: c.wid, env: e, queryJson: q) }) { logLines = J(text: r).a }
        if !isLocal, !following {
            let e2 = env
            if (try? await offMain { try core.followLogs(root: c.root, projectKey: c.pid, workspace: c.wid, env: e2) }) != nil { following = true }
        }
    }

    func stopFollowing() {
        guard let c = ctx, following else { return }
        core.stopFollowingLogs(workspace: c.wid, env: env)
        following = false
    }

    func heard(logs wid: String, env name: String, json: String) {
        guard wid == ctx?.wid, name == env else { return }
        Task { await loadLogs2() }
    }

    func loadLogs2() async {
        guard let c = ctx else { return }
        let core = core, e = isLocal ? "" : env, q = logQuery()
        if let r = try? await offMain({ try core.logs(root: c.root, projectKey: c.pid, workspace: c.wid, env: e, queryJson: q) }) { logLines = J(text: r).a }
    }

    /// The dev server printed something: the local tail follows when it is the one on screen.
    func localLogsPushed(_ wid: String) {
        guard isLocal, section == .logs, wid == ctx?.wid else { return }
        Task { await loadLogs2() }
    }

    // MARK: Settings

    func loadSettings() async {
        guard let c = ctx else { return }
        let core = core, e = env == "local" ? "production" : env
        if let r = await offMain2({ try core.secretNames(root: c.root, env: e) }) { secrets = J(text: r) } else { secrets = J(nil) }
        if let r = await offMain2({ try core.backups(root: c.root) }) { backups = J(text: r) } else { backups = J(nil) }
    }

    func askRestore(_ b: J) {
        let id = b["id"].s
        app?.dialog = .confirm(Confirm(title: "Restore this backup?", message: "The backup goes into a new Robodev project, so your existing project is not changed.", label: "Restore into a new project", destructive: false) { [weak self] in
            guard let self, let c = self.ctx else { return }
            let core = self.core
            if let r = await self.run({ try core.restoreBackup(root: c.root, backupId: id, into: "Restored \(id)", confirm: true) }) { self.applyNote = "Restore started: \(J(text: r)["restore"]["status"].s)" }
        })
    }

    func unlink() async {
        guard let c = ctx else { return }
        let core = core
        if (await run { try core.unlinkProject(root: c.root) }) != nil {
            app?.robodevRoots[c.pid] = nil
            objectWillChange.send()
            app?.objectWillChange.send()
        }
    }

    func link(projectId: String, apiUrl: String?) async {
        guard let c = ctx else { return }
        let core = core
        if (await run { try core.linkProject(root: c.root, projectId: projectId, apiUrl: apiUrl) }) != nil {
            app?.robodevRoots[c.pid] = nil
            objectWillChange.send()
            app?.objectWillChange.send()
            await refreshAll()
        }
    }

    // MARK: Projects

    func listProjects() async {
        let core = core, url = apiURL
        if let r = await run({ try core.listProjects(apiUrl: url) }) { projectsList = J(text: r).a }
    }

    func createProject(name: String, confirm: Bool) async -> J? {
        let core = core, url = apiURL
        do {
            let r = try await offMain { try core.createProject(apiUrl: url, name: name, organizationId: nil, confirm: confirm) }
            error = nil
            return J(text: r)
        } catch {
            if boardsCode(error) == "ConfirmationNeeded" {
                app?.dialog = .confirm(Confirm(title: "Create a Robodev project?", message: boardsWords(error), label: "Create it", destructive: false) { [weak self] in _ = await self?.createProject(name: name, confirm: true); await self?.listProjects() })
            } else { fail(error) }
            return nil
        }
    }
}

private final class BackendHear: BackendListener, @unchecked Sendable {
    weak var model: BackendModel?
    init(_ m: BackendModel) { model = m }
    func shareProgress(workspace: String, step: String) { Task { @MainActor [weak model] in model?.shareProgress = step } }
    func logLines(workspace: String, env: String, linesJson: String) { Task { @MainActor [weak model] in model?.heard(logs: workspace, env: env, json: linesJson) } }
}
