import AppKit
import Combine
import Foundation
import SwiftUI

enum StudioTab: String, CaseIterable, Identifiable {
    case overview = "Overview", build = "Build", design = "Design", test = "Test", demo = "Demo", backend = "Backend"
    var id: String { rawValue }
}

struct Confirm: Identifiable {
    let id = UUID()
    var title: String
    var message: String
    var label: String
    var destructive = false
    var run: @MainActor () async -> Void
    /// What No does, when it is more than closing the question.
    var onCancel: (@MainActor () async -> Void)?
}

enum ShellDialog: Identifiable {
    case startWork(carryBase: Bool)
    case share(Workspace)
    case unsavedPark(Workspace, count: Int)
    case confirm(Confirm)
    case conflicts(Workspace, [Conflict], fromBase: Bool)
    case pullFirst(Workspace, incoming: Int)
    case cloneRepo
    case saveEdits(Workspace)

    var id: String {
        switch self {
        case .startWork: "start"
        case .share(let w): "share-\(w.id)"
        case .unsavedPark(let w, _): "park-\(w.id)"
        case .confirm(let c): "confirm-\(c.id)"
        case .conflicts(let w, _, _): "conflicts-\(w.id)"
        case .pullFirst(let w, _): "pull-\(w.id)"
        case .cloneRepo: "clone"
        case .saveEdits(let w): "saveedits-\(w.id)"
        }
    }
}

struct AlertInfo: Identifiable { let id = UUID(); var title: String; var message: String }

/// Child processes inherit the signal state of the thread that starts them. With SIGTERM blocked or ignored, `git fetch`
/// of a ref that is not there waits forever for its own `git-upload-pack` (it can no longer be told to stop), so
/// every call into the core starts from a clean state.
func cleanSignalState() {
    var set = sigset_t()
    sigemptyset(&set)
    sigaddset(&set, SIGTERM)
    sigaddset(&set, SIGINT)
    pthread_sigmask(SIG_UNBLOCK, &set, nil)
    signal(SIGTERM, SIG_DFL)
}

/// Runs a blocking call of the core off the main thread.
func offMain<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async throws -> T {
    try await withCheckedThrowingContinuation { cont in
        DispatchQueue.global(qos: .userInitiated).async {
            cleanSignalState()
            do { cont.resume(returning: try work()) } catch { cont.resume(throwing: error) }
        }
    }
}

func words(_ error: Error) -> String {
    (error as? LocalizedError)?.errorDescription ?? "\(error)"
}

/// The shell's state: the projects, the open project's workspaces, the dialog on screen, and every button of the
/// model as an `async` function. The `do…` functions throw; the plain ones turn errors into dialogs.
@MainActor
final class AppModel: ObservableObject {
    let core: Workspaces
    @Published var projects: [Project] = []
    @Published var projectId: String?
    var variantStarted: Set<String> = []
    private var stackCache: [String: String] = [:]
    /// The current workspace's stack in words ("React, Tailwind 4, Vite, prettier"), read from its files once.
    var stackSummary: String? {
        guard let path = current?.path ?? project?.path else { return nil }
        if let s = stackCache[path] { return s }
        let s = detectStackSummary(root: path)
        stackCache[path] = s
        return s
    }
    @Published var workspaces: [String: [Workspace]] = [:]
    @Published var tab: StudioTab = .design
    @Published var dialog: ShellDialog?
    @Published var alert: AlertInfo?
    @Published var drawerOpen = false
    @Published var progress: String?
    @Published var busy = 0
    @Published var problems: [String] = []
    @Published var lastRefresh: Date?
    @Published var output: [String: [String]] = [:]
    @Published var toast: String?
    /// A button on the toast (Undo for a card move).
    @Published var toastAction: (label: String, run: () -> Void)?
    lazy var boards: BoardsModel = BoardsModel(app: self)
    lazy var backendModel: BackendModel = BackendModel(app: self)
    var backendStarted = false
    var boardsStarted = false
    var hookTasks: [Task<Void, Never>] = []
    var lastChecks: [String: String] = [:]
    var robodevRoots: [String: Bool] = [:]
    /// What the open mode is looking at, for Cmd K ("Test mode: plan x, step 2").
    var modeContext: String?
    /// Test and Demo mode models, made when the workspace has a canvas.
    var testMode: E2eModel?
    var demoMode: DemoModel?
    /// The canvas of Design mode: made when the first dev server runs, then pointed at the next URL.
    @Published var design: StudioModel?
    private var designKey: String?
    lazy var assistant: AssistantModel = AssistantModel(app: self)
    /// Agent threads (the new runner of Build's chat); the Cmd K assistant and variants still use `assistant`.
    lazy var threads: ThreadsModel = ThreadsModel(app: self)
    private var designSub: AnyCancellable?
    private var listener: Listener?
    private var timers: [Timer] = []

    init(dataDir: String? = nil) {
        core = Workspaces(dataDir: dataDir)
        let l = Listener(self)
        listener = l
        core.setListener(listener: l)
        projects = core.listProjects()
    }

    // MARK: Reading

    var project: Project? { projects.first { $0.id == projectId } }
    var list: [Workspace] { projectId.flatMap { workspaces[$0] } ?? [] }
    var current: Workspace? { list.first(where: \.current) ?? list.first }
    func ws(_ id: String, in pid: String) -> Workspace? { workspaces[pid]?.first { $0.id == id } }
    func key(_ pid: String, _ wid: String) -> String { "\(pid)/\(wid)" }

    func reloadProjects() { projects = core.listProjects() }

    func reload(_ pid: String) async {
        let core = core
        guard let list = try? await offMain({ try core.listWorkspaces(project: pid) }) else { return }
        workspaces[pid] = list
        if busy == 0 { progress = nil }
        if pid == projectId { syncDesign() }
    }

    func say(_ text: String) {
        toast = text
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 3_500_000_000)
            if self?.toast == text { self?.toast = nil }
        }
    }

    // MARK: Navigation

    func open(project id: String) async {
        projectId = id
        drawerOpen = false
        await reload(id)
        Task { await refresh() }
    }

    func goHome() {
        projectId = nil
        // The project closes: its States and fork server go with it.
        design?.rootPath = nil
        designKey = nil
    }

    // MARK: Projects

    func doOpenProject(folder: String) async throws -> Project {
        let core = core
        let p = try await offMain { try core.openProject(folder: folder) }
        reloadProjects()
        return p
    }

    func openFolderPanel() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.prompt = "Open"
        panel.message = "Choose a folder inside a git repository"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        Task { await attempt("Could not open the folder") { _ in let p = try await self.doOpenProject(folder: url.path); await self.open(project: p.id) } }
    }

    func doClone(repo: String) async throws -> Project {
        let core = core
        let p = try await offMain { try core.cloneProject(repo: repo, into: nil) }
        reloadProjects()
        return p
    }

    func clone(repo: String) async {
        await attempt("Could not clone \(repo)") { _ in let p = try await self.doClone(repo: repo); await self.open(project: p.id) }
    }

    func removeProject(_ id: String) async {
        let core = core
        await attempt("Could not remove the project") { _ in
            try await offMain { try core.removeProject(id: id) }
            self.reloadProjects()
            if self.projectId == id { self.projectId = nil }
        }
    }

    // MARK: The buttons

    func doStart(_ input: StartWork) async throws -> Workspace {
        guard let pid = projectId else { throw WorkspaceError.Invalid(message: "No project is open") }
        var params: [String: Any] = ["project": pid, "title": input.title, "carry_base_edits": input.carryBaseEdits, "start_dev_server": input.startDevServer]
        if let t = input.ticket { params["ticket"] = t }
        if let p = input.parent { params["parent"] = p }
        let robodev = isRobodev(pid)
        if robodev { params["start_dev_server"] = false }
        let o = try await act("start_work", params)
        await reload(pid)
        guard let id = o["id"] as? String, let w = workspaces[pid]?.first(where: { $0.id == id }) else { throw WorkspaceError.Invalid(message: "The new workspace did not show up.") }
        if robodev { await robodevPrepare(w, startDevServer: input.startDevServer) }
        hook { await self.moveCard("start_work", w) }
        return w
    }

    func start(_ input: StartWork) async {
        await attempt("Could not start work") { _ in
            let w = try await self.doStart(input)
            self.say("Started \(w.title)")
        }
    }

    func doSelect(_ wid: String) async throws {
        guard let pid = projectId else { return }
        let core = core
        _ = try await offMain { try core.selectWorkspace(project: pid, workspace: wid) }
        await reload(pid)
    }

    func select(_ w: Workspace) async {
        if w.id != current?.id, await askAboutEdits("Switch", { await self.select(w) }) { return }
        await attempt("Could not switch") { _ in try await self.doSelect(w.id) }
    }

    func doSave(_ w: Workspace, message: String?) async throws -> SaveResult {
        let pid = w.project, wid = w.id
        var params: [String: Any] = ["project": pid, "workspace": wid]
        if let message { params["message"] = message }
        let o = try await act("save", params)
        let push: PushOutcome = { switch o["push"] as? String { case "Pushed": return .pushed; case "NoRemote": return .noRemote; case "PullFirst": return .pullFirst; case "Failed": return .failed; default: return .upToDate } }()
        let r = SaveResult(commit: o["commit"] as? String, message: o["message"] as? String, files: (o["files"] as? NSNumber)?.uint32Value ?? 0, push: push, pushMessage: o["push_message"] as? String)
        await reload(pid)
        design?.states.appChanged()
        if r.commit != nil { hook { await self.studioEvent(w, "saved", "Saved \(r.files) \(r.files == 1 ? "file" : "files")" + (r.message.map { ": \($0)" } ?? "")) } }
        return r
    }

    func commitAndPush(_ w: Workspace) async {
        await attempt("Could not save") { _ in
            let r = try await self.doSave(w, message: nil)
            switch r.push {
            case .pullFirst: self.dialog = .pullFirst(w, incoming: Int(w.incoming))
            case .failed: self.alert = AlertInfo(title: "Saved, but not online yet", message: r.pushMessage ?? "The changes are saved here and not on GitHub yet.")
            case .noRemote: self.say("Saved \(r.files) \(r.files == 1 ? "file" : "files") (no online copy to send to)")
            default: self.say(r.commit == nil ? "Nothing new to save" : "Saved \(r.files) \(r.files == 1 ? "file" : "files")")
            }
        }
    }

    func doShare(_ w: Workspace, title: String?, body: String?, draft: Bool) async throws -> PullRequest {
        let pid = w.project, wid = w.id
        var params: [String: Any] = ["project": pid, "workspace": wid, "draft": draft]
        if let title { params["title"] = title }
        if let body { params["body"] = body }
        let pr = Self.pr(try await act("share", params))
        await reload(pid)
        hook {
            await self.studioEvent(w, "shared", "Opened pull request #\(pr.number): \(pr.url)")
            await self.moveCard("share", w)
            await self.robodevShare(w, pr)
        }
        return pr
    }

    func doUpdate(_ w: Workspace) async throws -> UpdateResult {
        let pid = w.project, wid = w.id
        let r = Self.update(try await act("update_from_base", ["project": pid, "workspace": wid]))
        await reload(pid)
        design?.states.appChanged()
        return r
    }

    func updateFromBase(_ w: Workspace) async {
        await attempt("Could not update from \(project?.baseBranch ?? "main")") { _ in
            let r = try await self.doUpdate(w)
            switch r.outcome {
            case .upToDate: self.say("Already up to date with \(w.base)")
            case .updated: self.say("Brought in \(r.commits) \(r.commits == 1 ? "change" : "changes") from \(w.base)")
            case .conflicts: self.dialog = .conflicts(w, r.conflicts, fromBase: true)
            }
        }
    }

    func doPull(_ w: Workspace) async throws -> UpdateResult {
        let core = core, pid = w.project, wid = w.id
        let r = try await offMain { try core.pull(project: pid, workspace: wid) }
        await reload(pid)
        return r
    }

    func pull(_ w: Workspace) async {
        await attempt("Could not pull") { _ in
            let r = try await self.doPull(w)
            if r.outcome == .conflicts { self.dialog = .conflicts(w, r.conflicts, fromBase: false) } else { self.say("Pulled \(r.commits) \(r.commits == 1 ? "commit" : "commits")") }
        }
    }

    func doPark(_ w: Workspace, _ choice: UnsavedChoice) async throws {
        let pid = w.project, wid = w.id
        let unsaved = choice == .save ? "save" : choice == .discard ? "discard" : "ask"
        _ = try await act("park", ["project": pid, "workspace": wid, "unsaved": unsaved], count: UInt32(w.changedFiles.count))
        await reload(pid)
        hook { await self.moveCard("park", w) }
    }

    func park(_ w: Workspace, _ choice: UnsavedChoice = .ask) async {
        if w.id == current?.id, await askAboutEdits("Park", { await self.park(w, choice) }) { return }
        await attempt("Could not park") { _ in try await self.doPark(w, choice) }
    }

    func doResume(_ w: Workspace, devServer: Bool = true) async throws {
        let pid = w.project, wid = w.id
        let robodev = isRobodev(pid)
        _ = try await act("resume", ["project": pid, "workspace": wid, "start_dev_server": devServer && !robodev])
        await reload(pid)
        if robodev, let fresh = ws(wid, in: pid) { await robodevPrepare(fresh, startDevServer: devServer) }
        hook { await self.moveCard("resume", w) }
    }

    func resume(_ w: Workspace) async { await attempt("Could not resume") { _ in try await self.doResume(w) } }

    func doDiscard(_ w: Workspace, confirm: Bool) async throws {
        let pid = w.project, wid = w.id
        // The card move reads the workspace's ticket, which is gone after the discard: move first, take it back if the discard fails.
        let record = confirm ? await moveCard("discard", w) : nil
        do { _ = try await act("discard", ["project": pid, "workspace": wid, "confirm": confirm]) } catch {
            if let record { _ = try? await assistant.perform("boards.undo_move", ["record": String(record)]) }
            throw error
        }
        await reload(pid)
        if isRobodev(pid) { await robodevDiscard(w) }
    }

    func askDiscard(_ w: Workspace) {
        if w.id == current?.id, pendingEdits > 0 {
            Task { _ = await askAboutEdits("Discard", { self.askDiscard(w) }) }
            return
        }
        dialog = .confirm(Confirm(title: "Discard \(w.title)?", message: "Its worktree and local branch are deleted and its dev server stops. The branch on GitHub and any pull request stay.", label: "Discard", destructive: true) {
            await self.attempt("Could not discard") { confirm in try await self.doDiscard(w, confirm: confirm); self.say("Discarded \(w.title)") }
        })
    }

    func doDiscardChanges(_ w: Workspace, paths: [String], confirm: Bool) async throws {
        let core = core, pid = w.project, wid = w.id
        _ = try await offMain { try core.discardChanges(project: pid, workspace: wid, paths: paths, confirm: confirm) }
        await reload(pid)
    }

    func askDiscardChanges(_ w: Workspace, paths: [String]) {
        let what = paths.count == 1 ? paths[0] : "all \(w.changedFiles.count) unsaved changes"
        dialog = .confirm(Confirm(title: "Discard changes?", message: "\(what) goes back to the last save. This cannot be undone.", label: "Discard changes", destructive: true) {
            await self.attempt("Could not discard changes") { confirm in try await self.doDiscardChanges(w, paths: paths, confirm: confirm) }
        })
    }

    func doSignOff(_ w: Workspace, confirm: Bool) async throws -> PullRequest {
        let pid = w.project, wid = w.id
        let pr = Self.pr(try await act("sign_off", ["project": pid, "workspace": wid, "confirm": confirm]))
        await reload(pid)
        hook { await self.moveCard("sign_off", w) }
        reloadProjects()
        return pr
    }

    func askSignOff(_ w: Workspace) {
        let pr = w.pullRequest
        dialog = .confirm(Confirm(title: "Sign off \(w.title)?", message: "Approves \(pr.map { "#\($0.number)" } ?? "the review") and brings the work into \(w.base). The workspace and its dev server are then removed.", label: "Sign off") {
            await self.attempt("Could not sign off") { confirm in let p = try await self.doSignOff(w, confirm: confirm); self.say("Signed off #\(p.number); it is in \(w.base)") }
        })
    }

    // MARK: Dev servers

    func doDev(_ w: Workspace, _ what: DevAction) async throws -> DevServer {
        let core = core, pid = w.project, wid = w.id
        let s = try await offMain {
            switch what {
            case .start: try core.startDevServer(project: pid, workspace: wid)
            case .stop: try core.stopDevServer(project: pid, workspace: wid)
            case .restart: try core.restartDevServer(project: pid, workspace: wid)
            }
        }
        setServer(pid, wid, s)
        return s
    }

    func dev(_ w: Workspace, _ what: DevAction) async {
        await attempt("The dev server did not \(what.rawValue)") { _ in _ = try await self.doDev(w, what) }
    }

    func setServer(_ pid: String, _ wid: String, _ s: DevServer) {
        guard var all = workspaces[pid], let i = all.firstIndex(where: { $0.id == wid }) else { return }
        all[i].devServer = s
        workspaces[pid] = all
        syncDesign()
    }

    func loadOutput(_ w: Workspace) async {
        let core = core, pid = w.project, wid = w.id
        if let lines = try? await offMain({ try core.devServerOutput(project: pid, workspace: wid, maxLines: 200) }) {
            output[key(pid, wid)] = lines
        }
    }

    // MARK: Conflicts

    func doResolve(_ w: Workspace, _ choices: [(String, Resolution)]) async throws -> UpdateResult {
        let core = core, pid = w.project, wid = w.id
        return try await offMain {
            for (path, r) in choices { _ = try core.resolveConflict(project: pid, workspace: wid, path: path, resolution: r) }
            return try core.continueUpdate(project: pid, workspace: wid)
        }
    }

    func doAbort(_ w: Workspace) async throws {
        let core = core, pid = w.project, wid = w.id
        _ = try await offMain { try core.abortUpdate(project: pid, workspace: wid) }
        await reload(pid)
    }

    func openConflicts(_ w: Workspace) {
        dialog = .conflicts(w, w.conflicts, fromBase: w.incoming == 0)
    }

    // MARK: Refresh

    func doRefresh(_ pid: String) async throws -> RefreshResult {
        let core = core
        let r = try await offMain { try core.refresh(project: pid) }
        workspaces[pid] = r.workspaces
        noteChecks(r.workspaces)
        problems = r.problems
        lastRefresh = Date()
        if pid == projectId { syncDesign() }
        return r
    }

    func refresh() async {
        guard let pid = projectId else { return }
        busy += 1
        defer { busy -= 1; progress = nil }
        do { _ = try await doRefresh(pid) } catch { problems = [words(error)] }
    }

    func startTimers() {
        guard timers.isEmpty else { return }
        timers.append(Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            Task { @MainActor in if let pid = self?.projectId { await self?.reload(pid) } }
        })
        // Overview and Build follow the board while they are on screen.
        timers.append(Timer.scheduledTimer(withTimeInterval: 60, repeats: true) { [weak self] _ in
            Task { @MainActor in if let s = self, s.boardsStarted, s.tab == .overview || s.tab == .build { await s.boards.reload() } }
        })
        timers.append(Timer.scheduledTimer(withTimeInterval: 90, repeats: true) { [weak self] _ in
            Task { @MainActor in await self?.refresh() }
        })
    }

    // MARK: Errors become dialogs

    /// Runs `work(confirm: false)`. `ConfirmationNeeded` asks, and on yes runs `work(confirm: true)`.
    func attempt(_ failure: String, _ work: @escaping @MainActor (Bool) async throws -> Void) async {
        busy += 1
        defer { busy -= 1; progress = nil }
        do { try await work(false) } catch { present(error, failure: failure, retry: work) }
    }

    private func present(_ error: Error, failure: String, retry: @escaping @MainActor (Bool) async throws -> Void) {
        guard let e = error as? WorkspaceError else { alert = AlertInfo(title: failure, message: words(error)); return }
        let target = current
        switch e {
        case .ConfirmationNeeded(let message, _, _):
            dialog = .confirm(Confirm(title: "Are you sure?", message: message, label: "Go ahead", destructive: true) {
                do { try await retry(true) } catch { self.alert = AlertInfo(title: failure, message: words(error)) }
            })
        case .UnsavedChanges(let message, let count):
            if let w = target, failure.contains("park") { dialog = .unsavedPark(w, count: Int(count)) }
            else { alert = AlertInfo(title: "Save your changes first", message: message); drawerOpen = true }
        case .Conflicts(let message, _):
            if let w = target, let pid = projectId {
                Task {
                    await self.reload(pid)
                    let fresh = self.ws(w.id, in: pid) ?? w
                    self.dialog = .conflicts(fresh, fresh.conflicts, fromBase: fresh.incoming == 0)
                }
            } else { alert = AlertInfo(title: failure, message: message) }
        case .PullFirst(_, let incoming):
            if let w = target { dialog = .pullFirst(w, incoming: Int(incoming)) } else { alert = AlertInfo(title: failure, message: e.errorDescription ?? "") }
        default:
            alert = AlertInfo(title: failure, message: e.errorDescription ?? "\(e)")
        }
    }

    // MARK: Design canvas

    func syncDesign() {
        syncVariants()
        guard let w = current, w.devServer.status == .running, let url = w.devServer.url else { return }
        let k = "\(w.project)/\(w.id)@\(url)"
        guard k != designKey else { return }
        designKey = k
        if let design { design.reload(url: url) } else {
            design = StudioModel(url: url)
            // The shell's buttons count edits that are only on the page: redraw when they change.
            designSub = design?.$pending.sink { [weak self] _ in self?.objectWillChange.send() }
            // Files a flow export writes are unsaved changes like any other.
            design?.states.flows.onFilesWritten = { [weak self] in Task { @MainActor in if let pid = self?.projectId { await self?.reload(pid) } } }
        }
        design?.rootPath = w.path
        design?.writeRoot = w.path
        syncModes()
    }

    /// Design shows a row of frames for each variant of the current workspace, served by that variant's own dev server.
    func syncVariants() {
        guard let design, let w = current else { return }
        var want: [(id: String, title: String, url: String)] = []
        for v in list where v.kind == .variant && v.parent == w.id && v.project == w.project {
            if v.devServer.status == .running, let u = v.devServer.url { want.append((v.id, v.title, u)) }
            else if v.devServer.status == .stopped, v.status != .parked, !variantStarted.contains(v.id) {
                variantStarted.insert(v.id)
                Task { await dev(v, .start) }
            }
        }
        design.setVariants(want)
    }

    // MARK: Listener (main actor)

    func heard(devServer pid: String, _ wid: String, _ s: DevServer) { setServer(pid, wid, s) }
    func heard(output pid: String, _ wid: String, _ lines: [String]) {
        robodevLogs(pid, wid, lines)
        var all = output[key(pid, wid), default: []]
        all.append(contentsOf: lines)
        if all.count > 500 { all.removeFirst(all.count - 500) }
        output[key(pid, wid)] = all
    }

    func shutdown() {
        if backendStarted { backendModel.core.shutdown() }
        design?.states.shutdown()
        core.shutdown()
    }
}

enum DevAction: String { case start, stop, restart }

private final class Listener: WorkspaceListener, @unchecked Sendable {
    weak var model: AppModel?
    init(_ model: AppModel) { self.model = model }
    func projectsChanged() { Task { @MainActor [weak model] in model?.reloadProjects() } }
    func workspacesChanged(project: String) { Task { @MainActor [weak model] in await model?.reload(project) } }
    func devServerChanged(project: String, workspace: String, server: DevServer) {
        Task { @MainActor [weak model] in model?.heard(devServer: project, workspace, server) }
    }
    func devServerOutput(project: String, workspace: String, lines: [String]) {
        Task { @MainActor [weak model] in model?.heard(output: project, workspace, lines) }
    }
    func progress(project: String, workspace: String, step: String) {
        Task { @MainActor [weak model] in model?.progress = step }
    }
}
