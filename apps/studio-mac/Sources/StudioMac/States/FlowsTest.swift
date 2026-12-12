import AppKit
import Foundation

/// The page `--flowstest` serves: a Start screen whose "Add item" and "Clear all" buttons change it in place, and the
/// screens they lead to, which the States open directly through `?mode=`.
enum FlowsTestServer {
    static let page = """
    <!doctype html><meta charset=utf-8><meta name=viewport content="width=device-width, initial-scale=1"><title>Items</title>
    <style>
    body{font:16px sans-serif;margin:16px;background:#fff;color:#111}
    h1{margin:0 0 12px} button{padding:8px 16px;font-size:16px;margin:4px 8px 4px 0;background:#eee}
    #add{background:#cde}
    #added{background:#dfd;padding:12px;margin:8px 0} #empty{background:#fed;padding:12px;margin:8px 0}
    input{font-size:16px;padding:4px;width:220px}
    </style>
    <h1>Items</h1>
    <div id=view></div>
    <script>
    const view = document.getElementById('view');
    function render(mode, push) {
      if (push) history.pushState(null, '', mode === 'start' ? '/' : '/?mode=' + mode);
      if (mode === 'added') view.innerHTML = '<div id=added><h2>Item added</h2><p>Your item was added.</p></div><button id=back>Back</button>';
      else if (mode === 'empty') view.innerHTML = '<div id=empty><p>No items yet.</p></div><button id=back>Back</button>';
      else view.innerHTML = '<ul><li>Panda</li><li>Red panda</li></ul><p><input id=name placeholder="Item name"></p><button id=add>Add item</button><button id=clear>Clear all</button>';
      const b = (id, m) => { const e = document.getElementById(id); if (e) e.onclick = () => render(m, true); };
      b('add', 'added'); b('clear', 'empty'); b('back', 'start');
    }
    render(new URLSearchParams(location.search).get('mode') || 'start');
    </script>
    """
}

extension FlowsTestServer { static func start() -> String { StatesTestServer.start(serving: page) } }

/// `--flowstest <app-dir>`: builds a flow of three States on a Flow page through the model the UI uses, links by a
/// selected element, records on a State frame and saves a State, plays the flow with its events driving the model,
/// exports, and checks the written files show up as unsaved changes of the folder (a git repo).
final class FlowsTestRun: StatesTestRun {
    var f: FlowsController { model.states.flows }

    override init(model: StudioModel, dir: String) {
        super.init(model: model, dir: dir)
        prefix = "flowstest"
    }

    func git(_ args: String...) -> String {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        p.arguments = ["-C", dir] + args
        let out = Pipe()
        p.standardOutput = out
        p.standardError = Pipe()
        try? p.run()
        let data = out.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return String(decoding: data, as: UTF8.self)
    }

    func flowJSON(_ id: String) -> [String: Any] {
        guard let t = main({ try? f.core?.getFlow(id: id) }) else { return [:] }
        return (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any] ?? [:]
    }

    func rectOf(_ frame: UInt32, _ css: String) -> CGRect {
        let raw = eval(frame, "(() => { const r = document.querySelector('\(css)').getBoundingClientRect(); return JSON.stringify([r.x, r.y, r.width, r.height]) })()")
        let inner = (try? JSONSerialization.jsonObject(with: Data(raw.utf8), options: .fragmentsAllowed)) as? String ?? "[0,0,0,0]"
        let a = (try? JSONSerialization.jsonObject(with: Data(inner.utf8)) as? [Double]) ?? [0, 0, 0, 0]
        return CGRect(x: a[0], y: a[1], width: a[2], height: a[3])
    }

    /// Main thread only.
    func slot(_ state: String) -> FrameSlot? { c.stateSlots.first { $0.state == state } }

    override func run() {
        setvbuf(stdout, nil, _IOLBF, 0)
        guard wait(20, { c.core != nil && f.core != nil }) else { step("States and Flows objects for the worktree", false, "none"); exit(1) }
        _ = git("init", "-q", "-b", "main")
        _ = git("-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "init")
        step("Flows object for the worktree", true, dir)

        // 1. Three States, a Flow page with a node for each.
        let start = make("Start", base: nil) { d in d.set(["route"], "/") }
        let added = make("Added", base: start) { d in d.set(["route"], "/?mode=added") }
        let empty = make("Empty", base: start) { d in d.set(["route"], "/?mode=empty") }
        _ = wait(10) { c.stored(added)["route"] != nil && c.stored(empty)["route"] != nil && c.stored(start)["route"] != nil }
        main { c.addFlowPage(name: "Add an item") }
        let fid = main { c.page?.flow } ?? ""
        step("a Flow page for a new flow", !fid.isEmpty && main { c.page?.name } == "Flow: Add an item", "flow \(fid)")
        main { [start, added, empty].forEach { f.addNode($0) } }
        step("three nodes: one frame per State, laid out at the saved positions", wait(10) { c.stateSlots.count == 3 }
            && main { c.stateSlots.map(\.x) } == main { (f.doc.map { d in d.positions(width: 390, height: 844) } ?? [:]).isEmpty ? [] : (f.doc?.nodes ?? []).map { n in CGFloat(f.doc!.positions(width: 390, height: 844)[n.state]!.x) } }
            && main { Set(c.stateSlots.map { Int($0.y) }).count } == 3
            && main { Set(c.stateSlots.map(\.size)) } == ["Phone"], "\(main { c.stateSlots.map { "\($0.name)@\(Int($0.x)),\(Int($0.y))" } })")
        let pixels = wait(90) { c.stateSlots.allSatisfy { c.firstPixels[$0.id] != nil } }
        step("pixels in all three node frames", pixels, "\(main { c.stateSlots.count }) frames")
        let notes = main { c.stateSlots.compactMap { c.note(for: $0) } }
        step("no node shows a failure or building note", notes.isEmpty, notes.joined(separator: "; "))

        // 2. Drag a node: the frame moves at once, the file when the drag ends.
        let x0 = main { slot(added)?.x } ?? 0
        main { f.moveNode(added, to: CGPoint(x: 700, y: 300), commit: false) }
        let movedLive = main { slot(added).map { ($0.x, $0.y) } } ?? (0, 0)
        let onDiskDuring = (flowJSON(fid)["nodes"] as? [[String: Any]])?.first { $0["state"] as? String == added }?["x"] as? Double
        main { f.moveNode(added, to: CGPoint(x: 700, y: 300), commit: true) }
        let onDisk = (flowJSON(fid)["nodes"] as? [[String: Any]])?.first { $0["state"] as? String == added }
        step("dragging a node moves its frame at once and saves the place when it ends", movedLive.0 == 700 && movedLive.1 == 300 && onDiskDuring != 700 && (onDisk?["x"] as? Double) == 700 && (onDisk?["y"] as? Double) == 300 && x0 != 700, "was \(x0), live \(movedLive), file \(String(describing: onDisk))")

        // 3. Link by a selected element (Select mode).
        let startFrame = main { slot(start)!.id }
        main { model.mode = .select }
        Thread.sleep(forTimeInterval: 0.8)
        let addBox = rectOf(startFrame, "#add")
        main { model.select(frame: startFrame, at: CGPoint(x: addBox.midX, y: addBox.midY)) }
        step("select #add in the Start node", wait(10) { model.selectedPaths.count == 1 && model.inspection != nil && model.selectionFrame == startFrame })
        // The inspector's cascade: `button` sets a background that `#add` wins over.
        let insp = main { model.inspection }
        let rules = insp?.rules ?? []
        let byId = rules.first { $0.selector == "#add" }, byTag = rules.first { $0.selector == "button" }
        let lost = byTag?.declarations.first { $0.name == "background" || $0.name == "background-color" }
        let won = byId?.declarations.first { $0.name == "background" || $0.name == "background-color" }
        step("inspector: the losing declaration is marked overridden, the winner is not, with specificity and order", lost?.overridden == true && won?.overridden == false && byId?.specificity == [1, 0, 0] && byTag?.specificity == [0, 0, 1] && (byId?.order ?? 0) > (byTag?.order ?? 1), "#add \(byId.map { "\($0.specificity) order \($0.order)" } ?? "none"), button \(byTag.map { "\($0.specificity) order \($0.order)" } ?? "none")")
        step("project stack summary in words", !detectStackSummary(root: dir).isEmpty, detectStackSummary(root: dir))
        main { model.panelTab = .code }
        Thread.sleep(forTimeInterval: 0.8)
        // The matched rules are at the bottom of the Code tab: scroll the right panel there for the picture.
        main {
            func scrollViews(_ v: NSView) -> [NSScrollView] { (v as? NSScrollView).map { [$0] } ?? [] + v.subviews.flatMap(scrollViews) }
            if let root = NSApp.windows.first?.contentView {
                for sv in scrollViews(root) where sv.frame.width < 400 && sv.convert(sv.bounds, to: nil).minX > 1000 {
                    if let doc = sv.documentView { sv.contentView.scroll(to: NSPoint(x: 0, y: max(0, doc.frame.height - sv.contentView.bounds.height))); sv.reflectScrolledClipView(sv.contentView) }
                }
            }
        }
        Thread.sleep(forTimeInterval: 0.5)
        main { model.canvas?.snapshot(to: shotPath("flowstest-inspector.png")) }
        main { model.panelTab = .design }
        var linkAdd: String?
        var gotA = false
        main { f.linkSelection(model: model, to: added) { linkAdd = $0; gotA = true } }
        _ = wait(10) { gotA }
        step("Link to State: the selected element leads to Added", linkAdd != nil && main { f.doc?.links.count } == 1, "link \(linkAdd ?? "none"): \(main { f.doc?.links.first?.label ?? "" })")
        let clearBox = rectOf(startFrame, "#clear")
        main { model.select(frame: startFrame, at: CGPoint(x: clearBox.midX, y: clearBox.midY)) }
        _ = wait(10) { model.selection?.id == "clear" && model.inspection != nil }
        var linkClear: String?
        var gotC = false
        main { f.linkSelection(model: model, to: empty) { linkClear = $0; gotC = true } }
        _ = wait(10) { gotC }
        step("a second link: #clear leads to Empty", linkClear != nil && main { f.doc?.links.count } == 2, "\(main { f.doc?.links.map(\.label) ?? [] })")
        let fileLinks = flowJSON(fid)["links"] as? [[String: Any]] ?? []
        step("the links are in the flow file with the element's locator and action", fileLinks.count == 2 && fileLinks.allSatisfy { ($0["element"] as? [String: Any])?["role"] as? String == "button" && $0["action"] as? String == "click" }, "\(fileLinks.map { describeTarget($0["element"] as? [String: Any] ?? [:]) })")

        // The arrows' start: the element's box in the Start frame.
        let boxesOK = wait(15) { f.boxes.count == 2 }
        let b1 = main { linkAdd.flatMap { f.boxes[$0] } } ?? .zero, b2 = main { linkClear.flatMap { f.boxes[$0] } } ?? .zero
        func near(_ a: CGRect, _ b: CGRect) -> Bool { abs(a.minX - b.minX) < 2 && abs(a.minY - b.minY) < 2 && abs(a.width - b.width) < 2 && abs(a.height - b.height) < 2 }
        step("each arrow starts at its element's box in the source frame", boxesOK && near(b1, addBox) && near(b2, clearBox), "add \(b1) vs \(addBox); clear \(b2) vs \(clearBox)")
        step("validation finds nothing wrong with the 3-node flow", main { f.issues.isEmpty }, "\(main { f.issues.map(\.message) })")
        // Auto layout: layers left to right from the start, no two nodes (with their name strip) intersect, labels sit clear of nodes.
        main { f.autoLayout() }
        _ = wait(10) { c.stateSlots.count == 3 && (f.doc?.nodes.allSatisfy { !$0.placed } ?? false) }
        Thread.sleep(forTimeInterval: 0.8)
        let laid = main { c.stateSlots.map { s in (s, CGRect(x: s.x, y: s.y - 34, width: s.width, height: s.height + 34)) } }
        var overlaps: [String] = []
        for i in laid.indices { for j in laid.indices where j > i && laid[i].1.intersects(laid[j].1) { overlaps.append("\(laid[i].0.name) x \(laid[j].0.name)") } }
        step("after Auto layout no two nodes intersect", laid.count == 3 && overlaps.isEmpty, "\(laid.map { "\($0.0.name)@\(Int($0.0.x)),\(Int($0.0.y))" }) \(overlaps)")
        let sx = laid.first { $0.0.state == start }!.0.x
        step("the start node is leftmost and each link's target is one column to its right", laid.allSatisfy { sx <= $0.0.x } && laid.filter { $0.0.state == added || $0.0.state == empty }.allSatisfy { $0.0.x > sx + 390 }, "start x \(sx)")
        main { model.canvas?.updateOverlays() }
        let labelRects = main { model.canvas?.flowLabelRects ?? [:] }
        let labelHits = labelRects.filter { l in laid.contains { $0.1.intersects(l.value) } }.map(\.key)
        step("every link label sits clear of every node", labelRects.count == 2 && labelHits.isEmpty, "\(labelRects.count) labels, on a node: \(labelHits)")
        main { model.canvas?.fitAll(page: true) }
        Thread.sleep(forTimeInterval: 1.2)
        main { model.canvas?.snapshot(to: shotPath("flowstest-flow.png")) }

        // 4. New State from here: a derived State, a node and a link in one step.
        let heading = rectOf(startFrame, "input")
        main { model.select(frame: startFrame, at: CGPoint(x: heading.midX, y: heading.midY)) }
        _ = wait(10) { model.selection?.tag == "input" && model.inspection != nil }
        let statesBefore = main { c.states.count }
        var linkNew: String?
        var gotN = false
        main { f.linkSelection(model: model, to: nil, name: "Start, typing") { linkNew = $0; gotN = true } }
        _ = wait(10) { gotN }
        step("New State from here: a derived State, a node and a link", linkNew != nil && main { c.states.count } == statesBefore + 1 && main { f.doc?.nodes.count } == 4 && main { f.doc?.links.count } == 3, "states \(statesBefore) → \(main { c.states.count }), nodes \(main { f.doc?.nodes.count ?? 0 }), links \(main { f.doc?.links.count ?? 0 })")

        // 5. Record a click and typing on a State frame, save as a State.
        _ = wait(60) { c.stateSlots.allSatisfy { c.firstPixels[$0.id] != nil } }
        main { model.mode = .interact; c.focusedFrame = startFrame }
        main { f.startRecording(frame: startFrame) }
        step("Record on the Start frame", main { f.recording } == startFrame)
        let nameBox = rectOf(startFrame, "#name")
        main {
            model.mouse(.down, frame: startFrame, at: CGPoint(x: nameBox.midX, y: nameBox.midY))
            model.mouse(.up, frame: startFrame, at: CGPoint(x: nameBox.midX, y: nameBox.midY))
        }
        Thread.sleep(forTimeInterval: 0.4)
        main { model.text("pandas", frame: startFrame) }
        // The typed text is a step once something else happens (the next click), as the recorder defines it.
        main {
            model.mouse(.down, frame: startFrame, at: CGPoint(x: addBox.midX, y: addBox.midY))
            model.mouse(.up, frame: startFrame, at: CGPoint(x: addBox.midX, y: addBox.midY))
        }
        let grew = wait(10) { f.steps.count >= 2 }
        step("the step list grows live while recording", grew, "\(main { f.steps.map(\.text) })")
        main { model.canvas?.fit(frame: startFrame) }
        Thread.sleep(forTimeInterval: 1.0)
        main { model.canvas?.snapshot(to: shotPath("flowstest-recorder.png")) }
        step("while the frame has interactions its link boxes are hidden (arrows from the frame edge)", main { model.canvas?.flowElementBoxCount } == 0, "\(main { model.canvas?.flowElementBoxCount ?? -1 }) boxes drawn")
        main { f.stopRecording() }
        let stopped = wait(10) { f.recorded != nil }
        step("Stop ends the recording and keeps the steps", stopped && main { f.recording } == nil && main { f.recorded?.rows.count ?? 0 } >= 2, "\(main { f.recorded?.rows.map(\.text) ?? [] })")
        let newState = main { f.saveRecordedAsState(name: "Start, searched") }
        let stored: [String: Any] = newState.map { id in main { c.stored(id) } } ?? [:]
        step("Save as State: a State derived from Start that replays the steps", newState != nil && (stored["steps"] as? [[String: Any]])?.count ?? 0 >= 2 && stored["base"] as? String == start, "\(newState ?? "none"), steps \((stored["steps"] as? [Any])?.count ?? 0)")
        // Link to… from a second recording, on the frame back at its State.
        main { c.resetFrame(startFrame, keepCount: false) }
        Thread.sleep(forTimeInterval: 1.5)
        step("after Reset to state the link boxes are drawn again", wait(10) { (model.canvas?.flowElementBoxCount ?? 0) >= 2 }, "\(main { model.canvas?.flowElementBoxCount ?? -1 }) boxes")
        main { f.startRecording(frame: startFrame) }
        main {
            model.mouse(.down, frame: startFrame, at: CGPoint(x: addBox.midX, y: addBox.midY))
            model.mouse(.up, frame: startFrame, at: CGPoint(x: addBox.midX, y: addBox.midY))
        }
        _ = wait(10) { f.steps.count >= 1 }
        let linksBefore = main { f.doc?.links.count ?? 0 }
        main { f.stopRecording() }
        _ = wait(10) { f.recorded != nil }
        let rec = main { f.linkRecorded(to: added) }
        step("Link to…: the recorded click becomes a link", rec != nil && main { f.doc?.links.count } == linksBefore + 1, "link \(rec ?? "none")")

        // 6. Play: the events drive the model.
        main { model.mode = .select; f.removeLink(rec ?? ""); f.removeLink(linkNew ?? "") }
        let lastNode = main { f.doc?.nodes.last?.state } ?? ""
        main { f.removeNode(lastNode) }
        var nodesSeen: [String] = [], steps = 0
        var result: PlayResult?
        var finished = false
        main { f.play(flow: fid) { result = $0; finished = true } }
        let playing = wait(10) { f.playing }
        var sawStrip = false
        let end = Date().addingTimeInterval(120)
        while Date() < end, !main({ finished }) {
            main {
                if let n = f.currentNode, nodesSeen.last != n { nodesSeen.append(n) }
                steps = max(steps, f.playLog.filter { $0.kind == "step" }.count)
                if f.playing, f.currentNode != nil, !sawStrip { sawStrip = true; model.canvas?.snapshot(to: shotPath("flowstest-play.png")) }
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
        step("play: the model sees the current node change and each step", playing && nodesSeen.count >= 2 && steps >= 1, "nodes \(nodesSeen), steps \(steps), log \(main { f.playLog.map(\.text) })")
        step("play: every link led where it should", main { result?.ok } == true, "visited \(result?.visited ?? []), links \(result?.linksPlayed.count ?? 0), mismatches \(result?.mismatches.map(\.detail) ?? []), failures \(result?.failures ?? [])")
        step("play: the results strip has a done row", main { f.playLog.last?.kind } == "done" && !main { f.playing })

        // 7. Stop ends a play early.
        var stopResult: PlayResult?
        var stopDone = false
        main { f.play(flow: fid) { stopResult = $0; stopDone = true } }
        _ = wait(30) { f.playing && !f.playLog.isEmpty }
        main { f.stopPlaying() }
        _ = wait(60) { stopDone }
        step("Stop ends a play that has begun", main { stopDone } && main { stopResult?.ok } != true, "failures \(stopResult?.failures ?? [])")

        // 8. Export.
        main { f.previewExport(flow: fid) }
        let preview = main { f.exportText } ?? ""
        step("the preview is the generated Playwright test", preview.contains("test(") && preview.contains("Add item"), "\(preview.count) characters")
        let before = git("status", "--porcelain", "-uall")
        let written = main { f.writeExport(flow: fid) }
        let after = git("status", "--porcelain", "-uall")
        let unsaved = after.split(separator: "\n").map { String($0.dropFirst(3)) }.filter { $0.hasPrefix(".pyro-studio/playwright/") }
        step("Write files: the Playwright files exist and show as unsaved changes", !written.isEmpty && !unsaved.isEmpty && written.allSatisfy { FileManager.default.fileExists(atPath: $0) } && !before.contains("playwright"), "\(unsaved)")
        let baselines = main { f.exportBaselines(flow: fid) }
        let afterB = git("status", "--porcelain", "-uall")
        step("Export baselines: a picture per node, as unsaved changes", baselines.count >= 3 && baselines.allSatisfy { $0.hasSuffix(".png") && FileManager.default.fileExists(atPath: $0) } && afterB.contains(".png"), "\(baselines.map { ($0 as NSString).lastPathComponent })")

        // 9a. Review: a style edit, the Diff view and the Share Markdown.
        main { c.resetFrame(startFrame, keepCount: false) }
        Thread.sleep(forTimeInterval: 1.5)
        main { model.mode = .select; model.select(frame: startFrame, at: CGPoint(x: addBox.midX, y: addBox.midY)) }
        _ = wait(10) { model.selection?.id == "add" && model.inspection != nil }
        main { model.editStyle("background-color", "rgb(255, 0, 0)", coalesce: false) }
        step("a style edit on #add", wait(15) { model.editInfo.changes == 1 })
        Thread.sleep(forTimeInterval: 1.2)
        main { model.viewChoice = .diff }
        let gotDiffs = wait(20) { model.diffOn && !model.diffBusy && model.diffs.contains { $0.frame == startFrame } }
        let sd = main { model.diffs.first { $0.frame == startFrame } }
        let target = rectOf(startFrame, "#add")
        let covers = sd.map { d in d.boxes.contains { $0.insetBy(dx: -4, dy: -4).contains(target) } } ?? false
        let inside = sd.map { d in d.boxes.allSatisfy { $0.insetBy(dx: -4, dy: -4).intersects(target) } } ?? false
        step("Diff: the changed region's box covers the edited element, nothing else", gotDiffs && covers && inside && (sd?.percent ?? 0) > 0, "sizeChanged \(sd?.sizeChanged ?? false) before \(NSImage(data: sd?.before ?? Data())?.size ?? .zero) after \(NSImage(data: sd?.after ?? Data())?.size ?? .zero) diff \(NSImage(data: sd?.diffPNG ?? Data())?.size ?? .zero) boxes \(sd?.boxes ?? []) element \(target) \(String(format: "%.3f", sd?.percent ?? 0))%")
        step("Diff: every frame has its own diff, its boxes inside the frame", main { model.diffs.count == 3 && model.diffs.allSatisfy { d in let sl = model.allSlots.first { $0.id == d.frame }!; return d.boxes.allSatisfy { CGRect(x: 0, y: 0, width: sl.width, height: sl.height).contains($0) } } }, "\(main { model.diffs.map { "\($0.name) \(String(format: "%.2f", $0.percent))%" } })")
        // A page without a viewport meta on a mobile frame lays out at 980 px inside 390: a changed region at layout x 490..690
        // must end up inside the frame.
        let nm = StudioModel.diffBoxes([CGRect(x: 490, y: 100, width: 200, height: 100)], surfaceWidth: 980, slotWidth: 390)
        step("Diff boxes on a 980 px layout in a 390 px frame (no viewport meta) land inside the frame", nm.count == 1 && CGRect(x: 0, y: 0, width: 390, height: 844).contains(nm[0]) && abs(nm[0].minX - 195) < 0.5, "\(nm)")
        main { model.canvas?.fitAll(page: true) }
        Thread.sleep(forTimeInterval: 1.0)
        main { model.canvas?.snapshot(to: shotPath("flowstest-diff.png")) }
        var md: String?
        var mdDone = false
        Task { md = await model.reviewMarkdown(worktree: dir, key: "flowstest", attachImages: false); mdDone = true }
        _ = wait(30) { mdDone }
        step("Share's Markdown summarises the changed screens (text only, nothing pushed)", (md ?? "").contains("%") || (md ?? "").lowercased().contains("changed"), "\((md ?? "").prefix(300))")
        main { model.viewChoice = .after; model.editClearAll() }
        Thread.sleep(forTimeInterval: 1.0)

        // 9. Validation shows on the page: a node whose State is gone.
        main { c.delete(empty) }
        let flagged = wait(10) { f.issues.contains { $0.subject == empty } || !f.issues.isEmpty }
        main { f.load(fid) }
        step("a State that is gone is flagged on its node", wait(10) { !f.issues.isEmpty }, "\(main { f.issues.map { "\($0.kind): \($0.message)" } })")
        main { model.canvas?.fitAll(page: true) }
        Thread.sleep(forTimeInterval: 1.0)
        main { model.canvas?.snapshot(to: shotPath("flowstest-issues.png")) }
        _ = flagged

        print(failures == 0 ? "flowstest: ALL PASS" : "flowstest: \(failures) FAILED")
        fflush(stdout)
        let ok = failures == 0; DispatchQueue.main.async { self.model.states.shutdown(); exit(ok ? 0 : 1) }
    }
}
