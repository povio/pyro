import AppKit
import Combine
import Foundation
import SwiftUI

enum BuildTab: String, CaseIterable, Identifiable { case chat = "Chat", brief = "Brief", plan = "Plan", compare = "Compare", map = "Map"; var id: String { rawValue } }
enum OverviewGroup: String, CaseIterable, Identifiable { case column = "Column", statusGroup = "Status", assignee = "Assignee"
    var id: String { rawValue }
    var key: String { switch self { case .column: "column"; case .statusGroup: "status_group"; case .assignee: "assignee" } }
}

/// What Overview and Build show: the linked board's cards joined with Studio's state, and the selected work item's
/// chat, brief, plan, compare and map. The core does the joining; this object asks for it off the main thread.
@MainActor
final class BoardsModel: ObservableObject {
    weak var app: AppModel?
    let tokens: BoardsTokenStore
    let boards: Boards
    let build: Build
    let backend: Backend
    private var attached = false
    private var events: BoardsHear?
    var serverURL: String?
    @Published var signedIn: Bool
    @Published var online = true
    @Published var offlineMessage: String?
    @Published var queued = 0
    @Published var boardList: [J] = []
    @Published var link: J = J(nil)
    @Published var overview: J = J(nil)
    @Published var items: [J] = []
    /// Plan progress (built, planned) per work item from the last Compare: what the Build sidebar shows, so it never disagrees with the Compare tab.
    var planProgress: [String: (Int, Int)] = [:]   // not @Published: it is set just before `compare` is, which is what redraws the sidebar
    /// Overview without a board: `{rows, waiting}` of the project's workspaces (the core's `local_overview`).
    @Published var local: J = J(nil)
    @Published var linkSheet = false
    @Published var error: String?
    @Published var loading = false
    @Published var signInSheet = false
    // Overview controls
    @Published var search = ""
    @Published var mine = false
    @Published var hasWorkspace = false
    @Published var agentFilter = ""
    @Published var group: OverviewGroup = .column
    // Build
    @Published var selected: String?
    @Published var tab: BuildTab = .chat
    @Published var timeline: [J] = []
    @Published var threads: [J] = []
    @Published var brief: J = J(nil)
    @Published var briefMarkdown = ""
    @Published var plan: J = J(nil)
    @Published var compare: J = J(nil)
    @Published var map: J = J(nil)
    @Published var sql = ""
    @Published var dialect = "postgres"
    @Published var syncConflict: (ours: String, theirs: String)?
    @Published var notice: String?
    @Published var planSection = 0

    init(app: AppModel, token: String? = nil, url: String? = nil) {
        self.app = app
        let t = BoardsTokenStore(fixed: token ?? ProcessInfo.processInfo.environment["PYRO_BOARDS_TOKEN"])
        tokens = t
        serverURL = url ?? ProcessInfo.processInfo.environment["PYRO_BOARDS_URL"]
        let me = t.saved?.me.map { jsonText($0) } ?? "{}"
        boards = Boards(workspaces: app.core, tokens: t, url: serverURL, meJson: me)
        build = Build(boards: boards)
        backend = app.backendModel.core
        signedIn = t.signedIn
    }

    func attachIfNeeded() {
        guard !attached, let app else { return }
        attached = true
        app.boardsStarted = true
        boards.attach(assistant: app.assistant.core)
        let h = BoardsHear(self)
        events = h
        boards.setListener(listener: h)
    }

    var project: String? { app?.projectId }
    var isLinked: Bool { link.exists }
    func me(_ json: String) { boards.setMe(meJson: json) }

    // MARK: Cmd K

    /// Card and work-item actions the spotlight can run: open, start work, approve the plan.
    func commands(_ query: String) -> [CardCommand] {
        let words = query.lowercased().split(separator: " ").map(String.init)
        guard !words.isEmpty, isLinked else { return [] }
        var out: [CardCommand] = []
        for c in overview["cards"].a {
            let key = c["key"].s, title = c["title"].s
            var list: [CardCommand] = [CardCommand(title: "Open \(key) \(title)", icon: "arrow.up.right.square") { [weak self] in await self?.open(card: key) }]
            if !c["workspace"].exists, c["group"].s != "done" { list.append(CardCommand(title: "Start work on \(key) \(title)", icon: "play.circle") { [weak self] in await self?.startWork(card: key) }) }
            if c["waiting"].a.map(\.s).contains("plan_approval") { list.append(CardCommand(title: "Approve plan \(key) \(title)", icon: "checkmark.seal") { [weak self] in self?.selected = key; await self?.agent("approve_plan") }) }
            out += list.filter { cmd in words.allSatisfy { cmd.title.lowercased().contains($0) } }
        }
        return Array(out.prefix(6))
    }

    // MARK: Loading

    func load() async {
        guard let pid = project else { return }
        attachIfNeeded()
        signedIn = tokens.signedIn
        let b = boards
        link = J(text: await offMainOr(nil) { b.linkedBoard(project: pid) })
        movesEnabled = (moveConfig(project: pid)?.config["enabled"] as? Bool) ?? true
        await loadLocal()
        guard signedIn else { overview = J(nil); return }
        if !isLinked {
            do { boardList = J(text: try await offMain { try b.listBoards() }).a; error = nil } catch { handle(error) }
            return
        }
        await reload()
    }

    /// The Boards-free state: every workspace as a work item and an Overview row, whether or not Boards is connected.
    func loadLocal() async {
        guard let pid = project else { return }
        attachIfNeeded()
        let b = build
        local = J(text: await offMainOr(nil) { try? b.localOverview(project: pid) })
        items = J(text: await offMainOr(nil) { try? b.items(project: pid) }).a
        if let s = selected { await loadItem(s) }
    }

    func reload() async {
        guard let pid = project, isLinked else { return }
        attachIfNeeded()
        loading = true
        defer { loading = false }
        let b = boards, build = build
        var fd: [String: Any] = ["search": search, "mine": mine, "has_workspace": hasWorkspace]
        if !agentFilter.isEmpty { fd["agent"] = agentFilter }
        let filter = jsonText(fd)
        let by = group.key
        do {
            let r = J(text: try await offMain { try b.refresh(project: pid) })
            online = !r["offline"].b
            offlineMessage = r["error"].opt
            overview = J(text: try await offMain { try b.overview(project: pid, filterJson: filter, groupBy: by) })
            items = J(text: try await offMain { try build.items(project: pid) }).a
            local = J(text: await offMainOr(nil) { try? build.localOverview(project: pid) })
            if online { _ = b.flushPendingMoves() }
            error = nil
            if let s = selected { await loadItem(s) }
        } catch { handle(error) }
    }

    func handle(_ e: Error) {
        let c = boardsCode(e)
        if c == "Unauthorized" { signedIn = false }
        if c == "Offline" { online = false }
        error = boardsWords(e)
    }

    func offMainOr<T: Sendable>(_ d: T, _ f: @escaping @Sendable () -> T) async -> T { (try? await offMain(f)) ?? d }

    func signIn(me: String? = nil) async {
        do {
            let presenter = SignInPresenter()
            try await BoardsOAuth.signIn(server: serverURL.map { URL(string: $0).flatMap { u in u.scheme.map { "\($0)://\(u.host ?? "")" + (u.port.map { ":\($0)" } ?? "") } } ?? BoardsOAuth.defaultServer } ?? BoardsOAuth.defaultServer, presenter: presenter, store: tokens)
            if let m = tokens.saved?.me { boards.setMe(meJson: jsonText(m)) }
            signedIn = tokens.signedIn
            await load()
        } catch { self.error = "Sign-in did not finish: \(words(error))" }
    }

    // MARK: Card moves on this board (the switch)

    /// Studio moves cards on the linked board (the board's `moves.json`: off after a "no" to the first question).
    @Published var movesEnabled = true

    func moveConfig(project pid: String) -> (key: String, config: [String: Any])? {
        guard let key = J(text: boards.linkedBoard(project: pid))["key"].opt else { return nil }
        let c = (try? JSONSerialization.jsonObject(with: Data(boards.moveConfig(board: key).utf8))) as? [String: Any] ?? [:]
        return (key, c)
    }

    func setMoves(project pid: String, on: Bool) {
        guard let r = moveConfig(project: pid) else { return }
        var c = r.config
        c["enabled"] = on
        try? boards.setMoveConfig(board: r.key, configJson: jsonText(c))
        if project == pid { movesEnabled = on }
    }

    func signOut() { tokens.signOut(); signedIn = false; overview = J(nil); Task { await loadLocal() } }

    func linkBoard(_ board: J) async {
        guard let pid = project else { return }
        let b = boards, text = board.text()
        do { _ = try await offMain { try b.linkProject(project: pid, boardJson: text) }; await load() } catch { handle(error) }
    }

    func unlink() async {
        guard let pid = project else { return }
        let b = boards
        try? await offMain { try b.unlinkProject(project: pid) }
        overview = J(nil); await load()
    }

    // MARK: Card actions

    /// Open: selects the card's workspace or creates it, then goes to Build.
    func open(card key: String) async {
        selected = key
        app?.tab = .build
        if let ws = workspace(of: key), let app { if app.current?.id != ws.id { await app.select(ws) } }
        await loadItem(key)
    }

    func workspace(of key: String) -> Workspace? {
        guard let app, let pid = app.projectId else { return nil }
        let all = app.workspaces[pid] ?? []
        // A card's workspace by its ticket; work without a card by its workspace id (the same key the core files it under).
        return all.first { $0.ticket?.caseInsensitiveCompare(key) == .orderedSame && $0.kind != .variant }
            ?? all.first { $0.kind != .base && $0.id.caseInsensitiveCompare(key) == .orderedSame }
    }

    /// Whether the key is a Boards card (the Boards-only parts of Build apply) or local work.
    func hasCard(_ key: String) -> Bool { overview["cards"].a.contains { $0["key"].s.caseInsensitiveCompare(key) == .orderedSame } }

    /// Start work: workspace, seeded brief, card moved; the first time on a board the move asks first.
    func startWork(card key: String) async {
        guard let pid = project, let app else { return }
        attachIfNeeded()
        let b = build
        do {
            let r = J(text: try await offMain { try b.start(project: pid, card: key, confirmMoves: false) })
            await app.reload(pid)
            if r["consent_needed"].exists {
                let w = workspace(of: key)
                app.dialog = .confirm(Confirm(title: "Move cards on this board?", message: r["consent_needed"].s, label: "Yes, move cards", run: { [weak self] in
                    if let w { await self?.app?.moveCard("start_work", w, confirm: true) }
                }, onCancel: { [weak self] in self?.app?.declineMoves(pid) }))
            } else if r["move"]["moved"].b {
                toastMove(r["move"])
            }
            await reload()
            await open(card: key)
        } catch { app.alert = AlertInfo(title: "Could not start work on \(key)", message: boardsWords(error)) }
    }

    func toastMove(_ move: J) {
        let what = move["changes"].a.map(\.s).joined(separator: ", ")
        let record = UInt64(move["record"].i)
        app?.sayUndo("Card moved: \(what.isEmpty ? "updated" : what)") { [weak self] in
            Task { @MainActor in
                guard let self else { return }
                _ = try? await self.app?.assistant.perform("boards.undo_move", ["record": String(record)])
                await self.reload()
            }
        }
    }

    // MARK: Build item

    func loadItem(_ key: String) async {
        guard let pid = project else { return }
        let b = build
        timeline = J(text: await offMainOr(nil) { try? b.timeline(project: pid, card: key) }).a
        threads = J(text: await offMainOr(nil) { try? b.threads(project: pid, card: key) }).a
        let briefText = await offMainOr(nil) { (try? b.brief(project: pid, card: key)) ?? nil }
        brief = J(text: briefText)
        briefMarkdown = brief["markdown"].s
        let planText = await offMainOr(nil) { (try? b.plan(project: pid, card: key)) ?? nil }
        plan = J(text: planText)
        let newCompare = J(text: await offMainOr(nil) { try? b.compare(project: pid, card: key, passingE2e: []) })
        planProgress[key] = newCompare.exists ? (newCompare["done"].i, newCompare["total"].i) : nil
        compare = newCompare
        if let ws = workspace(of: key) {
            map = J(text: await offMainOr(nil) { try? b.map(project: pid, workspace: ws.id) })
            dialect = await offMainOr("postgres") { (try? b.dialect(project: pid, card: key)) ?? "postgres" }
        } else { map = J(nil) }
        await refreshSQL()
    }

    func refreshSQL() async {
        guard plan.exists else { sql = ""; return }
        let b = build, text = plan["database"].text()
        sql = await offMainOr("") { (try? b.sqlPreview(databaseJson: text)) ?? "" }
    }

    func send(to: [String: Any], text: String) async {
        guard let pid = project, let key = selected else { return }
        let b = build
        do { _ = try await offMain { try b.send(project: pid, card: key, toJson: jsonText(to), text: text) }; await loadItem(key) } catch { handle(error) }
    }

    func agent(_ op: String, text: String? = nil) async {
        guard let key = selected else { return }
        do {
            var p: [String: Any] = ["card": key, "op": op]
            if let text { p["text"] = text }
            _ = try await app?.assistant.perform("boards.agent", p)
            await reload()
        } catch let e { self.error = actionWords(e) }
    }

    func saveBrief(_ markdown: String) async {
        guard let pid = project, let key = selected else { return }
        let b = build
        do { try await offMain { try b.saveBrief(project: pid, card: key, markdown: markdown) }; await loadItem(key) } catch { handle(error) }
    }

    /// Returns the outcome word; a conflict leaves `syncConflict` set for the dialog.
    func syncBrief() async -> String {
        guard let pid = project, let key = selected else { return "" }
        let b = build
        do {
            let r = J(text: try await offMain { try b.syncBrief(project: pid, card: key) })
            if r["outcome"].s == "conflict" { syncConflict = (r["ours"].s, r["theirs"].s) } else { await loadItem(key) }
            return r["outcome"].s
        } catch { handle(error); return "" }
    }

    func resolveBrief(_ side: String) async {
        guard let pid = project, let key = selected else { return }
        let b = build
        do { try await offMain { try b.resolveBrief(project: pid, card: key, side: side) }; syncConflict = nil; await loadItem(key) } catch { handle(error) }
    }

    func savePlan(_ p: [String: Any]) async {
        guard let pid = project, let key = selected else { return }
        let b = build, text = jsonText(p)
        do { try await offMain { try b.savePlan(project: pid, card: key, planJson: text) }; await loadItem(key) } catch { handle(error) }
    }

    func screenPrompt(_ screen: [String: Any]) async -> String? {
        guard let key = selected else { return nil }
        let b = build, text = jsonText(screen)
        return try? await offMain { try b.quickScreenPrompt(card: key, screenJson: text) }
    }
}

private final class BoardsHear: BoardsEvents, @unchecked Sendable {
    weak var model: BoardsModel?
    init(_ m: BoardsModel) { model = m }
    func boardChanged(board: String, changesJson: String) { Task { @MainActor [weak model] in await model?.reload() } }
    func connectionChanged(online: Bool, message: String?) { Task { @MainActor [weak model] in model?.online = online; model?.offlineMessage = message } }
}

struct CardCommand {
    let title: String
    let icon: String
    let run: () async -> Void
}
