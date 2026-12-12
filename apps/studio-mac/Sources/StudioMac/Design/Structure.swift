import AppKit
import SwiftUI

// Structure edits from the app's side: the Insert palette, drag and drop on the canvas and in the Layers tree,
// and the layer actions (delete, duplicate, wrap, unwrap, extract, move up and down). All of them become a
// `PathOp` that the core turns into an intent of the edit session (`Studio.edit_structure`), so undo, redo, the
// changes list and Save's write-back cover them like any other edit.

enum DragSource {
    case element([UInt32])
    case palette(PaletteItem)
}

/// A drag in progress: what is dragged, in which frame, and the drop target under the pointer.
struct DragState {
    var source: DragSource
    var frame: UInt32
    /// The frame's scroll offset when the geometry was read (page coordinates = frame point + scroll).
    var scroll = CGPoint.zero
    var ready = false
    var target: DropInfo?
    var parentRect: CGRect?
    var last: CGPoint?
    /// Why this place cannot be saved (the preview still works).
    var refusal: String?

    var isInsert: Bool { if case .palette = source { return true }; return false }
}

/// Where a Layers row drop goes: before, inside or after the row.
struct LayerDropZone: Equatable {
    enum Zone { case before, inside, after }
    var path: [UInt32]
    var zone: Zone
}

struct ExtractRequest: Identifiable {
    let id = UUID()
    var paths: [[UInt32]]
    var suggestedName: String
    var directory: String
}

private let voidTags: Set<String> = ["img", "input", "br", "hr", "meta", "link", "textarea", "select", "video", "audio", "canvas", "iframe", "svg"]

extension StudioModel {
    // MARK: Labels

    /// `<button#save>`, `<div.flex>`: a tag with its id, or its first class.
    func tagLabel(tag: String, id: String, classes: [String]) -> String {
        "<\(tag)\(!id.isEmpty ? "#\(id)" : (classes.first.map { ".\($0)" } ?? ""))>"
    }

    /// The text beside the drop indicator: "flex row · index 2", "grid · cell 3".
    func dropLabel(_ t: DropInfo) -> String {
        switch t.layout {
        case "flex-row": return "flex row · index \(t.index)"
        case "flex-row-reverse": return "flex row-reverse · index \(t.index)"
        case "flex-column": return "flex column · index \(t.index)"
        case "grid": return "grid · cell \(t.index + 1)"
        case "inline": return "inline · index \(t.index)"
        case "empty": return "empty container · inside"
        default: return "\(t.layout) · index \(t.index)"
        }
    }

    // MARK: Palette

    func refreshPalette() {
        guard let root = writeRoot ?? rootPath else { return }
        commands.async { [self] in
            let items = structure.palette(root: root)
            DispatchQueue.main.async { [self] in palette = items }
        }
    }

    func paletteItem(_ id: String) -> PaletteItem? { palette.first { $0.id == id } }

    // MARK: Drag and drop

    /// Reads the frame's geometry once and starts a drag session; moves before it is ready are remembered.
    func beginDrag(frame: UInt32, source: DragSource, completion: (() -> Void)? = nil) {
        guard let studio else { return }
        var dragged: [UInt32] = []
        if case .element(let p) = source { dragged = p }
        dragGeneration += 1
        let gen = dragGeneration
        drag = DragState(source: source, frame: frame)
        let root = writeRoot ?? rootPath
        let script = structure.dragGeometryScript()
        commands.async { [self] in
            let geo = try? studio.eval(frame: frame, source: script)
            let scroll = (try? studio.eval(frame: frame, source: "[window.scrollX||0,window.scrollY||0]")).flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) as? [Double] } ?? [0, 0]
            var ok = false
            if let geo {
                ok = (try? structure.dragBegin(geometryJson: geo, dragged: dragged, projectRoot: root)) != nil
                // Where the inspector found elements written helps the drop check name a container.
                if ok { structure.dragSetSources(sources: studio.knownSources()) }
            }
            DispatchQueue.main.async { [self] in
                guard gen == dragGeneration, var d = drag else { return }
                if ok {
                    d.ready = true
                    d.scroll = CGPoint(x: scroll.first ?? 0, y: scroll.last ?? 0)
                    drag = d
                    if let p = d.last { dragMove(frame: frame, at: p) }
                } else {
                    drag = nil
                    structureNote(ok ? "" : "Could not read the page's layout for the drag.")
                }
                completion?()
            }
        }
    }

    /// The pointer moved to `p` (CSS px inside `frame`); nil leaves the frame. Pure Rust on the snapshot: cheap.
    func dragMove(frame: UInt32?, at p: CGPoint?) {
        guard var d = drag else { return }
        guard let frame, frame == d.frame, let p else {
            d.target = nil; d.parentRect = nil; d.last = nil
            drag = d
            canvas?.showDrag(d)
            return
        }
        d.last = p
        if d.ready {
            let lp = toLayout(p, frame)
            let t = structure.dragTarget(x: lp.x + d.scroll.x, y: lp.y + d.scroll.y)
            let parentChanged = t?.parent != d.target?.parent
            d.target = t
            d.refusal = t?.previewOnly
            if t == nil || parentChanged { d.parentRect = nil }
            drag = d
            if let t, parentChanged, let studio {
                let parent = t.parent
                commands.async { [self] in
                    let r = studio.rects(frame: frame, paths: [parent]).first ?? nil
                    DispatchQueue.main.async { [self] in
                        guard var d2 = drag, d2.target?.parent == parent, let r else { return }
                        d2.parentRect = CGRect(x: r.x, y: r.y, width: r.width, height: r.height)
                        drag = d2
                        canvas?.showDrag(d2)
                    }
                }
            }
        } else {
            drag = d
        }
        canvas?.showDrag(d)
    }

    func cancelDrag() {
        dragGeneration += 1
        structure.dragEnd()
        drag = nil
        dragPayload = nil
        canvas?.showDrag(nil)
    }

    /// Drops: applies Move/Reorder (an element) or Insert (a palette entry) at the target. False when there was none.
    @discardableResult
    func endDrag(commit: Bool, done: ((Result<EditResult, Error>?) -> Void)? = nil) -> Bool {
        let d = drag
        cancelDrag()
        guard commit, let d, let t = d.target else { done?(nil); return false }
        let op: [String: Any]
        let landed: [UInt32]
        switch d.source {
        case .element(let path):
            if path.dropLast() == t.parent[...] && t.index == path.last { done?(nil); return false }
            op = ["op": "move", "path": path, "new_parent": t.parent, "index": t.index]
            landed = pathAfterMove(path, newParent: t.parent, index: t.index)
        case .palette(let item):
            guard let node = (try? JSONSerialization.jsonObject(with: Data(item.specJson.utf8))) else { done?(nil); return false }
            op = ["op": "insert", "parent": t.parent, "index": t.index, "node": node]
            landed = t.parent + [t.index]
        }
        applyStructure([op], frame: d.frame, select: landed, done: done)
        return true
    }

    /// Where a moved element is after the move: `newParent` is a path in the tree before the move,
    /// `index` the position once the element has left its place.
    func pathAfterMove(_ path: [UInt32], newParent: [UInt32], index: UInt32) -> [UInt32] {
        var parent = newParent
        let depth = path.count - 1
        if depth >= 0, parent.count > depth, Array(parent[0..<depth]) == Array(path[0..<depth]), parent[depth] > path[depth] { parent[depth] -= 1 }
        return parent + [index]
    }

    // MARK: Applying

    /// Runs structure operations one after the other in the edit session; the list refreshes when the last is in.
    func applyStructure(_ ops: [[String: Any]], frame: UInt32? = nil, select landed: [UInt32]? = nil, done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        guard let studio, !ops.isEmpty else { done?(nil); return }
        let f = frame ?? editFrame
        let texts = ops.compactMap { try? JSONSerialization.data(withJSONObject: $0) }.compactMap { String(data: $0, encoding: .utf8) }
        expectPixels()
        lastEdit = nil
        commands.async { [self] in
            var last: Result<EditResult, Error>?
            for t in texts {
                last = Result { try studio.editStructure(frame: f, opJson: t) }
                if case .failure = last! { break }
            }
            DispatchQueue.main.async { [self] in
                if let last {
                    finish(last)
                    switch last {
                    case .success: structureApplied(select: landed, frame: f)
                    case .failure(let e): structureNote("Could not do that: \(words(e))")
                    }
                }
                done?(last)
            }
        }
    }

    /// The paths in the tree changed: the selection and the layers are refetched, and Save's plan says what cannot be written.
    /// `select`: the new path of the element that was moved or inserted: it stays selected.
    func structureApplied(select landed: [UInt32]? = nil, frame: UInt32? = nil) {
        clearSelection()
        layersGeneration = nil
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [self] in refreshLayers(force: true) }
        if let landed, let frame {
            choose(path: landed, frame: frame, extend: false)
            // The tree is refetched by then: the header names the element.
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [self] in
                if selectedPaths == [landed] { choose(path: landed, frame: frame, extend: false) }
            }
        }
        guard let studio, let root = writeRoot else { return }
        let files = tokenFiles
        commands.async { [self] in
            let plan = studio.writebackPlan(root: root, choices: Array(writeChoices.values), tokenFiles: files)
            let p = studio.editPending()
            DispatchQueue.main.async { [self] in
                writePlan = plan
                pending = p
                if let c = p.last(where: { $0.kind == "structure" }), let r = plan.refusals.first(where: { $0.change == c.id }) {
                    structureNote("Not saved: \(r.reason) It stays as a live preview.")
                }
            }
        }
    }

    func structureNote(_ text: String, seconds: Double = 7) {
        if text.isEmpty { structureNote = nil; return }
        structureNote = text
        noteTick += 1
        let tick = noteTick
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { [self] in if tick == noteTick { structureNote = nil } }
    }

    // MARK: Layer actions

    private func before(_ a: [UInt32], _ b: [UInt32]) -> Bool {
        for (x, y) in zip(a, b) where x != y { return x < y }
        return a.count < b.count
    }

    /// The selection in document order, without elements inside another selected one.
    var selectedTopLevel: [[UInt32]] {
        let all = selectedPaths.sorted(by: before)
        return all.filter { p in !all.contains { $0 != p && p.starts(with: $0) } }
    }

    func siblings(of path: [UInt32]) -> Int {
        layers.filter { $0.path.count == path.count && $0.path.dropLast() == path.dropLast() }.count
    }

    func deleteSelected(done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        // Later siblings first: the earlier paths stay valid.
        applyStructure(selectedTopLevel.reversed().map { ["op": "delete", "path": $0] }, done: done)
    }

    func duplicateSelected(done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        applyStructure(selectedTopLevel.reversed().map { ["op": "duplicate", "path": $0] }, done: done)
    }

    func unwrapSelected(done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        applyStructure(selectedTopLevel.reversed().map { ["op": "unwrap", "path": $0] }, done: done)
    }

    func wrapSelected(tag: String = "div", done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        let paths = selectedTopLevel
        guard !paths.isEmpty else { return }
        applyStructure([["op": "wrap", "paths": paths, "wrapper": ["kind": "element", "tag": tag]]], done: done)
    }

    func moveSelected(by step: Int, done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        guard selectedTopLevel.count == 1, let path = selectedTopLevel.first, let i = path.last else { return }
        let n = siblings(of: path)
        let to = Int(i) + step
        guard to >= 0, to < n else { structureNote(step < 0 ? "Already the first in its parent." : "Already the last in its parent."); return }
        applyStructure([["op": "move", "path": path, "new_parent": Array(path.dropLast()), "index": to]], done: done)
    }

    func extractSelected(name: String, file: String?, done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        var op: [String: Any] = ["op": "extract_component", "paths": selectedTopLevel, "name": name]
        if let file, !file.isEmpty { op["file"] = file }
        applyStructure([op], done: done)
    }

    /// Opens the sheet that names the new component.
    func askExtract() {
        let paths = selectedTopLevel
        guard !paths.isEmpty else { return }
        let src = inspection?.source?.file
        var dir = "src/components"
        if let src, let root = writeRoot ?? rootPath, src.hasPrefix(root + "/") { dir = (String(src.dropFirst(root.count + 1)) as NSString).deletingLastPathComponent }
        let tag = selection?.tag ?? "Section"
        let base = tag.prefix(1).uppercased() + tag.dropFirst()
        extractRequest = ExtractRequest(paths: paths, suggestedName: base == "Div" ? "Block" : base, directory: dir.isEmpty ? "src" : dir)
    }

    /// Inserts a palette entry after the selection (inside the page's body when nothing is selected).
    func insertAfterSelection(_ item: PaletteItem, done: ((Result<EditResult, Error>?) -> Void)? = nil) {
        guard let node = try? JSONSerialization.jsonObject(with: Data(item.specJson.utf8)) else { return }
        var parent: [UInt32], index: UInt32
        if let sel = selectedTopLevel.last, let last = sel.last {
            parent = Array(sel.dropLast()); index = last + 1
        } else if let root = layers.first {
            parent = root.path; index = root.children
        } else { return }
        applyStructure([["op": "insert", "parent": parent, "index": index, "node": node]], select: parent + [index], done: done)
    }

    // MARK: Layers tree drops

    /// (container, index) for a drop on a row, in the tree as it is before the drop.
    func layerTarget(_ l: LayerInfo, zone: LayerDropZone.Zone) -> (parent: [UInt32], index: UInt32) {
        switch zone {
        case .before: return (Array(l.path.dropLast()), l.path.last ?? 0)
        case .after: return (Array(l.path.dropLast()), (l.path.last ?? 0) + 1)
        case .inside: return (l.path, l.children)
        }
    }

    func zoneFor(_ l: LayerInfo, y: CGFloat, height: CGFloat = 22) -> LayerDropZone.Zone {
        if voidTags.contains(l.tag) { return y < height / 2 ? .before : .after }
        if y < height * 0.28 { return .before }
        if y > height * 0.72 { return .after }
        return .inside
    }

    @discardableResult
    func dropOnLayer(_ l: LayerInfo, zone: LayerDropZone.Zone, done: ((Result<EditResult, Error>?) -> Void)? = nil) -> Bool {
        defer { layerDrop = nil; dragPayload = nil }
        guard let payload = dragPayload else { return false }
        var (parent, index) = layerTarget(l, zone: zone)
        switch payload {
        case .element(let path):
            if parent.starts(with: path) { structureNote("An element cannot go inside itself."); return false }
            // The index is the one after the element left.
            if path.dropLast() == parent[...], let i = path.last, i < index { index -= 1 }
            if path.dropLast() == parent[...], path.last == index { return false }
            applyStructure([["op": "move", "path": path, "new_parent": parent, "index": index]], frame: layersFrame, select: pathAfterMove(path, newParent: parent, index: index), done: done)
        case .palette(let item):
            guard let node = try? JSONSerialization.jsonObject(with: Data(item.specJson.utf8)) else { return false }
            applyStructure([["op": "insert", "parent": parent, "index": index, "node": node]], frame: layersFrame, select: parent + [index], done: done)
        }
        return true
    }

    // MARK: Words for the changes list

    func describe(_ c: ChangeInfo) -> String? {
        guard c.kind == "structure", let o = (try? JSONSerialization.jsonObject(with: Data(c.json.utf8))) as? [String: Any] else { return nil }
        func label(_ t: Any?) -> String {
            guard let t = t as? [String: Any] else { return "an element" }
            return tagLabel(tag: t["tag"] as? String ?? "?", id: t["id"] as? String ?? "", classes: t["classes"] as? [String] ?? [])
        }
        func node(_ n: Any?) -> String {
            guard let n = n as? [String: Any] else { return "an element" }
            if n["kind"] as? String == "component" { return "<\(n["name"] as? String ?? "?")>" }
            return "<\(n["tag"] as? String ?? "?")>"
        }
        func count(_ n: Int) -> String { n == 1 ? "1 element" : "\(n) elements" }
        let index = (o["index"] as? NSNumber)?.intValue ?? 0
        switch o["type"] as? String {
        case "insert": return "Inserted \(node(o["node"])) into \(label(o["parent"])) at \(index)"
        case "move": return "Moved \(label(o["target"])) into \(label(o["new_parent"])) at \(index)"
        case "reorder": return "Moved \(label(o["target"])) to position \(index)"
        case "wrap": return "Wrapped \(count((o["targets"] as? [Any])?.count ?? 0)) in \(node(o["wrapper"]))"
        case "unwrap": return "Unwrapped \(label(o["target"]))"
        case "delete": return "Deleted \(label(o["target"]))"
        case "duplicate": return "Duplicated \(label(o["target"]))"
        case "extract_component": return "Extracted \(count((o["targets"] as? [Any])?.count ?? 0)) as <\(o["name"] as? String ?? "Component")>\((o["file"] as? String).map { " in \($0)" } ?? "")"
        default: return c.property
        }
    }

    /// A component insert shows a placeholder on the page until Save writes it and HMR delivers the real component.
    func isComponentInsert(_ c: ChangeInfo) -> Bool {
        guard c.kind == "structure", let o = (try? JSONSerialization.jsonObject(with: Data(c.json.utf8))) as? [String: Any], o["type"] as? String == "insert" else { return false }
        return (o["node"] as? [String: Any])?["kind"] as? String == "component"
    }
}

// MARK: Views

/// The Insert tab: search, HTML primitives and the project's components by folder with their props.
struct InsertPanel: View {
    @ObservedObject var model: StudioModel
    @State private var query = ""

    private var items: [PaletteItem] {
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        return q.isEmpty ? model.palette : model.palette.filter { $0.label.lowercased().contains(q) || $0.group.lowercased().contains(q) || ($0.file ?? "").lowercased().contains(q) }
    }

    private var groups: [(String, [PaletteItem])] {
        var order: [String] = []
        var by: [String: [PaletteItem]] = [:]
        for i in items where i.kind == "component" { if by[i.group] == nil { order.append(i.group) }; by[i.group, default: []].append(i) }
        var out = order.sorted().map { ($0, by[$0] ?? []) }
        let prims = items.filter { $0.kind == "primitive" }
        if !prims.isEmpty { out.append(("HTML", prims)) }
        return out
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").font(.system(size: 11)).foregroundStyle(T.faint)
                TextField("Search elements and components", text: $query).textFieldStyle(.plain).font(T.xs)
            }
            .padding(.horizontal, 10).frame(height: 30)
            .background(RoundedRectangle(cornerRadius: 6).fill(T.field))
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            .padding(10)
            Divider().overlay(T.line)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0, pinnedViews: []) {
                    ForEach(groups, id: \.0) { name, list in
                        Text(name).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint).textCase(.uppercase)
                            .padding(.horizontal, 12).padding(.top, 12).padding(.bottom, 4)
                        ForEach(list, id: \.id) { item in row(item) }
                    }
                    if groups.isEmpty { Text("Nothing matches").font(T.xs).foregroundStyle(T.faint).padding(14) }
                }
                .padding(.bottom, 12)
            }
            Divider().overlay(T.line)
            Text("Drag onto the canvas or the Layers tree, or double-click to insert after the selection.")
                .font(.system(size: 10.5)).foregroundStyle(T.faint).padding(10).frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(T.panel)
        .onAppear { model.refreshPalette() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in model.refreshPalette() }
    }

    private func summary(_ item: PaletteItem) -> String {
        if item.kind == "primitive" { return "" }
        let props = item.props.map { $0.required ? $0.name : "\($0.name)?" }
        return props.isEmpty ? (item.acceptsChildren ? "children" : "no props") : props.prefix(4).joined(separator: ", ") + (props.count > 4 ? ", …" : "") + (item.acceptsChildren ? " + children" : "")
    }

    private func row(_ item: PaletteItem) -> some View {
        HStack(spacing: 8) {
            Image(systemName: item.kind == "component" ? "puzzlepiece.extension" : "chevron.left.forwardslash.chevron.right").font(.system(size: 11)).foregroundStyle(item.kind == "component" ? T.violetInk : T.blueInk).frame(width: 16)
            VStack(alignment: .leading, spacing: 1) {
                Text(item.label).font(.system(size: 12, weight: .medium, design: .monospaced)).foregroundStyle(T.ink).lineLimit(1)
                let s = summary(item)
                if !s.isEmpty { Text(s).font(.system(size: 10.5)).foregroundStyle(T.faint).lineLimit(1) }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12).padding(.vertical, 5)
        .contentShape(Rectangle())
        .onTapGesture(count: 2) { model.insertAfterSelection(item) }
        .onDrag {
            model.dragPayload = .palette(item)
            return NSItemProvider(object: "pyro-palette:\(item.id)" as NSString)
        }
        .help(item.file ?? "HTML element")
    }
}

/// What the last structure edit could not do, or could not save.
struct StructureToast: View {
    @ObservedObject var model: StudioModel
    var body: some View {
        if let n = model.structureNote {
            Text(n).font(.system(size: 12)).foregroundStyle(T.ink)
                .padding(.horizontal, 12).padding(.vertical, 8)
                .background(RoundedRectangle(cornerRadius: 8).fill(T.warnSoft))
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(T.warnLine))
                .frame(maxWidth: 520).padding(14).transition(.opacity)
        }
    }
}

/// Name and place of the component Extract makes.
struct ExtractSheet: View {
    @ObservedObject var model: StudioModel
    let request: ExtractRequest
    @State private var name = ""
    @State private var sameFile = false
    @State private var path = ""
    @Environment(\.dismiss) private var dismiss

    private var valid: Bool { name.first?.isUppercase == true && name.allSatisfy { $0.isLetter || $0.isNumber } }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Extract component").font(.system(size: 14, weight: .semibold))
            Text("\(request.paths.count == 1 ? "The selected element becomes" : "The \(request.paths.count) selected elements become") a component, and its place on the page shows it.").font(T.sm).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
            VStack(alignment: .leading, spacing: 4) {
                Text("Name").font(T.xxs).foregroundStyle(T.muted)
                TextField("PricingCard", text: $name).textFieldStyle(.roundedBorder).onChange(of: name) { n in if !sameFile { path = "\(request.directory)/\(n).tsx" } }
                if !name.isEmpty && !valid { Text("Start with a capital letter; letters and digits only.").font(T.xxs).foregroundStyle(T.warnInk) }
            }
            Picker("", selection: $sameFile) {
                Text("New file").tag(false)
                Text("Same file as the element").tag(true)
            }.pickerStyle(.segmented).labelsHidden()
            if !sameFile {
                VStack(alignment: .leading, spacing: 4) {
                    Text("File").font(T.xxs).foregroundStyle(T.muted)
                    TextField("src/components/Name.tsx", text: $path).textFieldStyle(.roundedBorder).font(T.mono)
                }
            }
            HStack {
                Spacer()
                Button("Cancel") { model.extractRequest = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
                Button("Extract") {
                    model.extractRequest = nil
                    model.extractSelected(name: name, file: sameFile ? nil : path)
                }.buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction).disabled(!valid || (!sameFile && path.isEmpty))
            }
        }
        .padding(18).frame(width: 440).background(T.panel).environment(\.colorScheme, .dark)
        .onAppear { name = request.suggestedName; path = "\(request.directory)/\(request.suggestedName).tsx" }
    }
}

/// The row's drop: before, inside or after, from where the pointer is.
struct LayerRowDrop: DropDelegate {
    let model: StudioModel
    let layer: LayerInfo
    func validateDrop(info: DropInfo2) -> Bool { model.dragPayload != nil }
    func dropUpdated(info: DropInfo2) -> DropProposal? {
        model.layerDrop = LayerDropZone(path: layer.path, zone: model.zoneFor(layer, y: info.location.y))
        return DropProposal(operation: .move)
    }
    func dropExited(info: DropInfo2) { if model.layerDrop?.path == layer.path { model.layerDrop = nil } }
    func performDrop(info: DropInfo2) -> Bool { model.dropOnLayer(layer, zone: model.zoneFor(layer, y: info.location.y)) }
}

typealias DropInfo2 = SwiftUI.DropInfo

/// ⌘D, ⌥⌘G, ⇧⌘G, ⌘[ and ⌘] act on the selection of the open canvas.
struct StructureCommands: Commands {
    var body: some Commands {
        CommandMenu("Structure") {
            Button("Duplicate") { StudioModel.active?.duplicateSelected() }.keyboardShortcut("d", modifiers: .command)
            Button("Wrap in div") { StudioModel.active?.wrapSelected() }.keyboardShortcut("g", modifiers: [.command, .option])
            Button("Unwrap") { StudioModel.active?.unwrapSelected() }.keyboardShortcut("g", modifiers: [.command, .shift])
            Button("Extract component…") { StudioModel.active?.askExtract() }
            Divider()
            Button("Move up") { StudioModel.active?.moveSelected(by: -1) }.keyboardShortcut("[", modifiers: .command)
            Button("Move down") { StudioModel.active?.moveSelected(by: 1) }.keyboardShortcut("]", modifiers: .command)
            Button("Delete") { StudioModel.active?.deleteSelected() }.keyboardShortcut(.delete, modifiers: .command)
        }
    }
}
