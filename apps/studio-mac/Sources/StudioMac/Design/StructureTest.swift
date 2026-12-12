import AppKit
import Foundation
import IOSurface

/// `--structuretest <app-dir>`: the structure gestures through the model calls the UI makes, on a copy of the
/// structure fixture (`testdata/structure-app`, see `reset-structure-app.sh`) served by its own Vite dev server:
/// palette drag into a flex row, a drag in a grid, wrap, delete, duplicate, a component from the palette, extract,
/// the words of the changes list, undo of everything (pixels equal the start), redo, Save with HMR, and a drag of
/// an item that is rendered by `.map` (which cannot be saved).
extension StudioModel {
    func runStructureTest() {
        guard let studio, let desktop = slots.last else { return }
        setvbuf(stdout, nil, _IOLBF, 0)
        let all = slots.map(\.id)
        Thread.detachNewThread { [self] in
            StructureTestRun(model: self, studio: studio, desktop: desktop.id, frames: all).run()
        }
    }
}

private final class StructureTestRun {
    let model: StudioModel
    let studio: Studio
    let desk: UInt32
    let frames: [UInt32]
    var failures = 0

    init(model: StudioModel, studio: Studio, desktop: UInt32, frames: [UInt32]) {
        self.model = model; self.studio = studio; self.desk = desktop; self.frames = frames
    }

    func main<T>(_ f: () -> T) -> T { DispatchQueue.main.sync(execute: f) }

    func step(_ name: String, _ ok: Bool, _ detail: String = "") {
        if !ok { failures += 1 }
        print("structuretest: \(ok ? "PASS" : "FAIL") \(name)\(detail.isEmpty ? "" : " — \(detail)")")
    }

    func wait(_ seconds: Double, _ cond: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end { if cond() { return true }; Thread.sleep(forTimeInterval: 0.05) }
        return cond()
    }

    func layers() -> [LayerInfo] { (try? studio.layers(frame: desk)) ?? [] }

    func path(_ id: String) -> [UInt32] {
        guard let l = layers().first(where: { $0.id == id }) else { print("structuretest: FAIL no #\(id) in the page"); exit(1) }
        return l.path
    }

    func js(_ s: String) -> String { (try? studio.eval(frame: desk, source: s)) ?? "?" }

    func rect(_ id: String) -> RectInfo {
        guard let r = studio.rects(frame: desk, paths: [path(id)]).first ?? nil else { print("structuretest: FAIL no box for #\(id)"); exit(1) }
        return r
    }

    func hash(_ frame: UInt32) -> UInt64 {
        guard let s = main({ model.lastSurface[frame] }) else { return 0 }
        IOSurfaceLock(s, .readOnly, nil)
        defer { IOSurfaceUnlock(s, .readOnly, nil) }
        let base = IOSurfaceGetBaseAddress(s), stride = IOSurfaceGetBytesPerRow(s)
        let w = IOSurfaceGetWidth(s) * 4, h = IOSurfaceGetHeight(s)
        var hash: UInt64 = 0xcbf29ce484222325
        for y in 0..<h {
            let row = base.advanced(by: y * stride).assumingMemoryBound(to: UInt8.self)
            for x in 0..<w { hash = (hash ^ UInt64(row[x])) &* 0x100000001b3 }
        }
        return hash
    }

    func settled() -> [UInt64] {
        var last = frames.map(hash)
        var stable = 0
        for _ in 0..<80 {
            Thread.sleep(forTimeInterval: 0.1)
            let h = frames.map(hash)
            if h == last { stable += 1; if stable >= 5 { return h } } else { stable = 0; last = h }
        }
        return last
    }

    /// Runs `start` on the main thread and waits for the completion it is given.
    func edit(_ start: (@escaping (Result<EditResult, Error>?) -> Void) -> Void) -> Result<EditResult, Error>? {
        let sem = DispatchSemaphore(value: 0)
        var out: Result<EditResult, Error>?
        main { start { out = $0; sem.signal() } }
        if sem.wait(timeout: .now() + 30) == .timedOut { print("structuretest: an edit did not finish"); return nil }
        return out
    }

    func choose(_ ids: [String]) {
        main { model.clearSelection() }
        for (i, id) in ids.enumerated() {
            let p = path(id)
            main { model.choose(path: p, frame: desk, extend: i > 0) }
        }
        Thread.sleep(forTimeInterval: 0.4)
    }

    func tree() -> String { js("(function(){const w=e=>{if(e.hasAttribute('data-pyro-placeholder'))return ['*'];const t=[...e.childNodes].filter(n=>n.nodeType===3).map(n=>n.data).join('').replace(/\\s+/g,' ').trim();return [e.tagName.toLowerCase(),t,[...e.children].filter(c=>!['SCRIPT','STYLE','TEMPLATE'].includes(c.tagName)).map(w)]};return w(document.body)})()") }

    /// A placeholder in the expected tree matches any element.
    func same(_ e: Any, _ a: Any) -> Bool {
        guard let e = e as? [Any], let a = a as? [Any] else { return false }
        if (e.first as? String) == "*" { return true }
        guard e.count >= 3, a.count >= 3, (e[0] as? String) == (a[0] as? String), (e[1] as? String) == (a[1] as? String), let ec = e[2] as? [Any], let ac = a[2] as? [Any], ec.count == ac.count else { return false }
        return zip(ec, ac).allSatisfy { same($0, $1) }
    }

    func parse(_ s: String) -> Any { (try? JSONSerialization.jsonObject(with: Data(s.utf8))) ?? [] }

    func dragTarget(_ source: DragSource, to point: CGPoint) -> DropInfo? {
        let sem = DispatchSemaphore(value: 0)
        main { model.beginDrag(frame: desk, source: source) { sem.signal() } }
        _ = sem.wait(timeout: .now() + 20)
        main { model.dragMove(frame: desk, at: point) }
        return main { model.drag?.target }
    }

    func label(_ t: DropInfo?) -> String { guard let t else { return "" }; return main { model.dropLabel(t) } }

    func snap(_ path: String) { main { model.canvas?.snapshot(to: path) } }

    func run() {
        // The page has to be rendered by its dev server.
        guard wait(60, { layers().contains { $0.id == "b1" } }) else { print("structuretest: FAIL the fixture page did not render"); exit(1) }
        Thread.sleep(forTimeInterval: 1.0)
        main { model.refreshPalette() }
        _ = wait(10) { main { !model.palette.isEmpty } }
        let items = main { model.palette }
        step("palette lists HTML primitives and the project's components", items.contains { $0.kind == "primitive" && $0.id == "button" } && items.contains { $0.kind == "component" && $0.label == "Badge" },
             "\(items.filter { $0.kind == "primitive" }.count) primitives; components: \(items.filter { $0.kind == "component" }.map { "\($0.label) (\($0.group); \($0.props.map(\.name).joined(separator: ", ")))" }.joined(separator: "; "))")
        main { model.states.leftTab = "insert" }
        Thread.sleep(forTimeInterval: 0.6)
        snap(shotPath("structuretest-insert.png"))
        main { model.states.leftTab = "layers" }

        let h0 = settled()
        let t0 = tree()
        print("structuretest: start pixels \(h0.map { String($0, radix: 16) })")

        // 1. A <button> from the palette into the flex row, between the first and the second button.
        guard let button = items.first(where: { $0.kind == "primitive" && $0.id == "button" }) else { print("structuretest: FAIL no button primitive"); exit(1) }
        let row = path("row")
        let b1 = rect("b1"), b2 = rect("b2")
        var t = dragTarget(.palette(button), to: CGPoint(x: (b1.x + b1.width + b2.x) / 2, y: b1.y + b1.height / 2))
        step("palette drag over a flex row: target is the row, index 1, a line", t?.parent == row && t?.index == 1 && t?.indicatorKind == "line" && t?.layout == "flex-row",
             "parent \(t?.parent ?? []) index \(t?.index ?? 99) \(t?.indicatorKind ?? "-") \(t?.layout ?? "-"); label \"\(label(t))\"")
        Thread.sleep(forTimeInterval: 0.5)
        snap(shotPath("structuretest-drag-flex.png"))
        var r = edit { done in model.endDrag(commit: true, done: done) }
        _ = wait(10) { js("document.getElementById('row').children.length") == "4" }
        step("drop inserts the <button> at index 1", js("document.getElementById('row').children.length") == "4" && js("document.getElementById('row').children[1].tagName") == "\"BUTTON\"" && js("document.getElementById('row').children[1].id") == "\"\"",
             "children \(js("document.getElementById('row').children.length")); result \(String(describing: r.map { try? $0.get().changes }))")

        // 2. Reorder in the grid: <section #card-d> to before #card-b.
        let cards = path("cards"), cardD = path("card-d")
        choose(["card-d"])
        let pressPoint = CGPoint(x: rect("card-d").x + 20, y: rect("card-d").y + 20)
        step("a press on the selected element is a drag, elsewhere a rubber band", main { model.canvas?.draggablePath(frame: desk, at: pressPoint) } == cardD && main { model.canvas?.draggablePath(frame: desk, at: CGPoint(x: 5, y: 5)) } == nil)
        let cb = rect("card-b")
        t = dragTarget(.element(cardD), to: CGPoint(x: cb.x + 12, y: cb.y + 12))
        step("drag in a grid: target is the grid, a cell before #card-b", t?.parent == cards && t?.layout == "grid" && t?.index == 1,
             "parent \(t?.parent ?? []) index \(t?.index ?? 99) \(t?.indicatorKind ?? "-") \(t?.layout ?? "-"); label \"\(label(t))\"")
        Thread.sleep(forTimeInterval: 0.5)
        snap(shotPath("structuretest-drag-grid.png"))
        r = edit { done in model.endDrag(commit: true, done: done) }
        _ = wait(10) { js("document.getElementById('cards').children[1].id") == "\"card-d\"" }
        step("drop reorders the cards: a, d, b, c", js("[...document.getElementById('cards').children].map(e=>e.id).join(',')") == "\"card-a,card-d,card-b,card-c\"", js("[...document.getElementById('cards').children].map(e=>e.id).join(',')"))

        // 3. Wrap two elements.
        choose(["t1", "t2"])
        r = edit { done in model.wrapSelected(done: done) }
        _ = wait(10) { js("document.getElementById('tools').children.length") == "1" }
        step("wrap #t1 and #t2 in a div", js("document.getElementById('tools').children.length") == "1" && js("document.getElementById('tools').children[0].tagName") == "\"DIV\"" && js("document.getElementById('tools').children[0].children.length") == "2")

        // 4. Delete one.
        choose(["lead"])
        r = edit { done in model.deleteSelected(done: done) }
        _ = wait(10) { js("document.getElementById('lead')") == "null" }
        step("delete #lead", js("document.getElementById('lead')") == "null")

        // 5. Duplicate one.
        choose(["b3"])
        let before = js("document.querySelectorAll('#row > button').length")
        r = edit { done in model.duplicateSelected(done: done) }
        _ = wait(10) { js("document.querySelectorAll('#row > button').length") != before }
        step("duplicate #b3", js("document.querySelectorAll('#row > button').length") == "\(Int(before)! + 1)", "buttons \(before) -> \(js("document.querySelectorAll('#row > button').length"))")

        // 6. A project component from the palette, after the title.
        guard let badge = items.first(where: { $0.kind == "component" && $0.label == "Badge" }) else { print("structuretest: FAIL no Badge component"); exit(1) }
        choose(["title"])
        r = edit { done in model.insertAfterSelection(badge, done: done) }
        _ = wait(10) { js("document.querySelectorAll('[data-pyro-placeholder]').length") == "1" }
        step("insert <Badge> shows the dashed placeholder after the title", js("document.querySelectorAll('[data-pyro-placeholder]').length") == "1" && js("document.querySelector('[data-pyro-placeholder]').previousElementSibling.id") == "\"title\"")

        // 7. Extract two cards.
        choose(["card-b", "card-c"])
        r = edit { done in model.extractSelected(name: "CardPair", file: "src/components/CardPair.tsx", done: done) }
        _ = wait(10) { main { model.editInfo.changes } == 7 }
        let info = main { model.editInfo }
        step("extract #card-b and #card-c as <CardPair>: 7 changes in the session", info.changes == 7 && info.canUndo, "changes \(info.changes), placeholders \(js("document.querySelectorAll('[data-pyro-placeholder]').length"))")

        // The words of the list.
        _ = wait(5) { main { model.pending.count } == 7 }
        let words = main { model.pending.compactMap { model.describe($0) } }
        for w in words { print("structuretest:   change: \(w)") }
        let expect = ["Inserted <button> into <div#row> at 1", "Moved <section#card-d> to position 1", "Wrapped 2 elements in <div>", "Deleted <p#lead>", "Duplicated <button#b3>", "Inserted <Badge> into <main.min-h-screen> at 1", "Extracted 2 elements as <CardPair>"]
        let wordsOk = words.count == 7 && zip(words, expect).allSatisfy { $0.hasPrefix($1) || $0.contains($1) }
        step("the changes list says what happened in plain words", wordsOk, "\(words.count) rows")
        let comp = main { model.pending.first { model.isComponentInsert($0) } }
        step("the component insert row says it is a placeholder", comp != nil)
        main { model.changesOpen = true }
        Thread.sleep(forTimeInterval: 1.0)
        let shot = Process()
        shot.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        shot.arguments = ["-x", shotPath("structuretest-changes.png")]
        try? shot.run(); shot.waitUntilExit()
        main { model.changesOpen = false }
        let s7 = tree()
        let h7 = settled()

        // 8. Undo everything: pixels equal the start.
        var guardN = 0
        while main({ model.editInfo.changes }) > 0, guardN < 12 {
            guardN += 1
            let n = main { model.editInfo.changes }
            main { model.editUndo() }
            _ = wait(10) { main { model.editInfo.changes } != n }
        }
        let hu = settled()
        step("undo all: no changes, DOM and pixels equal the start", main { model.editInfo.changes } == 0 && tree() == t0 && hu == h0, "changes \(main { model.editInfo.changes }); dom equal \(tree() == t0); pixels equal \(hu == h0) \(hu.map { String($0, radix: 16) })")

        // Redo everything.
        guardN = 0
        while main({ model.editInfo.canRedo }), guardN < 12 {
            guardN += 1
            let n = main { model.editInfo.changes }
            main { model.editRedo() }
            _ = wait(10) { main { model.editInfo.changes } != n }
        }
        let hr = settled()
        step("redo all: 7 changes, DOM and pixels equal the edited page", main { model.editInfo.changes } == 7 && tree() == s7 && hr == h7, "changes \(main { model.editInfo.changes }); dom equal \(tree() == s7); pixels equal \(hr == h7)")

        // 9. Save: write back, HMR, the page matches the preview.
        let sem = DispatchSemaphore(value: 0)
        var written: WriteResultInfo?
        main { model.applyToCode(timeoutMs: 40000) { written = $0; sem.signal() } }
        _ = sem.wait(timeout: .now() + 60)
        if let w = written {
            print("structuretest: \(main { model.summary(w) }); formatter \(w.formatter ?? "none"); hmr \(w.hmr); error \(w.error ?? "none")")
            for e in w.plan.edits { print("structuretest: diff of \(main { model.shortPath(e.file) }):"); print(e.diff) }
            for v in w.verified { print("structuretest:   verified #\(v.change): \(v.ok ? "MATCH" : "DIFFERS")") }
            step("Save wrote the structure edits and HMR delivered the page", w.error == nil && w.hmr && !w.written.isEmpty && w.verified.allSatisfy(\.ok), "\(w.written.count) files, kept \(w.kept.count)")
        } else {
            step("Save wrote the structure edits and HMR delivered the page", false, "no result")
        }
        Thread.sleep(forTimeInterval: 1.5)
        _ = settled()
        let after = tree()
        step("the DOM after HMR matches the preview (placeholders match any element)", same(parse(s7), parse(after)))
        step("no Vite error overlay", js("document.querySelector('vite-error-overlay')") == "null" && js("document.querySelectorAll('[data-pyro-placeholder]').length") == "0")
        step("nothing is pending after Save", main { model.editInfo.changes } == 0, "changes \(main { model.editInfo.changes })")

        // 10. A drag of an item that .map renders: previews, but is not saved, with the reason.
        let li = layers().filter { $0.tag == "li" }
        if li.count >= 2 {
            let second = studio.rects(frame: desk, paths: [li[1].path]).first ?? nil
            if let second {
                choose([])
                main { model.choose(path: li[0].path, frame: desk, extend: false) }
                t = dragTarget(.element(li[0].path), to: CGPoint(x: second.x + 20, y: second.y + second.height * 0.75))
                print("structuretest: .map drag target parent \(t?.parent ?? []) index \(t?.index ?? 99) layout \(t?.layout ?? "-") previewOnly \(t?.previewOnly ?? "nil")")
                r = edit { done in model.endDrag(commit: true, done: done) }
                _ = wait(10) { main { model.editInfo.changes } == 1 }
                _ = wait(10) { main { model.structureNote } != nil }
                let note = main { model.structureNote }
                let plan = main { model.writePlan }
                let reason = plan?.refusals.first?.reason
                step("a .map item drag previews and shows why it is not saved", reason != nil && (note ?? "").hasPrefix("Not saved"), "reason: \(reason ?? "none"); toast: \(note ?? "none")")
                let row = main { model.pending.last.flatMap { model.describe($0) } }
                print("structuretest:   change: \(row ?? "?")")
                main { model.editUndo() }
                _ = wait(10) { main { model.editInfo.changes } == 0 }
            } else { step("a .map item drag previews and shows why it is not saved", false, "no box for the second item") }
        } else { step("a .map item drag previews and shows why it is not saved", false, "no list items") }

        // 11. The drop container's refusal shows during the drag, before the drop.
        if let panel = studio.rects(frame: desk, paths: [path("panel")]).first ?? nil {
            main { model.choose(path: path("b1"), frame: desk, extend: false) }
            // The inspector has found where the panel is written (as when it was selected before).
            _ = try? studio.inspect(frame: desk, path: path("panel"))
            let t0 = CACurrentMediaTime()
            t = dragTarget(.element(path("b1")), to: CGPoint(x: panel.x + 6, y: panel.y + panel.height / 2))
            let first = (CACurrentMediaTime() - t0) * 1000
            var worst = 0.0
            for k in 0..<200 {
                let a = CACurrentMediaTime()
                _ = model.structure.dragTarget(x: panel.x + 6 + Double(k % 20), y: panel.y + panel.height / 2 + Double(k % 7))
                worst = max(worst, (CACurrentMediaTime() - a) * 1000)
                main { model.dragMove(frame: desk, at: CGPoint(x: panel.x + 6 + CGFloat(k % 20), y: panel.y + panel.height / 2 + CGFloat(k % 7))) }
            }
            let shown = main { model.drag?.refusal }
            step("dragging into a {children} container shows why it cannot be saved, before the drop", (shown ?? "").contains("children") && worst < 4, "parent \(t?.parent ?? []); \(shown ?? "no refusal"); first move \(String(format: "%.1f", first)) ms incl. drag setup, worst later core drag_target call \(String(format: "%.2f", worst)) ms")
            main { model.canvas?.snapshot(to: shotPath("structuretest-refusal.png")) }
            Thread.sleep(forTimeInterval: 0.5)
            main { model.cancelDrag() }
        } else { step("dragging into a {children} container shows why it cannot be saved, before the drop", false, "no #panel") }

        // The drop indicator on a page without a viewport meta on a mobile frame: the core's target is in layout px (980 wide),
        // the frame shows it at 390/980.
        do {
            let k: CGFloat = 390 / 980
            let target = DropInfo(parent: [1], index: 1, before: nil, indicatorKind: "line", x: 490, y: 300, width: 200, height: 4, layout: "flex-column", previewOnly: nil)
            let r = StudioModel.dropRect(target, scroll: CGPoint(x: 0, y: 100), scale: k)
            step("drop indicator on a no-meta mobile frame is scaled into the frame", abs(r.minX - 195) < 0.5 && abs(r.minY - 200 * k) < 0.5 && abs(r.width - 200 * k) < 0.5 && r.maxX <= 390, "\(r)")
        }
        print("structuretest: \(failures == 0 ? "ALL PASS" : "\(failures) FAILED")")
        exit(failures == 0 ? 0 : 1)
    }
}
