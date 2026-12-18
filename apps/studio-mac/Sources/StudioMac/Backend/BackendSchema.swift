import SwiftUI

struct SchemaSection: View {
    @ObservedObject var b: BackendModel
    var body: some View {
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                HStack {
                    Picker("", selection: $b.schemaView) { Text("Tables").tag(0); Text("ER diagram").tag(1) }.pickerStyle(.segmented).frame(width: 190).labelsHidden()
                    Text("\(b.schema["tables"].a.count) tables").font(T.xs).foregroundStyle(T.faint)
                    Spacer()
                }.padding(10)
                Divider().overlay(T.line)
                if b.schema["tables"].a.isEmpty {
                    Empty(title: "No tables", text: b.isLocal ? "This workspace has no local database yet. Start work, or start the dev server." : "Nothing to show for \(b.env).")
                } else if b.schemaView == 0 { TableList(tables: b.schema["tables"].a) } else { ERDiagram(tables: b.schema["tables"].a) }
            }
            if b.isLocal {
                Divider().overlay(T.line)
                MigrationsPanel(b: b).frame(width: 400)
            } else {
                Divider().overlay(T.line)
                ComparePanel(b: b).frame(width: 400)
            }
        }
    }
}

struct TableList: View {
    let tables: [J]
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(tables, id: \.id) { t in
                    VStack(alignment: .leading, spacing: 0) {
                        HStack { Text(t["name"].s).font(.system(size: 13, weight: .semibold)); Spacer(); Text("\(t["columns"].a.count) columns").font(T.xs).foregroundStyle(T.faint) }.padding(10)
                        Divider().overlay(T.line)
                        ForEach(t["columns"].a, id: \.id) { c in
                            let pk = t["primary_key"].a.map(\.s).contains(c["name"].s)
                            let fk = t["foreign_keys"].a.first { $0["columns"].a.map(\.s).contains(c["name"].s) }
                            HStack(spacing: 8) {
                                Image(systemName: pk ? "key.fill" : fk != nil ? "link" : "circle").font(.system(size: 9)).foregroundStyle(pk ? T.warnInk : fk != nil ? T.blueInk : T.faint).frame(width: 14)
                                Text(c["name"].s).font(T.mono).frame(width: 150, alignment: .leading)
                                Text(c["data_type"].s).font(T.mono).foregroundStyle(T.muted).frame(width: 190, alignment: .leading)
                                if !c["nullable"].b { Pill(text: "required") }
                                if let d = c["default"].opt { Text("default \(d)").font(T.xs).foregroundStyle(T.faint).lineLimit(1) }
                                if let fk { Text("-> \(fk["ref_table"].s)").font(T.xs).foregroundStyle(T.blueInk) }
                                Spacer()
                            }.padding(.horizontal, 10).padding(.vertical, 4)
                        }
                    }
                    .background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
                }
            }.padding(14)
        }
    }
}

/// Tables as cards (columns, types, keys) with relation lines; drag to pan, buttons or pinch to zoom.
struct ERDiagram: View {
    let tables: [J]
    @State private var pan = CGSize(width: 20, height: 20)
    @State private var dragStart: CGSize?
    @State private var zoom: CGFloat = 1
    private let cardW: CGFloat = 230, gapX: CGFloat = 70, gapY: CGFloat = 40

    func height(_ t: J) -> CGFloat { 30 + CGFloat(t["columns"].a.count) * 20 + 6 }

    /// Grid: three per row; each row as tall as its tallest card.
    func frames() -> [String: CGRect] {
        var out: [String: CGRect] = [:]
        var y: CGFloat = 0
        for row in stride(from: 0, to: tables.count, by: 3) {
            let slice = Array(tables[row..<min(row + 3, tables.count)])
            for (i, t) in slice.enumerated() { out[t["name"].s] = CGRect(x: CGFloat(i) * (cardW + gapX), y: y, width: cardW, height: height(t)) }
            y += (slice.map(height).max() ?? 0) + gapY
        }
        return out
    }

    var body: some View {
        let f = frames()
        ZStack(alignment: .topLeading) {
            T.canvas
            ZStack(alignment: .topLeading) {
                Canvas { ctx, _ in
                    for t in tables {
                        guard let a = f[t["name"].s] else { continue }
                        for fk in t["foreign_keys"].a {
                            guard let b = f[fk["ref_table"].s] else { continue }
                            let colIndex = t["columns"].a.firstIndex { $0["name"].s == fk["columns"][0].s } ?? 0
                            let y1 = a.minY + 30 + CGFloat(colIndex) * 20 + 10
                            let right = b.midX >= a.midX
                            let p1 = CGPoint(x: right ? a.maxX : a.minX, y: y1)
                            let p2 = CGPoint(x: right ? b.minX : b.maxX, y: b.minY + 15)
                            var path = Path()
                            path.move(to: p1)
                            let dx = (p2.x - p1.x) / 2
                            path.addCurve(to: p2, control1: CGPoint(x: p1.x + dx, y: p1.y), control2: CGPoint(x: p2.x - dx, y: p2.y))
                            ctx.stroke(path, with: .color(T.blueInk), lineWidth: 1.5)
                            ctx.fill(Path(ellipseIn: CGRect(x: p2.x - 3, y: p2.y - 3, width: 6, height: 6)), with: .color(T.blueInk))
                        }
                    }
                }
                ForEach(tables, id: \.id) { t in
                    if let r = f[t["name"].s] {
                        VStack(alignment: .leading, spacing: 0) {
                            Text(t["name"].s).font(.system(size: 12, weight: .semibold)).frame(height: 30, alignment: .leading).padding(.horizontal, 10).frame(width: cardW, alignment: .leading).background(T.panel3)
                            ForEach(t["columns"].a, id: \.id) { c in
                                let pk = t["primary_key"].a.map(\.s).contains(c["name"].s)
                                HStack(spacing: 5) {
                                    Image(systemName: pk ? "key.fill" : "circle.fill").font(.system(size: 7)).foregroundStyle(pk ? T.warnInk : T.faint).frame(width: 10)
                                    Text(c["name"].s).font(T.mono)
                                    Spacer(minLength: 4)
                                    Text(c["data_type"].s.replacingOccurrences(of: "timestamp with time zone", with: "timestamptz")).font(.system(size: 10.5, design: .monospaced)).foregroundStyle(T.muted).lineLimit(1)
                                }.frame(height: 20).padding(.horizontal, 10)
                            }
                        }
                        .frame(width: cardW, height: r.height, alignment: .top).background(T.panel).clipShape(RoundedRectangle(cornerRadius: 8)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.lineStrong))
                        .offset(x: r.minX, y: r.minY)
                    }
                }
            }
            .scaleEffect(zoom, anchor: .topLeading).offset(pan)
            VStack(spacing: 4) {
                Button { zoom = min(2, zoom + 0.15) } label: { Image(systemName: "plus") }.buttonStyle(.shell)
                Button { zoom = max(0.4, zoom - 0.15) } label: { Image(systemName: "minus") }.buttonStyle(.shell)
                Button { zoom = 1; pan = CGSize(width: 20, height: 20) } label: { Image(systemName: "scope") }.buttonStyle(.shell)
            }.padding(10).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
        }
        .clipped()
        .gesture(DragGesture().onChanged { v in
            if dragStart == nil { dragStart = pan }
            pan = CGSize(width: (dragStart?.width ?? 0) + v.translation.width, height: (dragStart?.height ?? 0) + v.translation.height)
        }.onEnded { _ in dragStart = nil })
        .gesture(MagnificationGesture().onChanged { zoom = min(2, max(0.4, $0)) })
    }
}

/// Pending migrations with their SQL, Apply, Rollback, drift and "Compare with…".
struct MigrationsPanel: View {
    @ObservedObject var b: BackendModel
    @State private var through = ""
    var rows: [J] { b.migrations["rows"].a }
    var pending: [J] { rows.filter { $0["status"].s == "pending" } }

    func sql(_ name: String) -> String {
        let dir = b.project["migrations_dir"].opt ?? ""
        return (try? String(contentsOfFile: dir + "/" + name, encoding: .utf8)) ?? ""
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                Text("Migrations in this workspace").font(.system(size: 13, weight: .semibold))
                if b.migrations.isNull { Text("This project has not turned on migrations (no robodev/migrations folder).").font(T.xs).foregroundStyle(T.muted) }
                if let n = b.applyNote { Text(n).font(T.xs).foregroundStyle(T.okInk) }
                ForEach(b.migrations["errors"].a + b.migrations["problems"].a, id: \.id) { e in Text(e.s).font(T.xs).foregroundStyle(T.badInk) }
                ForEach(rows, id: \.id) { r in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 6) {
                            Dot(tone: r["status"].s == "applied" ? .ok : r["status"].s == "pending" ? .warn : .bad)
                            Text(r["name"].s).font(T.mono)
                            Spacer()
                            Text(r["status"].s).font(T.xs).foregroundStyle(T.muted)
                        }
                        if r["status"].s == "pending" {
                            ForEach(r["warnings"].a, id: \.id) { w in Label(w.s, systemImage: "exclamationmark.triangle").font(T.xs).foregroundStyle(T.warnInk) }
                            Text(sql(r["name"].s)).font(T.mono).foregroundStyle(T.ink).textSelection(.enabled).padding(8).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.field))
                            Button("Apply through \(r["name"].s)") { Task { await b.apply(through: r["name"].s, confirm: false) } }.buttonStyle(.shellSmall).disabled(!b.migrations["errors"].a.isEmpty)
                        }
                    }.padding(8).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
                }
                HStack {
                    Button("Apply all pending") { Task { await b.apply(through: nil, confirm: false) } }.buttonStyle(.shellPrimary).disabled(pending.isEmpty)
                    Button("Roll back…") { b.askRollback() }.buttonStyle(.shell)
                }
                Text("Applying changes this workspace's database only. Rollback rebuilds the database from base and applies this workspace's migrations again.").font(T.xs).foregroundStyle(T.faint)
                if b.drift["drifted"].b {
                    VStack(alignment: .leading, spacing: 6) {
                        Label("The database differs from its migrations", systemImage: "exclamationmark.triangle.fill").font(.system(size: 12, weight: .semibold)).foregroundStyle(T.warnInk)
                        Text(b.drift["words"].s).font(T.xs).foregroundStyle(T.ink)
                        Button("Generate migration") { Task { await b.generateMigration(against: "local") } }.buttonStyle(.shell)
                    }.padding(10).background(RoundedRectangle(cornerRadius: 8).fill(T.warnSoft)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.warnLine))
                }
                if let g = b.generated {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack { Text(g.name).font(T.mono); Pill(text: "unsaved change", tone: .accent) }
                        Text(g.sql).font(T.mono).textSelection(.enabled).padding(8).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.field))
                        Text("Written into this workspace's migrations folder. Save it with the rest of your work.").font(T.xs).foregroundStyle(T.faint)
                    }
                }
                Divider().overlay(T.line)
                ComparePanel(b: b, embedded: true)
            }.padding(14)
        }
    }
}

/// "Compare with…": another environment against this one, in plain words and SQL.
struct ComparePanel: View {
    @ObservedObject var b: BackendModel
    var embedded = false
    var others: [String] { b.envRows.map { $0["name"].s }.filter { $0 != b.env } }
    var body: some View {
        let content = VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Compare with…").font(.system(size: 13, weight: .semibold))
                Menu(b.compareWith.isEmpty ? "Pick an environment" : b.compareWith) { ForEach(others, id: \.self) { n in Button(n == "local" ? "Local · this workspace" : n) { Task { await b.compare(with: n) } } } }.fixedSize()
            }
            if b.comparison.exists {
                Text(b.comparison["headline"].s).font(.system(size: 12, weight: .medium))
                ForEach(b.comparison["diff"]["changes"].a, id: \.id) { c in Text("• " + (c["words"].opt ?? c.text())).font(T.xs).foregroundStyle(T.muted) }
                if b.comparison["diff"]["changes"].a.isEmpty { Text("No differences.").font(T.xs).foregroundStyle(T.okInk) }
                else {
                    DisclosureGroup("SQL") { Text(b.comparison["diff"]["changes"].a.map { $0["sql"].s }.joined(separator: "\n")).font(T.mono).textSelection(.enabled).padding(8).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.field)) }.font(T.xs)
                }
            } else if !b.signedIn { Text("Sign in to Robodev to compare with an environment.").font(T.xs).foregroundStyle(T.faint) }
        }
        if embedded { content } else { ScrollView { content.padding(14) } }
    }
}
