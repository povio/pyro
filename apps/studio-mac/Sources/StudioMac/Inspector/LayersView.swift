import SwiftUI

/// The page's element tree: expand and collapse, hover to highlight in the canvas, click to select
/// (shift to add), and the selection scrolls into view.
struct LayersView: View {
    @ObservedObject var model: StudioModel
    @State private var expanded: Set<String> = []
    @State private var collapsed: Set<String> = []

    private func isExpanded(_ l: LayerInfo) -> Bool {
        let k = model.key(l.path)
        return expanded.contains(k) || (l.depth < 3 && !collapsed.contains(k))
    }

    /// The rows that are shown: those with no collapsed ancestor.
    private var rows: [LayerInfo] {
        var out: [LayerInfo] = []
        var hideBelow: UInt32?
        for l in model.layers {
            if let h = hideBelow {
                if l.depth > h { continue }
                hideBelow = nil
            }
            out.append(l)
            if l.children > 0 && !isExpanded(l) { hideBelow = l.depth }
        }
        return out
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Layers").font(.system(size: 12, weight: .semibold)).foregroundStyle(T.ink)
                Spacer()
                Text("\(model.layers.count)").font(T.xxs).foregroundStyle(T.faint)
            }
            .padding(.horizontal, 12).frame(height: 34)
            Divider().overlay(T.line)
            if model.layers.isEmpty {
                Text("The page has no elements yet").font(T.xs).foregroundStyle(T.faint).padding(14).frame(maxWidth: .infinity, alignment: .leading)
                Spacer()
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(spacing: 0) {
                            ForEach(rows, id: \.path) { l in
                                row(l).id(model.key(l.path))
                            }
                        }
                        .padding(.vertical, 4)
                    }
                    .onChange(of: model.selectedPaths.last) { path in
                        guard let path else { return }
                        revealAncestors(of: path)
                        DispatchQueue.main.async { withAnimation(.easeOut(duration: 0.15)) { proxy.scrollTo(model.key(path), anchor: .center) } }
                    }
                }
            }
        }
        .background(T.panel)
        .focusable()
        .onKeyPress(.delete) { model.selectedPaths.isEmpty ? .ignored : { model.deleteSelected(); return .handled }() }
        .onKeyPress(.deleteForward) { model.selectedPaths.isEmpty ? .ignored : { model.deleteSelected(); return .handled }() }
    }

    private func revealAncestors(of path: [UInt32]) {
        for n in 1..<max(1, path.count) {
            let k = model.key(Array(path.prefix(n)))
            collapsed.remove(k)
            expanded.insert(k)
        }
    }

    private func row(_ l: LayerInfo) -> some View {
        let selected = model.selectedPaths.contains(l.path)
        let primary = model.selectedPaths.last == l.path
        return HStack(spacing: 4) {
            Group {
                if l.children > 0 {
                    Image(systemName: isExpanded(l) ? "chevron.down" : "chevron.right").font(.system(size: 8, weight: .bold)).foregroundStyle(T.faint)
                        .frame(width: 14, height: 18).contentShape(Rectangle())
                        .onTapGesture { toggle(l) }
                } else {
                    Color.clear.frame(width: 14, height: 18)
                }
            }
            Text("<\(l.tag)>").font(.system(size: 11.5, design: .monospaced)).foregroundStyle(selected ? T.ink : T.blueInk)
            if !l.id.isEmpty { Text("#\(l.id)").font(.system(size: 11, design: .monospaced)).foregroundStyle(T.okInk).lineLimit(1) }
            else if !l.classes.isEmpty { Text(".\(l.classes.split(separator: " ").first.map(String.init) ?? "")").font(.system(size: 11, design: .monospaced)).foregroundStyle(T.warnInk).lineLimit(1) }
            if !l.text.isEmpty { Text(l.text).font(.system(size: 11)).foregroundStyle(T.faint).lineLimit(1) }
            Spacer(minLength: 0)
        }
        .padding(.leading, 6 + CGFloat(min(l.depth, 24)) * 12)
        .padding(.trailing, 6)
        .frame(height: 22)
        .background(primary ? T.accentSoft : (selected ? T.accentSoft.opacity(0.6) : (model.layerHover == l.path ? T.hover : Color.clear)))
        .overlay(alignment: .leading) { if primary { Rectangle().fill(T.accent).frame(width: 2) } }
        .overlay { dropMark(l) }
        .contentShape(Rectangle())
        .onTapGesture { model.layerRowTapped(l, extend: NSEvent.modifierFlags.contains(.shift)) }
        .onDrag {
            if !model.selectedPaths.contains(l.path) { model.layerRowTapped(l, extend: false) }
            model.dragPayload = .element(l.path)
            return NSItemProvider(object: "pyro-layer:\(model.key(l.path))" as NSString)
        }
        .onDrop(of: [.plainText], delegate: LayerRowDrop(model: model, layer: l))
        .background(GeometryReader { g in
            Color.clear
                .onAppear { model.layerRowFrames[model.key(l.path)] = g.frame(in: .global) }
                .onChange(of: g.frame(in: .global)) { _, f in model.layerRowFrames[model.key(l.path)] = f }
        })
        .contextMenu { menu(l) }
        .onHover { inside in
            if inside { model.hoverLayer(l.path) } else if model.layerHover == l.path { model.hoverLayer(nil) }
        }
    }

    /// Where a dragged row or palette entry would land: a line above or below the row, or the row outlined for "inside".
    @ViewBuilder private func dropMark(_ l: LayerInfo) -> some View {
        if let d = model.layerDrop, d.path == l.path {
            switch d.zone {
            case .before: VStack { Rectangle().fill(T.accent).frame(height: 2); Spacer() }
            case .after: VStack { Spacer(); Rectangle().fill(T.accent).frame(height: 2) }
            case .inside: RoundedRectangle(cornerRadius: 3).stroke(T.accent, lineWidth: 1.5).background(T.accent.opacity(0.12))
            }
        }
    }

    @ViewBuilder private func menu(_ l: LayerInfo) -> some View {
        Button("Duplicate  ⌘D") { prime(l); model.duplicateSelected() }
        Button("Wrap in div  ⌥⌘G") { prime(l); model.wrapSelected() }
        Button("Unwrap  ⇧⌘G") { prime(l); model.unwrapSelected() }.disabled(l.children == 0)
        Button("Extract component…") { prime(l); model.askExtract() }
        Divider()
        Button("Move up  ⌘[") { prime(l); model.moveSelected(by: -1) }
        Button("Move down  ⌘]") { prime(l); model.moveSelected(by: 1) }
        Divider()
        Button("Delete  ⌫", role: .destructive) { prime(l); model.deleteSelected() }
    }

    /// A menu acts on the selection; a row outside it becomes the selection first.
    private func prime(_ l: LayerInfo) {
        if !model.selectedPaths.contains(l.path) { model.choose(path: l.path, frame: model.selectionFrame ?? model.layersFrame ?? 0, extend: false) }
    }

    private func toggle(_ l: LayerInfo) {
        let k = model.key(l.path)
        if isExpanded(l) { expanded.remove(k); collapsed.insert(k) } else { collapsed.remove(k); expanded.insert(k) }
    }
}
