import Combine
import Foundation

// The decoded form of one agent thread, kept in step with the core's log. A snapshot builds it; event batches change it in
// place (the reducer mirrors crates/pyro-studio/src/threads/project.rs). A text delta touches one item's `text` and nothing
// else, so only that row redraws and a 2,000-item thread costs the same per delta as a 2-item one.

enum ItemType { case user, assistant, reasoning, tool, file, subagent, request, error, plan, notice }

/// One transcript item. A class so a row observes its own item: a delta redraws that row only.
@MainActor
final class TItem: ObservableObject, Identifiable {
    nonisolated let id: String
    let run: String
    let type: ItemType
    /// Message, reasoning, plan, notice and error text.
    @Published var text = ""
    /// A tool call's output.
    @Published var output = ""
    /// running, completed or failed (tool calls and subagents).
    @Published var status = "running"
    @Published var done = false
    @Published var children: [TItem] = []
    /// The answer to a request, once given.
    @Published var response: J?
    var name = "", input = "", path = "", summary = ""
    var steer = false
    var requestId = ""
    var request = J(nil)
    var auto = false

    init(id: String, run: String, type: ItemType) { self.id = id; self.run = run; self.type = type }

    /// Added and removed lines of a file change's summary (a unified diff when the agent gave one).
    var changeCounts: (added: Int, removed: Int) {
        var a = 0, r = 0
        for line in summary.split(separator: "\n", omittingEmptySubsequences: true) {
            if line.hasPrefix("+++") || line.hasPrefix("---") { continue }
            if line.hasPrefix("+") { a += 1 } else if line.hasPrefix("-") { r += 1 }
        }
        return (a, r)
    }
}

@MainActor
final class TRun: ObservableObject, Identifiable {
    nonisolated let id: String
    let messageId: String
    @Published var status: String
    @Published var error: String?
    @Published var usage: J?
    @Published var checkpoint: Int?
    init(id: String, messageId: String, status: String = "running") { self.id = id; self.messageId = messageId; self.status = status }
}

/// A transcript row: an item, or the footer that closes a run.
enum TRow: Identifiable {
    case item(TItem)
    case footer(TRun)
    var id: String { switch self { case .item(let i): i.id; case .footer(let r): "footer-\(r.id)" } }
}

struct QueuedItem: Identifiable, Equatable { let id: String; let text: String }
struct PendingItem: Identifiable { let id: String; let run: String; let request: J }

@MainActor
final class ThreadStore: ObservableObject {
    let id: String
    @Published var title = ""
    @Published var workspace = ""
    @Published var provider = ""
    @Published var model: String?
    @Published var effort: String?
    @Published var mode = "approval_required"
    @Published var archived = false
    @Published var status = "idle"
    @Published var sessionFailed = false
    @Published var deleted = false
    @Published var loaded = false
    @Published var rows: [TRow] = []
    @Published var queue: [QueuedItem] = []
    @Published var pending: [PendingItem] = []
    /// Bumped on every change a person would want to scroll to; a subject, so a bump never redraws the transcript.
    let tick = PassthroughSubject<Void, Never>()
    private(set) var runs: [TRun] = []
    private(set) var lastSeq: UInt64 = 0
    private var index: [String: TItem] = [:]
    private var titleLocked = false
    /// How many events were applied; the test reads it.
    private(set) var applied = 0
    var onResync: (() -> Void)?

    init(id: String) { self.id = id }

    var activeRun: TRun? { runs.last { $0.status == "running" } }
    var running: Bool { activeRun != nil }
    func run(_ id: String) -> TRun? { runs.first { $0.id == id } }
    /// Every item at any depth.
    var itemCount: Int { index.count }

    // MARK: Snapshot

    func load(snapshot p: J) {
        title = p["title"].s; workspace = p["workspace"].s; provider = p["provider"].s
        model = p["model"].opt; effort = p["effort"].opt; mode = p["mode"].s
        archived = p["archived"].b; status = p["status"].s; sessionFailed = p["session_failed"].b; deleted = p["deleted"].b
        lastSeq = UInt64(p["last_seq"].i)
        titleLocked = p["title_locked"].b
        index = [:]
        runs = p["runs"].a.map { r in
            let run = TRun(id: r["id"].s, messageId: r["message_id"].s, status: r["status"].s)
            run.error = r["error"].opt; run.usage = r["usage"].exists ? r["usage"] : nil; run.checkpoint = r["checkpoint"].exists ? r["checkpoint"].i : nil
            return run
        }
        var out: [TRow] = []
        let items = p["items"].a.map { makeItem($0) }
        var lastOfRun: [String: Int] = [:]
        for (i, it) in items.enumerated() { lastOfRun[it.run] = i }
        for (i, it) in items.enumerated() {
            out.append(.item(it))
            for r in runs where r.status != "running" && lastOfRun[r.id] == i { out.append(.footer(r)) }
        }
        // A run with no item (it cannot happen, but a footer is better than a lost run).
        for r in runs where r.status != "running" && lastOfRun[r.id] == nil { out.append(.footer(r)) }
        rows = out
        queue = p["queue"].a.map { QueuedItem(id: $0["message_id"].s, text: $0["text"].s) }
        pending = p["pending"].a.map { PendingItem(id: $0["request_id"].s, run: $0["run"].s, request: $0["request"]) }
        loaded = true
        tick.send()
    }

    private func makeItem(_ j: J) -> TItem {
        let body = j["body"]
        let it = TItem(id: j["id"].s, run: j["run"].s, type: type(of: body["type"].s))
        switch it.type {
        case .user: it.text = body["text"].s; it.steer = body["steer"].b
        case .assistant, .reasoning, .plan: it.text = body["text"].s; it.done = body["done"].b
        case .tool: it.name = body["name"].s; it.input = body["input"].s; it.status = body["status"].s; it.output = body["output"].s
        case .file: it.path = body["path"].s; it.summary = body["summary"].s
        case .subagent: it.name = body["name"].s; it.status = body["status"].s; it.children = body["items"].a.map { makeItem($0) }
        case .request: it.requestId = body["request_id"].s; it.request = body["request"]; it.response = body["response"].exists ? body["response"] : nil; it.auto = body["auto"].b
        case .error, .notice: it.text = body["message"].s + body["text"].s
        }
        index[it.id] = it
        return it
    }

    private func type(of s: String) -> ItemType {
        switch s {
        case "user_message": .user; case "assistant_text": .assistant; case "reasoning": .reasoning; case "tool_call": .tool
        case "file_change": .file; case "subagent": .subagent; case "request": .request; case "plan": .plan; case "notice": .notice
        default: .error
        }
    }

    // MARK: Events

    /// Applies a batch of stored events. Returns false when the batch does not follow what is held (a hole in the sequence):
    /// the caller then asks for a fresh snapshot. Merged deltas carry the sequence of the last delta they hold, so a hole before
    /// a delta is allowed; any other event must be the very next one.
    @discardableResult
    func apply(events: [J]) -> Bool {
        var grew = false
        for e in events {
            let seq = UInt64(e["seq"].i)
            let ev = e["event"]
            let kind = ev["type"].s
            if seq <= lastSeq { continue }
            if kind != "item_delta", seq != lastSeq + 1 { return false }
            lastSeq = seq
            applied += 1
            if apply(ev, kind: kind, at: e["at"].i) { grew = true }
        }
        status = statusNow()
        if grew || !events.isEmpty { tick.send() }
        return true
    }

    /// One event; true when a row was added.
    private func apply(_ ev: J, kind: String, at: Int) -> Bool {
        switch kind {
        case "thread_created":
            workspace = ev["workspace"].s; provider = ev["provider"].s; model = ev["model"].opt; effort = ev["effort"].opt; mode = ev["mode"].s
            if let t = ev["title"].opt { title = t; titleLocked = true } else { title = "New thread" }
            loaded = true
        case "user_message":
            queue.removeAll { $0.id == ev["message_id"].s }
            let it = TItem(id: ev["message_id"].s, run: ev["run"].s, type: .user)
            it.text = ev["text"].s; it.steer = ev["steer"].b
            index[it.id] = it; rows.append(.item(it))
            if !titleLocked { title = String(it.text.split(separator: "\n").first?.trimmingCharacters(in: .whitespaces).prefix(60) ?? ""); titleLocked = true }
            return true
        case "message_queued": queue.append(QueuedItem(id: ev["message_id"].s, text: ev["text"].s))
        case "message_unqueued": queue.removeAll { $0.id == ev["message_id"].s }
        case "queue_reordered":
            var old = queue; var next: [QueuedItem] = []
            for id in ev["order"].a.map(\.s) { if let i = old.firstIndex(where: { $0.id == id }) { next.append(old.remove(at: i)) } }
            queue = next + old
        case "run_started":
            sessionFailed = false
            runs.append(TRun(id: ev["run"].s, messageId: ev["message_id"].s))
        case "checkpoint_recorded":
            run(ev["run"].s)?.checkpoint = ev["number"].i
        case "item_started":
            let kindJ = ev["kind"]
            let body: [String: Any]
            switch kindJ["type"].s {
            case "assistant_text": body = ["type": "assistant_text", "text": "", "done": false]
            case "reasoning": body = ["type": "reasoning", "text": "", "done": false]
            case "tool_call": body = ["type": "tool_call", "name": kindJ["name"].s, "input": kindJ["input"].s, "status": "running", "output": ""]
            case "file_change": body = ["type": "file_change", "path": kindJ["path"].s, "summary": kindJ["summary"].s]
            case "subagent": body = ["type": "subagent", "name": kindJ["name"].s, "status": "running", "items": []]
            case "plan": body = ["type": "plan", "text": kindJ["text"].s, "done": false]
            case "notice": body = ["type": "notice", "text": kindJ["text"].s]
            default: body = ["type": "error", "message": kindJ["message"].s]
            }
            let it = makeItem(J(["id": ev["item"].s, "run": ev["run"].s, "body": body]))
            if let parent = ev["parent"].opt, let p = index[parent], p.type == .subagent { p.children.append(it); return false }
            rows.append(.item(it))
            return true
        case "item_delta":
            if let it = index[ev["item"].s] {
                switch it.type {
                case .assistant, .reasoning, .plan: it.text += ev["text"].s
                case .tool: it.output += ev["text"].s
                default: break
                }
            }
        case "item_completed":
            if let it = index[ev["item"].s] {
                switch it.type {
                case .assistant, .reasoning, .plan: it.done = true
                case .tool: it.status = ev["status"].s; if let o = ev["output"].opt { it.output = o }
                case .subagent: it.status = ev["status"].s
                default: break
                }
            }
        case "runtime_request_opened":
            pending.append(PendingItem(id: ev["request_id"].s, run: ev["run"].s, request: ev["request"]))
            let it = TItem(id: "request-\(ev["request_id"].s)", run: ev["run"].s, type: .request)
            it.requestId = ev["request_id"].s; it.request = ev["request"]
            index[it.id] = it; rows.append(.item(it))
            return true
        case "runtime_request_resolved":
            pending.removeAll { $0.id == ev["request_id"].s }
            if let it = index["request-\(ev["request_id"].s)"] { it.response = ev["response"]; it.auto = ev["auto"].b }
        case "run_completed": return end(ev["run"].s, "completed", error: nil, usage: ev["usage"])
        case "run_failed":
            let msg = ev["message"].s
            let e = TItem(id: "error-\(ev["run"].s)", run: ev["run"].s, type: .error)
            e.text = msg; index[e.id] = e; rows.append(.item(e))
            _ = end(ev["run"].s, "failed", error: msg, usage: J(nil))
            return true
        case "run_interrupted": return end(ev["run"].s, "interrupted", error: nil, usage: J(nil))
        case "model_set": model = ev["model"].opt
        case "effort_set": effort = ev["effort"].opt
        case "runtime_mode_set": mode = ev["mode"].s
        case "renamed": title = ev["title"].s; titleLocked = true
        case "archived": archived = ev["archived"].b
        case "rolled_back": rollBack(to: ev["run"].s, checkpoint: ev["checkpoint"].i); return true
        case "session_failed":
            sessionFailed = true
            let msg = ev["message"].s
            let dup = runs.last.map { $0.status == "failed" && $0.error == msg } ?? false
            var added = false
            if !dup {
                let e = TItem(id: "session-error-\(lastSeq)", run: runs.last?.id ?? "", type: .error)
                e.text = msg; index[e.id] = e; rows.append(.item(e)); added = true
            }
            if ev["resume_rejected"].b {
                let n = TItem(id: "session-notice-\(lastSeq)", run: runs.last?.id ?? "", type: .notice)
                n.text = "The earlier conversation could not be continued. The next message starts a new one."
                index[n.id] = n; rows.append(.item(n)); added = true
            }
            return added
        case "thread_deleted": deleted = true
        default: break
        }
        return false
    }

    /// Ends a run: its footer joins the transcript and what it was still asking is withdrawn.
    private func end(_ id: String, _ status: String, error: String?, usage: J) -> Bool {
        guard let r = run(id) else { return false }
        r.status = status; r.error = error; r.usage = usage.exists ? usage : nil
        pending.removeAll { $0.run == id }
        rows.append(.footer(r))
        return true
    }

    private func rollBack(to run: String, checkpoint: Int) {
        guard let at = runs.firstIndex(where: { $0.id == run }) else { return }
        let dropped = Set(runs[at...].map(\.id))
        runs.removeSubrange(at...)
        rows.removeAll { switch $0 { case .item(let i): dropped.contains(i.run); case .footer(let r): dropped.contains(r.id) } }
        pending.removeAll { dropped.contains($0.run) }
        index = index.filter { !dropped.contains($0.value.run) }
    }

    private func statusNow() -> String {
        if activeRun != nil { return pending.isEmpty ? "running" : "waiting_for_user" }
        if sessionFailed || runs.last?.status == "failed" { return "failed" }
        return "idle"
    }
}
