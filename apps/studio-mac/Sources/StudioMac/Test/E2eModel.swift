import AppKit
import Foundation
import SwiftUI

/// The page of a State frame as the sentence compiler's live page: names are resolved against the real page.
final class FrameLivePage: E2eLivePage, @unchecked Sendable {
    let states: States
    let frame: UInt32
    init(states: States, frame: UInt32) { self.states = states; self.frame = frame }
    func eval(expression: String) -> String? { try? states.frameEval(frame: frame, source: expression) }
    func click(kind: UInt32, x: Double, y: Double) {
        let e: MouseEvent = [MouseEvent.move, .down, .up, .wheel][Int(min(kind, 3))]
        try? states.frameMouse(frame: frame, event: e, x: x, y: y, dx: 0, dy: 0)
    }
    func text(text: String) { try? states.frameText(frame: frame, text: text) }
    func key(key: String) { try? states.frameKey(frame: frame, key: key) }
}

/// The assistant as a drafter: one read-only thread per question; the answer is that turn's assistant text.
final class AssistantDrafter: E2eDrafter, @unchecked Sendable {
    let ai: Assistant
    let project: String
    let workspace: String
    init(ai: Assistant, project: String, workspace: String) { self.ai = ai; self.project = project; self.workspace = workspace }

    func complete(prompt: String) throws -> String {
        do {
            let t = try ai.createThread(project: project, workspace: workspace, provider: .claudeCode, title: "E2E draft", permission: .readOnly, model: ProcessInfo.processInfo.environment["PYRO_STUDIO_MODEL"])
            try ai.ask(thread: t.id, text: prompt, context: AskContext(selection: nil, pendingEditIntentsJson: nil, route: nil, state: nil, note: "Answer with the JSON object only."))
            let end = Date().addingTimeInterval(120)
            while Date() < end {
                Thread.sleep(forTimeInterval: 0.05)
                let info = try ai.thread(id: t.id)
                if ai.isRunning(thread: t.id) || info.status == .running { continue }
                if info.status == .failed { throw E2eError.Failed(message: info.error ?? "the assistant failed") }
                let last = info.messages.lastIndex { $0.role == .user } ?? 0
                let text = info.messages[last...].filter { $0.role == .assistant }.map(\.text).joined(separator: "\n")
                if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { throw E2eError.Failed(message: info.error ?? "the assistant answered nothing") }
                return text
            }
            ai.stop(thread: t.id)
            throw E2eError.Failed(message: "the assistant took too long")
        } catch let e as E2eError { throw e } catch { throw E2eError.Failed(message: actionWords(error)) }
    }
}

private final class E2eHear: E2eListener, @unchecked Sendable {
    weak var model: E2eModel?
    init(_ m: E2eModel) { model = m }
    func libraryChanged() { DispatchQueue.main.async { [weak self] in self?.model?.reload() } }
    func runEvent(event: RunEvent) { DispatchQueue.main.async { [weak self] in self?.model?.heard(event) } }
}

/// One job (a plan at a size) of a run in progress.
struct JobProgress: Identifiable, Equatable {
    var plan: String
    var size: String
    var steps: [(n: UInt32, sentence: String, passed: Bool)] = []
    var result: PlanRunResult?
    var id: String { plan + "@" + size }
    static func == (a: JobProgress, b: JobProgress) -> Bool { a.id == b.id && a.steps.count == b.steps.count && a.result == b.result }
}

/// Everything about one recording being scrubbed.
struct Scrub {
    var ref: RecordingRef
    var run: RecordedRun
    var film: [Frame]
    var timeline: Timeline
    var index = 0
    var detail: StepDetail?
    var diagnosis: Diagnosis?
}

/// Test mode: the plan library, the open plan, runs and the scrubber of one workspace.
@MainActor
final class E2eModel: ObservableObject {
    let core: E2e
    let worktree: String
    weak var studio: StudioModel? { didSet { attachStates() } }
    /// Plans that start from a State run from a fork of its profile: the core needs the app's own `States`.
    func attachStates() { if let s = studio?.states.core { core.attachStates(states: s) } }
    weak var app: AppModel?
    @Published var entries: [PlanEntry] = []
    @Published var statuses: [String: PlanStatus] = [:]
    @Published var folders: [String] = []
    @Published var query = ""
    @Published var selected: String?
    @Published var plan: Plan?
    @Published var steps: [StepView] = []
    @Published var selectedStep: Int?
    @Published var notice: String?
    @Published var runs: [RunRecord] = []
    @Published var running = false
    @Published var stamp: RunStamp?
    @Published var jobs: [JobProgress] = []
    @Published var sizes: Set<String> = ["390x844@2"]
    @Published var scrub: Scrub?
    @Published var busy: String?
    @Published var patch: UpdateTest?
    @Published var snapshotFrame: UInt32?
    @Published var draftIssues: [DraftIssue] = []
    var snapshotURL: String?
    private var hear: E2eHear?

    static let sizeChoices: [(name: String, spec: String)] = [("Phone", "390x844@2"), ("Tablet", "820x1180@2"), ("Desktop", "1280x800")]

    init(worktree: String, dataDir: String, pyro: String? = nil) {
        self.worktree = worktree
        core = E2e(worktree: worktree, dataDir: dataDir, pyro: pyro)
        let h = E2eHear(self)
        hear = h
        core.setListener(listener: h)
        reload()
    }

    func reload() {
        entries = core.list(query: query, tags: [], folder: nil)
        folders = core.folders()
        statuses = Dictionary(uniqueKeysWithValues: core.statuses().map { ($0.plan, $0) })
        runs = core.runs()
        if let id = selected, plan != nil { plan = try? core.plan(id: id); steps = (try? core.steps(id: id)) ?? [] }
        publishContext()
    }

    /// What Cmd K is asked about: the plan and step on show.
    var contextText: String? {
        plan.map { p in "Test mode: plan \(p.id)" + (selectedStep.flatMap { i in steps.indices.contains(i) ? ", step \(i + 1): \(steps[i].sentence)" : nil } ?? "") }
    }
    func publishContext() { if let t = contextText { app?.modeContext = t } }

    func setDevURL(_ url: String?) { core.setDevUrl(url: url) }
    @Published var previewURL: String?
    func setPreviewURL(_ url: String?) { previewURL = url; core.setPreviewUrl(url: url) }

    func status(_ id: String) -> PlanStatus? { statuses[id] }

    /// The words next to a plan in the library.
    func statusWords(_ id: String) -> (text: String, tone: Color) {
        guard let s = statuses[id] else { return ("never run", T.faint) }
        switch s.state {
        case .neverRun: return ("never run", T.faint)
        case .passing: return ("passing", T.okInk)
        case .failing: return ("failing", T.badInk)
        case .flaky: return (String(format: "flaky, fails %.0f%%", s.failureRate * 100), T.warnInk)
        }
    }

    func open(_ id: String) {
        selected = id
        plan = try? core.plan(id: id)
        steps = (try? core.steps(id: id)) ?? []
        selectedStep = steps.isEmpty ? nil : 0
        scrub = nil
        patch = nil
        publishContext()
    }

    func fail(_ what: String, _ e: Error) {
        let m = e2eWords(e)
        notice = "\(what): \(m)"
        app?.alert = AlertInfo(title: what, message: m)
    }

    // MARK: Plans

    @discardableResult
    func create(folder: String, title: String, description: String = "", start: Start, tags: [String] = [], sentences: [String]) async -> Plan? {
        let core = core
        do {
            let p = try await offMain { try core.createPlan(folder: folder, title: title, description: description, start: start, tags: tags, sentences: sentences) }
            reload()
            open(p.id)
            return p
        } catch { fail("Could not create the plan", error); return nil }
    }

    /// The frame showing the start State of the open plan, when the canvas has one.
    func livePage() -> E2eLivePage? {
        guard let states = studio?.states, let core = states.core else { return nil }
        if case .state(let id) = plan?.start, let f = states.frame(showing: id) { return FrameLivePage(states: core, frame: f) }
        return nil
    }

    /// Edits a sentence (or the whole plan) and recompiles it against the live page when there is one.
    func save(_ p: Plan) async -> [SyncState] {
        let core = core, page = livePage()
        do {
            let s = try await offMain { () throws -> [SyncState] in if let page { return try core.savePlanLive(plan: p, page: page) }; return try core.savePlan(plan: p) }
            reload()
            return s
        } catch { fail("Could not save the plan", error); return [] }
    }

    func edit(step i: Int, sentence: String) async {
        guard var p = plan, p.steps.indices.contains(i) else { return }
        p.steps[i].sentence = sentence
        _ = await save(p)
    }

    func addStep(_ sentence: String) async {
        guard var p = plan else { return }
        p.steps.append(PlanStep(sentence: sentence, expect: []))
        _ = await save(p)
        selectedStep = p.steps.count - 1
    }

    func recompile() async {
        guard let id = selected else { return }
        let core = core, page = livePage()
        _ = try? await offMain { try core.compilePlan(id: id, page: page) }
        reload()
    }

    func askAI(step i: Int) async {
        guard let id = selected else { return }
        let core = core
        busy = "Asking the assistant for step \(i + 1)"
        defer { busy = nil }
        do { _ = try await offMain { try core.compileWithAi(id: id, step: UInt32(i + 1)) }; reload() } catch { fail("The assistant could not write the step", error) }
    }

    func accept(step i: Int) { guard let id = selected else { return }; do { try core.acceptEdit(id: id, step: UInt32(i + 1)); reload() } catch { fail("Could not accept the edit", error) } }

    /// Revert = compile the sentence again, discarding the hand edit.
    func revert(step i: Int) async {
        guard var p = plan, let id = selected, steps.indices.contains(i) else { return }
        let sentence = steps[i].sentence
        let core = core
        let c = core.compileSentence(sentence: sentence, expect: p.steps[i].expect)
        _ = c
        p.steps[i].sentence = sentence
        _ = try? await offMain { try core.compilePlan(id: id, page: nil) }
        reload()
    }

    func delete(_ id: String) { try? core.deletePlan(id: id); if selected == id { selected = nil; plan = nil; steps = [] }; reload() }

    func setFlaky(reason: String, retries: Int) { guard let id = selected else { return }; do { try core.markFlaky(plan: id, reason: reason, retries: UInt32(retries)); reload(); open(id) } catch { fail("Could not mark the test flaky", error) } }
    func clearFlaky() { guard let id = selected else { return }; try? core.unmarkFlaky(plan: id); reload(); open(id) }

    // MARK: Drafting

    func draft(_ source: DraftSource, folder: String) async -> Plan? {
        let core = core
        busy = "Drafting with the assistant"
        defer { busy = nil }
        do {
            let d = try await offMain { try core.draft(source: source, folder: folder) }
            draftIssues = d.issues
            let sentences = d.plan.steps.map(\.sentence)
            return await create(folder: folder, title: d.plan.title, description: d.plan.description, start: d.plan.start, tags: d.plan.tags, sentences: sentences)
        } catch { fail("Could not draft the plan", error); return nil }
    }

    /// A card's acceptance criteria, when a brief exists for it.
    func brief(forKey key: String) -> String? { try? String(contentsOfFile: worktree + "/.pyro-studio/work/\(key)/brief.md", encoding: .utf8) }

    // MARK: Running

    func run(_ scope: Scope, target: RunTarget? = nil) async -> RunRecord? {
        let core = core
        let chosen = E2eModel.sizeChoices.map(\.spec).filter { sizes.contains($0) }
        let req = RunRequest(scope: scope, sizes: chosen.isEmpty ? ["1280x800"] : chosen, target: target, concurrency: 4)
        running = true
        jobs = []
        scrub = nil
        defer { running = false }
        do {
            let r = try await offMain { try core.run(request: req) }
            reload()
            return r
        } catch { fail("The run did not start", error); return nil }
    }

    func stop() { core.stop() }

    func heard(_ e: RunEvent) {
        switch e {
        case .started(let s): stamp = s; jobs = []
        case .jobStarted(let p, let size): jobs.append(JobProgress(plan: p, size: size))
        case .stepDone(let p, let size, let n, let sentence, let passed):
            if let i = jobs.firstIndex(where: { $0.plan == p && $0.size == size }) { jobs[i].steps.append((n, sentence, passed)) }
        case .jobFinished(let r): if let i = jobs.firstIndex(where: { $0.plan == r.plan && $0.size == r.size }) { jobs[i].result = r }
        case .finished(let rec): stamp = rec.stamp; reload()
        }
    }

    // MARK: Scrubbing and fixing

    func openRecording(_ ref: RecordingRef) async {
        let core = core
        do {
            let (run, film, tl, diag) = try await offMain { (try core.recordedRun(r: ref), try core.filmstrip(r: ref), try core.timeline(r: ref), try core.diagnose(r: ref)) }
            var s = Scrub(ref: ref, run: run, film: film, timeline: tl, diagnosis: diag)
            // Failed runs open on the failed step.
            if let f = run.steps.firstIndex(where: { $0.status == .failed }) { s.index = f + 1 }
            scrub = s
            patch = nil
            await go(to: s.index)
        } catch { fail("Could not open the recording", error) }
    }

    func go(to i: Int) async {
        guard var s = scrub, !s.film.isEmpty else { return }
        s.index = max(0, min(i, s.film.count - 1))
        if s.index != scrub?.index { closeSnapshot() }
        scrub = s
        if s.index > 0 {
            let core = core, ref = s.ref, n = UInt32(s.index)
            let d = try? await offMain { try core.step(r: ref, n: n) }
            if scrub?.index == s.index { scrub?.detail = d }
        } else { scrub?.detail = nil }
        if let id = selected, s.index > 0 { selectedStep = s.index - 1; _ = id }
        publishContext()
    }

    func recordingOf(_ r: PlanRunResult, in run: RunRecord) -> RecordingRef { RecordingRef(run: run.stamp.id, plan: r.plan, size: r.size) }

    func showPatch() { patch = scrub?.diagnosis?.updateTest }

    func applyPatch(thenRerun: Bool) async {
        guard let fix = patch ?? scrub?.diagnosis?.updateTest else { return }
        do {
            try core.applyUpdateTest(fix: fix)
            patch = nil
            reload()
            open(fix.plan)
            if thenRerun { _ = await run(.plan(id: fix.plan)) }
        } catch { fail("Could not update the test", error) }
    }

    /// "Fix the app instead": the evidence goes to a variant ask.
    func fixAppAsk() -> String? {
        guard let f = scrub?.diagnosis?.fixApp else { return nil }
        return f.text + "\n\n" + f.note
    }

    // MARK: Snapshot replay

    /// Opens the step's DOM snapshot in a frame, without running the app.
    func openSnapshot() -> String? { scrub?.detail?.snapshotUrl }

    /// The step's DOM snapshot replayed in a Live frame of the canvas's engine, at the plan's own size (shown inside the scrubber).
    @Published var snapshotCSS = CGSize(width: 1280, height: 800)
    @Published var snapshotNote: String?
    func showSnapshot() {
        closeSnapshot()
        guard let u = openSnapshot(), let s = scrub, let model = studio, let engine = model.studio else { snapshotNote = "This step has no snapshot."; return }
        snapshotURL = u
        let css = cssSize(s.ref.size)
        do {
            let id = try engine.openDetached(url: u, width: UInt32(css.w), height: UInt32(css.h), scale: 1, mobile: false)
            model.detachedFrames.insert(id)
            snapshotCSS = CGSize(width: css.w, height: css.h)
            snapshotFrame = id
            snapshotNote = nil
        } catch { snapshotNote = "The snapshot did not open: \(error)" }
    }
    func closeSnapshot() {
        guard let f = snapshotFrame else { return }
        snapshotFrame = nil
        studio?.detachedFrames.remove(f)
        if let engine = studio?.studio { studio?.commands.async { engine.close(frame: f) } }
    }
}

func e2eWords(_ e: Error) -> String {
    switch e as? E2eError {
    case .NotFound(let m)?, .Invalid(let m)?, .Failed(let m)?: return m
    case nil: return words(e)
    }
}
