import AppKit
import IOSurface
import QuartzCore

/// `--edittest`: selects an element, edits it and the design tokens 30 times each through the
/// session, undoes everything, forces dark on one frame, and prints what it measured.
extension StudioModel {
    private func say(_ s: String) { print("edittest: \(s)") }
    private func fail(_ s: String) -> Never { print("edittest: FAIL \(s)"); exit(1) }

    /// A hash of a frame's latest pixels.
    private func pixelHash(_ frame: UInt32) -> UInt64 {
        guard let s = lastSurface[frame] else { return 0 }
        IOSurfaceLock(s, .readOnly, nil)
        defer { IOSurfaceUnlock(s, .readOnly, nil) }
        let base = IOSurfaceGetBaseAddress(s)
        let stride = IOSurfaceGetBytesPerRow(s)
        let w = IOSurfaceGetWidth(s) * 4, h = IOSurfaceGetHeight(s)
        var hash: UInt64 = 0xcbf29ce484222325
        for y in 0..<h {
            let row = base.advanced(by: y * stride).assumingMemoryBound(to: UInt8.self)
            var x = 0
            while x + 8 <= w {
                let v = UnsafeRawPointer(row.advanced(by: x)).loadUnaligned(as: UInt64.self)
                hash = (hash ^ v) &* 0x100000001b3
                x += 8
            }
        }
        return hash
    }

    private func hashes() -> [UInt32: UInt64] { Dictionary(uniqueKeysWithValues: slots.map { ($0.id, pixelHash($0.id)) }) }

    func runEditTest() {
        guard let studio, let desktop = slots.last else { return }
        setvbuf(stdout, nil, _IOLBF, 0)
        DispatchQueue.main.asyncAfter(deadline: .now() + 3.0) { [self] in
            commands.async { [self] in
                let layers = (try? studio.layers(frame: desktop.id)) ?? []
                guard let layer = layers.first(where: { $0.tag == "h1" }) ?? layers.first(where: { $0.tag == "button" }) else { fail("no heading or button in the page") }
                DispatchQueue.main.async { [self] in
                    self.layers = layers
                    choose(path: layer.path, frame: desktop.id, extend: false)
                    say("selected <\(layer.tag)> class=\"\(layer.classes.prefix(60))\" in all \(slots.count) frames")
                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [self] in phaseStyles(desktop: desktop.id) }
                }
            }
        }
    }

    /// Waits for every frame to show the edit (or 1.5 s), then calls `next`.
    private func edits(count: Int, label: String, apply: @escaping (Int) -> Void, done: @escaping ([Double], Int) -> Void) {
        var samples: [Double] = []
        var timeouts = 0
        func step(_ i: Int) {
            if i == count { done(samples, timeouts); return }
            editSamples = []
            let before = editSamples.count
            apply(i)
            var waited = 0
            func poll() {
                if editStart == nil, editSamples.count > before {
                    samples.append(editSamples.last!)
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.08) { step(i + 1) }
                } else if waited > 300 {
                    timeouts += 1
                    editStart = nil
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { step(i + 1) }
                } else {
                    waited += 1
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.005, execute: poll)
                }
            }
            poll()
        }
        step(0)
    }

    private func stats(_ v: [Double]) -> String {
        let s = v.sorted()
        guard !s.isEmpty else { return "no samples" }
        return String(format: "n=%d p50 %.1f ms  p95 %.1f ms  max %.1f ms", s.count, s[s.count / 2], s[min(s.count - 1, s.count * 95 / 100)], s[s.count - 1])
    }

    private func phaseStyles(desktop: UInt32) {
        let start = hashes()
        say("start pixels " + slots.map { "\($0.name.split(separator: " ")[0]) \(String(start[$0.id] ?? 0, radix: 16))" }.joined(separator: ", "))
        seq = [:]
        let colors: [String] = (0..<30).map { (i: Int) -> String in rgb(40 + i * 6, 200 - i * 5, 90 + (i * 11) % 120) }
        edits(count: 30, label: "style", apply: { [self] i in editStyle("background-color", colors[i], coalesce: false) }) { [self] samples, timeouts in
            say("30 style edits (background-color) -> pixels of all \(slots.count) frames: \(stats(samples)), \(timeouts) not shown in time")
            for s in slots { say("  \(s.name) updates during style edits: \(seq[s.id] ?? "")  (F full repaint, t dirty tile)") }
            let afterStyle = hashes()
            let changed = slots.filter { afterStyle[$0.id] != start[$0.id] }.count
            say("pixels differ from start in \(changed) of \(slots.count) frames after the style edits")
            canvas?.snapshot(to: shotPath("studio-mac-edit-design.png"))
            phaseTokens(start: start)
        }
    }

    private func phaseTokens(start: [UInt32: UInt64]) {
        guard let studio, let frame = layersFrame else { return }
        commands.async { [self] in
            let tokens = (try? studio.editTokens(frame: frame)) ?? []
            say("\(tokens.count) tokens read; groups " + Dictionary(grouping: tokens, by: \.group).map { "\($0.key) \($0.value.count)" }.sorted().joined(separator: ", "))
            if let t = tokens.first(where: { $0.group == "Colors" && $0.usage > 0 }) {
                say("sample token \(t.name) = \(t.value), resolved \(t.resolved ?? "?"), used by \(t.usage) rules, source \(t.file.map(shortPath) ?? "?"):\(t.line.map(String.init) ?? "?")")
            }
            // The colour token that most rules use: the edit that repaints the most.
            let surfaces = ["--color-panel", "--color-bg", "--color-canvas"]
            guard let token = surfaces.compactMap({ n in tokens.first { $0.name == n } }).first ?? tokens.filter({ $0.group == "Colors" }).max(by: { $0.usage < $1.usage }) else { fail("no colour token") }
            DispatchQueue.main.async { [self] in
                tokens.forEach { _ in }
                self.tokens = tokens
                say("editing token \(token.name) (used by \(token.usage) rules) 30 times")
                seq = [:]
                let values: [String] = (0..<30).map { (i: Int) -> String in rgb(200 - i * 4, 60 + i * 6, 120 + (i * 7) % 100) }
                edits(count: 30, label: "token", apply: { [self] i in editToken(token.name, values[i], coalesce: false) }) { [self] samples, timeouts in
                    say("30 token edits -> pixels of all \(slots.count) frames: \(stats(samples)), \(timeouts) not shown in time")
                    for s in slots { say("  \(s.name) updates during token edits: \(seq[s.id] ?? "")") }
                    phaseUndo(start: start)
                }
            }
        }
    }

    private func phaseUndo(start: [UInt32: UInt64]) {
        say("pending changes: \(editInfo.changes) (style + token keys), undo steps available")
        panelTab = .tokens
        refreshTokens()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [self] in canvas?.snapshot(to: shotPath("studio-mac-edit-tokens.png")); panelTab = .design }
        var n = 0
        func undo() {
            if editInfo.canUndo && n < 100 {
                n += 1
                editUndo()
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) { undo() }
            } else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [self] in
                    let now = hashes()
                    let same = slots.allSatisfy { now[$0.id] == start[$0.id] }
                    say("undid \(n) steps; changes left \(editInfo.changes); pixels equal the start in every frame: \(same)")
                    if !same { fail("pixels differ after undo") }
                    phaseSplit(start: start)
                }
            }
        }
        undo()
    }

    /// Redo, Split, and a second pass: the session still works after undo.
    private func phaseSplit(start: [UInt32: UInt64]) {
        for _ in 0..<70 { editRedo() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [self] in
            say("redo: \(editInfo.changes) changes back, canUndo \(editInfo.canUndo)")
            setViewMode(.split)
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [self] in
                canvas?.snapshot(to: shotPath("studio-mac-edit-split.png"))
                setViewMode(.before)
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [self] in
                    let now = hashes()
                    say("Before view: pixels equal the start in every frame: \(slots.allSatisfy { now[$0.id] == start[$0.id] })")
                    setViewMode(.after)
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [self] in
                        editClearAll()
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [self] in phaseText(start: start) }
                    }
                }
            }
        }
    }


    /// Double-click text editing: the overlay field sits on the element, Enter writes `SetText` (pixels change, the
    /// change list and the write-back plan carry it), undo restores the page.
    private func phaseText(start: [UInt32: UInt64]) {
        guard let studio, let desktop = slots.last, let layer = layers.first(where: { $0.children == 0 && $0.text.count > 3 && ["h1", "h2", "h3", "p", "button", "span", "a"].contains($0.tag) }) else { say("text edit: no text element, skipped"); phaseDark(start: start); return }
        commands.async { [self] in
            guard let r = studio.rects(frame: desktop.id, paths: [layer.path]).first.flatMap({ $0 }) else { fail("no rect for <\(layer.tag)>") }
            let centre = CGPoint(x: r.x + r.width / 2, y: r.y + r.height / 2)
            DispatchQueue.main.async { [self] in
                textTarget(frame: desktop.id, at: centre) { [self] t in
                    guard let t else { fail("double-click text target not found on <\(layer.tag)> \"\(layer.text)\"") }
                    canvas?.beginTextEdit(t)
                    guard let ff = canvas?.textFieldFrame, let fs = canvas?.textFieldFontSize else { fail("no text field over the element") }
                    say("text field over <\(t.tag)> at \(Int(ff.minX)),\(Int(ff.minY)) \(Int(ff.width))x\(Int(ff.height)), font \(String(format: "%.1f", fs)) pt for \(String(format: "%.1f", t.fontSize)) px")
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { [self] in
                        canvas?.snapshot(to: shotPath("studio-mac-edit-text.png"))
                        // Escape drops it: nothing changes.
                        canvas?.endTextEdit(commit: false)
                        if editInfo.changes != 0 { fail("Escape wrote a change") }
                        canvas?.beginTextEdit(t)
                        canvas?.finishTextEdit(with: "Edited in place")
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [self] in
                            let now = hashes()
                            let changed = slots.filter { now[$0.id] != start[$0.id] }.count
                            let kinds = pending.map(\.kind)
                            say("text edit: \(editInfo.changes) change(s) \(kinds), pixels differ in \(changed) of \(slots.count) frames")
                            if changed == 0 || !kinds.contains("text") { fail("the text edit did not show") }
                            let root = writeRoot ?? "../studio"
                            commands.async { [self] in
                                let plan = studio.writebackPlan(root: root, choices: [], tokenFiles: [])
                                let id = pending.first { $0.kind == "text" }?.id
                                let listed = plan.notes.contains { $0.change == id } || plan.refusals.contains { $0.change == id }
                                DispatchQueue.main.async { [self] in
                                    say("write-back plan lists the text change: \(listed) (\(plan.notes.count) notes, \(plan.refusals.count) refusals)")
                                    if !listed { fail("the write-back plan does not list the text change") }
                                    editUndo()
                                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [self] in
                                        let back = hashes()
                                        let same = slots.allSatisfy { back[$0.id] == start[$0.id] }
                                        say("text edit undone: pixels equal the start: \(same), changes \(editInfo.changes)")
                                        if !same { fail("undo of the text edit did not restore the page") }
                                        phaseDark(start: start)
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    private func rgb(_ r: Int, _ g: Int, _ b: Int) -> String { String(format: "#%02x%02x%02x", r, g, b) }

    private func phaseDark(start: [UInt32: UInt64]) {
        let now = hashes()
        say("cleared: \(editInfo.changes) changes; pixels equal the start: \(slots.allSatisfy { now[$0.id] == start[$0.id] })")
        guard let target = slots.first else { return }
        toggleDark(frame: target.id)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [self] in
            let dark = hashes()
            let changed = slots.filter { dark[$0.id] != start[$0.id] }.map(\.name)
            say("forced dark on \(target.name): frames whose pixels changed: \(changed.joined(separator: " | "))")
            let ok = changed.count == 1 && changed[0] == target.name
            panelTab = .design
            canvas?.snapshot(to: shotPath("studio-mac-edit-dark.png"))
            say(ok ? "PASS" : "FAIL only the forced frame should change")
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { exit(ok ? 0 : 1) }
        }
    }
}
