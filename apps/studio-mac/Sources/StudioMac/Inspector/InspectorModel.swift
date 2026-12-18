import AppKit
import Foundation

/// The inspector's side of `StudioModel`: selection by click, rectangle or layer; the layers tree
/// and the inspected element's data refetched when the page changes; spacing guides.
extension StudioModel {
    /// The frame whose DOM the layers tree shows (the widest one).
    var layersFrame: UInt32? { slots.last?.id }

    func key(_ path: [UInt32]) -> String { path.map(String.init).joined(separator: ".") }

    // MARK: Selection

    /// Selects the element `path` names (in every frame); `extend` toggles it in the selection.
    func choose(path: [UInt32], frame: UInt32, extend: Bool, hit: HitInfo? = nil) {
        if extend {
            if let i = selectedPaths.firstIndex(of: path) { selectedPaths.remove(at: i) } else { selectedPaths.append(path) }
        } else {
            selectedPaths = [path]
        }
        selectionFrame = frame
        syncPrimary(hit: hit)
        refreshSelection()
        refreshInspection()
    }

    func clearSelection() {
        selectedPaths = []
        selection = nil
        inspection = nil
        selectionFrame = nil
        refreshSelection()
        canvas?.showGuides([], frame: nil)
    }

    /// `selection` is the last selected element (what the quick edits and the header show).
    private func syncPrimary(hit: HitInfo?) {
        guard let last = selectedPaths.last else { selection = nil; return }
        if let hit, hit.path == last { selection = hit; return }
        if let l = layers.first(where: { $0.path == last }) {
            selection = HitInfo(tag: l.tag, id: l.id, classes: l.classes, x: 0, y: 0, width: 0, height: 0, path: l.path, source: nil)
        } else {
            selection = HitInfo(tag: "", id: "", classes: "", x: 0, y: 0, width: 0, height: 0, path: last, source: nil)
        }
    }

    /// Drag selection: the deepest elements wholly inside `rect` (CSS px of `frame`).
    func select(rect: CGRect, frame: UInt32, extend: Bool) {
        guard let studio else { return }
        commands.async { [self] in
            let k = layoutScale(frame)
            let found = studio.nodesInRect(frame: frame, x: rect.minX / k, y: rect.minY / k, width: rect.width / k, height: rect.height / k)
            DispatchQueue.main.async { [self] in
                if extend { for p in found where !selectedPaths.contains(p) { selectedPaths.append(p) } } else { selectedPaths = found }
                selectionFrame = frame
                syncPrimary(hit: nil)
                refreshSelection()
                if selectedPaths.isEmpty { inspection = nil } else { refreshInspection() }
            }
        }
    }

    // MARK: Layers

    func layerRowTapped(_ layer: LayerInfo, extend: Bool) {
        choose(path: layer.path, frame: selectionFrame ?? layersFrame ?? 0, extend: extend)
    }

    /// Highlights a layer in every frame while the pointer is over its row.
    func hoverLayer(_ path: [UInt32]?) {
        layerHover = path
        guard let studio, let path else { canvas?.showHoverRects([:]); return }
        let ids = slots.map(\.id)
        commands.async { [self] in
            var rects: [UInt32: CGRect] = [:]
            for id in ids {
                if let r = studio.rects(frame: id, paths: [path]).first ?? nil { rects[id] = CGRect(x: r.x, y: r.y, width: r.width, height: r.height) }
            }
            DispatchQueue.main.async { [self] in if layerHover == path { canvas?.showHoverRects(rects.reduce(into: [:]) { $0[$1.key] = toFrame($1.value, $1.key) }) } }
        }
    }

    /// Refetches the tree when the frame's render stamp moved (a cheap number), at most one at a time.
    func refreshLayers(force: Bool = false) {
        guard let studio, let frame = layersFrame, !layersBusy else { return }
        layersBusy = true
        commands.async { [self] in
            let gen = studio.generation(frame: frame)
            var fetched: [LayerInfo]?
            if force || gen != layersGeneration { fetched = try? studio.layers(frame: frame) }
            DispatchQueue.main.async { [self] in
                layersBusy = false
                if let fetched {
                    layers = fetched
                    layersGeneration = gen
                }
            }
        }
    }


    /// Called for every new frame: the layers and the inspected element may have changed.
    func frameChanged(_ frame: UInt32) {
        guard frame == layersFrame else { return }
        // Coalesce: one refresh shortly after the last frame.
        frameTick += 1
        let tick = frameTick
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [self] in
            guard tick == frameTick else { return }
            refreshLayers()
            if !selectedPaths.isEmpty { refreshInspection() }
        }
    }

    // MARK: The inspected element

    func refreshInspection() {
        guard let studio, let path = selectedPaths.last, let frame = selectionFrame ?? layersFrame else { return }
        if inspectBusy { inspectAgain = true; return }
        inspectBusy = true
        commands.async { [self] in
            let t = CACurrentMediaTime()
            let result = Result { try studio.inspect(frame: frame, path: path) }
            let ms = (CACurrentMediaTime() - t) * 1000
            DispatchQueue.main.async { [self] in
                inspectBusy = false
                switch result {
                case .success(let i):
                    if selectedPaths.last == path { inspection = i; inspectError = nil; inspectMs = ms }
                case .failure(let e):
                    inspection = nil
                    inspectError = "\(e)"
                }
                if inspectAgain { inspectAgain = false; refreshInspection() }
            }
        }
    }

    // MARK: Spacing guides

    /// With Option held: the distances between the selection and the hovered element (or to the
    /// parent's content box when the pointer is over the selection itself).
    func updateGuides(frame: UInt32, hit: HitInfo?) {
        guard optionHeld, let studio, let hit, let sel = selectedPaths.last, frame == (selectionFrame ?? frame) else {
            canvas?.showGuides([], frame: nil)
            return
        }
        commands.async { [self] in
            guard let s = studio.rects(frame: frame, paths: [sel]).first ?? nil else { return }
            var other: RectInfo?
            var parent: RectInfo?
            if hit.path == sel || hit.path.isEmpty {
                parent = sel.isEmpty ? nil : studio.contentRect(frame: frame, path: Array(sel.dropLast()))
            } else {
                other = RectInfo(x: hit.x, y: hit.y, width: hit.width, height: hit.height)
            }
            let guides = spacingGuides(selected: s, other: other, parentContent: parent)
            DispatchQueue.main.async { [self] in canvas?.showGuides(guides, frame: frame) }
        }
    }

    func optionChanged(_ held: Bool) {
        optionHeld = held
        if !held { canvas?.showGuides([], frame: nil) }
    }

    /// A path shown as a file, short when it is inside the workspace.
    func shortPath(_ file: String) -> String {
        if let root = rootPath, file.hasPrefix(root + "/") { return String(file.dropFirst(root.count + 1)) }
        if let r = file.range(of: "/apps/") { return String(file[file.index(after: r.lowerBound)...]) }
        return (file as NSString).lastPathComponent
    }

    func openInEditor(file: String, line: UInt32?, column: UInt32 = 1) {
        let url = editorUrl(file: file, line: line ?? 1, column: column)
        if let u = URL(string: url) { NSWorkspace.shared.open(u) }
    }

    // MARK: --inspecttest

    func runInspectTest() {
        guard let studio, let desktop = slots.last else { return }
        setvbuf(stdout, nil, _IOLBF, 0)
        afterPageLoaded(studio: studio, frame: desktop.id) { [self] in
            commands.async { [self] in
                func fail(_ m: String) -> Never { print("inspecttest: FAIL \(m)"); exit(1) }
                let layers = (try? studio.layers(frame: desktop.id)) ?? []
                print("inspecttest: layers \(layers.count)")
                guard let layer = layers.first(where: { $0.tag == "button" && $0.depth >= 4 }) ?? layers.first(where: { $0.tag == "button" }) else { fail("no button in the page") }
                DispatchQueue.main.async { [self] in
                    self.layers = layers
                    choose(path: layer.path, frame: desktop.id, extend: false)
                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [self] in finishInspectTest(layer: layer, desktop: desktop.id) }
                }
            }
        }
    }

    private func finishInspectTest(layer: LayerInfo, desktop: UInt32) {
        guard let i = inspection, let studio else { print("inspecttest: FAIL no inspection (\(inspectError ?? "none"))"); exit(1) }
        let b = i.borderBox
        print(String(format: "inspecttest: element <%@> path %@ border box %.1f,%.1f %.1fx%.1f", i.tag, key(layer.path), b.x, b.y, b.width, b.height))
        print(String(format: "inspecttest: margin %.0f/%.0f/%.0f/%.0f border %.0f padding %.0f/%.0f/%.0f/%.0f content %.1fx%.1f", i.margin.top, i.margin.right, i.margin.bottom, i.margin.left, i.border.top, i.padding.top, i.padding.right, i.padding.bottom, i.padding.left, i.contentBox.width, i.contentBox.height))
        for name in ["display", "font-size", "background-color"] {
            print("inspecttest: computed \(name) = \(i.computed.first { $0.name == name }?.value ?? "(none)")")
        }
        let first = i.rules.first { $0.file != nil }
        print("inspecttest: matched rules \(i.rules.count); first with a file: \(first.map { "\($0.selector) \(shortPath($0.file ?? "")):\($0.line.map(String.init) ?? "?")" } ?? "none")")
        print("inspecttest: components \(i.components.joined(separator: " < "))")
        if let s = i.source { print("inspecttest: component source \(shortPath(s.file)):\(s.line):\(s.column)\(i.sourceInferred ? " (inferred)" : "")") } else { print("inspecttest: component source unknown") }
        print("inspecttest: editor link \(i.source.map { editorUrl(file: $0.file, line: $0.line, column: $0.column) } ?? "none")")
        print(String(format: "inspecttest: inspect took %.1f ms", inspectMs ?? -1))
        // Spacing guides and rubber band.
        let guides = spacingGuides(selected: i.borderBox, other: nil, parentContent: studio.contentRect(frame: desktop, path: Array(layer.path.dropLast())))
        print("inspecttest: guides to the parent's content box: \(guides.map { String(format: "%.1f", $0.px) }.joined(separator: ", "))")
        let t = CACurrentMediaTime()
        let band = studio.nodesInRect(frame: desktop, x: 0, y: 0, width: 640, height: 120)
        print(String(format: "inspecttest: rubber band 0,0 640x120 selects %d elements (%.1f ms)", band.count, (CACurrentMediaTime() - t) * 1000))
        var hoverUs: [Double] = []
        for k in 0..<20 {
            let t0 = CACurrentMediaTime()
            _ = studio.hitTest(frame: desktop, x: 100 + Double(k) * 13, y: 60)
            hoverUs.append((CACurrentMediaTime() - t0) * 1e6)
        }
        hoverUs.sort()
        print(String(format: "inspecttest: hover hit test p50 %.0f us, max %.0f us", hoverUs[10], hoverUs[19]))
        select(rect: CGRect(x: 0, y: 0, width: 640, height: 120), frame: desktop, extend: false)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [self] in
            print("inspecttest: selection after drag: \(selectedPaths.count) elements")
            optionChanged(true)
            canvas?.snapshot(to: shotPath("studio-mac-inspect.png"))
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [self] in
                commands.async { [self] in mobileNoMetaCheck(studio) }
            }
        }
    }

    /// A mobile frame on a page without a viewport meta: the page lays out at 980 px inside the 390 px frame, the core's
    /// boxes and hit tests are in layout px, and the app maps them through `layoutScale`.
    private func mobileNoMetaCheck(_ studio: Studio) {
        func fail(_ m: String) -> Never { print("inspecttest: FAIL mobile page without a viewport meta: \(m)"); exit(1) }
        let file = NSTemporaryDirectory() + "inspecttest-nometa-\(getpid()).html"
        try? "<!doctype html><body style=\"margin:0\"><div id=a style=\"position:absolute;left:490px;top:100px;width:200px;height:100px;background:red\"></div><div id=b style=\"position:absolute;left:10px;top:10px;width:100px;height:50px;background:blue\"></div></body>".write(toFile: file, atomically: true, encoding: .utf8)
        guard let f = try? studio.openDetached(url: "file://" + file, width: 390, height: 844, scale: 1, mobile: true) else { fail("could not open a frame") }
        DispatchQueue.main.sync { detachedFrames.insert(f) }
        var ready = false
        for _ in 0..<100 where !ready { ready = (try? studio.eval(frame: f, source: "!!document.getElementById('a')")) == "true"; if !ready { Thread.sleep(forTimeInterval: 0.1) } }
        guard ready else { fail("the page did not load") }
        let w = Double((try? studio.eval(frame: f, source: "window.innerWidth")) ?? "") ?? 0
        let k = w > 390 ? 390 / w : 1
        let hit = studio.hitTest(frame: f, x: 550, y: 120)
        let rect = studio.rects(frame: f, paths: [[1, 0]]).first ?? nil
        print(String(format: "inspecttest: no-meta mobile frame: innerWidth %.0f, scale %.3f, hit at layout 550,120 is #%@, #a box %@", w, k, hit?.id ?? "none", rect.map { String(format: "%.0f,%.0f %.0fx%.0f", $0.x, $0.y, $0.width, $0.height) } ?? "none"))
        guard w > 390 else { fail("the layout width is \(w), not wider than the frame: nothing to map") }
        guard hit?.id == "a" else { fail("the core's hit test is not in layout px (hit #\(hit?.id ?? "none"))") }
        guard let r = rect, abs(r.x - 490) < 1, abs(r.width - 200) < 1 else { fail("the core's boxes are not in layout px") }
        // The app's mapping: the box drawn in the frame is the layout box scaled; a click in the frame maps back.
        let drawn = CGRect(x: r.x * k, y: r.y * k, width: r.width * k, height: r.height * k)
        guard drawn.maxX <= 390.5, abs(drawn.minX - 490 * k) < 0.5 else { fail("the mapped box is outside the frame: \(drawn)") }
        let back = studio.hitTest(frame: f, x: Double(drawn.midX) / k, y: Double(drawn.midY) / k)
        guard back?.id == "a" else { fail("a click on the drawn box does not map back to #a (hit #\(back?.id ?? "none"))") }
        // Spacing guides between #b and #a are measured in layout px: the label keeps the layout distance (380), the ends are
        // drawn in frame px.
        if let b = studio.rects(frame: f, paths: [[1, 1]]).first ?? nil {
            let gs = spacingGuides(selected: b, other: r, parentContent: nil)
            guard let g = gs.first(where: { abs($0.y1 - $0.y2) < 0.5 }) else { fail("no horizontal guide between #b and #a: \(gs)") }
            let ends = StudioModel.guideEnds(g, scale: CGFloat(k))
            guard abs(g.px - 380) < 1, abs(max(ends.0.x, ends.1.x) - 490 * k) < 0.5, max(ends.0.x, ends.1.x) <= 390 else { fail("guide ends \(ends) label \(g.px)") }
            print(String(format: "inspecttest: no-meta spacing guide: label %.0f px, ends x %.1f..%.1f in the 390 px frame", g.px, min(ends.0.x, ends.1.x), max(ends.0.x, ends.1.x)))
        } else { fail("no box for #b") }
        studio.close(frame: f)
        print("inspecttest: PASS")
        exit(0)
    }
}
