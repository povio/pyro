import AppKit
import Foundation
import Combine
import SwiftUI

/// The assistant in the app: the `Assistant` object of the core, the threads and approvals it reports, the host
/// actions it asks the app to perform, and the spotlight / thread panel state.
@MainActor
final class AssistantModel: ObservableObject {
    let core: Assistant
    weak var app: AppModel?
    @Published var providers: [ProviderStatus] = []
    @Published var threads: [ThreadInfo] = []
    @Published var approvals: [Approval] = []
    @Published var actions: [ActionInfo] = []
    @Published var log: [ActionLogEntry] = []
    @Published var spotlight = false
    @Published var panelOpen = false
    @Published var openThread: String?
    @Published var error: String?
    private var refreshing: Set<String> = []
    private var dirty: Set<String> = []
    private var listener: AssistantHear?
    private var bridge: HostBridge
    private var forward: Any?

    init(app: AppModel) {
        self.app = app
        let b = HostBridge()
        bridge = b
        let env = ProcessInfo.processInfo.environment
        core = Assistant(workspaces: app.core, host: b, mcpBinary: env["PYRO_STUDIO_MCP"], claudePath: env["PYRO_STUDIO_CLAUDE"], codexPath: nil)
        b.app = app
        forward = objectWillChange.sink { [weak app] _ in app?.objectWillChange.send() }
        let l = AssistantHear(self)
        listener = l
        core.setListener(listener: l)
        threads = core.listThreads(project: nil)
        approvals = core.pendingApprovals()
        Task { await detect() }
        Task { actions = (try? await offMain { [core] in core.listActions() }) ?? [] }
    }

    func detect() async {
        providers = await (try? offMain { [core] in core.detectProviders() }) ?? []
    }

    func status(_ k: ProviderKind) -> ProviderStatus? { providers.first { $0.kind == k } }

    /// Why a provider cannot be used, or nil when it can.
    func unavailable(_ k: ProviderKind) -> String? {
        guard let s = status(k) else { return "Checking…" }
        if !s.installed { return s.detail }
        if s.signedIn == false { return s.detail }
        return nil
    }

    func threads(of workspace: String) -> [ThreadInfo] { threads.filter { $0.workspace == workspace } }
    func thread(_ id: String?) -> ThreadInfo? { id.flatMap { i in threads.first { $0.id == i } } }

    // MARK: Actions through the bus (the buttons and the agents share the log)

    @discardableResult
    func perform(_ name: String, _ params: [String: Any] = [:], actor: Actor = .user) async throws -> String {
        let json = (try? JSONSerialization.data(withJSONObject: params)).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
        let core = core
        return try await offMain { try core.perform(name: name, paramsJson: json, actor: actor) }
    }

    /// A button of the app, through the bus as the user; failures become the usual alert.
    func user(_ name: String, _ params: [String: Any] = [:]) {
        Task {
            do { _ = try await perform(name, params) } catch { app?.alert = AlertInfo(title: "Could not \(name.replacingOccurrences(of: "_", with: " "))", message: actionWords(error)) }
        }
    }

    // MARK: Asking

    func context() -> AskContext {
        guard let d = app?.design else { return AskContext(selection: nil, pendingEditIntentsJson: nil, route: nil, state: nil, note: app?.modeContext) }
        var sel: SelectionContext?
        if let h = d.selection {
            let i = d.inspection
            let src = i?.source
            let root = app?.current?.path ?? ""
            var file = src?.file
            if let f = file, !root.isEmpty, f.hasPrefix(root + "/") { file = String(f.dropFirst(root.count + 1)) }
            sel = SelectionContext(element: describe(h), component: i?.components.first, sourceFile: file, sourceLine: src?.line, matchedRule: nil, text: nil)
        }
        let pending = d.pending.isEmpty ? nil : d.studio?.editPendingJson()
        return AskContext(selection: sel, pendingEditIntentsJson: pending, route: nil, state: nil, note: app?.tab == .test || app?.tab == .demo ? app?.modeContext : nil)
    }

    func describe(_ h: HitInfo) -> String {
        var s = h.tag
        if !h.id.isEmpty { s += "#" + h.id }
        if let c = h.classes.split(separator: " ").first { s += "." + c }
        return s
    }

    /// "Run here": a thread in the current workspace, asked at once.
    func askHere(provider: ProviderKind, text: String) async throws -> ThreadInfo {
        guard let w = app?.current else { throw AssistantError.NotFound(message: "No workspace is open.") }
        let ctx = context(), core = core
        let t = try await offMain { try core.createThread(project: w.project, workspace: w.id, provider: provider, title: nil, permission: .edit, model: ProcessInfo.processInfo.environment["PYRO_STUDIO_MODEL"]) }
        try await offMain { try core.ask(thread: t.id, text: text, context: ctx) }
        openThread = t.id
        panelOpen = true
        refreshThreads()
        return t
    }

    /// "Try as N variants": N child workspaces, one agent in each.
    func askVariants(provider: ProviderKind, text: String, n: Int) async throws -> [VariantRun] {
        guard let w = app?.current else { throw AssistantError.NotFound(message: "No workspace is open.") }
        let ctx = context(), core = core
        let runs = try await offMain { try core.askAsVariant(project: w.project, workspace: w.id, provider: provider, text: text, n: UInt32(n), context: ctx, permission: .edit, model: ProcessInfo.processInfo.environment["PYRO_STUDIO_MODEL"]) }
        openThread = runs.first?.thread
        panelOpen = true
        refreshThreads()
        await app?.reload(w.project)
        return runs
    }

    func keep(_ variant: Workspace) async {
        let core = core
        do {
            let r = try await offMain { try core.keepVariant(project: variant.project, variant: variant.id) }
            await app?.reload(variant.project)
            if r.outcome == .conflicts, let parent = app?.ws(variant.parent ?? "", in: variant.project) { app?.dialog = .conflicts(parent, r.conflicts, fromBase: false) }
            else { app?.say("Kept \(variant.title)") }
        } catch { app?.alert = AlertInfo(title: "Could not keep the variant", message: actionWords(error)) }
        refreshThreads()
    }

    func discard(_ variant: Workspace) async {
        let core = core
        do {
            try await offMain { try core.discardVariant(project: variant.project, variant: variant.id) }
            await app?.reload(variant.project)
        } catch { app?.alert = AlertInfo(title: "Could not discard the variant", message: actionWords(error)) }
        refreshThreads()
    }

    func stop(_ id: String) { let core = core; Task { _ = try? await offMain { core.stop(thread: id) } } }

    func delete(_ id: String) {
        let core = core
        Task { _ = try? await offMain { try core.deleteThread(id: id) }; if openThread == id { openThread = nil }; refreshThreads() }
    }

    func approve(_ a: Approval) { let core = core; Task { do { try await offMain { try core.approve(approvalId: a.id) } } catch { self.error = actionWords(error) } } }
    func deny(_ a: Approval) { let core = core; Task { do { try await offMain { try core.deny(approvalId: a.id) } } catch { self.error = actionWords(error) } } }

    // MARK: Listener (main actor)

    func refreshThreads() { threads = core.listThreads(project: nil); approvals = core.pendingApprovals() }

    func heard(thread id: String) {
        guard !refreshing.contains(id) else { dirty.insert(id); return }
        refreshing.insert(id)
        Task {
            repeat {
                dirty.remove(id)
                try? await Task.sleep(nanoseconds: 80_000_000)
                if let t = try? core.thread(id: id) {
                    if let i = threads.firstIndex(where: { $0.id == id }) { threads[i] = t } else { threads.insert(t, at: 0) }
                }
                approvals = core.pendingApprovals()
            } while dirty.contains(id)
            refreshing.remove(id)
        }
    }

    func heard(action e: ActionLogEntry) {
        if let i = log.firstIndex(where: { $0.id == e.id }) { log[i] = e } else { log.append(e); if log.count > 200 { log.removeFirst() } }
    }
}

func actionWords(_ error: Error) -> String {
    switch error {
    case let e as ActionError:
        switch e {
        case .Unknown(let m), .Invalid(let m), .Denied(let m), .HostUnavailable(let m): return m
        case .Failed(_, let m): return m
        }
    case let e as AssistantError:
        switch e {
        case .NotFound(let m), .Invalid(let m), .Busy(let m), .ProviderUnavailable(let m), .BaseIsReadOnly(let m), .Storage(let m): return m
        case .Workspace(_, let m): return m
        }
    default: return words(error)
    }
}

private final class AssistantHear: AssistantListener, @unchecked Sendable {
    weak var model: AssistantModel?
    init(_ m: AssistantModel) { model = m }
    func threadChanged(thread: ThreadInfo) { Task { @MainActor [weak model] in model?.heard(thread: thread.id) } }
    func threadEvent(thread: String, event: ThreadEvent) { Task { @MainActor [weak model] in model?.heard(thread: thread) } }
    func actionLogged(entry: ActionLogEntry) { Task { @MainActor [weak model] in model?.heard(action: entry) } }
    func approvalNeeded(approval: Approval) { Task { @MainActor [weak model] in model?.refreshThreads() } }
    func approvalResolved(approvalId: String, approved: Bool) { Task { @MainActor [weak model] in model?.refreshThreads() } }
}

/// The host actions come in on a background thread; the app answers them on the main actor.
final class HostBridge: ActionHost, @unchecked Sendable {
    weak var app: AppModel?
    func perform(name: String, paramsJson: String, actor: Actor) throws -> String {
        let sem = DispatchSemaphore(value: 0)
        var out: Result<String, ActionError> = .failure(.HostUnavailable(message: "The app did not answer."))
        Task { @MainActor [weak self] in
            if let app = self?.app { out = await app.host(name, paramsJson) }
            sem.signal()
        }
        sem.wait()
        return try out.get()
    }
}
