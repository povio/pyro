import SwiftUI

/// The app map: screens and routes as nodes, navigation as edges, work items as badges; click a screen to open it in Design.
struct MapTab: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel

    private var nodes: [J] { boards.map["nodes"].a }
    private var edges: [J] { boards.map["edges"].a }

    /// Layers by distance from the first node; the rest in a last row.
    private func layout(_ size: CGSize) -> [String: CGPoint] {
        var layer: [String: Int] = [:]
        let ids = nodes.map { $0["id"].s }
        let incoming = Set(edges.map { $0["to"].s })
        var frontier = ids.filter { !incoming.contains($0) }
        if frontier.isEmpty, let f = ids.first { frontier = [f] }
        for f in frontier { layer[f] = 0 }
        var d = 0
        while !frontier.isEmpty && d < 12 {
            d += 1
            var next: [String] = []
            for f in frontier { for e in edges where e["from"].s == f && layer[e["to"].s] == nil { layer[e["to"].s] = d; next.append(e["to"].s) } }
            frontier = next
        }
        for id in ids where layer[id] == nil { layer[id] = d + 1 }
        let rows = Dictionary(grouping: ids, by: { layer[$0] ?? 0 })
        let n = max(1, rows.keys.max().map { $0 + 1 } ?? 1)
        var out: [String: CGPoint] = [:]
        for (l, row) in rows { for (i, id) in row.enumerated() { out[id] = CGPoint(x: size.width * (CGFloat(i) + 1) / CGFloat(row.count + 1), y: 50 + (size.height - 100) * (n == 1 ? 0 : CGFloat(l) / CGFloat(n - 1))) } }
        return out
    }

    var body: some View {
        if nodes.isEmpty {
            Text(boards.map.exists ? "No screens or routes were found in this workspace." : "The map needs a workspace.").font(T.sm).foregroundStyle(T.muted).frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            GeometryReader { geo in
                let pos = layout(geo.size)
                ZStack {
                    Canvas { ctx, _ in
                        for e in edges {
                            guard let a = pos[e["from"].s], let b = pos[e["to"].s] else { continue }
                            var p = Path(); p.move(to: a); p.addLine(to: b)
                            ctx.stroke(p, with: .color(e["kind"].s == "state" ? T.blueLine : T.lineStrong), style: StrokeStyle(lineWidth: 1.5, dash: e["kind"].s == "state" ? [4, 3] : []))
                        }
                    }
                    ForEach(nodes, id: \.id) { n in
                        if let p = pos[n["id"].s] {
                            Button { open(n) } label: {
                                VStack(spacing: 4) {
                                    Text(n["label"].s).font(T.sm).lineLimit(1)
                                    Text(n["kind"].s).font(T.xxs).foregroundStyle(T.faint)
                                    if !n["work_items"].a.isEmpty { HStack(spacing: 3) { ForEach(n["work_items"].a.map(\.s), id: \.self) { Pill(text: $0, tone: $0 == boards.selected ? .accent : .neutral, mono: true) } } }
                                }
                                .padding(.horizontal, 12).padding(.vertical, 8).frame(minWidth: 110)
                                .background(RoundedRectangle(cornerRadius: 8).fill(n["kind"].s == "state" ? T.blueSoft : T.panel2)).overlay(RoundedRectangle(cornerRadius: 8).stroke(n["work_items"].a.map(\.s).contains(boards.selected ?? "") ? T.accentLine : T.lineStrong))
                            }.buttonStyle(.plain).position(p).help("Open in Design")
                        }
                    }
                }
            }.background(T.canvas)
        }
    }

    private func open(_ n: J) { _ = model.openMapNode(n) }
}

extension AppModel {
    /// A screen of the map in Design: the Live frames navigate to that route of the workspace's dev server; the States keep
    /// the server's address without the route. Returns the address the frames were sent to (nil: no dev server running).
    @discardableResult
    func openMapNode(_ n: J) -> String? {
        let id = n["id"].s
        let route = id.hasPrefix("/") ? id : ""
        tab = .design
        guard let base = current?.devServer.url else { return nil }
        guard !route.isEmpty else { return base }
        let full = (base.hasSuffix("/") ? String(base.dropLast()) : base) + route
        design?.reload(url: full, appBase: base)
        return full
    }
}
