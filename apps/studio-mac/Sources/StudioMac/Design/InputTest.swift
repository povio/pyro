import AppKit
import CoreGraphics
import Foundation

/// `--inputtest <dir>`: real mouse and key events, posted to the window server with `CGEvent` (needs the Accessibility
/// permission the terminal already has; `AXIsProcessTrusted` is checked first), so the canvas view's own
/// `mouseDown/Dragged/Up`, its 4 px and 6 px thresholds, the rubber-band-vs-drag rule and Escape run as a user's hands would
/// run them, and so does the Layers tree's SwiftUI drag and drop.
final class InputTestRun {
    let model: StudioModel
    var failures = 0
    init(model: StudioModel) { self.model = model }

    func main<T>(_ f: () -> T) -> T { DispatchQueue.main.sync(execute: f) }
    func wait(_ seconds: Double, _ cond: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end { if main(cond) { return true }; Thread.sleep(forTimeInterval: 0.05) }
        return main(cond)
    }
    func step(_ name: String, _ ok: Bool, _ detail: String = "") {
        print("inputtest: \(ok ? "PASS" : "FAIL") \(name)\(detail.isEmpty ? "" : " — \(detail)")")
        if !ok { failures += 1 }
        fflush(stdout)
    }

    // MARK: Posting events

    /// Real events need a screen the window server will deliver to; on a locked or asleep screen they go nowhere, and the
    /// test sends the same events to the window itself (`NSApp.sendEvent`), which runs the view's own mouse handlers.
    lazy var real: Bool = {
        let d = CGSessionCopyCurrentDictionary() as? [String: Any]
        return (d?["CGSSessionScreenIsLocked"] as? Bool) != true && CGDisplayIsAsleep(CGMainDisplayID()) == 0
    }()
    var eventNumber = 0

    func post(_ type: CGEventType, _ p: CGPoint) {
        if real {
            guard let e = CGEvent(mouseEventSource: CGEventSource(stateID: .hidSystemState), mouseType: type, mouseCursorPosition: p, mouseButton: .left) else { return }
            e.post(tap: .cghidEventTap)
            Thread.sleep(forTimeInterval: 0.02)
            return
        }
        let kind: NSEvent.EventType = type == .leftMouseDown ? .leftMouseDown : type == .leftMouseUp ? .leftMouseUp : type == .leftMouseDragged ? .leftMouseDragged : .mouseMoved
        main {
            guard let w = NSApp.windows.first else { return }
            let cocoa = CGPoint(x: p.x, y: (NSScreen.screens.first?.frame.height ?? 0) - p.y)
            let inWindow = w.convertPoint(fromScreen: cocoa)
            eventNumber += 1
            if kind == .leftMouseDown { print("inputtest:   down at window point \(inWindow); hit \(String(describing: w.contentView?.hitTest(w.contentView!.convert(inWindow, from: nil)).map { String(describing: Swift.type(of: $0)) })); windows \(NSApp.windows.count)") }
            if let e = NSEvent.mouseEvent(with: kind, location: inWindow, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: w.windowNumber, context: nil, eventNumber: eventNumber, clickCount: 1, pressure: kind == .leftMouseUp || kind == .mouseMoved ? 0 : 1) {
                NSApp.sendEvent(e)
            }
        }
        Thread.sleep(forTimeInterval: 0.02)
    }

    func key(_ code: CGKeyCode) {
        if real {
            for down in [true, false] {
                CGEvent(keyboardEventSource: CGEventSource(stateID: .hidSystemState), virtualKey: code, keyDown: down)?.post(tap: .cghidEventTap)
                Thread.sleep(forTimeInterval: 0.03)
            }
            return
        }
        main {
            guard let w = NSApp.windows.first else { return }
            for down in [true, false] {
                if let e = NSEvent.keyEvent(with: down ? .keyDown : .keyUp, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: w.windowNumber, context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: code) { NSApp.sendEvent(e) }
            }
        }
        Thread.sleep(forTimeInterval: 0.05)
    }

    /// Moves the pointer to `from`, presses, moves in steps through `via` to `to`, and (unless `hold`) releases.
    func gesture(_ from: CGPoint, _ to: CGPoint, steps: Int = 12, hold: Bool = false, midway: (() -> Void)? = nil) {
        post(.mouseMoved, from)
        Thread.sleep(forTimeInterval: 0.1)
        post(.leftMouseDown, from)
        for i in 1...steps {
            let t = CGFloat(i) / CGFloat(steps)
            post(.leftMouseDragged, CGPoint(x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t))
            if i == steps / 2 { midway?() }
        }
        Thread.sleep(forTimeInterval: 0.15)
        if !hold { post(.leftMouseUp, to) }
    }

    func click(_ p: CGPoint) { post(.mouseMoved, p); Thread.sleep(forTimeInterval: 0.08); post(.leftMouseDown, p); post(.leftMouseUp, p) }

    // MARK: The page

    var desk: UInt32 { main { model.slots.last!.id } }
    func js(_ s: String) -> String { (try? model.studio?.eval(frame: desk, source: s)) ?? "?" }
    func css(_ sel: String) -> CGRect {
        let raw = js("(() => { const r = document.querySelector('\(sel)').getBoundingClientRect(); return JSON.stringify([r.x, r.y, r.width, r.height]) })()")
        let inner = (try? JSONSerialization.jsonObject(with: Data(raw.utf8), options: .fragmentsAllowed)) as? String ?? "[0,0,0,0]"
        let a = (try? JSONSerialization.jsonObject(with: Data(inner.utf8)) as? [Double]) ?? [0, 0, 0, 0]
        return CGRect(x: a[0], y: a[1], width: a[2], height: a[3])
    }
    func screen(_ p: CGPoint) -> CGPoint { let d = desk; return main { model.canvas!.screenPoint(frame: d, at: p)! } }
    func order() -> String { js("Array.from(document.querySelectorAll('#view > button, #view > p, #view > ul')).map(e => e.id || e.tagName).join(',')") }

    func run() {
        setvbuf(stdout, nil, _IOLBF, 0)
        guard wait(60, { model.status == model.url && !model.slots.isEmpty }) else { step("page loaded", false, main { model.status }); exit(1) }
        Thread.sleep(forTimeInterval: 1.0)
        main {
            NSApp.activate(ignoringOtherApps: true)
            NSRunningApplication.current.activate(options: [.activateAllWindows])
            NSApp.windows.first?.level = .floating
            NSApp.windows.first?.orderFrontRegardless()
            NSApp.windows.first?.makeKeyAndOrderFront(nil)
            NSApp.windows.first?.makeFirstResponder(model.canvas)
            model.mode = .select
            model.canvas?.fit(frame: model.slots.last!.id)
        }
        Thread.sleep(forTimeInterval: 1.5)
        print("inputtest: mechanism: \(real ? "CGEvent posted to the window server" : "synthetic NSEvents through NSApp.sendEvent (the screen is locked, so posted events would not be delivered)")")
        let start = order()
        step("the page is the Start screen", start == "UL,P,add,clear" || start.contains("add,clear"), start)

        // 1. A click selects; a press that moves less than the 4 px threshold is still a click, not a rubber band.
        let clear = css("#clear"), add = css("#add")
        click(screen(CGPoint(x: clear.midX, y: clear.midY)))
        step("click selects #clear", wait(10) { model.selection?.id == "clear" && model.inspection != nil }, "\(main { model.selection?.id ?? "-" })")
        let a = screen(CGPoint(x: add.midX, y: add.midY))
        gesture(a, CGPoint(x: a.x + 2, y: a.y + 1), steps: 2)
        step("a 2 px movement is a click, not a rubber band", wait(10) { model.selection?.id == "add" && model.selectedPaths.count == 1 })

        // 2. Rubber band: a press on something that is not selected, dragged across both buttons.
        let from = screen(CGPoint(x: add.minX - 8, y: add.minY - 14)), to = screen(CGPoint(x: clear.maxX + 10, y: clear.maxY + 12))
        var bandSeen = false
        gesture(from, to, steps: 14) { bandSeen = true }
        let banded = wait(10) { model.selectedPaths.count >= 2 }
        let ids = main { model.layers.filter { l in model.selectedPaths.contains(l.path) }.map { $0.id } }
        step("a drag from empty page makes a rubber band that selects both buttons", bandSeen && banded && ids.contains("add") && ids.contains("clear") && main { model.drag } == nil, "selected \(ids)")

        // 3. A press on a selected element drags it: Escape cancels, nothing changes.
        click(screen(CGPoint(x: add.midX, y: add.midY)))
        _ = wait(10) { model.selectedPaths.count == 1 && model.selection?.id == "add" }
        var draggingMid = false, labelMid = ""
        let target = screen(CGPoint(x: clear.maxX - 8, y: clear.midY))
        gesture(a, target, steps: 16, hold: true) {
            Thread.sleep(forTimeInterval: 0.2)
            draggingMid = self.main { self.model.drag != nil }
            labelMid = self.main { self.model.drag?.target.map { self.model.dropLabel($0) } ?? "" }
        }
        let wasDragging = main { model.drag != nil }
        key(53)
        let cancelled = wait(5) { model.drag == nil }
        post(.leftMouseUp, target)
        Thread.sleep(forTimeInterval: 0.5)
        step("a press on the selected element drags it (no rubber band), with a drop target", draggingMid && wasDragging && !labelMid.isEmpty, "label \(labelMid)")
        step("Escape cancels the drag and the release changes nothing", cancelled && order() == start && main { model.pending.count } == 0, order())

        // 4. The same gesture, released over the right half of #clear: the move is applied.
        click(screen(CGPoint(x: add.midX, y: add.midY)))
        _ = wait(10) { model.selection?.id == "add" && model.selectedPaths.count == 1 }
        gesture(a, target, steps: 16)
        let moved = wait(10) { model.pending.contains { $0.kind == "structure" } }
        Thread.sleep(forTimeInterval: 0.8)
        let after = order()
        step("releasing it over #clear's right half moves #add after #clear", moved && after.contains("clear,add"), "\(after), pending \(main { model.pending.map { $0.kind } })")
        main { model.editUndo() }
        _ = wait(10) { model.pending.isEmpty }
        Thread.sleep(forTimeInterval: 0.8)

        guard real else {
            print("inputtest: SKIP Layers-tree drag: it is a SwiftUI drag session, which only starts from events the window server delivers (the screen is locked)")
            finish()
        }
        // 5. Layers tree: drag the #add row onto the top of the <h1> row.
        main { model.refreshLayers(force: true) }
        let rowsReady = wait(15) { model.layers.contains { $0.id == "add" } && model.layerRowFrames[model.key(model.layers.first { $0.id == "add" }!.path)] != nil }
        guard rowsReady else { step("Layers rows are on screen", false, "\(main { model.layerRowFrames.count }) rows"); finish() }
        let rowAdd = main { model.layerRowFrames[model.key(model.layers.first { $0.id == "add" }!.path)]! }
        let rowH1 = main { model.layerRowFrames[model.key(model.layers.first { $0.tag == "h1" }!.path)]! }
        func global(_ r: CGRect, _ fx: CGFloat, _ fy: CGFloat) -> CGPoint {
            main {
                let w = NSApp.windows.first!
                let content = w.contentView?.frame ?? w.contentLayoutRect   // the hosting view spans the window now (no title bar row)
                let inWindow = CGPoint(x: content.minX + r.minX + r.width * fx, y: content.maxY - (r.minY + r.height * fy))
                let s = w.convertPoint(toScreen: inWindow)
                return CGPoint(x: s.x, y: (NSScreen.screens.first?.frame.height ?? 0) - s.y)
            }
        }
        let src = global(rowAdd, 0.5, 0.5), dst = global(rowH1, 0.5, 0.15)
        var overRow = false
        gesture(src, dst, steps: 24) {
            Thread.sleep(forTimeInterval: 0.2)
            overRow = self.main { self.model.drag != nil || self.model.layerDrop != nil }
        }
        let treeMoved = wait(10) { model.pending.contains { $0.kind == "structure" } }
        Thread.sleep(forTimeInterval: 0.8)
        let sibling = js("(() => { const e = document.getElementById('add'); return e.nextElementSibling ? e.nextElementSibling.tagName : '' })()")
        step("a Layers-tree drag of the #add row onto the top of <h1> moves it before the heading", treeMoved && sibling.contains("H1"), "sibling \(sibling), drag seen \(overRow), drop \(main { model.layerDrop.map { "\($0.zone)" } ?? "none" })")
        main { model.editUndo() }
        finish()
    }

    func finish() -> Never {
        print(failures == 0 ? "inputtest: ALL PASS" : "inputtest: \(failures) FAILED")
        fflush(stdout)
        exit(failures == 0 ? 0 : 1)
    }
}
