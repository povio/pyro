import Combine
import Foundation
import SwiftUI

/// A provider as `Threads.providers()` reports it.
struct TProvider: Identifiable, Equatable {
    struct Model: Identifiable, Equatable { let key: String?; let name: String; let note: String; var id: String { key ?? "default" } }
    let id: String
    let name: String
    let installed: Bool
    let models: [Model]
    let efforts: [String]
    let modes: [String]
}

/// One row of the thread list.
struct TSummary: Identifiable, Equatable {
    let id: String
    var title: String
    var workspace: String
    var provider: String
    var status: String
    var pending: Int
    var queued: Int
    var archived: Bool
    var updatedAt: Int
    var preview: String
    var model: String?
    var mode: String

    init(_ j: J) {
        id = j["id"].s; title = j["title"].s; workspace = j["workspace"].s; provider = j["provider"].s; status = j["status"].s
        pending = j["pending_requests"].i; queued = j["queued"].i; archived = j["archived"].b; updatedAt = j["updated_at"].i
        preview = j["preview"].s; model = j["model"].opt; mode = j["mode"].s
    }
}

/// The words a person sees for a mode.
func modeWords(_ m: String) -> (name: String, note: String) {
    switch m {
    case "approval_required": ("Ask before everything", "Every file change and command waits for your answer.")
    case "auto_accept_edits": ("Accept edits", "File changes go through; commands still ask.")
    case "auto": ("Auto", "File changes and commands go through.")
    case "full_access": ("Full access", "The agent can do anything in this workspace without asking. Use it only for work you trust.")
    default: (m, "")
    }
}

func statusWords(_ s: String) -> String {
    switch s { case "running": "Running"; case "waiting_for_user": "Waiting for you"; case "failed": "Failed"; default: "Idle" }
}

/// Threads of the app: the core's `Threads` object, the thread list, and one `ThreadStore` per thread that is open. Every
/// callback of the core arrives on a library thread; the JSON is parsed there and applied on the main queue, in order.
@MainActor
final class ThreadsModel: ObservableObject {
    weak var app: AppModel?
    /// nil when the core could not start (the text is in `startError`).
    private(set) var core: Threads?
    let startError: String?
    @Published var providers: [TProvider] = []
    @Published private(set) var all: [TSummary] = []
    /// Requests waiting for the person, across threads (the core's `waiting()`).
    @Published private(set) var waiting: [J] = []
    @Published var selected: String?
    /// Set when the person asked for a new thread (the composer shows the pickers).
    @Published var creating = false
    @Published var lastError: String?
    /// Unsent text per thread; "new" is the new-thread composer.
    @Published var drafts: [String: String] = [:]
    private var byId: [String: TSummary] = [:]
    private var listSub: ThreadsSubscription?
    private var listHear: ListHear?
    private var stores: [String: ThreadStore] = [:]
    private var subs: [String: ThreadsSubscription] = [:]
    private var generation: [String: Int] = [:]
    private var storeSubs: [String: AnyCancellable] = [:]
    /// Batches applied to open threads and how long the main thread spent on them (the test reads these).
    var applyMillis: [Double] = []

    init(app: AppModel) {
        self.app = app
        do {
            let t = try Threads(workspaces: app.core, assistant: app.assistant.core)
            core = t; startError = nil
        } catch {
            core = nil; startError = threadsWords(error)
        }
        guard let core else { return }
        providers = Self.decodeProviders(core.providers())
        let h = ListHear(self)
        listHear = h
        listSub = try? core.subscribeList(listener: h)
    }

    deinit { listSub?.cancel(); subs.values.forEach { $0.cancel() } }

    /// Lets go of the core (the app model is being opened again on the same data folder, or the app ends).
    func close() {
        listSub?.cancel(); listSub = nil
        subs.values.forEach { $0.cancel() }; subs = [:]; stores = [:]; storeSubs = [:]
        core = nil
    }

    static func decodeProviders(_ text: String) -> [TProvider] {
        J(text: text).a.map { p in
            TProvider(id: p["id"].s, name: p["name"].s, installed: p["installed"].b,
                      models: p["models"].a.map { TProvider.Model(key: $0["id"].opt, name: $0["name"].s, note: $0["note"].s) },
                      efforts: p["efforts"].a.map(\.s), modes: p["modes"].a.map(\.s))
        }
    }

    var usingFake: Bool { core?.usingFake() ?? false }
    func provider(_ id: String) -> TProvider? { providers.first { $0.id == id } }

    // MARK: The list

    /// Threads of a workspace, newest change first.
    func threads(in workspace: String) -> [TSummary] { all.filter { $0.workspace == workspace }.map(live) }
    func summary(_ id: String) -> TSummary? { byId[id].map(live) }

    /// The row of the open thread says what the thread itself says (the list stream can be a batch behind it).
    private func live(_ s: TSummary) -> TSummary {
        guard s.id == selected, let st = stores[s.id], st.loaded else { return s }
        var o = s
        o.title = st.listState.title; o.status = st.listState.status; o.pending = st.listState.pending; o.queued = st.listState.queued
        if !st.listState.preview.isEmpty { o.preview = st.listState.preview }
        return o
    }
    var pendingCount: Int { all.reduce(0) { $0 + $1.pending } }
    func workspaceKey(_ w: Workspace) -> String { "\(w.project)/\(w.id)" }

    fileprivate func heard(list batch: [String: Any]) {
        let b = J(batch)
        if b["snapshot"].exists { byId = Dictionary(b["snapshot"].a.map { ($0["id"].s, TSummary($0)) }, uniquingKeysWith: { $1 }) }
        for c in b["changes"].a {
            if c["type"].s == "providers_changed" { refreshProviders(); continue }
            if c["type"].s == "removed" { byId[c["id"].s] = nil; forget(c["id"].s) } else { let s = TSummary(c["thread"]); byId[s.id] = s }
        }
        let before = pendingCount
        all = byId.values.sorted { $0.updatedAt != $1.updatedAt ? $0.updatedAt > $1.updatedAt : $0.id < $1.id }
        if before != pendingCount || b["snapshot"].exists || waiting.count != pendingCount { refreshWaiting() }
        if let s = selected, byId[s] == nil { selected = nil }
    }

    /// An agent reported its own model list: the pickers read the new one.
    func refreshProviders() {
        guard let core else { return }
        let next = Self.decodeProviders(core.providers())
        if next != providers { providers = next }
    }

    func refreshWaiting() {
        guard let core else { return }
        waiting = J(text: core.waiting()).a
    }

    // MARK: Open threads

    /// The store of a thread, subscribed on first use. The snapshot arrives with the first batch.
    func store(_ id: String) -> ThreadStore {
        if let s = stores[id] { return s }
        let s = ThreadStore(id: id)
        stores[id] = s
        storeSubs[id] = s.$listState.dropFirst().sink { [weak self] _ in self?.objectWillChange.send() }
        s.onResync = { [weak self] in self?.resubscribe(id) }
        subscribe(id, after: nil)
        return s
    }

    private func subscribe(_ id: String, after: UInt64?) {
        guard let core else { return }
        subs[id]?.cancel()
        let gen = (generation[id] ?? 0) + 1
        generation[id] = gen
        let hear = StoreHear(self, id: id, generation: gen)
        do { subs[id] = try core.subscribe(thread: id, afterSequence: after, listener: hear) } catch { lastError = threadsWords(error); stores[id]?.loaded = true }
    }

    private func resubscribe(_ id: String) { subscribe(id, after: nil) }

    func forget(_ id: String) {
        subs[id]?.cancel(); subs[id] = nil; stores[id] = nil; storeSubs[id] = nil
    }

    fileprivate func heard(thread id: String, generation gen: Int, batch: [String: Any]) {
        guard generation[id] == gen, let store = stores[id] else { return }
        let t0 = DispatchTime.now().uptimeNanoseconds
        let b = J(batch)
        if b["snapshot"].exists { store.load(snapshot: b["snapshot"]) }
        let events = b["events"].a
        if !events.isEmpty, !store.apply(events: events) {
            // A hole in the sequence: start again from a snapshot.
            resubscribe(id)
        }
        applyMillis.append(Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6)
    }

    // MARK: Buttons (every one catches its failure into words)

    private func fail(_ error: Error) {
        let m = threadsWords(error)
        lastError = m
        app?.alert = AlertInfo(title: "Could not do that", message: m)
    }

    /// A new thread in a workspace. Returns its id.
    @discardableResult
    func create(workspace w: Workspace, provider: String, model: String?, effort: String?, mode: String, title: String? = nil) async -> String? {
        guard let core else { return nil }
        let (p, ws) = (w.project, w.id)
        do {
            let id = try await offMain { try core.create(project: p, workspace: ws, provider: provider, model: model, effort: effort, mode: mode, title: title) }
            selected = id
            creating = false
            _ = store(id)
            return id
        } catch { fail(error); return nil }
    }

    /// Sends a message. On a running thread it queues, or with `steer` goes into the run.
    @discardableResult
    func send(_ thread: String, _ text: String, steer: Bool = false) -> String? {
        guard let core else { return nil }
        do { return try core.send(thread: thread, text: text, steer: steer) } catch { fail(error); return nil }
    }

    func interrupt(_ thread: String) { run { try $0.interrupt(thread: thread) } }
    func queueRemove(_ thread: String, _ message: String) { run { try $0.queueRemove(thread: thread, messageId: message) } }
    func queueReorder(_ thread: String, _ order: [String]) { run { try $0.queueReorder(thread: thread, order: order) } }
    func setModel(_ thread: String, _ m: String?) { run { try $0.setModel(thread: thread, model: m) } }
    func setEffort(_ thread: String, _ e: String?) { run { try $0.setEffort(thread: thread, effort: e) } }
    func setMode(_ thread: String, _ m: String) { run { try $0.setMode(thread: thread, mode: m) } }
    func rename(_ thread: String, _ title: String) { run { try $0.rename(thread: thread, title: title) } }
    func archive(_ thread: String, _ archived: Bool) { run { try $0.archive(thread: thread, archived: archived) } }

    func delete(_ thread: String) {
        run { try $0.delete(thread: thread) }
    }

    func respond(_ thread: String, request: String, decision: String, answers: [String: [String]]? = nil) {
        let text = answers.map { jsonText($0) }
        run { try $0.respond(thread: thread, requestId: request, decision: decision, answersJson: text) }
    }

    func rollback(_ thread: String, run runId: String) { run { try $0.rollback(thread: thread, run: runId) } }

    /// The unified diff of what a run changed; runs git, so off the main thread.
    func turnDiff(_ thread: String, run runId: String) async -> String {
        guard let core else { return "" }
        do { return try await offMain { try core.turnDiff(thread: thread, run: runId) } } catch { fail(error); return "" }
    }

    private func run(_ body: (Threads) throws -> Void) {
        guard let core else { return }
        do { try body(core) } catch { fail(error) }
    }

    // MARK: Navigation

    /// Opens Build on a thread (a request in Overview or the top bar leads here).
    func open(thread id: String) async {
        guard let app, let s = byId[id] ?? Optional(summaryFallback(id)) else { return }
        let parts = s.workspace.split(separator: "/", maxSplits: 1).map(String.init)
        guard parts.count == 2 else { return }
        if app.projectId != parts[0] { await app.open(project: parts[0]) }
        await app.boards.load()
        if let key = app.boards.items.first(where: { $0["workspace"].s == parts[1] })?["key"].s {
            await app.boards.open(card: key)
            app.boards.tab = .chat
        } else { app.tab = .build }
        selected = id
        creating = false
    }

    private func summaryFallback(_ id: String) -> TSummary { TSummary(J(["id": id])) }
}

func threadsWords(_ e: Error) -> String {
    if let t = e as? ThreadsFfiError, case .Failed(let m) = t { return m }
    return actionWords(e)
}

// MARK: Callbacks of the core

private final class ListHear: ThreadListListener, @unchecked Sendable {
    weak var model: ThreadsModel?
    init(_ m: ThreadsModel) { model = m }
    func listChanged(batchJson: String) {
        guard let o = (try? JSONSerialization.jsonObject(with: Data(batchJson.utf8))) as? [String: Any] else { return }
        let box = Boxed(o)
        DispatchQueue.main.async { [weak model] in MainActor.assumeIsolated { model?.heard(list: box.value) } }
    }
}

private final class StoreHear: ThreadListener, @unchecked Sendable {
    weak var model: ThreadsModel?
    let id: String
    let generation: Int
    init(_ m: ThreadsModel, id: String, generation: Int) { model = m; self.id = id; self.generation = generation }
    func threadEvents(thread: String, batchJson: String) {
        guard let o = (try? JSONSerialization.jsonObject(with: Data(batchJson.utf8))) as? [String: Any] else { return }
        let box = Boxed(o)
        let (id, gen) = (self.id, generation)
        DispatchQueue.main.async { [weak model] in MainActor.assumeIsolated { model?.heard(thread: id, generation: gen, batch: box.value) } }
    }
}

/// A parsed batch handed from the library's thread to the main queue (it is read once there and never touched again here).
private final class Boxed: @unchecked Sendable { let value: [String: Any]; init(_ v: [String: Any]) { value = v } }
