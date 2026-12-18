import AppKit
import CoreImage
import IOSurface
import QuartzCore
import SwiftUI

enum Mode: String, CaseIterable, Identifiable {
    case select = "Select"
    case interact = "Interact"
    var id: String { rawValue }
}

struct FrameSlot: Identifiable {
    let id: UInt32
    var name: String
    let width: CGFloat
    let height: CGFloat
    /// Left edge on the canvas (world units = CSS px).
    var x: CGFloat
    /// Top edge on the canvas.
    var y: CGFloat = 0
    /// The State this frame shows; nil: the workspace's live app.
    var state: String? = nil
    var size: String = ""
    var mobile = false
    /// What the frame's label shows when it differs from `name` (a State matrix labels each frame with its size only).
    var label: String? = nil
    /// The label's box in world units: the band above the frame, as wide as the frame (labels never leave it).
    var labelBand: CGFloat = 0
}

/// A State matrix row's header: the State's name once, in the column left of the row's frames.
struct RowHeader: Equatable {
    var state: String
    var title: String
    var rect: CGRect
}

struct FrameStats {
    var frames = 0
    var full = 0
    var paintMs = 0.0
    var rasterMs = 0.0
    var copyMs = 0.0
    var sinceCauseMs: Double?
}

/// The app's state, and the core's listener. The core calls `frame` and `loaded` on its browser
/// thread; everything published is set on the main thread.
final class StudioModel: ObservableObject, FrameListener, @unchecked Sendable {
    @Published var mode: Mode = .select
    @Published var status = "Starting"
    @Published var selection: HitInfo?
    @Published var stats: [UInt32: FrameStats] = [:]
    /// The last style edit, from the click to the last of the frames showing it.
    @Published var editMs: Double?
    @Published var editSamples: [Double] = []
    @Published var hoverUs: Double?

    private(set) var slots: [FrameSlot] = []
    private(set) var studio: Studio?
    weak var canvas: CanvasNSView?
    /// Calls into the core block until its browser thread answers: keep them off the main thread.
    let commands = DispatchQueue(label: "studio.commands")
    /// The workspace folder, to show paths short. The States live in it.
    var rootPath: String? {
        didSet { if rootPath != oldValue { states.attach(worktree: rootPath) } }
    }
    /// States, pages and State frames (see States/).
    lazy var states = StatesController(model: self)
    /// Every frame of the page on show: the live ones, or the active page's State frames.
    /// A row of live frames for each variant of the workspace, below the workspace's own (see Design/Variants.swift).
    @Published var variantRows: [VariantRow] = []
    var variantSlots: [FrameSlot] { variantRows.flatMap(\.slots) }
    var allSlots: [FrameSlot] { states.activePage == livePageId ? slots + variantSlots : states.stateSlots }
    /// How many live frames announce their load before the canvas counts as loaded.
    private var expectedLoads = 0
    // Inspector state (see Inspector/InspectorModel.swift).
    /// Everything selected, as paths; the last is the primary one (`selection`).
    @Published var selectedPaths: [[UInt32]] = []
    /// The frame the primary selection was made in: the one inspected.
    @Published var selectionFrame: UInt32?
    @Published var layers: [LayerInfo] = []
    @Published var inspection: InspectInfo?
    @Published var inspectError: String?
    @Published var layerHover: [UInt32]?
    @Published var inspectMs: Double?
    @Published var hoverGuideInfo: String?
    var layersGeneration: UInt64?
    var layersBusy = false
    var inspectBusy = false
    var inspectAgain = false
    var optionHeld = false
    var frameTick = 0
    let inspecttest: Bool
    var editStart: CFTimeInterval?
    var editPending: Set<UInt32> = []
    private var hoverBusy = false
    private var hoverNext: (UInt32, CGPoint)?
    /// Loads each live frame still owes: one per open and one per navigation. A reload while an earlier load is in
    /// flight owes two, so the frames count as loaded when the last answer is in, not when a number happens to match.
    private var pendingLoads: [UInt32: Int] = [:]
    private var loadedCount: Int { slots.filter { (pendingLoads[$0.id] ?? 0) == 0 }.count }
    private let selftest: Bool
    var editT0: UInt64 = 0
    var traceRows: [[UInt64]] = []
    @Published var needsInput = false
    // Edit session state (see Design/EditModel.swift).
    @Published var panelTab: PanelTab = .design
    @Published var editInfo = EditResult(applied: 0, missing: 0, canUndo: false, canRedo: false, changes: 0)
    @Published var viewMode: ViewMode = .after
    // Review (see Design/ReviewModel.swift).
    @Published var diffOn = false
    /// The device pixels each frame's content fills (its surface can be larger).
    var frameSize: [UInt32: CGSize] = [:]
    /// Each Layers row's frame in the window's content (for --inputtest).
    var layerRowFrames: [String: CGRect] = [:]
    @Published var diffs: [FrameDiff] = []
    @Published var diffBusy = false
    @Published var reviewOpen = false
    @Published var pending: [ChangeInfo] = []
    @Published var tokens: [TokenInfo] = []
    @Published var forcing: [UInt32: ForcingInfo] = [:]
    var lastEdit: (key: String, at: CFTimeInterval)?
    var tokensTick = 0
    let edittest: Bool
    /// `--writetest <app-dir>`: the app folder (also the write-back root).
    var writetest: String?
    var statestest: String?
    // Write-back state (see Design/WriteBack.swift).
    @Published var writeRoot: String?
    @Published var writePlan: WritePlanInfo?
    @Published var writeChoices: [UInt64: ChoiceInfo] = [:]
    /// Changes the user chose to keep as a live override on this page only ("Only this one"): not written, not asked about again.
    @Published var keptLive: Set<UInt64> = []
    @Published var writeBusy = false
    @Published var writeMessage: String?
    var lastSurface: [UInt32: IOSurfaceRef] = [:]
    // Structure edits (see Design/Structure.swift).
    let structure = StructureEditor()
    @Published var palette: [PaletteItem] = []
    @Published var drag: DragState?
    @Published var layerDrop: LayerDropZone?
    @Published var structureNote: String?
    @Published var changesOpen = false
    @Published var extractRequest: ExtractRequest?
    var dragPayload: DragSource?
    var dragGeneration = 0
    var noteTick = 0
    var structuretest: String?
    /// Frames opened for a mode's own pane (Test mode's snapshot replay): not on the canvas, not part of the load count.
    var detachedFrames: Set<UInt32> = []
    /// The width each frame's page lays out at (`innerWidth`, read once after it loads). A mobile page without a
    /// viewport meta lays out at 980 px inside a 390 px frame and is shown scaled down; its boxes come in layout px.
    var layoutWidth: [UInt32: CGFloat] = [:]
    /// Frame px per layout px: 1 unless the page lays out wider than its frame.
    func layoutScale(_ frame: UInt32) -> CGFloat {
        guard let w = layoutWidth[frame], let slot = allSlots.first(where: { $0.id == frame }), w > slot.width + 0.5 else { return 1 }
        return slot.width / w
    }
    func toFrame(_ r: CGRect, _ frame: UInt32) -> CGRect { let k = layoutScale(frame); return k == 1 ? r : CGRect(x: r.minX * k, y: r.minY * k, width: r.width * k, height: r.height * k) }
    /// A spacing guide's two ends in frame px (the core measures in layout px; the label keeps the layout distance).
    static func guideEnds(_ g: GuideInfo, scale k: CGFloat) -> (CGPoint, CGPoint) {
        (CGPoint(x: g.x1 * k, y: g.y1 * k), CGPoint(x: g.x2 * k, y: g.y2 * k))
    }
    /// The drop indicator's box in frame px, relative to the frame (target and scroll are in layout px).
    static func dropRect(_ t: DropInfo, scroll: CGPoint, scale k: CGFloat) -> CGRect {
        CGRect(x: (t.x - scroll.x) * k, y: (t.y - scroll.y) * k, width: t.width * k, height: t.height * k)
    }
    /// Review diff boxes: the core reports them in the capture's pixels; the frame shows that capture scaled to its own width,
    /// so a page laid out wider than its frame (no viewport meta on a mobile frame) still gets boxes in frame px.
    static func diffBoxes(_ boxes: [CGRect], surfaceWidth: CGFloat, slotWidth: CGFloat) -> [CGRect] {
        let scale = max(1, surfaceWidth / max(1, slotWidth))
        return boxes.map { CGRect(x: $0.minX / scale, y: $0.minY / scale, width: $0.width / scale, height: $0.height / scale) }
    }
    func toLayout(_ p: CGPoint, _ frame: UInt32) -> CGPoint { let k = layoutScale(frame); return k == 1 ? p : CGPoint(x: p.x / k, y: p.y / k) }

    /// One eval per loaded frame (live frames and State frames): the layout width its boxes are measured in.
    func readLayoutWidth(_ frame: UInt32) {
        let state = states.isStateFrame(frame)
        let live = studio, core = states.core
        commands.async { [self] in
            let r = state ? (try? core?.frameEval(frame: frame, source: "window.innerWidth")) : (try? live?.eval(frame: frame, source: "window.innerWidth"))
            guard let r, let w = Double(r.trimmingCharacters(in: CharacterSet(charactersIn: "\" "))) else { return }
            DispatchQueue.main.async { [self] in
                guard layoutWidth[frame] != CGFloat(w) else { return }
                layoutWidth[frame] = CGFloat(w)
                canvas?.updateOverlays()
                if !selectedPaths.isEmpty { refreshSelection() }
            }
        }
    }
    static weak var active: StudioModel?
    /// Self-test: each frame's updates in order, F a full repaint and t a dirty tile.
    var seq: [UInt32: String] = [:]
    private let pendingFramesLock = NSLock()
    private var pendingFrames: [(FrameInfo, IOSurfaceRef, UInt64)] = []
    private var pendingScheduled = false
    private(set) var url: String

    convenience init(arguments: [String]) {
        let rest = arguments.dropFirst().filter { !$0.hasPrefix("--") }.filter { arg in !(arguments.firstIndex(of: arg).map { $0 > 0 && ["--statestest", "--flowstest", "--inputtest", "--e2etest", "--demotest"].contains(arguments[$0 - 1]) } ?? false) }
        var url = rest.first ?? "http://127.0.0.1:5301/"
        var writetest: String?
        var statestest: String?
        var structuretest: String?
        var flowstest: String?
        var inputtest: String?
        var e2etest: String?
        var demotest: String?
        if let i = arguments.firstIndex(of: "--e2etest"), i + 1 < arguments.count {
            e2etest = arguments[i + 1]
            try? FileManager.default.createDirectory(atPath: arguments[i + 1], withIntermediateDirectories: true)
            url = E2eTestServer.start()
        }
        if let i = arguments.firstIndex(of: "--demotest"), i + 1 < arguments.count {
            demotest = arguments[i + 1]
            try? FileManager.default.createDirectory(atPath: arguments[i + 1], withIntermediateDirectories: true)
            url = E2eTestServer.start()
        }
        if let i = arguments.firstIndex(of: "--inputtest"), i + 1 < arguments.count {
            inputtest = arguments[i + 1]
            try? FileManager.default.createDirectory(atPath: arguments[i + 1], withIntermediateDirectories: true)
            url = FlowsTestServer.start()
        }
        if let i = arguments.firstIndex(of: "--flowstest"), i + 1 < arguments.count {
            flowstest = arguments[i + 1]
            try? FileManager.default.createDirectory(atPath: arguments[i + 1], withIntermediateDirectories: true)
            url = FlowsTestServer.start()
        }
        if let i = arguments.firstIndex(of: "--structuretest"), i + 1 < arguments.count {
            structuretest = arguments[i + 1]
            url = WriteTestServer.start(dir: arguments[i + 1])
        }
        if let i = arguments.firstIndex(of: "--statestest"), i + 1 < arguments.count {
            statestest = arguments[i + 1]
            try? FileManager.default.createDirectory(atPath: arguments[i + 1], withIntermediateDirectories: true)
            url = StatesTestServer.start()
        }
        if let i = arguments.firstIndex(of: "--writetest"), i + 1 < arguments.count {
            writetest = arguments[i + 1]
            url = WriteTestServer.start(dir: arguments[i + 1])
        }
        self.init(url: url, selftest: arguments.contains("--selftest"), inspecttest: arguments.contains("--inspecttest"), edittest: arguments.contains("--edittest"))
        self.writetest = writetest
        self.writeRoot = writetest ?? structuretest
        self.structuretest = structuretest
        if structuretest != nil { rootPath = structuretest }
        self.statestest = statestest
        if inputtest != nil { Thread.detachNewThread { InputTestRun(model: self).run() } }
        if let e2etest {
            rootPath = e2etest
            states.attach(worktree: e2etest)
            Thread.detachNewThread { E2eTestRun(model: self, dir: e2etest).run() }
        }
        if let demotest {
            rootPath = demotest
            states.attach(worktree: demotest)
            Thread.detachNewThread { DemoTestRun(model: self, dir: demotest).run() }
        }
        if let flowstest {
            rootPath = flowstest
            states.attach(worktree: flowstest)
            Thread.detachNewThread { FlowsTestRun(model: self, dir: flowstest).run() }
        }
        if let statestest {
            rootPath = statestest
            states.attach(worktree: statestest)
            runStatesTest(dir: statestest)
        }
    }

    /// The shell's canvas: the frames open on `url` and `reload(url:)` points them elsewhere later.
    init(url: String, selftest: Bool = false, inspecttest: Bool = false, edittest: Bool = false) {
        self.url = url
        self.edittest = edittest
        self.selftest = selftest
        self.inspecttest = inspecttest
        do {
            let studio = try Studio(listener: self)
            self.studio = studio
            var x: CGFloat = 0
            for (name, w, h, mobile) in [("Phone", 390, 844, true), ("Tablet", 820, 1180, true), ("Desktop", 1280, 900, false)] {
                let id = try studio.open(url: url, width: UInt32(w), height: UInt32(h), scale: 2, mobile: mobile)
                slots.append(FrameSlot(id: id, name: "\(name)  \(w) × \(h)", width: CGFloat(w), height: CGFloat(h), x: x))
                x += CGFloat(w) + 80
            }
            status = "Loading \(url)"
            for sl in slots { pendingLoads[sl.id] = 1 }
            expectedLoads = slots.count
        } catch {
            status = "The engine did not start: \(error)"
        }
    }

    /// The frames load another page (another workspace, or the same one's dev server on a new port).
    func reload(url: String, appBase: String? = nil) {
        guard let studio else { return }
        self.url = url
        states.appURLChanged(appBase ?? url)
        for sl in slots { pendingLoads[sl.id, default: 0] += 1 }
        status = "Loading \(url)"
        selection = nil
        selectedPaths = []
        inspection = nil
        tokens = []
        layers = []
        layersGeneration = nil
        refreshSelection()
        let ids = slots.map(\.id)
        commands.async { for id in ids { studio.navigate(frame: id, url: url) } }
    }

    // MARK: FrameListener (browser thread)

    func frame(info: FrameInfo) {
        guard let raw = UnsafeRawPointer(bitPattern: UInt(info.surface)) else { return }
        // Retained here: the core reuses its surfaces a few frames later.
        let surface = Unmanaged<IOSurfaceRef>.fromOpaque(raw).takeUnretainedValue()
        let arrived = traceNowNs()
        // One main-thread hop for every frame that is waiting: a block per frame let the main run loop do its
        // SwiftUI and Core Animation work between frames, and the last frame of an edit reached the layer
        // 8-15 ms after the first (measured with --selftest's stage table).
        pendingFramesLock.lock()
        pendingFrames.append((info, surface, arrived))
        pendingFramesLock.unlock()
    }

    /// The core delivered every frame of a render pass (browser thread).
    func framesDone() {
        pendingFramesLock.lock()
        let schedule = !pendingScheduled && !pendingFrames.isEmpty
        if schedule { pendingScheduled = true }
        pendingFramesLock.unlock()
        guard schedule else { return }
        DispatchQueue.main.async { [self] in
            pendingFramesLock.lock()
            let batch = pendingFrames
            pendingFrames = []
            pendingScheduled = false
            pendingFramesLock.unlock()
            let mainStart = traceNowNs()
            // The pixels first, then the bookkeeping the interface observes.
            for (info, surface, _) in batch { canvas?.show(frame: info.frame, surface: surface) }
            for (info, surface, arrived) in batch { deliver(info: info, surface: surface, arrived: arrived, mainStart: mainStart) }
        }
    }

    private func deliver(info: FrameInfo, surface: IOSurfaceRef, arrived: UInt64, mainStart: UInt64) {
        do {
            frameSize[info.frame] = CGSize(width: CGFloat(info.width), height: CGFloat(info.height))
            if states.isStateFrame(info.frame) {
                lastSurface[info.frame] = surface
                states.framePixels(info.frame)
                stats[info.frame, default: FrameStats()].frames += 1
                return
            }
            var s = stats[info.frame] ?? FrameStats()
            s.frames += 1
            s.full += info.full ? 1 : 0
            if selftest || edittest { seq[info.frame, default: ""] += info.full ? "F" : "t" }
            lastSurface[info.frame] = surface
            s.paintMs = info.paintMs
            s.rasterMs = info.rasterMs
            s.copyMs = info.copyMs
            s.sinceCauseMs = info.sinceCauseMs ?? s.sinceCauseMs
            stats[info.frame] = s
            if let start = editStart, editPending.remove(info.frame) != nil, editPending.isEmpty {
                let ms = (CACurrentMediaTime() - start) * 1000
                editStart = nil
                editMs = ms
                if selftest, editT0 != 0 {
                    let m = traceMarks()
                    traceRows.append(m + [editT0, arrived, mainStart, traceNowNs()])
                }
                editSamples.append(ms)
                if editSamples.count > 200 { editSamples.removeFirst() }
            }
            if !selectedPaths.isEmpty { refreshSelection() }
            frameChanged(info.frame)
        }
    }

    func loaded(frame: UInt32, ok: Bool) {
        DispatchQueue.main.async { [self] in
            if states.isStateFrame(frame) {
                if !ok { states.openErrors[frame] = "its page is too large to show"; canvas?.updateOverlays() } else { maintainEdits(); readLayoutWidth(frame) }
                return
            }
            if variantSlots.contains(where: { $0.id == frame }) { readLayoutWidth(frame); canvas?.updateOverlays(); return }
            if detachedFrames.contains(frame) { return }
            if slots.contains(where: { $0.id == frame }) { pendingLoads[frame] = max(0, (pendingLoads[frame] ?? 1) - 1) }
            status = ok ? "Loaded \(loadedCount) of \(slots.count)" : "A frame could not load \(url)"
            readLayoutWidth(frame)
            if loadedCount == expectedLoads {
                status = url
                if selftest { runSelftest() }
                if inspecttest { runInspectTest() }
                if edittest { runEditTest() }
                if writetest != nil { runWriteTest() }
                if structuretest != nil { runStructureTest() }
                editReloaded()
                refreshLayers(force: true)
            }
        }
    }

    // MARK: From the canvas (main thread)

    func slot(at world: CGPoint) -> (FrameSlot, CGPoint)? {
        for s in allSlots where world.x >= s.x && world.x < s.x + s.width && world.y >= s.y && world.y < s.y + s.height {
            return (s, CGPoint(x: world.x - s.x, y: world.y - s.y))
        }
        return nil
    }

    func mouse(_ event: MouseEvent, frame: UInt32, at p: CGPoint, dx: CGFloat = 0, dy: CGFloat = 0) {
        if event != .move { states.focusedFrame = frame }
        if states.isStateFrame(frame) {
            if event != .move { states.bump(frame) }
            // Recording: the recorder hears of the event before the page does, and sees what it did after.
            let flows = states.flows
            let lp = toLayout(p, frame)
            states.input(frame) { core in
                flows.beforeInput(frame) { try $0.recordMouse(frame: frame, event: event, x: lp.x, y: lp.y) }
                try core.frameMouse(frame: frame, event: event, x: lp.x, y: lp.y, dx: dx, dy: dy)
                if event != .move && event != .wheel { flows.afterInput(frame) }
            }
            return
        }
        guard let studio else { return }
        if event != .move { states.bump(frame) }
        let lp = toLayout(p, frame)
        commands.async { studio.mouse(frame: frame, event: event, x: lp.x, y: lp.y, dx: dx, dy: dy) }
    }

    func text(_ text: String, frame: UInt32) {
        states.bump(frame)
        if states.isStateFrame(frame) {
            let flows = states.flows
            states.input(frame) { core in
                flows.beforeInput(frame) { try $0.recordText(frame: frame, text: text) }
                try core.frameText(frame: frame, text: text)
                flows.afterInput(frame)
            }
            return
        }
        guard let studio else { return }
        commands.async { studio.text(frame: frame, text: text) }
    }

    /// A key or chord for the frame under the keyboard (State frames; a live frame gets text only).
    func key(_ key: String, frame: UInt32) {
        guard states.isStateFrame(frame) else { return }
        states.bump(frame)
        let flows = states.flows
        states.input(frame) { core in
            flows.beforeInput(frame) { try $0.recordKey(frame: frame, key: key) }
            try core.frameKey(frame: frame, key: key)
            flows.afterInput(frame)
        }
    }

    /// The element under the pointer, for the hover outline. One hit test at a time; the newest
    /// point waits.
    func hover(frame: UInt32, at p: CGPoint) {
        guard let studio else { return }
        if hoverBusy {
            hoverNext = (frame, p)
            return
        }
        hoverBusy = true
        let lp = toLayout(p, frame)
        commands.async { [self] in
            let t = CACurrentMediaTime()
            let hit = studio.hitTest(frame: frame, x: lp.x, y: lp.y)
            let us = (CACurrentMediaTime() - t) * 1e6
            DispatchQueue.main.async { [self] in
                hoverUs = us
                canvas?.showHover(frame: frame, hit: hit)
                updateGuides(frame: frame, hit: hit)
                hoverBusy = false
                if let (f, p) = hoverNext {
                    hoverNext = nil
                    hover(frame: f, at: p)
                }
            }
        }
    }

    func select(frame: UInt32, at p: CGPoint, extend: Bool = false) {
        guard let studio else { return }
        let lp = toLayout(p, frame)
        commands.async { [self] in
            let hit = studio.hitTest(frame: frame, x: lp.x, y: lp.y)
            DispatchQueue.main.async { [self] in
                guard let hit else { if !extend { clearSelection() }; return }
                choose(path: hit.path, frame: frame, extend: extend, hit: hit)
            }
        }
    }

    /// Where the selected elements are in every frame (the same elements, by their paths).
    func refreshSelection() {
        guard let studio, !selectedPaths.isEmpty else {
            canvas?.showSelection([:])
            return
        }
        let ids = allSlots.map(\.id)
        let paths = selectedPaths
        commands.async { [self] in
            var rects: [UInt32: [CGRect]] = [:]
            for id in ids {
                let r = studio.rects(frame: id, paths: paths)
                rects[id] = r.compactMap { $0.map { CGRect(x: $0.x, y: $0.y, width: $0.width, height: $0.height) } }
            }
            DispatchQueue.main.async { [self] in
                for (id, list) in rects where layoutScale(id) != 1 { rects[id] = list.map { toFrame($0, id) } }
                canvas?.showSelection(rects, paths: paths)
            }
        }
    }

    /// Sets a style on the selected element in every frame.
    func setStyle(_ property: String, _ value: String, done: (() -> Void)? = nil) {
        guard let studio, !selectedPaths.isEmpty else { return }
        let ids = slots.map(\.id)
        let paths = selectedPaths
        editStart = CACurrentMediaTime()
        editT0 = traceNowNs()
        editPending = Set(ids)
        commands.async {
            for path in paths { _ = studio.setStyle(frames: ids, path: path, property: property, value: value) }
            if let done { DispatchQueue.main.async(execute: done) }
        }
    }

    // MARK: Selftest

    /// Runs `body` once the frame's page has rendered its app (a cold dev server serves the modules
    /// for seconds): polls the layers until there are `minLayers`, at most 40 s.
    func afterPageLoaded(studio: Studio, frame: UInt32, minLayers: Int = 40, _ body: @escaping () -> Void) {
        let started = Date()
        func poll() {
            commands.async {
                let n = (try? studio.layers(frame: frame))?.count ?? 0
                DispatchQueue.main.async {
                    if n >= minLayers || Date().timeIntervalSince(started) > 40 { DispatchQueue.main.asyncAfter(deadline: .now() + 0.5, execute: body) }
                    else { DispatchQueue.main.asyncAfter(deadline: .now() + 0.3, execute: poll) }
                }
            }
        }
        poll()
    }

    /// `--selftest`: picks an element, edits it 30 times and prints what the app measured.
    private func runSelftest() {
        guard let studio, let desktop = slots.last else { return }
        afterPageLoaded(studio: studio, frame: desktop.id) { [self] in
            commands.async { [self] in
                var hit: HitInfo?
                search: for y in stride(from: 40.0, to: 400.0, by: 12.0) {
                    for x in stride(from: 40.0, to: 600.0, by: 20.0) {
                        if let h = studio.hitTest(frame: desktop.id, x: x, y: y), h.width < 400, h.height < 120, h.width > 20, h.tag != "div" {
                            hit = h
                            break search
                        }
                    }
                }
                DispatchQueue.main.async { [self] in
                    guard let hit else {
                        print("selftest: no element to edit")
                        exit(1)
                    }
                    selection = hit
                    selectedPaths = [hit.path]
                    refreshSelection()
                    print("selftest: editing <\(hit.tag)> class=\"\(hit.classes)\"")
                    editSamples = []
                    step(0)
                }
            }
        }
    }

    /// Per-stage p50 over the edits: where the milliseconds between the Swift call and the pixels on the main thread go.
    private func printStageTable() {
        // Row layout: the core's marks (see engine::trace), then t0, listener arrival of the last frame, main-thread start, main-thread done.
        let names = ["Swift call -> FFI (commands queue hop)", "FFI -> browser thread dequeues the command", "edit script runs", "reply -> render pass starts",
                     "paint (every frame)", "raster threads (wait)", "first sink -> last sink done (surface copy + listener)", "last frame: listener -> main thread starts", "main thread: show + stats + selection"]
        func d(_ r: [UInt64], _ a: Int, _ b: Int) -> Double { r[b] >= r[a] ? Double(r[b] - r[a]) / 1e6 : 0 }
        let n = 10   // marks count
        var cols = [[Double]](repeating: [], count: names.count + 1)
        for r in traceRows where r.count >= n + 4 {
            let t0 = r[n], arrived = r[n + 1], ms = r[n + 2], done = r[n + 3]
            let vals: [Double] = [
                r[0] >= t0 ? Double(r[0] - t0) / 1e6 : 0,
                d(r, 0, 1), d(r, 1, 2), d(r, 2, 4), d(r, 4, 5), d(r, 5, 6), d(r, 7, 8),
                ms >= arrived ? Double(ms - arrived) / 1e6 : 0,
                done >= ms ? Double(done - ms) / 1e6 : 0,
                Double(done - t0) / 1e6,
            ]
            for (i, v) in vals.enumerated() { cols[i].append(v) }
        }
        func p50(_ a: [Double]) -> Double { a.isEmpty ? 0 : a.sorted()[a.count / 2] }
        print("selftest: per-stage p50 over \(cols[0].count) edits (ms)")
        for (i, name) in names.enumerated() { print(String(format: "selftest:   %6.2f  %@", p50(cols[i]), name)) }
        print(String(format: "selftest:   %6.2f  total (last frame on the main thread)", p50(cols[names.count])))
    }

    private func step(_ i: Int) {
        let colors = ["rgb(220, 31, 38)", "rgb(20, 110, 220)", "rgb(16, 150, 90)", "rgb(240, 170, 0)"]
        if i == 30 {
            let v = editSamples.sorted()
            if v.isEmpty {
                print("selftest: no edit reached the pixels of all frames")
                exit(1)
            }
            printStageTable()
            print(String(format: "selftest: style edit -> all %d frames on the main thread: n=%d p50 %.1f ms  p95 %.1f ms  max %.1f ms", slots.count, v.count, v[v.count / 2], v[min(v.count - 1, v.count * 95 / 100)], v[v.count - 1]))
            for s in slots {
                if let st = stats[s.id] {
                    print("selftest:   \(s.name) updates: \(seq[s.id] ?? "")")
                    print(String(format: "selftest:   %@: %d frames (%d full), last paint %.1f ms, raster %.1f ms, copy to surface %.1f ms", s.name, st.frames, st.full, st.paintMs, st.rasterMs, st.copyMs))
                }
            }
            if let us = hoverUs { print(String(format: "selftest: last hover hit test %.0f us", us)) }
            canvas?.snapshot(to: shotPath("studio-mac-selftest.png"))
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { exit(0) }
            return
        }
        setStyle("background-color", colors[i % colors.count])
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { [self] in step(i + 1) }
    }
}

extension StudioModel {
    /// A PNG of one frame's latest pixels (not the window), in a temporary file.
    func framePNG(_ frame: UInt32) -> (path: String, width: Int, height: Int)? {
        guard let surface = lastSurface[frame] else { return nil }
        let image = CIImage(ioSurface: surface)
        guard let cg = CIContext().createCGImage(image, from: image.extent) else { return nil }
        let rep = NSBitmapImageRep(cgImage: cg)
        guard let data = rep.representation(using: .png, properties: [:]) else { return nil }
        let path = NSTemporaryDirectory() + "pyro-studio-frame-\(frame)-\(Int(Date().timeIntervalSince1970)).png"
        guard (try? data.write(to: URL(fileURLWithPath: path))) != nil else { return nil }
        return (path, cg.width, cg.height)
    }
}
