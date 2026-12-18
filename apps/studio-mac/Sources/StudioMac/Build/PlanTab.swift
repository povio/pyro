import SwiftUI

/// An editable JSON document with path bindings: unknown fields of the plan survive an edit.
@MainActor
final class Doc: ObservableObject {
    @Published var root: [String: Any] = [:]
    var dirty = false

    func get(_ path: [Any]) -> Any? {
        var cur: Any? = root
        for p in path {
            if let k = p as? String { cur = (cur as? [String: Any])?[k] } else if let i = p as? Int { let a = cur as? [Any]; cur = a != nil && i < a!.count ? a![i] : nil }
        }
        return cur
    }

    func set(_ path: [Any], _ v: Any) {
        func put(_ cur: Any?, _ rest: ArraySlice<Any>) -> Any {
            guard let p = rest.first else { return v }
            if let k = p as? String { var d = cur as? [String: Any] ?? [:]; d[k] = put(d[k], rest.dropFirst()); return d }
            if let i = p as? Int { var a = cur as? [Any] ?? []; if i < a.count { a[i] = put(a[i], rest.dropFirst()) }; return a }
            return v
        }
        root = put(root, path[...]) as? [String: Any] ?? root
        dirty = true
    }

    func str(_ path: [Any]) -> Binding<String> { Binding(get: { (self.get(path) as? String) ?? "" }, set: { self.set(path, $0) }) }
    func flag(_ path: [Any]) -> Binding<Bool> { Binding(get: { (self.get(path) as? Bool) ?? false }, set: { self.set(path, $0) }) }
    func count(_ path: [Any]) -> Int { (get(path) as? [Any])?.count ?? 0 }
    func append(_ path: [Any], _ v: Any) { var a = get(path) as? [Any] ?? []; a.append(v); set(path, a) }
    func remove(_ path: [Any], _ i: Int) { var a = get(path) as? [Any] ?? []; if i < a.count { a.remove(at: i) }; set(path, a) }
    func strings(_ path: [Any]) -> [String] { (get(path) as? [Any] ?? []).compactMap { $0 as? String } }
}

let componentPalette = ["Button", "Input", "Heading", "Text", "Card", "Table", "Form", "List", "Nav", "Tabs", "Modal", "Image", "Toggle", "PricingCard"]

struct PlanTab: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let key: String
    @StateObject private var doc = Doc()
    private var section: Int { get { boards.planSection } nonmutating set { boards.planSection = newValue } }

    var body: some View {
        VStack(spacing: 0) {
            if !boards.plan.exists && !doc.dirty {
                VStack(spacing: 10) {
                    Text(boards.workspace(of: key) == nil ? "Start work on this card to plan its changes." : "No change plan yet.").font(T.sm).foregroundStyle(T.muted)
                    if boards.workspace(of: key) != nil { Button("Start a plan") { Task { await boards.savePlan(["card": key, "status": "draft", "changes": [], "database": ["dialect": boards.dialect, "tables": []], "screens": []]) } }.buttonStyle(.shellPrimary) }
                }.frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                HStack {
                    Picker("", selection: Binding(get: { section }, set: { section = $0 })) { Text("Changes").tag(0); Text("Database").tag(1); Text("Quick screens").tag(2) }.pickerStyle(.segmented).labelsHidden().fixedSize()
                    Spacer()
                    Text("Plan").font(T.xs).foregroundStyle(T.muted)
                    Picker("", selection: doc.str(["status"])) { Text("Draft").tag("draft"); Text("Approved").tag("approved"); Text("Changes requested").tag("changes_requested") }.labelsHidden().fixedSize()
                    Button("Save plan") { Task { await boards.savePlan(doc.root); doc.dirty = false } }.buttonStyle(.shellPrimary)
                }.padding(.horizontal, 16).padding(.vertical, 8)
                Divider().overlay(T.line)
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        switch section { case 0: changes; case 1: database; default: screens }
                    }.padding(20).frame(maxWidth: 900, alignment: .leading).frame(maxWidth: .infinity)
                }
            }
        }
        .onAppear { doc.root = boards.plan.v as? [String: Any] ?? [:]; doc.dirty = false }
        .onChange(of: boards.plan["card"].s + boards.plan["status"].s + "\(boards.plan["changes"].a.count)") { _, _ in if !doc.dirty { doc.root = boards.plan.v as? [String: Any] ?? [:] } }
        .onChange(of: key) { _, _ in doc.root = boards.plan.v as? [String: Any] ?? [:]; doc.dirty = false }
    }

    private func box<C: View>(@ViewBuilder _ c: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 8) { c() }.padding(12).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
    }

    // MARK: Changes

    @ViewBuilder private var changes: some View {
        ForEach(0..<doc.count(["changes"]), id: \.self) { i in
            box {
                HStack {
                    Text("\(i + 1)").font(T.mono).foregroundStyle(T.faint)
                    Picker("", selection: doc.str(["changes", i, "kind"])) { ForEach(["screen", "component", "api", "database", "copy"], id: \.self) { Text($0.capitalized).tag($0) } }.labelsHidden().fixedSize()
                    ShellTextField(placeholder: "Target: /pricing, state:name, table", text: doc.str(["changes", i, "target"]), mono: true)
                    Picker("", selection: doc.str(["changes", i, "status"])) { Text("Planned").tag("planned"); Text("In progress").tag("in_progress"); Text("Built").tag("built") }.labelsHidden().fixedSize()
                    Button { doc.remove(["changes"], i) } label: { Image(systemName: "trash") }.buttonStyle(.shellGhost)
                }
                ShellTextField(placeholder: "What changes", text: doc.str(["changes", i, "description"]))
                HStack(spacing: 6) {
                    ForEach(doc.strings(["changes", i, "commits"]), id: \.self) { Pill(text: String($0.prefix(8)), mono: true, icon: "arrow.triangle.branch") }
                    ForEach(doc.strings(["changes", i, "states"]), id: \.self) { Pill(text: $0, tone: .info, icon: "rectangle.on.rectangle") }
                    Spacer()
                    Button("Move up") { if i > 0 { swapChanges(i, i - 1) } }.buttonStyle(.shellSmall).disabled(i == 0)
                    Button("Move down") { if i < doc.count(["changes"]) - 1 { swapChanges(i, i + 1) } }.buttonStyle(.shellSmall).disabled(i >= doc.count(["changes"]) - 1)
                }
            }
        }
        Button("Add a change") { doc.append(["changes"], ["id": "c\(doc.count(["changes"]) + 1)", "kind": "screen", "target": "", "description": "", "status": "planned", "commits": [], "states": [], "criteria": [], "effects": []]) }.buttonStyle(.shell)
    }

    private func swapChanges(_ a: Int, _ b: Int) {
        var arr = doc.get(["changes"]) as? [Any] ?? []
        arr.swapAt(a, b); doc.set(["changes"], arr)
    }

    // MARK: Database

    @ViewBuilder private var database: some View {
        HStack {
            Text("Dialect").font(T.xs).foregroundStyle(T.muted)
            Picker("", selection: doc.str(["database", "dialect"])) { Text("PostgreSQL").tag("postgres"); Text("MySQL").tag("mysql"); Text("SQLite").tag("sqlite") }.labelsHidden().fixedSize()
            Text("detected: \(boards.dialect)").font(T.xxs).foregroundStyle(T.faint)
        }
        ForEach(0..<doc.count(["database", "tables"]), id: \.self) { t in
            box {
                HStack {
                    Image(systemName: "tablecells").foregroundStyle(T.muted)
                    ShellTextField(placeholder: "Table name", text: doc.str(["database", "tables", t, "name"]), mono: true)
                    Picker("", selection: doc.str(["database", "tables", t, "action"])) { Text("Create").tag("create"); Text("Alter").tag("alter"); Text("Drop").tag("drop") }.labelsHidden().fixedSize()
                    Button { doc.remove(["database", "tables"], t) } label: { Image(systemName: "trash") }.buttonStyle(.shellGhost)
                }
                ForEach(0..<doc.count(["database", "tables", t, "columns"]), id: \.self) { c in
                    let p: [Any] = ["database", "tables", t, "columns", c]
                    HStack(spacing: 6) {
                        ShellTextField(placeholder: "column", text: doc.str(p + ["name"]), mono: true).frame(width: 130)
                        ShellTextField(placeholder: "type", text: doc.str(p + ["ty"]), mono: true).frame(width: 100)
                        Toggle("PK", isOn: doc.flag(p + ["primary_key"])).toggleStyle(.checkbox).font(T.xs)
                        Toggle("Null", isOn: doc.flag(p + ["nullable"])).toggleStyle(.checkbox).font(T.xs)
                        Toggle("Unique", isOn: doc.flag(p + ["unique"])).toggleStyle(.checkbox).font(T.xs)
                        ShellTextField(placeholder: "references table.column", text: refBinding(p), mono: true)
                        Button { doc.remove(["database", "tables", t, "columns"], c) } label: { Image(systemName: "minus.circle") }.buttonStyle(.shellGhost)
                    }
                }
                Button("Add column") { doc.append(["database", "tables", t, "columns"], ["name": "", "ty": "text", "action": "create", "nullable": false, "primary_key": false, "unique": false]) }.buttonStyle(.shellSmall)
            }
        }
        Button("Add a table") { doc.append(["database", "tables"], ["name": "", "action": "create", "columns": [["name": "id", "ty": "uuid", "action": "create", "nullable": false, "primary_key": true, "unique": false]]]) }.buttonStyle(.shell)
        box {
            HStack { Text("SQL preview").font(.system(size: 12, weight: .semibold)); Pill(text: (doc.get(["database", "dialect"]) as? String) ?? boards.dialect, mono: true); Spacer() }
            Text(sqlText.isEmpty ? "-- Add a table to see the migration." : sqlText).font(T.mono).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
        .task(id: doc.root.description.hashValue) { await refreshSQL() }
    }

    @State private var sqlText = ""
    private func refreshSQL() async {
        let b = boards.build
        let text = jsonText(doc.get(["database"]) as? [String: Any] ?? [:])
        sqlText = (try? await offMain { try b.sqlPreview(databaseJson: text) }) ?? ""
    }

    private func refBinding(_ p: [Any]) -> Binding<String> {
        Binding(get: { let t = doc.get(p + ["references", "table"]) as? String, c = doc.get(p + ["references", "column"]) as? String; return t.map { "\($0).\(c ?? "id")" } ?? "" },
                set: { v in
                    let parts = v.split(separator: ".", maxSplits: 1).map(String.init)
                    if parts.isEmpty { doc.set(p + ["references"], NSNull()) } else { doc.set(p + ["references"], ["table": parts[0], "column": parts.count > 1 ? parts[1] : "id"]) }
                })
    }

    // MARK: Quick screens

    @ViewBuilder private var screens: some View {
        ForEach(0..<doc.count(["screens"]), id: \.self) { s in
            box {
                HStack {
                    ShellTextField(placeholder: "Screen name", text: doc.str(["screens", s, "title"]))
                    ShellTextField(placeholder: "/route", text: doc.str(["screens", s, "route"]), mono: true).frame(width: 200)
                    Button { doc.remove(["screens"], s) } label: { Image(systemName: "trash") }.buttonStyle(.shellGhost)
                }
                ForEach(0..<doc.count(["screens", s, "sections"]), id: \.self) { x in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack { ShellTextField(placeholder: "Section", text: doc.str(["screens", s, "sections", x, "name"])).frame(width: 220)
                            Menu("Add component") { ForEach(componentPalette, id: \.self) { n in Button(n) { doc.append(["screens", s, "sections", x, "components"], ["component": n, "props": [String: String]()]) } } }.menuStyle(.borderlessButton).fixedSize()
                            Button { doc.remove(["screens", s, "sections"], x) } label: { Image(systemName: "minus.circle") }.buttonStyle(.shellGhost) }
                        HStack(spacing: 5) { ForEach(0..<doc.count(["screens", s, "sections", x, "components"]), id: \.self) { c in Pill(text: (doc.get(["screens", s, "sections", x, "components", c, "component"]) as? String) ?? "", tone: .info) } }
                    }
                }
                HStack {
                    Button("Add section") { doc.append(["screens", s, "sections"], ["name": "Section", "components": []]) }.buttonStyle(.shellSmall)
                    Spacer()
                    Button("Ask an agent to build it") { Task { await askAgent(s) } }.buttonStyle(.shellPrimary)
                }
            }
        }
        Button("Add a quick screen") { doc.append(["screens"], ["id": "s\(doc.count(["screens"]) + 1)", "route": "/new", "title": "New screen", "sections": []]) }.buttonStyle(.shell)
    }

    private func askAgent(_ s: Int) async {
        guard let screen = doc.get(["screens", s]) as? [String: Any] else { return }
        await boards.savePlan(doc.root); doc.dirty = false
        guard let prompt = await boards.screenPrompt(screen) else { return }
        do { _ = try await model.assistant.askHere(provider: .claudeCode, text: prompt); boards.tab = .chat; await boards.loadItem(key) } catch { model.alert = AlertInfo(title: "Could not ask the agent", message: actionWords(error)) }
    }
}
