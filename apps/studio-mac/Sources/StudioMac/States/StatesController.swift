import AppKit
import Foundation
import IOSurface
import SwiftUI

// MARK: Canvas pages (saved in <worktree>/.pyro-studio/canvas.json)

struct CanvasSize: Codable, Equatable, Identifiable {
    var name: String
    var width: Int
    var height: Int
    var mobile: Bool
    var id: String { name }
    static let defaults = [
        CanvasSize(name: "Phone", width: 390, height: 844, mobile: true),
        CanvasSize(name: "Tablet", width: 820, height: 1180, mobile: true),
        CanvasSize(name: "Desktop", width: 1280, height: 900, mobile: false),
    ]
}

/// A page: a grid. Rows are States (by id), columns are sizes.
struct CanvasPage: Codable, Equatable, Identifiable {
    var id: String
    var name: String
    var sizes: [CanvasSize]
    var rows: [String]
    /// A Flow page: the frames are this flow's nodes (one State each, at the first size), at the flow's positions.
    var flow: String?
}

struct CanvasFile: Codable {
    var version = 1
    var activePage: String?
    var pages: [CanvasPage]
}

let livePageId = "live"

/// What the State frames on the canvas need, and everything about States the app does: the `States`
/// object of the workspace, its list and build status, the pages, frames opened from them, input
/// to them, Reset to state, copy and paste.
final class StatesController: ObservableObject, StatesListener, @unchecked Sendable {
    weak var model: StudioModel?
    @Published var states: [StateInfo] = []
    @Published var status: [String: StateStatus] = [:]
    @Published var server: ServerStatus?
    @Published var selected: String?
    @Published var pages: [CanvasPage] = []
    @Published var activePage = livePageId
    @Published var stateSlots: [FrameSlot] = []
    @Published var counts: [UInt32: UInt64] = [:]
    @Published var openErrors: [UInt32: String] = [:]
    @Published var notice: String?
    @Published var stateGeneration = 0
    /// The left sidebar's tab: "layers" or "states".
    @Published var leftTab = "layers"

    private(set) var core: States?
    private(set) var worktree: String?
    private var nextFrame: UInt32 = 1000
    /// Frame -> State and the build hash it was opened (or reset) at; main thread.
    private var opened: [UInt32: (state: String, hash: String)] = [:]
    /// Frame ids by "state|size", so a page edit keeps the frames it still shows.
    private var frameKeys: [String: UInt32] = [:]
    let openQueue = DispatchQueue(label: "studio.states.open", attributes: .concurrent)
    let inputQueue = DispatchQueue(label: "studio.states.input")
    private var timer: Timer?
    private var saveTimers: [String: Timer] = [:]
    private var monitor: Any?
    /// Measured: when a frame was asked for and when its first pixels came (main thread).
    var openedAt: [UInt32: CFTimeInterval] = [:]
    var firstPixels: [UInt32: CFTimeInterval] = [:]
    var openCalledAt: [UInt32: CFTimeInterval] = [:]
    var focusedFrame: UInt32?
    /// The flow of the Flow page on show, its recorder and player (see FlowsController).
    lazy var flows = FlowsController(states: self)

    init(model: StudioModel) { self.model = model }

    // MARK: Attach

    func attach(worktree: String?) {
        guard worktree != self.worktree else { return }
        detach()
        self.worktree = worktree
        guard let worktree else { return }
        let core = States(worktree: worktree, pyro: nil, frames: model!)
        core.setListener(listener: self)
        self.core = core
        flows.attach(worktree: worktree, states: core)
        loadCanvas()
        refreshStates()
        if let url = model?.url { core.setAppUrl(url: url) }
        timer = Timer.scheduledTimer(withTimeInterval: 3, repeats: true) { [weak self] _ in
            guard let self, let core = self.core else { return }
            self.openQueue.async { _ = core.rescan() }
        }
        installMonitor()
    }

    func detach() {
        timer?.invalidate()
        timer = nil
        saveTimers.values.forEach { $0.invalidate() }
        saveTimers = [:]
        let old = core
        core = nil
        flows.detach()
        opened = [:]
        frameKeys = [:]
        stateSlots = []
        states = []
        status = [:]
        counts = [:]
        selected = nil
        if activePage != livePageId { activePage = livePageId; model?.canvas?.rebuild(fit: true) }
        if let old { DispatchQueue.global().async { old.shutdown() } }
    }

    /// The project closes or the app quits.
    func shutdown() {
        timer?.invalidate()
        core?.shutdown()
    }

    func appURLChanged(_ url: String?) { core?.setAppUrl(url: url) }

    /// The app changed under the States (write-back, HMR, Save, Update from main): rebuild them.
    func appChanged() {
        guard let core else { return }
        openQueue.async { [weak self] in
            _ = core.bumpGeneration()
            let ids = DispatchQueue.main.sync { self?.pageStateIds() ?? [] }
            if !ids.isEmpty { _ = core.materialize(ids: ids) }
        }
    }

    func isStateFrame(_ frame: UInt32) -> Bool { frame >= 1000 }

    // MARK: StatesListener (core threads)

    func statesChanged(ids: [String]) {
        DispatchQueue.main.async { [self] in
            refreshStates()
            // A State changed on disk (git, an agent): build what a page shows.
            let shown = Set(pageStateIds())
            if !shown.isEmpty, !shown.isDisjoint(with: ids) || ids.isEmpty { rebuild(ids: Array(shown)) }
        }
    }

    func statusChanged(status s: StateStatus) {
        DispatchQueue.main.async { [self] in
            status[s.id] = s
            if s.phase == .ready {
                // Reload the frames of a State that was built again.
                for (frame, o) in opened where o.state == s.id && o.hash != s.hash && !s.hash.isEmpty {
                    opened[frame] = (o.state, s.hash)
                    resetFrame(frame, keepCount: false)
                }
                // Frames waiting for this State.
                for slot in stateSlots where slot.state == s.id && opened[slot.id] == nil { open(slot) }
            }
            model?.canvas?.updateOverlays()
        }
    }

    func serverChanged(status s: ServerStatus) {
        DispatchQueue.main.async { [self] in server = s }
    }

    // MARK: States

    func refreshStates() {
        guard let core else { return }
        let list = core.listStates()
        let fresh = Dictionary(uniqueKeysWithValues: core.listStates().compactMap { i in core.stateStatus(id: i.id).map { (i.id, $0) } })
        states = list
        for (k, v) in fresh where status[k] == nil { status[k] = v }
        if let s = selected, !list.contains(where: { $0.id == s }) { selected = nil }
        stateGeneration += 1
    }

    func info(_ id: String) -> StateInfo? { states.first { $0.id == id } }
    func name(_ id: String) -> String { info(id)?.name ?? id }

    /// States in display order: each base followed by what derives from it.
    var tree: [(info: StateInfo, depth: Int)] {
        var out: [(StateInfo, Int)] = []
        let ids = Set(states.map(\.id))
        func add(_ s: StateInfo, _ d: Int, _ seen: Set<String>) {
            out.append((s, d))
            for c in states where c.base == s.id && !seen.contains(c.id) { add(c, d + 1, seen.union([c.id])) }
        }
        for s in states where s.base == nil || !ids.contains(s.base!) { add(s, 0, [s.id]) }
        return out
    }

    func descendants(of id: String) -> [StateInfo] { states.filter { $0.base == id } }

    @discardableResult
    func create(name: String, base: String? = nil) -> StateInfo? {
        guard let core else { return nil }
        do {
            let s = try core.createState(name: name, base: base)
            refreshStates()
            selected = s.id
            return s
        } catch { notice = "\(error)"; return nil }
    }

    func duplicate(_ id: String) {
        guard let core else { return }
        do { let s = try core.duplicateState(id: id, name: name(id) + " copy"); refreshStates(); selected = s.id } catch { notice = "\(error)" }
    }

    func rename(_ id: String, to name: String) {
        guard let core, !name.isEmpty else { return }
        do { _ = try core.renameState(id: id, name: name); refreshStates(); relayoutLabels() } catch { notice = "\(error)" }
    }

    func delete(_ id: String) {
        guard let core else { return }
        do {
            try core.deleteState(id: id)
            for i in pages.indices { pages[i].rows.removeAll { $0 == id } }
            saveCanvas()
            refreshStates()
            if activePage != livePageId { relayout() }
        } catch { notice = "\(error)" }
    }

    // MARK: Editing

    func stored(_ id: String) -> [String: Any] {
        guard let core, let t = try? core.getState(id: id) else { return [:] }
        return (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any] ?? [:]
    }

    func resolved(_ id: String) -> [String: Any] {
        guard let core, let t = try? core.resolveState(id: id) else { return [:] }
        return (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any] ?? [:]
    }

    /// Saves the State soon (typing coalesces) and builds it and what derives from it again.
    func save(_ id: String, _ json: [String: Any], delay: TimeInterval = 0.5) {
        saveTimers[id]?.invalidate()
        saveTimers[id] = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            self?.saveNow(id, json)
        }
    }

    func saveNow(_ id: String, _ json: [String: Any]) {
        guard let core, let data = try? JSONSerialization.data(withJSONObject: json), let text = String(data: data, encoding: .utf8) else { return }
        saveTimers[id]?.invalidate()
        saveTimers[id] = nil
        openQueue.async { [weak self] in
            do {
                _ = try core.updateState(json: text)
                DispatchQueue.main.async { self?.refreshStates() }
                _ = core.materialize(ids: [])
            } catch {
                DispatchQueue.main.async { self?.notice = "\(error)" }
            }
        }
    }

    /// Builds every State a page shows (or `ids`), in the background.
    func rebuild(ids: [String]) {
        guard let core else { return }
        openQueue.async { _ = core.materialize(ids: ids) }
    }

    // MARK: Copy and paste

    func copy(_ id: String, parts: [String] = [], resolved: Bool = false) {
        guard let core else { return }
        do {
            let text = try core.exportState(id: id, parts: parts, resolved: resolved)
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(text, forType: .string)
            notice = "Copied \(name(id))" + (parts.isEmpty ? "" : " (\(parts.joined(separator: ", ")))")
        } catch { notice = "\(error)" }
    }

    /// Pastes the clipboard: merges into `onto`, or makes a new State.
    @discardableResult
    func paste(onto: String?, name: String? = nil) -> StateInfo? {
        guard let core, let text = NSPasteboard.general.string(forType: .string) else { return nil }
        do {
            let s = try core.importState(text: text, onto: onto, name: name)
            refreshStates()
            selected = s.id
            notice = onto == nil ? "Pasted as \(s.name)" : "Merged into \(s.name)"
            rebuild(ids: [])
            return s
        } catch { notice = "That is not a State: \(error)"; return nil }
    }

    private func installMonitor() {
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] e in
            guard let self, self.core != nil else { return e }
            let flags = e.modifierFlags.intersection([.command, .shift, .option, .control])
            let key = e.charactersIgnoringModifiers?.lowercased() ?? ""
            if flags == [.command, .shift], key == "r" { self.resetFocused(); return nil }
            let inText = NSApp.keyWindow?.firstResponder is NSText
            if flags == .command, !inText {
                if key == "c", let id = self.copyTarget { self.copy(id); return nil }
                if key == "v", NSPasteboard.general.string(forType: .string)?.contains("\"id\"") == true {
                    self.paste(onto: self.selected); return nil
                }
            }
            return e
        }
    }

    /// The State ⌘C copies: the selected one, else the one of the frame last clicked.
    var copyTarget: String? {
        if let s = selected { return s }
        if let f = focusedFrame, let slot = stateSlots.first(where: { $0.id == f }) { return slot.state }
        return nil
    }

    // MARK: Pages

    var canvasPath: String? { worktree.map { $0 + "/.pyro-studio/canvas.json" } }

    func loadCanvas() {
        pages = []
        activePage = livePageId
        guard let p = canvasPath, let data = FileManager.default.contents(atPath: p),
              let file = try? JSONDecoder().decode(CanvasFile.self, from: data) else { return }
        pages = file.pages
        if let a = file.activePage, a == livePageId || pages.contains(where: { $0.id == a }) { activePage = a }
        if let f = page?.flow { flows.load(f) }
    }

    func saveCanvas() {
        guard let p = canvasPath else { return }
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        guard let data = try? enc.encode(CanvasFile(activePage: activePage, pages: pages)) else { return }
        try? FileManager.default.createDirectory(atPath: (p as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
        try? (data + Data("\n".utf8)).write(to: URL(fileURLWithPath: p))
    }

    var page: CanvasPage? { pages.first { $0.id == activePage } }

    func pageStateIds() -> [String] {
        if page?.flow != nil { return flows.doc?.nodes.map(\.state) ?? [] }
        return page?.rows ?? []
    }

    /// A page for a new flow, shown at once.
    func addFlowPage(name: String) {
        guard let f = flows.create(name: name) else { return }
        var id = "flow-" + f.id
        while pages.contains(where: { $0.id == id }) { id += "-2" }
        pages.append(CanvasPage(id: id, name: "Flow: \(f.name)", sizes: [CanvasSize.defaults[0]], rows: [], flow: f.id))
        showPage(id)
    }

    func addPage(name: String) {
        var id = name.lowercased().replacingOccurrences(of: " ", with: "-")
        if id.isEmpty || id == livePageId { id = "page" }
        while pages.contains(where: { $0.id == id }) { id += "-2" }
        pages.append(CanvasPage(id: id, name: name, sizes: CanvasSize.defaults, rows: []))
        showPage(id)
    }

    func removePage(_ id: String) {
        pages.removeAll { $0.id == id }
        if activePage == id { showPage(livePageId) } else { saveCanvas() }
    }

    func showPage(_ id: String) {
        activePage = id
        saveCanvas()
        if let f = page?.flow { flows.load(f) } else { flows.close() }
        relayout()
    }

    func editPage(_ change: (inout CanvasPage) -> Void) {
        guard let i = pages.firstIndex(where: { $0.id == activePage }) else { return }
        change(&pages[i])
        saveCanvas()
        relayout()
    }

    func addRow(_ state: String) { editPage { if !$0.rows.contains(state) { $0.rows.append(state) } } }
    func removeRow(_ state: String) { editPage { $0.rows.removeAll { $0 == state } } }
    func moveRow(_ state: String, by d: Int) {
        editPage { p in
            guard let i = p.rows.firstIndex(of: state), p.rows.indices.contains(i + d) else { return }
            p.rows.swapAt(i, i + d)
        }
    }
    func addSize(_ s: CanvasSize) { editPage { if !$0.sizes.contains(where: { $0.name == s.name }) { $0.sizes.append(s) } } }
    func removeSize(_ name: String) { editPage { if $0.sizes.count > 1 { $0.sizes.removeAll { $0.name == name } } } }

    /// The grid of the active page: where each frame sits on the canvas.
    func layout(_ page: CanvasPage) -> [FrameSlot] {
        rowHeaders = []
        if let f = page.flow {
            // A Flow page: one frame per node, at the node's place.
            guard let size = page.sizes.first, flows.doc?.id == f else { return [] }
            let places = flows.doc?.positions(width: Double(size.width), height: Double(size.height)) ?? [:]
            return (flows.doc?.nodes ?? []).map { n in
                let key = "\(n.state)|\(size.name)"
                if frameKeys[key] == nil { frameKeys[key] = nextFrame; nextFrame += 1 }
                let at = places[n.state] ?? CGPoint(x: n.x, y: n.y)
                return FrameSlot(id: frameKeys[key]!, name: name(n.state), width: CGFloat(size.width), height: CGFloat(size.height), x: at.x, y: at.y, state: n.state, size: size.name, mobile: size.mobile)
            }
        }
        // A grid: each row is as tall as its tallest frame plus a band for the labels above it and a gap below;
        // each column as wide as its widest frame plus a gap; the State's name is a header column on the left.
        let gap = Self.colGap, band = Self.labelBand
        var colX: [CGFloat] = [], acc: CGFloat = 0
        for (i, _) in page.sizes.enumerated() {
            colX.append(acc)
            acc += CGFloat(page.sizes[i].width) + gap
        }
        var out: [FrameSlot] = [], headers: [RowHeader] = []
        var y: CGFloat = 0
        for state in page.rows {
            let rowH = CGFloat(page.sizes.map(\.height).max() ?? 0)
            for (c, size) in page.sizes.enumerated() {
                let key = "\(state)|\(size.name)"
                if frameKeys[key] == nil { frameKeys[key] = nextFrame; nextFrame += 1 }
                var slot = FrameSlot(id: frameKeys[key]!, name: "\(name(state)) · \(size.name)", width: CGFloat(size.width), height: CGFloat(size.height), x: colX[c], y: y + band, state: state, size: size.name, mobile: size.mobile)
                slot.label = "\(size.name) \(Int(size.width)) × \(Int(size.height))"
                slot.labelBand = band
                out.append(slot)
            }
            headers.append(RowHeader(state: state, title: name(state), rect: CGRect(x: -Self.headerW, y: y + band, width: Self.headerW - 40, height: rowH)))
            y += band + rowH + Self.rowGap
        }
        rowHeaders = headers
        return out
    }

    static let colGap: CGFloat = 80, rowGap: CGFloat = 80, labelBand: CGFloat = 170, headerW: CGFloat = 220
    /// Where the rows' header columns are (a State matrix only).
    var rowHeaders: [RowHeader] = []

    /// Every rectangle a matrix page puts on the canvas: each frame with its label band, each row header. None may intersect another.
    static func occupied(_ slots: [FrameSlot], _ headers: [RowHeader]) -> [(String, CGRect)] {
        slots.map { ("\($0.state ?? "-")/\($0.size)", CGRect(x: $0.x, y: $0.y - $0.labelBand, width: $0.width, height: $0.height + $0.labelBand)) }
            + headers.map { ("header \($0.state)", $0.rect) }
    }

    /// Lays the active page out and opens the frames it does not have yet; closes those it no longer shows.
    func relayout() {
        guard let core else { stateSlots = []; model?.canvas?.rebuild(fit: true); return }
        let next = page.map(layout) ?? []
        let keep = Set(next.map(\.id))
        for (frame, _) in opened where !keep.contains(frame) {
            opened[frame] = nil
            counts[frame] = nil
            openQueue.async { core.closeFrame(frame: frame) }
        }
        let known = Set(stateSlots.map(\.id))
        stateSlots = next
        model?.canvas?.rebuild(fit: true)
        let fresh = next.filter { !known.contains($0.id) || opened[$0.id] == nil }
        guard !fresh.isEmpty else { return }
        let ids = Array(Set(next.compactMap(\.state)))
        for s in fresh { openedAt[s.id] = CACurrentMediaTime() }
        // Build what is missing (in the background), then open every frame at once.
        let t0 = CACurrentMediaTime()
        openQueue.async { [weak self] in
            let built = core.materialize(ids: ids)
            DispatchQueue.main.async {
                guard let self else { return }
                for b in built where b.phase != .building { self.status[b.id] = b }
                for s in fresh where self.opened[s.id] == nil && self.stateSlots.contains(where: { $0.id == s.id }) { self.open(s) }
                self.pageBuildMs = (CACurrentMediaTime() - t0) * 1000
            }
        }
    }

    var pageBuildMs: Double?

    func relayoutLabels() {
        guard let p = page else { return }
        stateSlots = layout(p)
        model?.canvas?.rebuild(fit: false)
    }

    // MARK: Frames

    /// Why a frame shows no pixels: the State is building or failed (with what failed).
    func note(for slot: FrameSlot) -> String? {
        guard let state = slot.state else { return nil }
        if let e = openErrors[slot.id] { return "Could not open: \(e)" }
        guard let s = status[state] else { return counts[slot.id] == nil && opened[slot.id] == nil ? "Building…" : nil }
        switch s.phase {
        case .building: return "Building…"
        case .failed: return "Failed" + (s.part.isEmpty ? "" : " in \(s.part)") + ": " + s.message
        case .ready: return firstPixels[slot.id] == nil ? "Opening…" : nil
        }
    }

    func open(_ slot: FrameSlot) {
        guard let core, let state = slot.state, let s = status[state] ?? core.stateStatus(id: state), s.phase == .ready else { return }
        guard opened[slot.id] == nil else { return }
        opened[slot.id] = (state, s.hash)
        openCalledAt[slot.id] = CACurrentMediaTime()
        openErrors[slot.id] = nil
        let n = stateSlots.count
        if openedAt[slot.id] == nil { openedAt[slot.id] = CACurrentMediaTime() }
        let (w, h, mobile, scale) = (UInt32(slot.width), UInt32(slot.height), slot.mobile, n > 6 ? 1.0 : 2.0)
        let id = slot.id
        openQueue.async { [weak self] in
            do {
                try core.openFrame(frame: id, state: state, width: w, height: h, scale: scale, mobile: mobile, minIntervalMs: 33)
                DispatchQueue.main.async { self?.counts[id] = 0 }
            } catch {
                DispatchQueue.main.async { self?.opened[id] = nil; self?.openErrors[id] = "\(error)"; self?.model?.canvas?.updateOverlays() }
            }
        }
    }

    func closeAllFrames() {
        guard let core else { return }
        let ids = Array(opened.keys)
        opened = [:]
        frameKeys = [:]
        counts = [:]
        firstPixels = [:]
        openQueue.async { for f in ids { core.closeFrame(frame: f) } }
    }

    /// The first pixels of a frame (main thread).
    func framePixels(_ frame: UInt32) {
        if firstPixels[frame] == nil {
            firstPixels[frame] = CACurrentMediaTime()
            model?.canvas?.updateOverlays()
        }
    }

    func resetFrame(_ frame: UInt32, keepCount: Bool) {
        guard let core else { return }
        if !keepCount { counts[frame] = 0 }
        inputQueue.async { [weak self] in
            do {
                try core.resetFrame(frame: frame)
                // The reset page lost the overrides of the edit session: put them back.
                DispatchQueue.main.async { self?.model?.maintainEdits(); self?.flows.refreshBoxes() }
            } catch {
                DispatchQueue.main.async { self?.notice = "Could not reset: \(error)"; self?.model?.canvas?.updateOverlays() }
            }
        }
        model?.canvas?.updateOverlays()
    }

    /// Reset to state for one frame (any kind).
    func reset(_ frame: UInt32) {
        if isStateFrame(frame) {
            resetFrame(frame, keepCount: false)
        } else if let m = model, let studio = m.studio {
            counts[frame] = 0
            let url = m.url
            m.commands.async { studio.navigate(frame: frame, url: url) }
        }
        model?.canvas?.updateOverlays()
    }

    func resetFocused() {
        if let f = focusedFrame { reset(f); return }
        for (f, n) in counts where n > 0 { reset(f) }
    }

    /// Clicks, keys, texts and wheel events counted for a frame (main thread).
    func bump(_ frame: UInt32) {
        counts[frame, default: 0] += 1
        model?.canvas?.updateOverlays()
    }

    func input(_ frame: UInt32, _ work: @escaping (States) throws -> Void) {
        guard let core else { return }
        inputQueue.async { [weak self] in
            do { try work(core) } catch {
                DispatchQueue.main.async { self?.notice = "\(error)" }
            }
        }
    }

    func eval(_ frame: UInt32, _ source: String) -> String? {
        try? core?.frameEval(frame: frame, source: source)
    }

    /// Fills the State's form values and scroll from what the frame's page shows now.
    func capture(from frame: UInt32, into id: String, done: @escaping ([String: Any]) -> Void) {
        let js = """
        (() => { const forms = {}; document.querySelectorAll('input, textarea, select').forEach(e => {
          const sel = e.id ? '#' + e.id : (e.name ? e.tagName.toLowerCase() + '[name="' + e.name + '"]' : null); if (!sel) return;
          if (e.type === 'checkbox' || e.type === 'radio') { if (e.checked) forms[sel] = true }
          else if (e.type !== 'password' && e.type !== 'file' && e.value) forms[sel] = e.value });
          return JSON.stringify({forms, scroll: {x: scrollX, y: scrollY}}) })()
        """
        openQueue.async { [weak self] in
            let text = (try? self?.core?.frameEval(frame: frame, source: js)) ?? "null"
            // The value comes back as JSON text of a JSON string.
            let inner = (try? JSONSerialization.jsonObject(with: Data(text.utf8), options: .fragmentsAllowed)) as? String ?? "{}"
            let obj = (try? JSONSerialization.jsonObject(with: Data(inner.utf8))) as? [String: Any] ?? [:]
            DispatchQueue.main.async { done(obj) }
        }
    }

    /// A frame of `state` on the active page (or any State frame), for the editor's Capture.
    func frame(showing state: String) -> UInt32? { stateSlots.first { $0.state == state && opened[$0.id] != nil }?.id }

    func openFrameCount() -> Int { opened.count }
    func isOpen(_ frame: UInt32) -> Bool { opened[frame] != nil }
    func openedState(_ frame: UInt32) -> String? { opened[frame]?.state }
}
