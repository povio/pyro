import AppKit
import SwiftUI

struct DataSection: View {
    @ObservedObject var b: BackendModel
    @State private var editing: String?
    @State private var draft = ""
    @State private var inserting = false
    @State private var newRow: [String: String] = [:]

    var columns: [J] { b.page["columns"].a }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Menu(b.table.isEmpty ? "Table" : b.table) { ForEach(b.schema["tables"].a, id: \.id) { t in Button(t["name"].s) { b.table = t["name"].s; b.offset = 0; b.sort = nil; Task { await b.loadPage() } } } }.fixedSize()
                Picker("", selection: $b.filterColumn) { Text("Filter column").tag(""); ForEach(columns, id: \.id) { Text($0["name"].s).tag($0["name"].s) } }.labelsHidden().frame(width: 140)
                ShellTextField(placeholder: "contains…", text: $b.filterValue).frame(width: 150)
                Button("Apply") { b.offset = 0; Task { await b.loadPage() } }.buttonStyle(.shell)
                Spacer()
                if let n = b.dataNote { Text(n).font(T.xs).foregroundStyle(T.okInk).lineLimit(1) }
                if b.isLocal {
                    Button("Undo" + (b.undoDepth > 0 ? " (\(b.undoDepth))" : "")) { Task { await b.undo() } }.buttonStyle(.shell).disabled(b.undoDepth == 0)
                    Button("Add row") { inserting.toggle(); newRow = [:] }.buttonStyle(.shell)
                } else {
                    Pill(text: "read-only", tone: .info, icon: "lock.fill")
                }
                Menu("Export") { Button("CSV") { export(true) }; Button("JSON") { export(false) } }.fixedSize()
            }.padding(10)
            Divider().overlay(T.line)
            if inserting && b.isLocal {
                HStack(spacing: 6) {
                    ForEach(columns.filter { $0["name"].s != "id" || !$0["primary_key"].b }, id: \.id) { c in
                        ShellTextField(placeholder: c["name"].s, text: Binding(get: { newRow[c["name"].s] ?? "" }, set: { newRow[c["name"].s] = $0 }), mono: true).frame(width: 130)
                    }
                    Button("Insert") { Task { _ = await b.edit(["op": "insert", "table": b.table, "values": newRow.filter { !$0.value.isEmpty }]); inserting = false } }.buttonStyle(.shellPrimary)
                    Button("Cancel") { inserting = false }.buttonStyle(.shell)
                    Spacer()
                }.padding(10).background(T.panel)
                Divider().overlay(T.line)
            }
            if columns.isEmpty { Empty(title: "No rows to show", text: b.table.isEmpty ? "Pick a table." : "Nothing loaded for \(b.table).") }
            else {
                ScrollView([.horizontal, .vertical]) {
                    LazyVStack(alignment: .leading, spacing: 0, pinnedViews: [.sectionHeaders]) {
                        Section {
                            ForEach(Array(b.page["rows"].a.enumerated()), id: \.offset) { i, row in
                                HStack(spacing: 0) {
                                    ForEach(columns, id: \.id) { c in cell(row, c, i) }
                                    if b.isLocal { Button { Task { _ = await b.edit(["op": "delete", "table": b.table, "row": b.rowKey(row)]) } } label: { Image(systemName: "trash").font(.system(size: 11)) }.buttonStyle(.shellGhost).frame(width: 36) }
                                }.background(i % 2 == 0 ? Color.clear : T.panel.opacity(0.5))
                            }
                        } header: {
                            HStack(spacing: 0) {
                                ForEach(columns, id: \.id) { c in
                                    Button { b.sort = (c["name"].s, b.sort?.0 == c["name"].s ? !(b.sort?.1 ?? false) : false); Task { await b.loadPage() } } label: {
                                        HStack(spacing: 4) {
                                            Text(c["name"].s).font(.system(size: 11.5, weight: .semibold))
                                            if c["primary_key"].b { Image(systemName: "key.fill").font(.system(size: 8)).foregroundStyle(T.warnInk) }
                                            if b.sort?.0 == c["name"].s { Image(systemName: b.sort?.1 == true ? "arrow.down" : "arrow.up").font(.system(size: 9)) }
                                            Spacer(minLength: 0)
                                        }.padding(.horizontal, 8).frame(width: 170, height: 28, alignment: .leading)
                                    }.buttonStyle(.plain)
                                }
                                if b.isLocal { Spacer().frame(width: 36) }
                            }.background(T.panel2)
                        }
                    }
                }
                HStack {
                    Text(plural(Int(b.page["total"].i), "row")).font(T.xs).foregroundStyle(T.muted)
                    Spacer()
                    Button("Previous") { b.offset = max(0, b.offset - 50); Task { await b.loadPage() } }.buttonStyle(.shellSmall).disabled(b.offset == 0)
                    Text("\(b.offset + 1)-\(min(b.offset + 50, b.page["total"].i))").font(T.xs).foregroundStyle(T.muted)
                    Button("Next") { b.offset += 50; Task { await b.loadPage() } }.buttonStyle(.shellSmall).disabled(b.offset + 50 >= b.page["total"].i)
                }.padding(8)
            }
            Divider().overlay(T.line)
            SQLConsole(b: b)
        }
        .task(id: b.env) { if b.table.isEmpty { await b.loadSchema() }; await b.loadPage() }
    }

    @ViewBuilder func cell(_ row: J, _ c: J, _ i: Int) -> some View {
        let name = c["name"].s
        let key = "\(i)/\(name)"
        let v = row[name]
        let ref = c["references"]
        if editing == key {
            TextField("", text: $draft, onCommit: { Task { _ = await b.edit(["op": "update", "table": b.table, "row": b.rowKey(row), "column": name, "value": draft]); editing = nil } })
                .textFieldStyle(.plain).font(T.mono).padding(.horizontal, 8).frame(width: 170, height: 26, alignment: .leading).background(T.field).overlay(Rectangle().stroke(T.accent))
        } else {
            HStack(spacing: 4) {
                Text(v.isNull ? "null" : display(v)).font(T.mono).foregroundStyle(v.isNull ? T.faint : T.ink).lineLimit(1)
                if ref.exists, !v.isNull {
                    Button { b.table = ref[0].s; b.filterColumn = ref[1].s; b.filterValue = v.s; b.offset = 0; Task { await b.loadPage() } } label: { Image(systemName: "arrow.up.right.square").font(.system(size: 10)).foregroundStyle(T.blueInk) }.buttonStyle(.plain).help("Go to \(ref[0].s)")
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8).frame(width: 170, height: 26, alignment: .leading).contentShape(Rectangle())
            .onTapGesture(count: 2) { if b.isLocal, !c["primary_key"].b { editing = key; draft = v.isNull ? "" : display(v) } }
        }
    }

    func display(_ v: J) -> String { if let n = v.v as? NSNumber, CFGetTypeID(n) == CFBooleanGetTypeID() { return n.boolValue ? "true" : "false" }; return v.s }

    func export(_ csv: Bool) {
        Task {
            guard let text = await b.export(csv: csv) else { return }
            let p = NSSavePanel()
            p.nameFieldStringValue = "\(b.table).\(csv ? "csv" : "json")"
            if p.runModal() == .OK, let u = p.url { try? text.write(to: u, atomically: true, encoding: .utf8) }
        }
    }
}

struct SQLConsole: View {
    @ObservedObject var b: BackendModel
    @State private var open = false
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { open.toggle() } label: { Label("SQL console", systemImage: open ? "chevron.down" : "chevron.right").font(.system(size: 12, weight: .medium)) }.buttonStyle(.plain).padding(.horizontal, 10).padding(.top, 8).frame(maxWidth: .infinity, alignment: .leading)
            if open {
                Text(b.isLocal ? "Runs against this workspace's database. A statement that updates or deletes without WHERE asks first." : "Read-only: \(b.env) accepts queries that read and nothing else.").font(T.xs).foregroundStyle(T.muted).padding(.horizontal, 10)
                TextEditor(text: $b.consoleSQL).font(T.mono).scrollContentBackground(.hidden).background(T.field).frame(height: 70).padding(.horizontal, 10)
                HStack {
                    Button("Run") { Task { await b.runSQL() } }.buttonStyle(.shellPrimary)
                    if let t = b.console["tag"].opt { Text(t).font(T.xs).foregroundStyle(T.okInk) }
                    Spacer()
                }.padding(.horizontal, 10)
                if b.console["columns"].a.count > 0 {
                    ScrollView([.horizontal, .vertical]) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(b.console["columns"].a.map(\.s).joined(separator: "   |   ")).font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                            ForEach(Array(b.console["rows"].a.enumerated()), id: \.offset) { _, r in Text(r.a.map { $0.isNull ? "null" : $0.s }.joined(separator: "   |   ")).font(T.mono) }
                        }.padding(.horizontal, 10)
                    }.frame(maxHeight: 120)
                }
            }
        }.padding(.bottom, 8).background(T.panel)
    }
}

// MARK: APIs

struct ApisSection: View {
    @ObservedObject var b: BackendModel
    @State private var selected: String?
    @State private var method = "GET"
    @State private var path = ""
    @State private var reqBody = ""

    var endpoints: [J] { b.catalogue["endpoints"].a }
    func resource(_ e: J) -> String { e["path"].s.split(separator: "/").dropFirst().first.map(String.init) ?? "root" }
    var groups: [(String, [J])] {
        let names = Array(Set(endpoints.map(resource))).sorted()
        return names.map { n in (n, endpoints.filter { resource($0) == n }) }
    }
    func id(_ e: J) -> String { e["method"].s + " " + e["path"].s }

    var body: some View {
        HStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(groups, id: \.0) { g in
                        Text(g.0).font(.system(size: 11, weight: .semibold)).foregroundStyle(T.faint).textCase(.uppercase)
                        ForEach(g.1, id: \.id) { e in
                            Button { selected = id(e); method = e["method"].s; path = e["path"].s.replacingOccurrences(of: ":id", with: "1"); reqBody = "" } label: {
                                HStack(spacing: 8) {
                                    Text(e["method"].s).font(.system(size: 10.5, weight: .bold, design: .monospaced)).foregroundStyle(color(e["method"].s)).frame(width: 46, alignment: .leading)
                                    Text(e["path"].s).font(T.mono)
                                    Spacer()
                                    if e["auth"].s == "required" { Image(systemName: "lock").font(.system(size: 10)).foregroundStyle(T.faint) }
                                }.padding(8).background(RoundedRectangle(cornerRadius: 6).fill(selected == id(e) ? T.panel3 : T.panel))
                            }.buttonStyle(.plain)
                        }
                    }
                    if !b.catalogue["jobs"].a.isEmpty { Text("Jobs").font(.system(size: 11, weight: .semibold)).foregroundStyle(T.faint).textCase(.uppercase); ForEach(b.catalogue["jobs"].a, id: \.id) { Text($0.s).font(T.mono) } }
                    if endpoints.isEmpty { Text("No endpoints found in the project's api folder.").font(T.xs).foregroundStyle(T.muted) }
                    Divider().overlay(T.line)
                    Text("Saved requests").font(.system(size: 11, weight: .semibold)).foregroundStyle(T.faint).textCase(.uppercase)
                    ForEach(b.saved.a, id: \.id) { r in
                        HStack { Button { method = r["method"].s; path = r["path"].s; reqBody = r["body"].exists ? r["body"].text() : "" } label: { Text("\(r["method"].s) \(r["name"].s)").font(T.xs) }.buttonStyle(.plain); Spacer(); Button { Task { await b.deleteRequest(r["name"].s) } } label: { Image(systemName: "xmark").font(.system(size: 9)) }.buttonStyle(.plain) }
                    }
                }.padding(14)
            }.frame(width: 360)
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let e = endpoints.first(where: { id($0) == selected }) {
                        Text("\(e["method"].s) \(e["path"].s)").font(.system(size: 14, weight: .semibold, design: .monospaced))
                        if let s = e["summary"].opt { Text(s).font(T.xs).foregroundStyle(T.muted) }
                        HStack { Pill(text: "auth: \(e["auth"].s)"); if !e["tables"].a.isEmpty { Pill(text: "tables: " + e["tables"].a.map(\.s).joined(separator: ", ")) } }
                        schemaBlock("Query", e["query_schema"].opt); schemaBlock("Body", e["body_schema"].opt); schemaBlock("Response", e["response_schema"].opt)
                        Text("\(e["file"].s):\(e["line"].i)").font(T.mono).foregroundStyle(T.faint)
                    } else { Text("Pick an endpoint.").font(T.sm).foregroundStyle(T.muted) }
                    Divider().overlay(T.line)
                    Text("Try it").font(.system(size: 13, weight: .semibold))
                    Text(b.ctx?.devURL.map { "Sends to this workspace's server at \($0). Never to a hosted environment." } ?? "Start this workspace's dev server in Design to try requests.").font(T.xs).foregroundStyle(T.muted)
                    HStack { Picker("", selection: $method) { ForEach(["GET", "POST", "PUT", "PATCH", "DELETE"], id: \.self) { Text($0) } }.labelsHidden().frame(width: 90); ShellTextField(placeholder: "/api/…", text: $path, mono: true) }
                    TextEditor(text: $reqBody).font(T.mono).scrollContentBackground(.hidden).background(T.field).frame(height: 80).overlay(alignment: .topLeading) { if reqBody.isEmpty { Text("JSON body (optional)").font(T.mono).foregroundStyle(T.faint).padding(6).allowsHitTesting(false) } }
                    HStack {
                        Button("Send") { Task { await b.tryIt(method: method, path: path, body: reqBody) } }.buttonStyle(.shellPrimary).disabled(b.ctx?.devURL == nil)
                        Button("Save request") { Task { await b.saveRequest(name: "\(method) \(path)", method: method, path: path, body: reqBody) } }.buttonStyle(.shell)
                    }
                    if b.tryResult.exists {
                        HStack { Pill(text: "\(b.tryResult["status"].i)", tone: b.tryResult["status"].i < 400 ? .ok : .bad); Text("\(b.tryResult["elapsed_ms"].i) ms").font(T.xs).foregroundStyle(T.faint) }
                        Text(b.tryResult["body"].s).font(T.mono).textSelection(.enabled).padding(8).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.field))
                    }
                }.padding(14)
            }
        }
        .task { await b.loadAPIs() }
    }

    @ViewBuilder func schemaBlock(_ title: String, _ text: String?) -> some View {
        if let text { VStack(alignment: .leading, spacing: 3) { Text(title).font(.system(size: 11, weight: .semibold)).foregroundStyle(T.faint); Text(text).font(T.mono).textSelection(.enabled).padding(8).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.field)) } }
    }
    func color(_ m: String) -> Color { switch m { case "GET": T.okInk; case "POST": T.blueInk; case "DELETE": T.badInk; default: T.warnInk } }
}
