import AppKit
import Foundation

/// The UI-bound actions agents (and the spotlight) can call: what the app does when `ActionHost.perform` is asked.
extension AppModel {
    func host(_ name: String, _ json: String) async -> Result<String, ActionError> {
        let params = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] ?? [:]
        func out(_ o: Any) -> Result<String, ActionError> {
            let d = (try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys])) ?? Data("{}".utf8)
            return .success(String(data: d, encoding: .utf8) ?? "{}")
        }
        func bad(_ m: String) -> Result<String, ActionError> { .failure(.Failed(code: "Unavailable", message: m)) }
        switch name {
        case "set_mode":
            guard let m = params["mode"] as? String else { return .failure(.Invalid(message: "mode is required")) }
            if m == "projects" { goHome(); return out(["mode": m]) }
            guard let t = StudioTab.allCases.first(where: { $0.rawValue.lowercased() == m.lowercased() }) else { return .failure(.Invalid(message: "mode is one of overview, build, design, projects")) }
            tab = t
            return out(["mode": m])
        case "open_state":
            guard let want = params["state"] as? String else { return .failure(.Invalid(message: "state is required")) }
            guard let d = design, d.states.core != nil else { return bad("Design has no workspace open: open Design on a running workspace first.") }
            return await openState(d, want: want, frame: (params["frame"] as? NSNumber)?.uint32Value ?? (params["frame"] as? String).flatMap { UInt32($0) }, out: out, bad: bad)
        default: break
        }
        guard let d = design, d.studio != nil, !d.slots.isEmpty else { return bad("Design has no running canvas: start the workspace's dev server and open Design.") }
        let frame: UInt32 = (params["frame"] as? NSNumber)?.uint32Value ?? (params["frame"] as? String).flatMap { UInt32($0) } ?? d.selectionFrame ?? d.slots.last!.id
        switch name {
        case "select_element":
            var path: [UInt32]?
            if let sel = params["selector"] as? String {
                // A frame that is still loading has no elements yet (or the ones of the page before): look again
                // until every frame has loaded, then once more, instead of answering from half a page.
                var tries = 0
                while true {
                    let loading = d.status != d.url
                    let found: [LayerInfo]?? = await onStudio(d) { try? $0.layers(frame: frame) }
                    let layers: [LayerInfo] = (found ?? nil) ?? []
                    path = layers.first { selectorMatches(sel, $0) }?.path
                    if path != nil || (!loading && tries >= 1) || tries >= 100 { break }
                    tries += 1
                    try? await Task.sleep(nanoseconds: 100_000_000)
                }
                if path == nil { return bad("No element matches \(sel) in this frame.") }
            } else if let x = (params["x"] as? NSNumber)?.doubleValue, let y = (params["y"] as? NSNumber)?.doubleValue {
                let hit = await onStudio(d) { $0.hitTest(frame: frame, x: x, y: y) }
                path = hit??.path
                if path == nil { return bad("Nothing is at \(x), \(y).") }
            } else { return .failure(.Invalid(message: "give a selector, or x and y")) }
            d.choose(path: path!, frame: frame, extend: false)
            for _ in 0..<30 { if d.inspection != nil { break }; try? await Task.sleep(nanoseconds: 100_000_000) }
            return out(selectionJSON(d))
        case "get_selection":
            if d.selection != nil && d.inspection == nil { for _ in 0..<30 { if d.inspection != nil { break }; try? await Task.sleep(nanoseconds: 100_000_000) } }
            return out(selectionJSON(d))
        case "apply_edit_intents":
            guard let intents = params["intents"], JSONSerialization.isValidJSONObject(intents), let data = try? JSONSerialization.data(withJSONObject: intents), let text = String(data: data, encoding: .utf8) else { return .failure(.Invalid(message: "intents must be a JSON array of EditIntent")) }
            let r: Result<EditResult, Error>? = await onStudio(d) { s in Result { try s.editJson(intents: text, coalesce: false) } }
            guard let r else { return bad("The canvas is not ready.") }
            switch r {
            case .failure(let e): return .failure(.Failed(code: "EditFailed", message: "\(e)"))
            case .success(let e):
                d.refreshPending()
                return out(["applied": e.applied, "missing": e.missing, "changes": e.changes])
            }
        case "undo": d.editUndo(); return out(["ok": true])
        case "redo": d.editRedo(); return out(["ok": true])
        case "open_frame":
            guard let route = params["route"] as? String else { return .failure(.Invalid(message: "route is required")) }
            guard let base = current?.devServer.url else { return bad("The dev server is not running.") }
            let url = route.hasPrefix("http") ? route : base.trimmingCharacters(in: CharacterSet(charactersIn: "/")) + (route.hasPrefix("/") ? route : "/" + route)
            if let st = params["state"] as? String, let d = design { return await openState(d, want: st, frame: nil, out: out, bad: bad) }
            let target = d.slots.first { $0.name.lowercased().hasPrefix((params["viewport"] as? String ?? "desktop").lowercased()) } ?? d.slots.last!
            await onStudio(d) { $0.navigate(frame: target.id, url: url) }
            return out(["frame": target.id, "url": url])
        case "screenshot_frame":
            guard let shot = d.framePNG(frame) else { return bad("Frame \(frame) has no pixels yet (it may still be building or loading).") }
            return out(["path": shot.path, "width": shot.width, "height": shot.height, "frame": frame, "note": "The pixels of this frame only (device pixels)." + ((params["selection_only"] as? Bool) == true ? " selection_only is not supported yet: the whole frame is returned." : "")])
        default:
            return .failure(.Unknown(message: "The app does not serve \(name)."))
        }
    }

    /// Shows State `want` (a name or id) on the canvas: on a page, in a frame of its own; waits for its pixels.
    private func openState(_ d: StudioModel, want: String, frame: UInt32?, out: @escaping (Any) -> Result<String, ActionError>, bad: @escaping (String) -> Result<String, ActionError>) async -> Result<String, ActionError> {
        let c = d.states
        let key = want.lowercased()
        guard let info = c.states.first(where: { $0.id == key || $0.name.lowercased() == key }) else {
            return bad("No State named \(want). States: " + c.states.map(\.name).joined(separator: ", "))
        }
        if c.page == nil {
            if let p = c.pages.first(where: { $0.id == "assistant" }) { c.showPage(p.id) } else { c.addPage(name: "Assistant") }
        }
        // A named frame that shows another State: that row becomes this State.
        if let frame, let old = c.stateSlots.first(where: { $0.id == frame })?.state, old != info.id {
            c.editPage { p in if let i = p.rows.firstIndex(of: old) { p.rows[i] = info.id } }
        } else {
            c.addRow(info.id)
        }
        let size = c.page?.sizes.last?.name
        guard let slot = c.stateSlots.last(where: { $0.state == info.id && ($0.size == size || frame != nil) }) ?? c.stateSlots.last(where: { $0.state == info.id }) else { return bad("The page has no frame for \(info.name).") }
        for _ in 0..<200 {
            if c.firstPixels[slot.id] != nil { break }
            if let n = c.note(for: slot), n.hasPrefix("Failed") || n.hasPrefix("Could not") { return bad("\(info.name): \(n)") }
            try? await Task.sleep(nanoseconds: 100_000_000)
        }
        return out(["frame": slot.id, "state": info.id, "name": info.name, "page": c.page?.name ?? "", "pixels": c.firstPixels[slot.id] != nil])
    }

    private func onStudio<T>(_ d: StudioModel, _ f: @escaping (Studio) -> T) async -> T? {
        await withCheckedContinuation { c in
            guard let s = d.studio else { c.resume(returning: nil); return }
            d.commands.async { c.resume(returning: f(s)) }
        }
    }

    private func selectorMatches(_ sel: String, _ l: LayerInfo) -> Bool {
        var tag = "", id = "", classes: [String] = []
        var cur = "", kind: Character = "t"
        func flush() { if cur.isEmpty { return }; switch kind { case "#": id = cur; case ".": classes.append(cur); default: tag = cur.lowercased() }; cur = "" }
        for ch in sel { if ch == "#" || ch == "." { flush(); kind = ch } else { cur.append(ch) } }
        flush()
        let have = Set(l.classes.split(separator: " ").map(String.init))
        return (tag.isEmpty || l.tag == tag) && (id.isEmpty || l.id == id) && classes.allSatisfy(have.contains)
    }

    func selectionJSON(_ d: StudioModel) -> [String: Any] {
        guard let h = d.selection else { return ["selected": false] }
        var o: [String: Any] = ["selected": true, "tag": h.tag, "id": h.id, "classes": h.classes, "frame": d.selectionFrame ?? 0, "count": d.selectedPaths.count]
        if let i = d.inspection {
            o["components"] = i.components
            if let s = i.source { o["source"] = ["file": s.file, "line": s.line, "column": s.column] }
        }
        return o
    }
}
