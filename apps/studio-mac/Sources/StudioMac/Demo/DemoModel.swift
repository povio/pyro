import AppKit
import Foundation
import SwiftUI

typealias JSON = [String: Any]

private final class DemosHear: DemosListener, @unchecked Sendable {
    weak var model: DemoModel?
    init(_ m: DemoModel) { model = m }
    func demosChanged(ids: [String]) { DispatchQueue.main.async { [weak self] in self?.model?.reload() } }
}

private final class DemoPlayEvents: DemoEvents, @unchecked Sendable {
    weak var model: DemoModel?
    init(_ m: DemoModel) { model = m }
    func event(event: DemoEventInfo) { DispatchQueue.main.async { [weak self] in self?.model?.heard(event) } }
}

final class ProgressSink: DemoProgress, @unchecked Sendable {
    let handler: @Sendable (ProgressInfo) -> Void
    init(_ h: @escaping @Sendable (ProgressInfo) -> Void) { handler = h }
    func progress(progress: ProgressInfo) { handler(progress) }
}

/// One focus tag of a step with where it is now.
struct FocusChip: Identifiable { var id: Int; var title: String; var outcome: String; var detail: String }

/// Demo mode: the library, the demo being edited (as the JSON of its file), live playback and the video jobs.
@MainActor
final class DemoModel: ObservableObject {
    let core: Demos
    let worktree: String
    let dataDir: String
    weak var studio: StudioModel?
    weak var app: AppModel?
    @Published var rows: [DemoRow] = []
    @Published var folders: [String] = []
    @Published var query = ""
    @Published var selected: String?
    @Published var doc: JSON = [:]
    @Published var stepIndex = 0
    @Published var lang = "en"
    @Published var chips: [Int: [FocusChip]] = [:]
    @Published var stageFrame: UInt32?
    private var coreStage: CGSize?
    @Published var picking = false
    var pickAction: String?
    @Published var notice: String?
    @Published var busy: String?
    @Published var progress: ProgressInfo?
    @Published var check: CheckInfo?
    @Published var exported: ExportInfo?
    @Published var rendered: RenderInfo?
    @Published var recorded: RecordInfo?
    @Published var narration = "skill"
    @Published var commandLine = ""
    // Live playback
    @Published var playing = false
    @Published var current: DemoEventInfo?
    @Published var events: [DemoEventInfo] = []
    @Published var overlayOverride: String?
    @Published var fullWindow = false
    private var nextFrame: UInt32 = 0x7000_0000
    private var stageKey: String?
    private var hear: DemosHear?
    private var playEvents: DemoPlayEvents?
    static let skillDir = NSHomeDirectory() + "/Povio/robodev-lite/packages/skills/feature-video"

    init(worktree: String, dataDir: String, pyro: String? = nil) {
        self.worktree = worktree
        self.dataDir = dataDir
        core = Demos(worktree: worktree, pyro: pyro)
        let h = DemosHear(self)
        hear = h
        core.setListener(listener: h)
        reload()
    }

    func attach(studio: StudioModel) {
        self.studio = studio
        if let s = studio.states.core { core.attachStates(states: s) }
        core.setAppUrl(url: studio.url)
        reload()
    }

    var skillFound: Bool { FileManager.default.fileExists(atPath: Self.skillDir) }
    var cliLine: String { "studio-demos check|export|render \(selected ?? "<demo>") --worktree \(worktree)" }

    func reload() {
        rows = core.listDemos(query: query, wpm: 150)
        folders = core.folders()
        if let id = selected, !loading { loadDoc(id, keepStep: true) }
    }
    private var loading = false

    func row(_ id: String) -> DemoRow? { rows.first { $0.id == id } }

    func statusWords(_ r: DemoRow) -> (String, Tone) {
        switch r.status {
        case "up-to-date": return ("up to date", .ok)
        case "stale": return (r.statusSince.isEmpty ? "not rendered yet" : "stale since \(r.statusSince.prefix(7))", .warn)
        case "rendering": return ("rendering", .info)
        case "failed": return ("failed", .bad)
        default: return (r.status, .neutral)
        }
    }

    // MARK: Library

    func create(title: String, folder: String) {
        do { let r = try core.createDemo(title: title, folder: folder); reload(); open(r.id) } catch { fail("Could not create the demo", error) }
    }
    func duplicate(_ id: String) { do { let r = try core.duplicateDemo(id: id, title: (row(id)?.title ?? id) + " copy"); reload(); open(r.id) } catch { fail("Could not duplicate", error) } }
    func move(_ id: String, to folder: String) { do { _ = try core.moveDemo(id: id, folder: folder); reload() } catch { fail("Could not move", error) } }
    func delete(_ id: String) { try? core.deleteDemo(id: id); if selected == id { selected = nil; doc = [:] }; reload() }
    func fail(_ what: String, _ e: Error) {
        let m: String
        switch e { case let d as DemosError: if case .Failed(let msg) = d { m = msg } else { m = "\(d)" }; default: m = words(e) }
        notice = "\(what): \(m)"
        app?.alert = AlertInfo(title: what, message: m)
    }

    // MARK: The demo as a document

    func open(_ id: String) {
        selected = id
        stepIndex = 0
        check = nil; exported = nil; rendered = nil; recorded = nil
        loadDoc(id, keepStep: false)
        publishContext()
    }

    func loadDoc(_ id: String, keepStep: Bool) {
        guard let t = try? core.getDemo(id: id), let o = (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? JSON else { return }
        if NSDictionary(dictionary: o).isEqual(to: doc) { return }
        doc = o
        refreshStageSize(id)
        if let first = languages.first, !languages.contains(lang) { lang = first }
        stepIndex = min(stepIndex, max(0, steps.count - 1))
    }

    var contextLine: String { selected.map { id in "Demo mode: demo \(id)" + (steps.indices.contains(stepIndex) ? ", step \(stepIndex + 1): \(steps[stepIndex]["label"] as? String ?? "")" : "") } ?? "" }
    func publishContext() { if selected != nil { app?.modeContext = contextLine } }

    var steps: [JSON] { doc["steps"] as? [JSON] ?? [] }
    var languages: [String] { (doc["languages"] as? [JSON] ?? []).compactMap { $0["code"] as? String } }
    var step: JSON? { steps.indices.contains(stepIndex) ? steps[stepIndex] : nil }
    var title: String { (doc["title"] as? [String: String])?[languages.first ?? "en"] ?? selected ?? "" }

    /// Changes the document and writes it (the file is the demo).
    func edit(_ change: (inout JSON) -> Void) {
        var d = doc
        change(&d)
        doc = d
        save()
    }
    func editStep(_ i: Int? = nil, _ change: (inout JSON) -> Void) {
        let at = i ?? stepIndex
        edit { d in
            var s = d["steps"] as? [JSON] ?? []
            guard s.indices.contains(at) else { return }
            change(&s[at])
            d["steps"] = s
        }
    }
    /// The size the core opens this demo's frames at (its viewport); a step's own size still overrides it. Asked again
    /// whenever the demo is read or written, so a changed viewport reaches the stage.
    func refreshStageSize(_ id: String? = nil) {
        guard let id = id ?? selected else { return }
        coreStage = (try? core.demoStageSize(id: id)).map { CGSize(width: Double($0.width), height: Double($0.height)) }
    }

    func save() {
        guard let data = try? JSONSerialization.data(withJSONObject: doc), let t = String(data: data, encoding: .utf8) else { return }
        do { _ = try core.updateDemo(json: t); rows = core.listDemos(query: query, wpm: 150); refreshStageSize() } catch { fail("Could not save the demo", error) }
    }

    func addStep(state: String, label: String = "New step") {
        let id = "s\((steps.count) + 1)" + String(Int.random(in: 100...999))
        edit { d in var s = d["steps"] as? [JSON] ?? []; s.append(["id": id, "state": state, "label": label]); d["steps"] = s }
        stepIndex = steps.count - 1
    }
    func removeStep(_ i: Int) { edit { d in var s = d["steps"] as? [JSON] ?? []; if s.indices.contains(i) { s.remove(at: i) }; d["steps"] = s }; stepIndex = max(0, min(stepIndex, steps.count - 1)) }
    func moveStep(from: IndexSet, to: Int) {
        edit { d in
            var s = d["steps"] as? [JSON] ?? []
            let moving = from.map { s[$0] }
            for i in from.sorted(by: >) { s.remove(at: i) }
            let dest = to - from.filter { $0 < to }.count
            s.insert(contentsOf: moving, at: max(0, min(dest, s.count)))
            d["steps"] = s
        }
    }

    func narrationText(_ lang: String) -> String { ((step?["narration"] as? [String: String])?[lang]) ?? "" }
    func setNarration(_ text: String, lang: String) {
        editStep { s in var n = s["narration"] as? [String: String] ?? [:]; n[lang] = text; s["narration"] = n }
    }
    func seconds(_ text: String) -> Double { Double(text.split(whereSeparator: \.isWhitespace).count) / 150 * 60 }
    func addLanguage(_ code: String) {
        let c = code.trimmingCharacters(in: .whitespaces).lowercased()
        guard !c.isEmpty, !languages.contains(c) else { return }
        edit { d in var l = d["languages"] as? [JSON] ?? []; l.append(["code": c]); d["languages"] = l }
        lang = c
    }

    // MARK: The stage: the step's State in a frame

    var cssSize: CGSize {
        func dims(_ j: Any?) -> CGSize? {
            guard let o = j as? JSON, let w = (o["width"] as? NSNumber)?.doubleValue, let h = (o["height"] as? NSNumber)?.doubleValue else { return nil }
            return CGSize(width: w, height: h)
        }
        return dims(step?["size"]) ?? coreStage ?? dims(doc["viewport"]) ?? CGSize(width: 1440, height: 900)
    }

    /// Opens (or reuses) the frame that shows the selected step's State.
    func ensureStage() {
        guard let core = studio?.states.core, let state = step?["state"] as? String else { stageFrame = nil; return }
        let size = cssSize
        let key = "\(state)|\(Int(size.width))x\(Int(size.height))"
        if key == stageKey, stageFrame != nil { return }
        if let old = stageFrame { closeFrame(old) }
        stageKey = key
        nextFrame += 1
        let f = nextFrame
        stageFrame = f
        DispatchQueue.global().async { try? core.openFrame(frame: f, state: state, width: UInt32(size.width), height: UInt32(size.height), scale: 1, mobile: false, minIntervalMs: 33) }
        refreshChips()
    }

    private func closeFrame(_ f: UInt32) { if let c = studio?.states.core { DispatchQueue.global().async { c.closeFrame(frame: f) } } }

    func closeStage() { if let f = stageFrame { closeFrame(f); stageFrame = nil; stageKey = nil } }

    func focusList(_ i: Int? = nil) -> [JSON] { (steps[safe: i ?? stepIndex]?["focus"] as? [JSON]) ?? [] }

    func refreshChips() {
        guard let f = stageFrame, let id = selected else { return }
        let focus = focusList()
        guard !focus.isEmpty, let data = try? JSONSerialization.data(withJSONObject: focus), let text = String(data: data, encoding: .utf8) else { chips[stepIndex] = []; return }
        let core = core, at = stepIndex
        Task {
            try? await Task.sleep(nanoseconds: 700_000_000)
            let r = try? await offMain { try core.resolveFocus(frame: f, focusJson: text, scale: 1) }
            chips[at] = (r ?? []).map { t in FocusChip(id: Int(t.index), title: self.focusTitle(focus[safe: Int(t.index)] ?? [:]), outcome: t.outcome, detail: t.detail) }
            _ = id
        }
    }

    func focusTitle(_ f: JSON) -> String {
        let role = f["role"] as? String ?? "", name = f["name"] as? String ?? ""
        if !role.isEmpty { return name.isEmpty ? role : "\(role) \u{201C}\(name)\u{201D}" }
        return (f["key"] as? String) ?? (f["tag"] as? String) ?? "element"
    }

    /// Picks the element at a point of the stage (CSS px) as the step's focus.
    func pick(at p: CGPoint) {
        guard let f = stageFrame else { return }
        let js = "JSON.stringify((()=>{const el=document.elementFromPoint(\(p.x),\(p.y));const p=[];let e=el;while(e&&e!==document.documentElement){p.unshift(Array.prototype.indexOf.call(e.parentElement.children,e));e=e.parentElement;}return p;})())"
        guard let states = studio?.states.core,
              let rawPath = try? states.frameEval(frame: f, source: js),
              let inner = (try? JSONSerialization.jsonObject(with: Data(rawPath.utf8), options: .fragmentsAllowed)) as? String,
              let path = (try? JSONSerialization.jsonObject(with: Data(inner.utf8))) as? [Int] else { fail("Could not tag the element", DemosError.Failed(message: "The page did not answer.")); return }
        let core = core
        Task {
            do {
                let raw = try await offMain { try core.tagFromSelection(frame: f, path: path.map { UInt32($0) }) }
                guard let o = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? JSON else { return }
                if pickAction == "click" {
                    var t: JSON = [:]
                    if let r = o["role"] as? String, !r.isEmpty { t["role"] = r; t["name"] = o["name"] } else if let k = o["key"] as? String { t["css"] = k }
                    editStep { s in var l = s["action"] as? [JSON] ?? []; l.append(["do": "click", "target": t]); s["action"] = l }
                    pickAction = nil; picking = false
                    return
                }
                editStep { s in var l = s["focus"] as? [JSON] ?? []; l.append(o); s["focus"] = l }
                picking = false
                refreshChips()
            } catch { fail("Could not tag the element", error) }
        }
    }

    func removeFocus(_ i: Int) { editStep { s in var l = s["focus"] as? [JSON] ?? []; if l.indices.contains(i) { l.remove(at: i) }; s["focus"] = l }; refreshChips() }

    /// Re-tags a focus that moved or was renamed to what the page has now.
    func retag(_ i: Int) {
        guard let f = stageFrame, let data = try? JSONSerialization.data(withJSONObject: focusList()), let text = String(data: data, encoding: .utf8) else { return }
        let core = core
        Task {
            guard let r = try? await offMain({ try core.resolveFocus(frame: f, focusJson: text, scale: 1) }), let t = r.first(where: { Int($0.index) == i }), !t.updated.isEmpty, let o = (try? JSONSerialization.jsonObject(with: Data(t.updated.utf8))) as? JSON else { return }
            editStep { s in var l = s["focus"] as? [JSON] ?? []; if l.indices.contains(i) { l[i] = o }; s["focus"] = l }
            refreshChips()
        }
    }

    // MARK: Live playback

    func play(reset: Bool = false) {
        guard let id = selected else { return }
        events = []; current = nil
        let ev = DemoPlayEvents(self)
        playEvents = ev
        let core = core, lang = lang
        playing = true
        Task {
            do { try await offMain { try core.play(id: id, lang: lang, scale: 1, resetOnStep: reset, events: ev) } } catch { playing = false; fail("Could not play the demo", error) }
        }
    }
    func next() { let core = core; Task { _ = try? await offMain { try core.playNext() } } }
    func previous() { let core = core; Task { _ = try? await offMain { try core.playPrevious() } } }
    func jump(_ i: Int) { let core = core; Task { try? await offMain { try core.playJump(step: UInt32(i)) } } }
    func refocus() { let core = core; Task { try? await offMain { try core.playRefocus() } } }
    func autoplay() { let core = core; Task { try? await offMain { try core.playAuto() } } }
    func stopPlay() { core.playStop() }
    func closePlay() { core.playClose(); playing = false; current = nil; fullWindow = false }

    func heard(_ e: DemoEventInfo) {
        events.append(e)
        switch e.kind {
        case "step-entered": current = e; stepIndex = Int(e.index); publishContext()
        case "finished": break
        default: break
        }
    }

    /// The overlay for the event on show: none unless the demo or the step asks for one (or the presenter does).
    var overlay: OverlayModel {
        guard let e = current else { return OverlayModel() }
        var boxes: [CGRect] = []
        var i = 0
        while i + 3 < e.boxes.count { boxes.append(CGRect(x: e.boxes[i], y: e.boxes[i + 1], width: e.boxes[i + 2], height: e.boxes[i + 3])); i += 4 }
        return OverlayModel(kind: overlayOverride ?? e.overlay, boxes: boxes)
    }

    // MARK: Check, export, render, record (blocking calls off the main thread)

    private func sink() -> ProgressSink { ProgressSink { [weak self] p in DispatchQueue.main.async { self?.progress = p } } }

    func runCheck() async {
        guard let id = selected else { return }
        let core = core, s = sink()
        busy = "Checking for changes"; defer { busy = nil }
        do {
            let c = try await offMain { try core.checkDemo(id: id, progress: s) }
            check = c
            // The check answers with the library row as it is now: no second listing.
            if let i = rows.firstIndex(where: { $0.id == id }) { rows[i] = c.row } else { reload() }
        } catch { fail("Could not check the demo", error) }
    }

    func runExport() async {
        guard let id = selected else { return }
        let core = core, s = sink(), out = exportDir(id)
        busy = "Exporting for feature-video"; defer { busy = nil }
        do { exported = try await offMain { try core.exportDemo(id: id, outDir: out, scale: 3, progress: s) }; reload() } catch { fail("Could not export", error) }
    }
    func exportDir(_ id: String) -> String { dataDir + "/demos/\(id)/work" }

    func runRender() async {
        guard let id = selected else { return }
        let core = core, s = sink(), dd = dataDir, skill = skillFound ? Self.skillDir : ""
        let n = narration == "command" ? "command:" + commandLine : narration
        busy = "Rendering the video"; defer { busy = nil }
        do { rendered = try await offMain { try core.renderDemo(id: id, dataDir: dd, skillDir: skill, narration: n, scale: 1, progress: s) }; reload() } catch { fail("Could not render", error) }
    }

    func renderStale() async {
        let core = core, s = sink(), dd = dataDir, skill = skillFound ? Self.skillDir : ""
        let n = narration == "command" ? "command:" + commandLine : narration
        busy = "Re-rendering stale demos"; defer { busy = nil }
        do { let ids = try await offMain { try core.renderStale(dataDir: dd, skillDir: skill, narration: n, scale: 1, progress: s) }; notice = "Re-rendered \(ids.count) demos"; reload() } catch { fail("Could not re-render", error) }
    }

    func runRecord() async {
        guard let id = selected else { return }
        let core = core, s = sink(), out = dataDir + "/demos/\(id)/motion.mp4"
        busy = "Recording a motion clip"; defer { busy = nil }
        try? FileManager.default.createDirectory(atPath: (out as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
        do { recorded = try await offMain { try core.recordDemo(id: id, outFile: out, fps: 30, scale: 1, progress: s) } } catch { fail("Could not record", error) }
    }
}
