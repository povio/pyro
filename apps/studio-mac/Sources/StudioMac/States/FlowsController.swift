import AppKit
import Foundation
import IOSurface

// MARK: The flow on a Flow page: nodes (States on the canvas), links (arrows), and what the UI does with them.

struct FlowNodeDoc: Equatable {
    var state: String
    var x: Double
    var y: Double
    /// The user put the node here; otherwise the layered layout does.
    var placed = false
}

struct FlowLinkDoc: Identifiable, Equatable {
    var id: String
    var from: String
    var to: String
    var action: String
    var value: String?
    /// The element in the words of its locator: `button “Add”`.
    var element: String
    /// What the arrow says: `click button “Add”`.
    var label: String { (action == "fill" || action == "press") && value != nil ? "\(action) “\(value!)” in \(element)" : "\(action) \(element)" }
}

struct FlowDoc: Equatable {
    var id: String
    var name: String
    var start: String
    var nodes: [FlowNodeDoc]
    var links: [FlowLinkDoc]

    init?(json: String) {
        guard let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any], let id = o["id"] as? String else { return nil }
        self.id = id
        name = o["name"] as? String ?? id
        start = o["start"] as? String ?? ""
        nodes = (o["nodes"] as? [[String: Any]] ?? []).map { FlowNodeDoc(state: $0["state"] as? String ?? "", x: ($0["x"] as? NSNumber)?.doubleValue ?? 0, y: ($0["y"] as? NSNumber)?.doubleValue ?? 0, placed: $0["placed"] as? Bool ?? false) }
        links = (o["links"] as? [[String: Any]] ?? []).map { l in
            FlowLinkDoc(id: l["id"] as? String ?? "", from: l["from"] as? String ?? "", to: l["to"] as? String ?? "", action: l["action"] as? String ?? "click", value: l["value"] as? String, element: describeTarget(l["element"] as? [String: Any] ?? [:]))
        }
    }
}

extension FlowDoc {
    /// Horizontal space between two columns of nodes: room for the arrows' labels.
    static let columnGap: Double = 420
    /// Vertical space between two nodes of a column.
    static let rowGap: Double = 200

    /// The layered layout for frames of `width` x `height`: the start node on the left, each link's target one column to
    /// the right of its source, siblings stacked with a gap; links back to an earlier column do not move anything.
    func autoPositions(width: Double, height: Double) -> [String: CGPoint] {
        var layer: [String: Int] = [:]
        var order: [String] = []   // discovery order
        func walk(from root: String) {
            guard layer[root] == nil else { return }
            layer[root] = 0
            order.append(root)
            var queue = [root]
            while !queue.isEmpty {
                let u = queue.removeFirst()
                for l in links where l.from == u && nodes.contains(where: { $0.state == l.to }) && layer[l.to] == nil {
                    layer[l.to] = layer[u]! + 1
                    order.append(l.to)
                    queue.append(l.to)
                }
            }
        }
        if nodes.contains(where: { $0.state == start }) { walk(from: start) }
        for n in nodes { walk(from: n.state) }   // what the start does not reach follows in its own tree
        // Within a column: by the position of the source in its column, then discovery.
        var columns: [Int: [String]] = [:]
        for s in order { columns[layer[s]!, default: []].append(s) }
        var out: [String: CGPoint] = [:]
        let pitch = height + Self.rowGap
        var lined = Set<String>()
        for c in columns.keys.sorted() {
            var nextY = 0.0
            for s in columns[c]! {
                var y = nextY
                // The first child of a node lines up with it.
                if let parent = links.first(where: { $0.to == s && layer[$0.from] == c - 1 })?.from, !lined.contains(parent), let py = out[parent]?.y {
                    lined.insert(parent)
                    y = max(y, py)
                }
                out[s] = CGPoint(x: Double(c) * (width + Self.columnGap), y: y)
                nextY = y + pitch
            }
        }
        return out
    }

    /// Where each node is: its saved place when the user put it there, otherwise the layered layout.
    func positions(width: Double, height: Double) -> [String: CGPoint] {
        let auto = autoPositions(width: width, height: height)
        var out: [String: CGPoint] = [:]
        for n in nodes { out[n.state] = n.placed ? CGPoint(x: n.x, y: n.y) : (auto[n.state] ?? CGPoint(x: n.x, y: n.y)) }
        return out
    }
}

/// A locator or step target in words.
func describeTarget(_ t: [String: Any]) -> String {
    if let r = t["role"] as? String { return t["name"].flatMap { $0 as? String }.map { "\(r) “\($0)”" } ?? r }
    if let l = t["label"] as? String { return "field “\(l)”" }
    if let x = t["text"] as? String { return "“\(x)”" }
    if let id = t["test_id"] as? String { return "[data-testid=\(id)]" }
    if let c = t["css"] as? String { return c }
    return "an element"
}

/// A recorded step in words.
func describeStep(_ s: [String: Any]) -> String {
    let t = describeTarget(s["target"] as? [String: Any] ?? [:])
    switch s["do"] as? String ?? "" {
    case "click": return "click \(t)"
    case "hover": return "hover \(t)"
    case "fill": return "fill \(t) with “\(s["value"] as? String ?? "")”"
    case "check": return "check \(t)"
    case "uncheck": return "uncheck \(t)"
    case "press": return "press \(s["key"] as? String ?? "") " + (s["target"] != nil ? "at \(t)" : "")
    case "type": return "type “\(s["text"] as? String ?? "")”"
    case "wait": return "wait"
    case let other: return other
    }
}

struct RecordedStep: Identifiable, Equatable {
    let id: Int
    let text: String
}

struct PlayRow: Identifiable, Equatable {
    let id: Int
    /// `node`, `step`, `mismatch`, `failed`, `done`.
    let kind: String
    let text: String
}

/// A finished recording waiting for what to do with it.
struct RecordingDone: Identifiable {
    let id = UUID()
    let frame: UInt32
    let state: String
    let json: String
    let rows: [RecordedStep]
}

final class FlowsController: ObservableObject, FlowsListener, PlayEvents, @unchecked Sendable {
    weak var states: StatesController?
    private(set) var core: Flows?
    private let queue = DispatchQueue(label: "studio.flows")
    @Published var list: [FlowInfo] = []
    /// The flow of the active Flow page.
    @Published var doc: FlowDoc?
    @Published var issues: [FlowIssue] = []
    /// Where each link's element is in the frame showing its source State (CSS px of that frame).
    @Published var boxes: [String: CGRect] = [:]
    @Published var notice: String?
    /// Told when files were written into the worktree, so the shell's changes list counts them.
    var onFilesWritten: (() -> Void)?

    // Recording
    @Published var recording: UInt32? { didSet { lock.lock(); recFrame = recording; lock.unlock() } }
    private let lock = NSLock()
    private var recFrame: UInt32?
    /// Safe from any thread.
    func recordingNow(_ frame: UInt32) -> Bool { lock.lock(); defer { lock.unlock() }; return recFrame == frame }
    @Published var steps: [RecordedStep] = []
    @Published var recorded: RecordingDone?
    private var recordingBase: String?
    private var stepsGeneration = 0

    // Playing
    @Published var playing = false
    @Published var currentNode: String?
    @Published var currentLink: String?
    @Published var playLog: [PlayRow] = []
    @Published var playResult: PlayResult?

    // Export
    @Published var exportText: String?
    @Published var exported: [String] = []

    init(states: StatesController) { self.states = states }

    func attach(worktree: String, states core: States) {
        let f = Flows(worktree: worktree, states: core)
        f.setListener(listener: self)
        self.core = f
        refreshList()
    }

    func detach() {
        core = nil
        list = []
        doc = nil
        issues = []
        boxes = [:]
        recording = nil
        steps = []
    }

    // MARK: Flows

    func refreshList() { list = core?.listFlows() ?? [] }

    func flowsChanged(ids: [String]) {
        DispatchQueue.main.async { [self] in
            refreshList()
            if let d = doc, ids.contains(d.id) { load(d.id) }
        }
    }

    /// Reads the flow, validates it and lays the page out again.
    func load(_ id: String) {
        guard let core else { return }
        if let text = try? core.getFlow(id: id) { doc = FlowDoc(json: text) } else { doc = nil }
        issues = (try? core.validateFlow(id: id)) ?? []
        states?.relayoutLabels()
        refreshBoxes()
    }

    func close() { doc = nil; issues = []; boxes = [:] }

    @discardableResult
    func create(name: String) -> FlowInfo? {
        guard let core else { return nil }
        do { let f = try core.createFlow(name: name); refreshList(); return f } catch { notice = "\(error)"; return nil }
    }

    /// Where a new node goes: right of the last one.
    private func nextPosition() -> (Double, Double) {
        let size = Double(states?.page?.sizes.first?.width ?? 390)
        let right = doc?.nodes.map { $0.x + size }.max() ?? 0
        return doc?.nodes.isEmpty == false ? (right + 160, doc?.nodes.last?.y ?? 0) : (0, 0)
    }

    func addNode(_ state: String) {
        guard let core, let d = doc, !d.nodes.contains(where: { $0.state == state }) else { return }
        let (x, y) = nextPosition()
        do { try core.addNode(flow: d.id, state: state, x: x, y: y) } catch { notice = "\(error)" }
        load(d.id)
        states?.relayout()
    }

    func removeNode(_ state: String) {
        guard let core, let d = doc else { return }
        do { try core.removeNode(flow: d.id, state: state) } catch { notice = "\(error)" }
        load(d.id)
        states?.relayout()
    }

    /// Dragging a node: the canvas moves it at once, the file is written when the drag ends.
    func moveNode(_ state: String, to p: CGPoint, commit: Bool) {
        guard var d = doc, let i = d.nodes.firstIndex(where: { $0.state == state }) else { return }
        d.nodes[i].x = Double(p.x)
        d.nodes[i].y = Double(p.y)
        d.nodes[i].placed = true
        doc = d
        states?.relayoutLabels()
        if commit, let core { do { try core.placeNode(flow: d.id, state: state, x: Double(p.x), y: Double(p.y)) } catch { notice = "\(error)" } }
    }

    /// Edit > Auto layout: every node goes where the layered layout puts it.
    func autoLayout() {
        guard let core, let d = doc else { return }
        do { try core.resetLayout(flow: d.id) } catch { notice = "\(error)" }
        load(d.id)
        states?.relayoutLabels()
        states?.model?.canvas?.fitAll(page: true)
    }

    func removeLink(_ id: String) {
        guard let core, let d = doc else { return }
        do { try core.removeLink(flow: d.id, link: id) } catch { notice = "\(error)" }
        load(d.id)
    }

    /// A link `from` -> `to`, made by the element at the middle of `box` (CSS px) in `frame`.
    @discardableResult
    func link(from: String, to: String, element locator: String, action: String = "click") -> String? {
        guard let core, let d = doc else { return nil }
        guard let target = (try? JSONSerialization.jsonObject(with: Data(locator.utf8))) else { notice = "That element cannot be named for a test."; return nil }
        let link: [String: Any] = ["id": "", "from": from, "to": to, "element": target, "action": action]
        guard let data = try? JSONSerialization.data(withJSONObject: link), let text = String(data: data, encoding: .utf8) else { return nil }
        do {
            if !d.nodes.contains(where: { $0.state == to }) { addNode(to) }
            let id = try core.addLink(flow: d.id, linkJson: text)
            load(d.id)
            return id
        } catch { notice = "\(error)"; return nil }
    }

    /// The locator of the element at (x, y) of `frame`, as JSON; nil when it has none.
    func locate(frame: UInt32, x: Double, y: Double) -> String? {
        guard let core, let t = try? core.locate(frame: frame, x: x, y: y), !t.isEmpty else { return nil }
        return t
    }

    /// Where each link's element is, from the frames showing their source States.
    func refreshBoxes() {
        guard let core, let d = doc, let states else { return }
        let jobs: [(String, UInt32)] = d.links.compactMap { l in states.frame(showing: l.from).map { (l.id, $0) } }
        guard !jobs.isEmpty else { boxes = [:]; return }
        let flow = d.id
        queue.async { [weak self] in
            var out: [String: CGRect] = [:]
            for (link, frame) in jobs {
                if let b = try? core.linkBox(frame: frame, flow: flow, link: link) { out[link] = CGRect(x: b.x, y: b.y, width: b.width, height: b.height) }
            }
            DispatchQueue.main.async {
                guard let self, self.doc?.id == flow else { return }
                self.boxes = out
                self.states?.model?.canvas?.updateOverlays()
            }
        }
    }

    // MARK: Recording

    func isRecording(_ frame: UInt32) -> Bool { recording == frame }

    func startRecording(frame: UInt32) {
        guard let core, recording == nil, let states, states.isStateFrame(frame) else { return }
        do {
            try core.recordStart(frame: frame)
            recordingBase = states.stateSlots.first { $0.id == frame }?.state
            recording = frame
            steps = []
            stepsGeneration = 0
        } catch { notice = "\(error)" }
    }

    /// Runs on the input queue, before the event goes to the page.
    func beforeInput(_ frame: UInt32, _ record: (Flows) throws -> Void) {
        guard recordingNow(frame), let core else { return }
        do { try record(core) } catch { DispatchQueue.main.async { self.notice = "\(error)" } }
    }

    /// Runs on the input queue, after the event went to the page: the step list grows.
    func afterInput(_ frame: UInt32) {
        guard let core, recordingNow(frame) else { return }
        guard let text = try? core.recordSteps(frame: frame) else { return }
        let rows = Self.rows(text)
        DispatchQueue.main.async { [self] in if recording == frame { steps = rows } }
    }

    static func rows(_ json: String) -> [RecordedStep] {
        let arr = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [[String: Any]] ?? []
        return arr.enumerated().map { RecordedStep(id: $0.offset, text: describeStep($0.element)) }
    }

    /// Ends the recording; `recorded` then holds the steps for Save as State or Link to.
    func stopRecording() {
        guard let core, let frame = recording else { return }
        // After the input queue drained, so the last event is in.
        states?.inputQueue.async { [weak self] in
            let text = (try? core.recordFinish(frame: frame)) ?? "[]"
            DispatchQueue.main.async {
                guard let self else { return }
                self.recording = nil
                let rows = Self.rows(text)
                self.steps = rows
                self.recorded = rows.isEmpty ? nil : RecordingDone(frame: frame, state: self.recordingBase ?? "", json: text, rows: rows)
                if rows.isEmpty { self.notice = "Nothing was recorded." }
            }
        }
    }

    func cancelRecording() {
        if let f = recording { core?.recordCancel(frame: f) }
        recording = nil
        recorded = nil
        steps = []
    }

    func discardRecorded() { recorded = nil; steps = [] }

    /// Save as State: a State derived from the one the frame shows, with the recorded steps.
    @discardableResult
    func saveRecordedAsState(name: String) -> String? {
        guard let core, let r = recorded else { return nil }
        do {
            let id = try core.saveStepsAsState(base: r.state, name: name, stepsJson: r.json)
            states?.refreshStates()
            states?.rebuild(ids: [])
            recorded = nil
            steps = []
            return id
        } catch { notice = "\(error)"; return nil }
    }

    /// Link to…: the first step is the arrow's action, the rest happen between.
    @discardableResult
    func linkRecorded(to: String) -> String? {
        guard let core, let r = recorded, let d = doc else { if doc == nil { notice = "Open a Flow page to link into." }; return nil }
        do {
            if !d.nodes.contains(where: { $0.state == r.state }) { addNode(r.state) }
            if !(doc?.nodes.contains(where: { $0.state == to }) ?? false) { addNode(to) }
            let link = try core.linkFromSteps(from: r.state, to: to, stepsJson: r.json)
            let id = try core.addLink(flow: d.id, linkJson: link)
            recorded = nil
            steps = []
            load(d.id)
            return id
        } catch { notice = "\(error)"; return nil }
    }

    // MARK: Playing

    func play(flow: String, done: ((PlayResult?) -> Void)? = nil) {
        guard let core, !playing, let size = states?.page?.sizes.first else { return }
        playing = true
        playLog = []
        playResult = nil
        currentNode = nil
        currentLink = nil
        let (w, h) = (UInt32(size.width), UInt32(size.height))
        queue.async { [weak self] in
            guard let self else { return }
            // The States must be built before frames open on them.
            let ids = DispatchQueue.main.sync { self.doc?.nodes.map(\.state) ?? [] }
            self.states?.core.map { _ = $0.materialize(ids: ids) }
            let result = try? core.play(id: flow, width: w, height: h, scale: 1.0, firstFrame: nil, events: self)
            DispatchQueue.main.async {
                self.playing = false
                self.playResult = result
                self.currentLink = nil
                self.states?.model?.canvas?.updateOverlays()
                done?(result)
            }
        }
    }

    func stopPlaying() { core?.playStop() }

    func event(event e: PlayEventInfo) {
        DispatchQueue.main.async { [self] in
            let n = playLog.count
            switch e.kind {
            case "node-entered":
                currentNode = e.node
                if !e.link.isEmpty { currentLink = e.link }
                playLog.append(PlayRow(id: n, kind: "node", text: "at \(states?.name(e.node) ?? e.node)"))
            case "step-run":
                currentLink = e.link
                playLog.append(PlayRow(id: n, kind: "step", text: e.message))
            case "mismatch":
                playLog.append(PlayRow(id: n, kind: "mismatch", text: "\(states?.name(e.node) ?? e.node) does not look as expected: \(e.message)"))
            case "failed":
                playLog.append(PlayRow(id: n, kind: "failed", text: e.message == "stopped" ? "stopped" : "\(e.link): \(e.message)"))
            case "done":
                playLog.append(PlayRow(id: n, kind: "done", text: e.ok ? "done: every link led where it should" : "done with problems"))
            default: break
            }
            states?.model?.canvas?.updateOverlays()
        }
    }

    // MARK: Export

    func previewExport(flow: String) {
        guard let core else { return }
        do { exportText = try core.exportPreview(id: flow) } catch { notice = "\(error)" }
    }

    @discardableResult
    func writeExport(flow: String) -> [String] {
        guard let core else { return [] }
        do {
            let files = try core.exportFlow(id: flow)
            exported = files
            onFilesWritten?()
            return files
        } catch { notice = "\(error)"; return [] }
    }

    /// Baselines: the picture of each node's frame on the page.
    @discardableResult
    func exportBaselines(flow: String) -> [String] {
        guard let core, let d = doc, let model = states?.model else { return [] }
        var nodes: [String] = [], pngs: [Data] = []
        let review = Review()
        for n in d.nodes {
            guard let frame = states?.frame(showing: n.state), let s = model.lastSurface[frame] else { continue }
            let ptr = UInt64(UInt(bitPattern: Unmanaged.passUnretained(s).toOpaque()))
            if let png = try? review.captureSurfacePng(surface: ptr) { nodes.append(n.state); pngs.append(png) }
        }
        guard !nodes.isEmpty else { notice = "No node has pixels yet."; return [] }
        do {
            let files = try core.exportBaselines(id: flow, nodes: nodes, pngs: pngs)
            exported += files
            onFilesWritten?()
            return files
        } catch { notice = "\(error)"; return [] }
    }
}
