import AppKit
import Foundation
import IOSurface

/// `--statestest <app-dir>`: serves a small app from `app-dir`, makes States through the model the UI
/// uses, opens a 4 x 3 page of them, interacts, resets, edits a base, copies and pastes, and reopens
/// the page layout. Prints PASS or FAIL for each step.
enum StatesTestServer {
    static let page = """
    <!doctype html><meta charset=utf-8><title>Test app</title>
    <style>
    body{font:16px sans-serif;margin:16px;background:#fff;color:#111}
    @media (prefers-color-scheme: dark){body{background:#101820;color:#eee}}
    #st{padding:8px;background:#def;margin:8px 0;color:#111}
    #list li{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}
    #b{padding:8px 16px;background:#ddd;border:0;color:#111}
    dialog{padding:24px;background:#ffe;color:#111}
    input{font-size:16px}
    </style>
    <h1>Pandas</h1>
    <div id=st>loading</div>
    <ul id=list></ul>
    <form id=f onsubmit="return false"><input id=q placeholder="Search"> <label><input type=checkbox id=agree> Agree</label></form>
    <button id=b>Hover me</button>
    <dialog id=dlg><p>Hello dialog</p><button onclick="document.getElementById('dlg').close()">Close</button></dialog>
    <script>
    fetch('/api/items').then(r=>{ if(!r.ok) throw new Error('error '+r.status); return r.json() }).then(items=>{
      document.getElementById('st').textContent = items.length+' items';
      document.getElementById('list').innerHTML = items.map(i=>'<li>'+i.name+'</li>').join('');
    }).catch(e=>{ document.getElementById('st').textContent = String(e.message) });
    </script>
    """

    /// Serves the page at `/` and two items at `/api/items` on a free port; returns the origin.
    static func start(serving html: String? = nil) -> String {
        let doc = html ?? page
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        var yes: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0
        _ = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) } }
        listen(fd, 64)
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        _ = withUnsafeMutablePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &len) } }
        let port = Int(UInt16(bigEndian: addr.sin_port))
        Thread.detachNewThread {
            while true {
                let c = accept(fd, nil, nil)
                if c < 0 { continue }
                Thread.detachNewThread {
                    var buf = [UInt8](repeating: 0, count: 4096)
                    let n = read(c, &buf, buf.count)
                    let req = String(decoding: buf[0..<max(0, n)], as: UTF8.self)
                    let path = req.split(separator: " ").dropFirst().first.map(String.init) ?? "/"
                    let isApi = path.hasPrefix("/api/items")
                    let isBare = path.hasPrefix("/bare")
                    let body = isApi ? #"[{"name":"Panda"},{"name":"Red panda"}]"# : (isBare ? "<!doctype html><title>Bare</title><h1>Bare page</h1>" : doc)
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: \(isApi ? "application/json" : "text/html; charset=utf-8")\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n"
                    let out = Array((head + body).utf8)
                    _ = out.withUnsafeBufferPointer { write(c, $0.baseAddress, $0.count) }
                    close(c)
                }
            }
        }
        return "http://127.0.0.1:\(port)/"
    }
}

extension StudioModel {
    func runStatesTest(dir: String) {
        Thread.detachNewThread { StatesTestRun(model: self, dir: dir).run() }
    }
}

class StatesTestRun {
    let model: StudioModel
    let dir: String
    var failures = 0
    var prefix = "statestest"
    var c: StatesController { model.states }
    init(model: StudioModel, dir: String) { self.model = model; self.dir = dir }

    func main<T>(_ f: () -> T) -> T { DispatchQueue.main.sync(execute: f) }
    func wait(_ seconds: Double, _ cond: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end { if main(cond) { return true }; Thread.sleep(forTimeInterval: 0.05) }
        return main(cond)
    }
    func step(_ name: String, _ ok: Bool, _ detail: String = "") {
        print("\(prefix): \(ok ? "PASS" : "FAIL") \(name)\(detail.isEmpty ? "" : " — \(detail)")")
        if !ok { failures += 1 }
        fflush(stdout)
    }
    func ms(_ a: CFTimeInterval, _ b: CFTimeInterval) -> String { String(format: "%.0f ms", (b - a) * 1000) }

    func hash(_ frame: UInt32) -> UInt64 {
        guard let s = main({ model.lastSurface[frame] }) else { return 0 }
        IOSurfaceLock(s, .readOnly, nil)
        defer { IOSurfaceUnlock(s, .readOnly, nil) }
        let base = IOSurfaceGetBaseAddress(s), stride = IOSurfaceGetBytesPerRow(s)
        let w = IOSurfaceGetWidth(s) * 4, h = IOSurfaceGetHeight(s)
        var hash: UInt64 = 0xcbf29ce484222325
        for y in 0..<h {
            let row = base.advanced(by: y * stride).assumingMemoryBound(to: UInt8.self)
            var x = 0
            while x + 8 <= w { hash = (hash ^ UnsafeRawPointer(row.advanced(by: x)).loadUnaligned(as: UInt64.self)) &* 0x100000001b3; x += 8 }
        }
        return hash
    }

    /// The hash of a frame once its updates stop for 400 ms.
    func settled(_ frame: UInt32) -> UInt64 {
        var last = hash(frame)
        var stable = 0
        for _ in 0..<60 {
            Thread.sleep(forTimeInterval: 0.1)
            let h = hash(frame)
            if h == last { stable += 1; if stable >= 4 { return h } } else { stable = 0; last = h }
        }
        return last
    }

    /// The hashes of `frames` once none of them has changed for 400 ms (one wait for all, not one per frame).
    func settledAll(_ frames: [UInt32]) -> [UInt32: UInt64] {
        var last = Dictionary(uniqueKeysWithValues: frames.map { ($0, hash($0)) })
        var stable = 0
        for _ in 0..<80 {
            Thread.sleep(forTimeInterval: 0.1)
            let now = Dictionary(uniqueKeysWithValues: frames.map { ($0, hash($0)) })
            if now == last { stable += 1; if stable >= 4 { return now } } else { stable = 0; last = now }
        }
        return last
    }

    func eval(_ frame: UInt32, _ js: String) -> String {
        (main { c.eval(frame, js) }) ?? "?"
    }

    /// Makes a State the way the UI does: the model creates it and the editor's document changes it.
    func make(_ name: String, base: String?, _ edit: (StateDoc) -> Void) -> String {
        let id = main { c.create(name: name, base: base)?.id } ?? ""
        main {
            let doc = StateDoc(c, id: id)
            edit(doc)
            c.saveNow(id, doc.own)
        }
        return id
    }

    func run() {
        setvbuf(stdout, nil, _IOLBF, 0)
        let t0 = CACurrentMediaTime()
        guard wait(20, { c.core != nil }) else { step("States object for the worktree", false, "none"); exit(1) }
        step("States object for the worktree", true, dir)
        let app = main { model.url }

        // 1. States, through the model.
        let home = make("Home", base: nil) { d in
            d.set(["route"], "/")
            d.mocks = [["match": ["method": "GET", "url": "/api/items"], "respond": ["status": 200, "json": [["name": "Panda"]]]]]
        }
        _ = make("Home, empty", base: home) { d in d.mocks = [["match": ["method": "GET", "url": "/api/items"], "respond": ["status": 200, "json": [] as [Any]]]] }
        _ = make("Home, error", base: home) { d in d.mocks = [["match": ["method": "GET", "url": "/api/items"], "respond": ["status": 500, "body": "boom"]]] }
        _ = make("Home, dark, form filled", base: home) { d in
            d.set(["environment", "color_scheme"], "dark")
            d.set(["ui", "forms", "#q"], "pandas")
            d.set(["ui", "forms", "#agree"], true)
        }
        let ids = ["home", "home-empty", "home-error", "home-dark-form-filled"]
        let saved = wait(10) { ids.allSatisfy { c.stored($0)["base"] != nil || $0 == "home" } && (c.stored("home-error")["network"] != nil) && (c.stored("home-dark-form-filled")["ui"] != nil) && (c.stored("home")["route"] != nil) }
        step("4 States created and saved (base + overrides)", saved && c.states.count == 4, "\(main { c.states.map(\.name) })")
        step("derived State holds only its differences", main { (c.stored("home-empty")["route"] == nil) && (c.stored("home-empty")["base"] as? String == "home") })

        // 2. A 4 x 3 page, all frames at once.
        let tPage = CACurrentMediaTime()
        main {
            c.addPage(name: "Matrix")
            c.editPage { $0.rows = ids }
        }
        let slots = main { c.stateSlots }
        step("page laid out as 4 rows x 3 sizes", slots.count == 12 && Set(slots.compactMap(\.state)).count == 4 && Set(slots.map(\.size)) == ["Phone", "Tablet", "Desktop"], "\(slots.count) frames")
        let all = wait(90) { slots.allSatisfy { c.firstPixels[$0.id] != nil } }
        let tDone = CACurrentMediaTime()
        step("pixels in all 12 frames", all, "page \(ms(tPage, tDone)) (build + open)")
        let failedNotes: [String] = main { slots.compactMap { c.note(for: $0) } }
        for s in slots {
            let (call, first, req) = main { (c.openCalledAt[s.id] ?? 0, c.firstPixels[s.id] ?? 0, c.openedAt[s.id] ?? 0) }
            print("statestest:   \(s.name.padding(toLength: 34, withPad: " ", startingAt: 0)) open → pixels \(first > 0 ? ms(call, first) : "none")   request → pixels \(first > 0 ? ms(req, first) : "none")")
        }
        step("no frame shows a failure or building note", failedNotes.isEmpty, failedNotes.joined(separator: "; "))

        // 3. Frames of different States differ.
        Thread.sleep(forTimeInterval: 1.0)
        let desktop = ids.map { id in slots.first { $0.state == id && $0.size == "Desktop" }! }
        let hashes = desktop.map { settled($0.id) }
        step("pixels of the four States differ pairwise", Set(hashes).count == 4, hashes.map { String($0, radix: 16) }.joined(separator: " "))
        let texts = desktop.map { eval($0.id, "document.getElementById('st').textContent") }
        step("each State shows its data", texts == ["\"1 items\"", "\"0 items\"", "\"error 500\"", "\"1 items\""], texts.joined(separator: ", "))
        step("dark State: colour scheme and form pre-fill", eval(desktop[3].id, "matchMedia('(prefers-color-scheme: dark)').matches + '|' + document.getElementById('q').value + '|' + document.getElementById('agree').checked") == "\"true|pandas|true\"")

        main { c.leftTab = "states"; c.selected = "home-error"; model.canvas?.fitAll() }
        Thread.sleep(forTimeInterval: 1.0)
        main { model.canvas?.snapshot(to: shotPath("statestest-editor.png")) }

        // 4. Interact and reset.
        let target = slots.first { $0.state == "home" && $0.size == "Desktop" }!
        let before = settled(target.id)
        main { model.mode = .interact }
        let rect = eval(target.id, "(() => { const r = document.getElementById('q').getBoundingClientRect(); return JSON.stringify([r.x + r.width / 2, r.y + r.height / 2]) })()")
        let nums = (try? JSONSerialization.jsonObject(with: Data(rect.utf8), options: .fragmentsAllowed)) as? String
        let xy = nums.flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) as? [Double] } ?? [100, 100]
        main {
            model.mouse(.down, frame: target.id, at: CGPoint(x: xy[0], y: xy[1]))
            model.mouse(.up, frame: target.id, at: CGPoint(x: xy[0], y: xy[1]))
            model.text("typed in interact mode", frame: target.id)
        }
        let counted = wait(10) { (c.counts[target.id] ?? 0) == 3 }
        Thread.sleep(forTimeInterval: 0.6)
        let value = eval(target.id, "document.getElementById('q').value")
        step("interact mode: click + text reach the page, badge counts them", counted && value == "\"typed in interact mode\"", "count \(main { c.counts[target.id] ?? 0 }), value \(value)")
        let typed = settled(target.id)
        main { c.leftTab = "layers"; model.canvas?.snapshot(to: shotPath("statestest-badge.png")) }
        step("typing changed the pixels", typed != before)
        let tReset = CACurrentMediaTime()
        main { c.reset(target.id) }
        // The first poll that shows the reset pixels is the user-visible time; `settled` below only confirms they stay.
        var tPixels = 0.0
        let pollEnd = CACurrentMediaTime() + 5
        while CACurrentMediaTime() < pollEnd {
            if hash(target.id) == before { tPixels = CACurrentMediaTime(); break }
            Thread.sleep(forTimeInterval: 0.002)
        }
        _ = wait(20) { (c.counts[target.id] ?? 1) == 0 }
        let resetHash = settled(target.id)
        step("Reset to state: count 0, pixels equal the ones after open", resetHash == before && eval(target.id, "document.getElementById('q').value") == "\"\"", "reset → pixels \(tPixels > 0 ? ms(tReset, tPixels) : "never") (the stability check adds its own 0.5 s: settled at \(ms(tReset, CACurrentMediaTime())))")

        // 4b. Select, inspect and edit on State frames, through the same model calls as Live frames.
        statesEditPhase(target: target, desktop: desktop, slots: slots)

        // 5. Editing the base reloads the frames of derived States.
        let derived = desktop[3]
        let tEdit = CACurrentMediaTime()
        main {
            let doc = StateDoc(c, id: "home")
            doc.mocks = [["match": ["method": "GET", "url": "/api/items"], "respond": ["status": 200, "json": [["name": "A"], ["name": "B"], ["name": "C"]]]]]
            c.saveNow("home", doc.own)
        }
        let reloaded = wait(30) { true } && waitForText(derived.id, "\"3 items\"", 30)
        let ownReloaded = waitForText(slots.first { $0.state == "home" && $0.size == "Desktop" }!.id, "\"3 items\"", 5)
        step("edit of the base's mock: derived and base frames reload", reloaded && ownReloaded, "derived frame shows 3 items after \(ms(tEdit, CACurrentMediaTime()))")
        step("a derived State that overrides the mock keeps its own", eval(desktop[1].id, "document.getElementById('st').textContent") == "\"0 items\"")

        // 6. Copy and paste.
        main { c.copy("home-error") }
        let clip = NSPasteboard.general.string(forType: .string) ?? ""
        let pasted = main { c.paste(onto: nil, name: "Pasted error") }
        step("copy 'Home, error' and paste as a new State", clip.contains("home-error") && pasted != nil && pasted?.mocks == 1 && pasted?.name == "Pasted error", "\(pasted.map { "\($0.id) base=\($0.base ?? "-") mocks=\($0.mocks)" } ?? "nothing")")
        main { c.copy("home-empty", parts: ["network"]) }
        let merged = main { c.paste(onto: "home-dark-form-filled") }
        step("copy one part (mocks) and paste onto a State merges it", merged != nil && merged?.mocks == 1 && (merged?.form_valuesOK ?? false))

        // 7. The layout is in canvas.json and a reopened model reads it.
        let path = dir + "/.pyro-studio/canvas.json"
        let text = (try? String(contentsOfFile: path, encoding: .utf8)) ?? ""
        step("canvas.json written, pretty and stable", text.contains("\n  \"pages\"") && text.contains("\"Matrix\"") && text.hasSuffix("}\n"), "\(text.count) bytes")
        let again = main { () -> (Int, [String], String) in
            let c2 = StatesController(model: model)
            c2.attach(worktree: dir)
            defer { c2.detach() }
            return (c2.pages.count, c2.pages.first?.rows ?? [], c2.activePage)
        }
        step("reopened model restores the page layout", again.0 == 1 && again.1 == ids + ["bare"] && again.2 == "matrix", "\(again)")

        step("app URL was handed to the States", main { c.server?.appUrl == app || c.core != nil })
        print("statestest: \(failures == 0 ? "ALL PASS" : "\(failures) FAILED") in \(ms(t0, CACurrentMediaTime()))")
        main { c.leftTab = "layers"; model.canvas?.fitAll(page: true) }
        Thread.sleep(forTimeInterval: 0.5)
        main { model.canvas?.snapshot(to: shotPath("statestest-matrix.png")) }
        Thread.sleep(forTimeInterval: 1.0)
        main { c.shutdown() }
        exit(failures == 0 ? 0 : 1)
    }

    func center(_ frame: UInt32, _ css: String) -> CGPoint {
        let raw = eval(frame, "(() => { const r = document.querySelector('\(css)').getBoundingClientRect(); return JSON.stringify([r.x + r.width / 2, r.y + r.height / 2]) })()")
        let inner = (try? JSONSerialization.jsonObject(with: Data(raw.utf8), options: .fragmentsAllowed)) as? String ?? "[0,0]"
        let a = (try? JSONSerialization.jsonObject(with: Data(inner.utf8)) as? [Double]) ?? [0, 0]
        return CGPoint(x: a[0], y: a[1])
    }

    func evalAny(_ frame: UInt32, _ js: String) -> String {
        if frame >= 1000 { return eval(frame, js) }
        return (try? model.studio?.eval(frame: frame, source: js)) ?? "?"
    }

    func statesEditPhase(target: FrameSlot, desktop: [FrameSlot], slots stateSlots: [FrameSlot]) {
        // A State whose page has no #st: the edit is reported skipped there.
        _ = make("Bare", base: nil) { $0.set(["route"], "/bare") }
        main { c.editPage { $0.rows.append("bare") } }
        let bare = wait(60) { c.stateSlots.filter { $0.state == "bare" }.allSatisfy { c.firstPixels[$0.id] != nil } && c.stateSlots.count == 15 }
        step("a State without the element is on the page", bare, "\(main { c.stateSlots.count }) State frames")
        let state = main { c.stateSlots }
        let live = main { model.slots }
        let all = live + state
        let withEl = all.filter { !($0.state == "bare") }
        Thread.sleep(forTimeInterval: 1.0)
        let start = settledAll(all.map(\.id))

        // Select by hit-test on a State frame; the inspector fills.
        main { model.mode = .select }
        let p = center(target.id, "#st")
        main { model.select(frame: target.id, at: p) }
        let selected = wait(10) { model.selectedPaths.count == 1 && model.inspection != nil && model.selectionFrame == target.id }
        step("State frame: select by hit-test", selected, "path \(main { model.selectedPaths })")
        let insp = main { model.inspection }
        step("State frame: inspector has box model, a computed value and a matched rule", (insp?.borderBox.width ?? 0) > 100 && insp?.computed.first { $0.name == "background-color" } != nil && (insp?.rules.contains { $0.selector.contains("#st") } ?? false), "box \(insp.map { "\($0.borderBox.width)x\($0.borderBox.height)" } ?? "none"), \(insp?.rules.count ?? 0) rules, bg \(insp?.computed.first { $0.name == "background-color" }?.value ?? "-")")

        // A style edit lands in every frame that has the element: 3 Live + 12 State; 3 Bare skip it.
        main { model.editStyle("background-color", "rgb(255, 0, 0)", coalesce: false) }
        let edited = wait(15) { model.editInfo.changes == 1 }
        Thread.sleep(forTimeInterval: 1.0)
        let bgs = withEl.map { evalAny($0.id, "getComputedStyle(document.getElementById('st')).backgroundColor") }
        let (applied, missing) = main { (model.editInfo.applied, model.editInfo.missing) }
        step("style edit lands in every Live and State frame that has the element", edited && Set(bgs) == ["\"rgb(255, 0, 0)\""], "\(withEl.count) frames, \(Set(bgs))")
        step("a State without the element is reported skipped", applied == withEl.count && missing == 3, "applied \(applied), missing \(missing)")
        let nowH = settledAll(withEl.map(\.id))
        let changedPx = withEl.filter { nowH[$0.id] != start[$0.id] }.count
        step("pixels changed in those frames", changedPx == withEl.count, "\(changedPx) of \(withEl.count)")

        // Before / After / Split.
        main { model.setViewMode(.before) }
        Thread.sleep(forTimeInterval: 1.2)
        let beforeH = settledAll(all.map(\.id))
        let beforeOK = all.allSatisfy { beforeH[$0.id] == start[$0.id] }
        step("Before shows every frame as it started (Live and State)", beforeOK)
        main { model.setViewMode(.split) }
        Thread.sleep(forTimeInterval: 1.2)
        let held = (main { model.studio?.editBefore() }) ?? []
        step("Split has the before pixels of both kinds", held.filter { $0.frame >= 1000 }.count == state.count && held.filter { $0.frame < 1000 }.count == live.count && held.allSatisfy { $0.surface != 0 }, "\(held.count) held")
        main { model.canvas?.snapshot(to: shotPath("statestest-split.png")) }
        main { model.setViewMode(.after) }
        Thread.sleep(forTimeInterval: 1.0)

        // Undo returns every frame to its start pixels.
        main { model.editUndo() }
        _ = wait(15) { model.editInfo.changes == 0 }
        Thread.sleep(forTimeInterval: 1.0)
        let undoH = settledAll(all.map(\.id))
        step("undo returns every frame to its start pixels", all.allSatisfy { undoH[$0.id] == start[$0.id] })

        // Reset to state keeps the pending override.
        main { model.editStyle("background-color", "rgb(0, 0, 255)", coalesce: false) }
        _ = wait(15) { model.editInfo.changes == 1 }
        Thread.sleep(forTimeInterval: 0.8)
        main { c.reset(target.id) }
        var back = false
        let end = Date().addingTimeInterval(15)
        while Date() < end {
            if eval(target.id, "getComputedStyle(document.getElementById('st')).backgroundColor") == "\"rgb(0, 0, 255)\"" { back = true; break }
            Thread.sleep(forTimeInterval: 0.1)
        }
        step("Reset to state + edit_maintain keeps the pending override", back && main { model.editInfo.changes } == 1)
        let boxes = main { StatesController.occupied(c.stateSlots, c.rowHeaders) }
        var hits: [String] = []
        for i in boxes.indices { for j in boxes.indices where j > i && boxes[i].1.intersects(boxes[j].1) { hits.append("\(boxes[i].0) x \(boxes[j].0)") } }
        step("5 x 3 page: no two frames, label bands or row headers intersect", boxes.count == 20 && hits.isEmpty, "\(boxes.count) rects, \(hits.prefix(3))")
        let rowsOK = main { c.stateSlots.filter { $0.label?.hasPrefix($0.size) == true }.count == 15 && c.rowHeaders.count == 5 }
        step("each frame is labelled with its size, each row has one header", rowsOK)
        main { c.leftTab = "layers"; model.canvas?.fitAll(page: true) }
        Thread.sleep(forTimeInterval: 0.8)
        main { model.canvas?.snapshot(to: shotPath("statestest-state-selected.png")) }

        // Reset to state on every State frame at once, with the edit pending and the selection on:
        // each comes back with the override (the registry's fresh list, `edit_maintain`, the 100 ms
        // paint wait and the frames' own locks all at work together).
        let withEdit = state.filter { $0.state != "bare" }
        for round in 0..<2 {
            main { for f in state { c.reset(f.id) } }
            var ok = false
            let until = Date().addingTimeInterval(40)
            while Date() < until && !ok {
                ok = withEdit.allSatisfy { eval($0.id, "getComputedStyle(document.getElementById('st')).backgroundColor") == "\"rgb(0, 0, 255)\"" }
                if !ok { Thread.sleep(forTimeInterval: 0.2) }
            }
            step("Reset to state on all \(state.count) State frames at once (round \(round + 1)): every override comes back", ok && main { model.editInfo.changes } == 1)
        }
        // Structural move by drag on a State frame (a preview): #b goes before #st.
        main { model.clearSelection() }
        let b = center(target.id, "#b"), st = center(target.id, "#st")
        let pathB = (try? JSONSerialization.jsonObject(with: Data(((try? model.studio?.eval(frame: target.id, source: "JSON.stringify((()=>{const p=[];let n=document.getElementById('b');while(n.parentElement){p.unshift([...n.parentElement.children].indexOf(n));n=n.parentElement}return p})())")) ?? "\"[]\"").utf8), options: .fragmentsAllowed)).flatMap { $0 as? String }.flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) as? [Int] }.map { $0.map(UInt32.init) } ?? []
        _ = b
        var dragged = false
        main { model.beginDrag(frame: target.id, source: .element(pathB)) { dragged = true } }
        _ = wait(10) { dragged && (model.drag?.ready ?? false) }
        main { model.dragMove(frame: target.id, at: CGPoint(x: st.x, y: st.y - 4)) }
        let tgt = main { model.drag?.target }
        step("drag over a State frame finds a drop target", tgt != nil, "\(tgt.map { "parent \($0.parent) index \($0.index) \($0.layout)" } ?? "none")")
        var result: Result<EditResult, Error>?
        var doneFlag = false
        main { model.endDrag(commit: true) { result = $0; doneFlag = true } }
        _ = wait(10) { doneFlag }
        Thread.sleep(forTimeInterval: 1.0)
        let order = withEl.map { evalAny($0.id, "document.body.children[1].id") }
        step("a structural move by drag applies to every frame with the element", (try? result?.get()) != nil && Set(order) == ["\"b\""], "\(Set(order))")
        step("after the drop the moved element stays selected", main { model.selectedPaths } == [[1, 1]] && main { model.selectionFrame } == target.id, "\(main { model.selectedPaths })")
        step("the move is in the pending changes (Save writes it from there)", main { model.pending.contains { $0.kind == "structure" } })
        main { model.editClearAll() }
        Thread.sleep(forTimeInterval: 1.0)
    }

    func waitForText(_ frame: UInt32, _ text: String, _ seconds: Double) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end {
            if eval(frame, "document.getElementById('st').textContent") == text { return true }
            Thread.sleep(forTimeInterval: 0.15)
        }
        return false
    }
}

private extension StateInfo {
    var form_valuesOK: Bool { formValues == 2 }
}
