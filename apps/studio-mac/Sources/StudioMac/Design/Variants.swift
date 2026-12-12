import SwiftUI

struct VariantRow: Identifiable, Equatable {
    var id: String
    var title: String
    var url: String
    var slots: [FrameSlot]
    static func == (a: VariantRow, b: VariantRow) -> Bool { a.id == b.id && a.url == b.url && a.slots.map(\.id) == b.slots.map(\.id) }
}

extension StudioModel {
    /// Makes the rows match `want` (workspace id, title, the variant's own dev server): opens frames for new ones, closes the
    /// ones of variants that are gone. The frames are detached from the edit session, so an edit never reaches them.
    func setVariants(_ want: [(id: String, title: String, url: String)]) {
        guard let studio else { return }
        let have = Dictionary(uniqueKeysWithValues: variantRows.map { ($0.id, $0) })
        let gone = variantRows.filter { r in !want.contains { $0.id == r.id && $0.url == r.url } }
        let fresh = want.filter { w in !(have[w.id].map { $0.url == w.url } ?? false) }
        guard !gone.isEmpty || !fresh.isEmpty else { return }
        let closing = gone.flatMap(\.slots).map(\.id)
        variantRows.removeAll { r in gone.contains { $0.id == r.id } }
        let kept = variantRows.map(\.id)
        let order = want.map(\.id)
        let sizes = CanvasSize.defaults
        commands.async { [self] in
            for f in closing { studio.close(frame: f) }
            var made: [VariantRow] = []
            for w in fresh {
                var slots: [FrameSlot] = []
                for s in sizes {
                    guard let id = try? studio.openDetached(url: w.url, width: UInt32(s.width), height: UInt32(s.height), scale: 1, mobile: s.mobile) else { continue }
                    slots.append(FrameSlot(id: id, name: "\(w.title) · \(s.name)", width: CGFloat(s.width), height: CGFloat(s.height), x: 0, y: 0, size: s.name, mobile: s.mobile))
                }
                made.append(VariantRow(id: w.id, title: w.title, url: w.url, slots: slots))
            }
            DispatchQueue.main.async { [self] in
                var rows = variantRows.filter { kept.contains($0.id) } + made
                rows.sort { (order.firstIndex(of: $0.id) ?? 0) < (order.firstIndex(of: $1.id) ?? 0) }
                // Row i sits below the workspace's own frames, with its frames at the same columns.
                let rowH = CGFloat(sizes.map(\.height).max() ?? 0)
                for i in rows.indices {
                    var x: CGFloat = 0
                    for j in rows[i].slots.indices {
                        rows[i].slots[j].x = x
                        rows[i].slots[j].name = "Variant \(i + 1) · \(rows[i].slots[j].size)"
                        rows[i].slots[j].y = CGFloat(i + 1) * (rowH + 130)
                        x += rows[i].slots[j].width + 80
                    }
                }
                variantRows = rows
                canvas?.rebuild(fit: true)
            }
        }
    }
}

/// The variants of the workspace on show: one line each with the agent's status, Keep and Discard.
struct VariantsBar: View {
    @ObservedObject var app: AppModel
    @ObservedObject var studio: StudioModel
    @ObservedObject var assistant: AssistantModel

    private var variants: [Workspace] { app.list.filter { $0.kind == .variant && $0.parent == app.current?.id } }

    var body: some View {
        if !variants.isEmpty {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Image(systemName: "square.stack.3d.up").font(.system(size: 11)).foregroundStyle(T.accentInk)
                    Text("\(app.current?.title ?? "This workspace") (parent) is the top row; each variant is below it, served by its own dev server.").font(T.xxs).foregroundStyle(T.muted).lineLimit(1)
                    Spacer()
                }.padding(.horizontal, 12).frame(height: 24)
                ForEach(variants, id: \.id) { v in
                    Divider().overlay(T.line)
                    HStack(spacing: 8) {
                        let t = assistant.threads(of: v.id).first
                        if let t { StatusDot(status: t.status) } else { Circle().fill(T.faint).frame(width: 6, height: 6) }
                        Text(v.title).font(.system(size: 12, weight: .medium)).lineLimit(1)
                        Text(status(v, t)).font(T.xxs).foregroundStyle(T.muted).lineLimit(1)
                        Spacer()
                        Button("Keep") { Task { await assistant.keep(v) } }.buttonStyle(.shellSmall)
                        Button("Discard") { Task { await assistant.discard(v) } }.buttonStyle(.shellSmall)
                    }.padding(.horizontal, 12).frame(height: 28)
                }
            }.background(T.panel).foregroundStyle(T.ink)
        }
    }

    private func status(_ v: Workspace, _ t: ThreadInfo?) -> String {
        let server = studio.variantRows.contains { $0.id == v.id } ? "shown below" : (v.devServer.status == .running ? "opening" : "dev server \(String(describing: v.devServer.status))")
        return [t.map { "agent \(String(describing: $0.status))" }, server].compactMap { $0 }.joined(separator: " · ")
    }
}
