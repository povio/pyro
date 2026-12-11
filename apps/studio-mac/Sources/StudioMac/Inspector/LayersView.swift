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
        .contentShape(Rectangle())
        .onTapGesture { model.layerRowTapped(l, extend: NSEvent.modifierFlags.contains(.shift)) }
        .onHover { inside in
            if inside { model.hoverLayer(l.path) } else if model.layerHover == l.path { model.hoverLayer(nil) }
        }
    }

    private func toggle(_ l: LayerInfo) {
        let k = model.key(l.path)
        if isExpanded(l) { expanded.remove(k); collapsed.insert(k) } else { collapsed.remove(k); expanded.insert(k) }
    }
}
