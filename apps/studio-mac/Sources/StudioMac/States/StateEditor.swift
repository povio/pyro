import SwiftUI

/// The State editor (right column while the States tab is open): sections for what a State sets.
/// What a derived State inherits is dimmed, what it overrides is marked, each with a way back.
struct StateEditor: View {
    @ObservedObject var states: StatesController
    var body: some View {
        if let id = states.selected, states.info(id) != nil {
            EditorBody(states: states, id: id).id("\(id)-\(states.stateGeneration > 0 ? 1 : 0)")
        } else {
            VStack(spacing: 8) {
                Text("No State selected").font(.system(size: 13, weight: .semibold))
                Text("Pick one in the list, or make a new one.").font(T.xs).foregroundStyle(T.muted)
            }.frame(maxWidth: .infinity, maxHeight: .infinity).background(T.panel).foregroundStyle(T.ink)
        }
    }
}

private struct EditorBody: View {
    @ObservedObject var states: StatesController
    let id: String
    @StateObject private var doc: StateDoc

    init(states: StatesController, id: String) {
        self.states = states
        self.id = id
        _doc = StateObject(wrappedValue: StateDoc(states, id: id))
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    routeSection
                    NetworkSection(doc: doc)
                    StorageSection(doc: doc)
                    EnvironmentSection(doc: doc)
                    UISection(doc: doc)
                    StepsSection(doc: doc)
                    notes
                }
                .padding(12)
            }
        }
        .background(T.panel).foregroundStyle(T.ink)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack {
                Text(states.name(id)).font(.system(size: 13, weight: .semibold)).lineLimit(1)
                Spacer()
                if let s = states.status[id] { StatusPill(status: s) }
            }
            if let base = doc.base {
                Text("Derived from \(states.name(base)). Dimmed values are inherited; a dot marks what this State overrides.").font(T.xxs).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
            } else {
                Text("A base State. What you set here is inherited by the States derived from it.").font(T.xxs).foregroundStyle(T.muted)
            }
            if let s = states.status[id], s.phase == .failed {
                Text("Failed" + (s.part.isEmpty ? "" : " in \(s.part)") + ": " + s.message).font(T.xxs).foregroundStyle(T.badInk).fixedSize(horizontal: false, vertical: true)
            }
        }.padding(12)
    }

    private var routeSection: some View {
        EditSection(title: "Route", marked: doc.has(["route"])) {
            FieldRow(doc: doc, label: "Path", path: ["route"], placeholder: "/")
        }
    }

    private var notes: some View {
        EditSection(title: "Notes", marked: doc.has(["notes"])) {
            FieldRow(doc: doc, label: "Notes", path: ["notes"], placeholder: "What this State shows")
        }
    }
}

struct StatusPill: View {
    let status: StateStatus
    var body: some View {
        switch status.phase {
        case .building: Pill(text: "Building", tone: .warn)
        case .ready: Pill(text: status.cached ? "Ready" : String(format: "Ready %.0f ms", status.buildMs), tone: .ok)
        case .failed: Pill(text: "Failed", tone: .bad)
        }
    }
}

// MARK: Building blocks

struct EditSection<Content: View>: View {
    let title: String
    var marked = false
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 6) {
                Text(title).font(.system(size: 11, weight: .semibold)).foregroundStyle(T.muted).textCase(.uppercase)
                if marked { Circle().fill(T.accent).frame(width: 6, height: 6).help("This State overrides something here") }
            }
            content
        }
    }
}

/// A text value: shows the inherited one as the placeholder (dimmed) and marks an override with a way back.
struct FieldRow: View {
    @ObservedObject var doc: StateDoc
    let label: String
    let path: [String]
    var placeholder = ""
    var number = false
    var body: some View {
        let own = doc.get(path)
        let inherited = doc.inh(path)
        HStack(spacing: 6) {
            Circle().fill(own != nil ? T.accent : Color.clear).frame(width: 6, height: 6)
            Text(label).font(T.xs).foregroundStyle(own != nil ? T.ink : T.muted).frame(width: 100, alignment: .leading)
            TextField(inherited != nil ? StateDoc.text(inherited) : placeholder, text: Binding(
                get: { own.map(StateDoc.text) ?? "" },
                set: { v in
                    if v.isEmpty { doc.set(path, nil) }
                    else if number, let n = Double(v) { doc.set(path, n == n.rounded() ? NSNumber(value: Int(n)) : NSNumber(value: n)) }
                    else { doc.set(path, v) }
                }))
                .textFieldStyle(.plain).font(T.xs)
                .padding(.horizontal, 7).frame(height: 24)
                .background(RoundedRectangle(cornerRadius: 5).fill(T.field))
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(own != nil ? T.accentLine : T.line))
            ResetButton(shown: own != nil, inherits: inherited != nil) { doc.set(path, nil) }
        }
    }
}

struct ResetButton: View {
    let shown: Bool
    let inherits: Bool
    let action: () -> Void
    var body: some View {
        Button(action: action) { Image(systemName: "arrow.uturn.backward").font(.system(size: 10)) }
            .buttonStyle(.plain).foregroundStyle(T.muted).opacity(shown ? 1 : 0).disabled(!shown)
            .help(inherits ? "Reset to inherited" : "Clear")
            .frame(width: 16)
    }
}

/// A choice among a few values, with "inherit" as the first.
struct ChoiceRow: View {
    static func value(_ c: String) -> Any {
        if c == "true" { return true }
        if c == "false" { return false }
        return c
    }
    func shown(_ own: Any?, _ inherited: Any?) -> String {
        if let own { return StateDoc.text(own) }
        if inherited != nil { return StateDoc.text(inherited) }
        return "not set"
    }
    @ObservedObject var doc: StateDoc
    let label: String
    let path: [String]
    let choices: [String]
    var body: some View {
        let own = doc.get(path)
        let inherited = doc.inh(path)
        HStack(spacing: 6) {
            Circle().fill(own != nil ? T.accent : Color.clear).frame(width: 6, height: 6)
            Text(label).font(T.xs).foregroundStyle(own != nil ? T.ink : T.muted).frame(width: 100, alignment: .leading)
            Menu {
                Button(inherited != nil ? "Inherit (\(StateDoc.text(inherited)))" : "Not set") { doc.set(path, nil) }
                ForEach(choices, id: \.self) { c in Button(c) { doc.set(path, Self.value(c)) } }
            } label: {
                Text(shown(own, inherited)).font(T.xs)
                    .foregroundStyle(own != nil ? T.ink : T.faint)
            }.menuStyle(.borderlessButton).fixedSize()
            Spacer()
            ResetButton(shown: own != nil, inherits: inherited != nil) { doc.set(path, nil) }
        }
    }
}

struct MiniField: View {
    let placeholder: String
    @Binding var text: String
    var width: CGFloat? = nil
    var body: some View {
        TextField(placeholder, text: $text).textFieldStyle(.plain).font(T.xs)
            .padding(.horizontal, 6).frame(height: 24)
            .background(RoundedRectangle(cornerRadius: 5).fill(T.field))
            .overlay(RoundedRectangle(cornerRadius: 5).stroke(T.line))
            .frame(width: width)
    }
}

struct InheritedRow: View {
    let text: String
    var actions: [(String, () -> Void)] = []
    var body: some View {
        HStack(spacing: 6) {
            Text(text).font(T.mono).foregroundStyle(T.faint).lineLimit(1).truncationMode(.middle)
            Spacer(minLength: 2)
            ForEach(actions.indices, id: \.self) { i in
                Button(actions[i].0, action: actions[i].1).buttonStyle(.shellSmall)
            }
        }
        .padding(.horizontal, 7).frame(height: 26)
        .background(RoundedRectangle(cornerRadius: 5).fill(T.panel2.opacity(0.5)))
    }
}

/// A map of strings: own entries (editable, marked), inherited ones (dimmed, to override or remove).
struct MapSection: View {
    @ObservedObject var doc: StateDoc
    let title: String
    let path: [String]
    var keyPlaceholder = "key"
    var valuePlaceholder = "value"
    /// Text <-> stored value.
    var encode: (String) -> Any? = { $0 }
    var decode: (Any?) -> String = StateDoc.text
    /// What a derived State stores to delete an inherited entry (nil: cannot).
    var tombstone: Any? = NSNull()

    var body: some View {
        let own = (doc.get(path) as? [String: Any]) ?? [:]
        let inh = (doc.inh(path) as? [String: Any]) ?? [:]
        EditSection(title: title, marked: !own.isEmpty) {
            ForEach(own.keys.sorted(), id: \.self) { k in
                HStack(spacing: 6) {
                    Circle().fill(T.accent).frame(width: 6, height: 6)
                    Text(k).font(T.mono).lineLimit(1).frame(width: 90, alignment: .leading)
                    if own[k] is NSNull {
                        Text("removed").font(T.xs).foregroundStyle(T.warnInk)
                        Spacer()
                    } else {
                        MiniField(placeholder: valuePlaceholder, text: Binding(get: { decode(own[k]) }, set: { v in doc.set(path + [k], encode(v)) }))
                    }
                    ResetButton(shown: true, inherits: inh[k] != nil) { doc.set(path + [k], nil) }
                }
            }
            ForEach(inh.keys.sorted().filter { own[$0] == nil }, id: \.self) { k in
                InheritedRow(text: "\(k) = \(decode(inh[k]))", actions: [("Override", { doc.set(path + [k], inh[k]) })] + (tombstone != nil ? [("Remove", { doc.set(path + [k], tombstone) })] : []))
            }
            AddRow(keyPlaceholder: keyPlaceholder) { k in doc.set(path + [k], encode("")) }
        }
    }
}

struct AddRow: View {
    let keyPlaceholder: String
    let add: (String) -> Void
    @State private var key = ""
    var body: some View {
        HStack(spacing: 6) {
            MiniField(placeholder: "Add \(keyPlaceholder)", text: $key)
            Button { if !key.isEmpty { add(key); key = "" } } label: { Image(systemName: "plus") }.buttonStyle(.shellSmall)
        }
    }
}

// MARK: Network

struct NetworkSection: View {
    @ObservedObject var doc: StateDoc
    var body: some View {
        let own = doc.mocks
        let ownKeys = Set(own.map(StateDoc.mockKey))
        let inherited = (doc.inh(["network"]) as? [[String: Any]] ?? []).filter { !ownKeys.contains(StateDoc.mockKey($0)) && ($0["off"] as? Bool) != true }
        EditSection(title: "Network mocks", marked: !own.isEmpty) {
            ForEach(own.indices, id: \.self) { i in
                MockRow(doc: doc, index: i)
            }
            ForEach(inherited.indices, id: \.self) { i in
                let m = inherited[i]
                InheritedRow(text: doc.describe(mock: m), actions: [
                    ("Override", { doc.mocks = doc.mocks + [m] }),
                    ("Off", { doc.mocks = doc.mocks + [["match": m["match"] ?? [:], "off": true]] }),
                ])
            }
            Button { doc.mocks = doc.mocks + [["match": ["method": "GET", "url": "/api/"], "respond": ["status": 200, "json": []]]] } label: {
                Label("Add mock", systemImage: "plus").font(T.xs)
            }.buttonStyle(.shellSmall)
        }
    }
}

private struct MockRow: View {
    @ObservedObject var doc: StateDoc
    let index: Int
    var body: some View {
        let mocks = doc.mocks
        if index < mocks.count {
            let m = mocks[index]
            let match = m["match"] as? [String: Any] ?? [:]
            let respond = m["respond"] as? [String: Any] ?? [:]
            let off = (m["off"] as? Bool) == true
            let mode = off ? "off" : m["fail"] != nil ? "fail" : m["hold"] != nil ? "hold" : "respond"
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 5) {
                    Circle().fill(T.accent).frame(width: 6, height: 6)
                    MiniField(placeholder: "GET", text: Binding(get: { match["method"] as? String ?? "" }, set: { v in edit { $0["match"] = merge(match, "method", v.isEmpty ? nil : v.uppercased()) } }), width: 52)
                    MiniField(placeholder: "/api/items", text: Binding(get: { match["url"] as? String ?? "" }, set: { v in edit { $0["match"] = merge(match, "url", v) } }))
                    Button { doc.mocks = mocks.enumerated().filter { $0.offset != index }.map(\.element) } label: { Image(systemName: "trash").font(.system(size: 11)) }.buttonStyle(.plain).foregroundStyle(T.muted)
                }
                HStack(spacing: 5) {
                    Picker("", selection: Binding(get: { mode }, set: { setMode($0) })) {
                        Text("Respond").tag("respond"); Text("Fail").tag("fail"); Text("Hold").tag("hold"); Text("Off").tag("off")
                    }.labelsHidden().pickerStyle(.segmented).frame(width: 190)
                    MiniField(placeholder: "delay ms", text: Binding(get: { (m["delay_ms"] as? NSNumber).map { "\($0.intValue)" } ?? "" }, set: { v in edit { $0["delay_ms"] = Int(v) } }), width: 62)
                }
                switch mode {
                case "respond":
                    HStack(spacing: 5) {
                        MiniField(placeholder: "status", text: Binding(get: { (respond["status"] as? NSNumber).map { "\($0.intValue)" } ?? "" }, set: { v in edit { $0["respond"] = merge(respond, "status", Int(v)) } }), width: 52)
                        MiniField(placeholder: "JSON body, or text", text: Binding(get: { respond["json"] != nil ? StateDoc.jsonText(respond["json"]) : (respond["body"] as? String ?? "") }, set: { v in
                            var r = respond
                            r["json"] = nil; r["body"] = nil
                            if v.isEmpty {} else if let d = v.data(using: .utf8), let j = try? JSONSerialization.jsonObject(with: d, options: .fragmentsAllowed), !(j is NSNull && v != "null") { r["json"] = j } else { r["body"] = v }
                            edit { $0["respond"] = r }
                        }))
                    }
                case "fail": MiniField(placeholder: "Failed, ConnectionRefused, TimedOut…", text: Binding(get: { m["fail"] as? String ?? "" }, set: { v in edit { $0["fail"] = v.isEmpty ? "Failed" : v } }))
                case "hold": MiniField(placeholder: "name (never answers: a loading State)", text: Binding(get: { m["hold"] as? String ?? "" }, set: { v in edit { $0["hold"] = v.isEmpty ? "hold" : v } }))
                default: Text("Turns off the inherited mock with this pattern.").font(T.xxs).foregroundStyle(T.muted)
                }
            }
            .padding(7).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
        }
    }

    private func merge(_ d: [String: Any], _ k: String, _ v: Any?) -> [String: Any] { var d = d; d[k] = v; return d }

    private func edit(_ f: (inout [String: Any]) -> Void) {
        var all = doc.mocks
        guard index < all.count else { return }
        f(&all[index])
        doc.mocks = all
    }

    private func setMode(_ mode: String) {
        edit { m in
            m["off"] = nil; m["fail"] = nil; m["hold"] = nil
            switch mode {
            case "off": m["off"] = true; m["respond"] = nil
            case "fail": m["fail"] = "Failed"; m["respond"] = nil
            case "hold": m["hold"] = "hold"; m["respond"] = nil
            default: if m["respond"] == nil { m["respond"] = ["status": 200, "json": []] }
            }
        }
    }
}

// MARK: Storage and auth

struct StorageSection: View {
    @ObservedObject var doc: StateDoc
    var body: some View {
        EditSection(title: "Storage and auth", marked: doc.has(["storage"]) || doc.has(["auth"])) {
            MapSection(doc: doc, title: "localStorage", path: ["storage", "localStorage"])
            MapSection(doc: doc, title: "sessionStorage", path: ["storage", "sessionStorage"])
            cookieList
            authRow
        }
    }

    private var cookieList: some View {
        let own = doc.cookies
        let ownNames = Set(own.compactMap { $0["name"] as? String })
        let inherited = (doc.inh(["storage", "cookies"]) as? [[String: Any]] ?? []).filter { !ownNames.contains($0["name"] as? String ?? "") && ($0["remove"] as? Bool) != true }
        return VStack(alignment: .leading, spacing: 5) {
            Text("Cookies").font(T.xxs).foregroundStyle(T.muted)
            ForEach(own.indices, id: \.self) { i in
                HStack(spacing: 5) {
                    Circle().fill(T.accent).frame(width: 6, height: 6)
                    Text(own[i]["name"] as? String ?? "").font(T.mono).frame(width: 80, alignment: .leading).lineLimit(1)
                    if (own[i]["remove"] as? Bool) == true { Text("removed").font(T.xs).foregroundStyle(T.warnInk); Spacer() }
                    else { MiniField(placeholder: "value", text: Binding(get: { doc.cookies[safe: i]?["value"] as? String ?? "" }, set: { v in var c = doc.cookies; if i < c.count { c[i]["value"] = v; doc.cookies = c } })) }
                    ResetButton(shown: true, inherits: false) { doc.cookies = own.enumerated().filter { $0.offset != i }.map(\.element) }
                }
            }
            ForEach(inherited.indices, id: \.self) { i in
                let c = inherited[i]
                InheritedRow(text: "\(c["name"] as? String ?? "") = \(c["value"] as? String ?? "")", actions: [("Override", { doc.cookies = doc.cookies + [c] }), ("Remove", { doc.cookies = doc.cookies + [["name": c["name"] ?? "", "remove": true]] })])
            }
            AddRow(keyPlaceholder: "cookie") { n in doc.cookies = doc.cookies + [["name": n, "value": ""]] }
        }
    }

    private var authRow: some View {
        let own = doc.get(["auth"]) as? [String: Any]
        let inh = doc.inh(["auth"]) as? [String: Any]
        let kind = own?["kind"] as? String
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Circle().fill(own != nil ? T.accent : Color.clear).frame(width: 6, height: 6)
                Text("Login").font(T.xs).foregroundStyle(own != nil ? T.ink : T.muted).frame(width: 100, alignment: .leading)
                Menu {
                    Button(inh != nil ? "Inherit (\(inh?["name"] as? String ?? inh?["kind"] as? String ?? "login"))" : "Not set") { doc.set(["auth"], nil) }
                    Button("Signed out") { doc.set(["auth"], ["kind": "none"]) }
                    Button("Named login") { doc.set(["auth"], ["kind": "login", "name": "user", "route": "/login", "steps": [] as [Any]]) }
                } label: {
                    Text(kind == "none" ? "Signed out" : kind == "login" ? "Named login" : kind == "cookies" ? "Cookie session" : (inh != nil ? "inherited" : "not set")).font(T.xs).foregroundStyle(own != nil ? T.ink : T.faint)
                }.menuStyle(.borderlessButton).fixedSize()
                Spacer()
                ResetButton(shown: own != nil, inherits: inh != nil) { doc.set(["auth"], nil) }
            }
            if kind == "login" {
                FieldRow(doc: doc, label: "Name", path: ["auth", "name"])
                FieldRow(doc: doc, label: "Login page", path: ["auth", "route"], placeholder: "/login")
                Text("Its steps are run once before the route loads. Edit them as JSON in the State's file.").font(T.xxs).foregroundStyle(T.faint)
            }
        }
    }
}

extension Array {
    subscript(safe i: Int) -> Element? { indices.contains(i) ? self[i] : nil }
}

// MARK: Environment

struct EnvironmentSection: View {
    @ObservedObject var doc: StateDoc
    var body: some View {
        let e = ["environment"]
        EditSection(title: "Environment", marked: doc.has(e)) {
            ChoiceRow(doc: doc, label: "Colour scheme", path: e + ["color_scheme"], choices: ["light", "dark"])
            FieldRow(doc: doc, label: "Locale", path: e + ["locale"], placeholder: "en-US")
            FieldRow(doc: doc, label: "Time zone", path: e + ["time_zone"], placeholder: "Europe/Ljubljana")
            FieldRow(doc: doc, label: "Frozen clock", path: e + ["frozen_clock"], placeholder: "2031-05-06T07:08:09Z")
            ChoiceRow(doc: doc, label: "Reduced motion", path: e + ["reduced_motion"], choices: ["true", "false"])
            FieldRow(doc: doc, label: "Latitude", path: e + ["geolocation", "latitude"], placeholder: "46.05", number: true)
            FieldRow(doc: doc, label: "Longitude", path: e + ["geolocation", "longitude"], placeholder: "14.50", number: true)
            FieldRow(doc: doc, label: "Viewport w", path: e + ["viewport", "width"], placeholder: "1280", number: true)
            FieldRow(doc: doc, label: "Viewport h", path: e + ["viewport", "height"], placeholder: "900", number: true)
            MapSection(doc: doc, title: "Permissions", path: e + ["permissions"], keyPlaceholder: "permission", valuePlaceholder: "granted, denied, prompt", tombstone: nil)
        }
    }
}

// MARK: UI

struct UISection: View {
    @ObservedObject var doc: StateDoc
    var body: some View {
        let ui = ["ui"]
        EditSection(title: "UI", marked: doc.has(ui)) {
            Button { capture() } label: { Label("Capture from frame", systemImage: "camera.viewfinder").font(T.xs) }
                .buttonStyle(.shellSmall)
                .disabled(doc.controller.frame(showing: doc.id) == nil)
                .help("Fills the form values and the scroll position from the page a frame of this State shows now")
            MapSection(doc: doc, title: "Form values", path: ui + ["forms"], keyPlaceholder: "selector (#q)",
                       encode: { (t: String) -> Any? in ChoiceRow.value(t) })
            MapSection(doc: doc, title: "Forced pseudo-states", path: ui + ["pseudo"], keyPlaceholder: "selector (#b)", valuePlaceholder: "hover, focus, active",
                       encode: { $0.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty } },
                       tombstone: [] as [Any])
            MapSection(doc: doc, title: "Scroll", path: ui + ["scroll"], keyPlaceholder: "window or selector", valuePlaceholder: "x, y",
                       encode: { t in let p = t.split(separator: ",").map { Double($0.trimmingCharacters(in: .whitespaces)) ?? 0 }; return ["x": p.first ?? 0, "y": p.count > 1 ? p[1] : 0] },
                       decode: { v in let d = v as? [String: Any]; return "\(StateDoc.text(d?["x"])), \(StateDoc.text(d?["y"]))" }, tombstone: nil)
            dialogs
        }
    }

    private var dialogs: some View {
        let own = doc.dialogs
        let ownSel = Set(own.compactMap { $0["selector"] as? String })
        let inherited = (doc.inh(["ui", "dialogs"]) as? [[String: Any]] ?? []).filter { !ownSel.contains($0["selector"] as? String ?? "") && ($0["open"] as? Bool) != false }
        return VStack(alignment: .leading, spacing: 5) {
            Text("Open dialogs").font(T.xxs).foregroundStyle(T.muted)
            ForEach(own.indices, id: \.self) { i in
                HStack(spacing: 5) {
                    Circle().fill(T.accent).frame(width: 6, height: 6)
                    Text(own[i]["selector"] as? String ?? "").font(T.mono).lineLimit(1)
                    Text((own[i]["open"] as? Bool) == false ? "closed" : (own[i]["modal"] as? Bool) == false ? "show()" : "showModal()").font(T.xxs).foregroundStyle(T.muted)
                    Spacer()
                    ResetButton(shown: true, inherits: false) { doc.dialogs = own.enumerated().filter { $0.offset != i }.map(\.element) }
                }
            }
            ForEach(inherited.indices, id: \.self) { i in
                let d = inherited[i]
                InheritedRow(text: "\(d["selector"] as? String ?? "") open", actions: [("Close", { doc.dialogs = doc.dialogs + [["selector": d["selector"] ?? "", "open": false]] })])
            }
            AddRow(keyPlaceholder: "dialog (#dlg)") { s in doc.dialogs = doc.dialogs + [["selector": s]] }
        }
    }

    private func capture() {
        guard let frame = doc.controller.frame(showing: doc.id) else { return }
        doc.controller.capture(from: frame, into: doc.id) { found in
            if let forms = found["forms"] as? [String: Any] { for (k, v) in forms { doc.set(["ui", "forms", k], v) } }
            if let s = found["scroll"] as? [String: Any], ((s["x"] as? NSNumber)?.doubleValue ?? 0) != 0 || ((s["y"] as? NSNumber)?.doubleValue ?? 0) != 0 { doc.set(["ui", "scroll", "window"], s) }
        }
    }
}

// MARK: Steps

struct StepsSection: View {
    @ObservedObject var doc: StateDoc
    private static let kinds = ["click", "fill", "press", "wait", "hover", "check", "uncheck", "type", "goto"]
    var body: some View {
        let own = doc.steps
        let inherited = doc.inh(["steps"]) as? [[String: Any]] ?? []
        EditSection(title: "Steps", marked: !own.isEmpty) {
            ForEach(inherited.indices, id: \.self) { i in
                InheritedRow(text: "\(i + 1). \(describe(inherited[i])) (inherited, runs first)")
            }
            ForEach(own.indices, id: \.self) { i in StepRow(doc: doc, index: i, number: inherited.count + i + 1) }
            Menu {
                ForEach(Self.kinds, id: \.self) { k in Button(k.capitalized) { doc.steps = doc.steps + [newStep(k)] } }
            } label: { Label("Add step", systemImage: "plus").font(T.xs) }.menuStyle(.borderlessButton).fixedSize()
        }
    }

    private func newStep(_ kind: String) -> [String: Any] {
        switch kind {
        case "press": return ["do": kind, "key": "Enter"]
        case "type": return ["do": kind, "text": ""]
        case "goto": return ["do": kind, "route": "/"]
        case "wait": return ["do": kind, "ms": 500]
        case "fill": return ["do": kind, "target": ["role": "textbox", "name": ""], "value": ""]
        default: return ["do": kind, "target": ["role": "button", "name": ""]]
        }
    }

    private func describe(_ s: [String: Any]) -> String {
        let t = s["target"] as? [String: Any] ?? [:]
        let target = t.keys.sorted().map { "\($0)=\(StateDoc.text(t[$0]))" }.joined(separator: " ")
        return "\(s["do"] as? String ?? "?") \(target)\(s["key"].map { " " + StateDoc.text($0) } ?? "")\(s["value"].map { " ← " + StateDoc.text($0) } ?? "")"
    }
}

private struct StepRow: View {
    @ObservedObject var doc: StateDoc
    let index: Int
    let number: Int
    var body: some View {
        let steps = doc.steps
        if index < steps.count {
            let s = steps[index]
            let kind = s["do"] as? String ?? ""
            let target = s["target"] as? [String: Any]
            let targetKey = ["role", "text", "label", "css", "test_id"].first { target?[$0] != nil } ?? "role"
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 5) {
                    Circle().fill(T.accent).frame(width: 6, height: 6)
                    Text("\(number). \(kind)").font(.system(size: 12, weight: .medium))
                    Spacer()
                    arrow("chevron.up", -1); arrow("chevron.down", 1)
                    Button { doc.steps = steps.enumerated().filter { $0.offset != index }.map(\.element) } label: { Image(systemName: "trash").font(.system(size: 11)) }.buttonStyle(.plain).foregroundStyle(T.muted)
                }
                if target != nil {
                    HStack(spacing: 5) {
                        Picker("", selection: Binding(get: { targetKey }, set: { k in
                            let v = StateDoc.text(target?[targetKey])
                            edit { $0["target"] = [k: v] }
                        })) { ForEach(["role", "text", "label", "css", "test_id"], id: \.self) { Text($0).tag($0) } }.labelsHidden().frame(width: 80)
                        MiniField(placeholder: targetKey == "role" ? "button" : "value", text: Binding(get: { StateDoc.text(target?[targetKey]) }, set: { v in var t = target ?? [:]; t[targetKey] = v; edit { $0["target"] = t } }))
                        if targetKey == "role" {
                            MiniField(placeholder: "name", text: Binding(get: { StateDoc.text(target?["name"]) }, set: { v in var t = target ?? [:]; t["name"] = v.isEmpty ? nil : v; edit { $0["target"] = t } }))
                        }
                    }
                }
                switch kind {
                case "fill": MiniField(placeholder: "value", text: Binding(get: { StateDoc.text(s["value"]) }, set: { v in edit { $0["value"] = v } }))
                case "press": MiniField(placeholder: "Enter, Tab, Control+a", text: Binding(get: { StateDoc.text(s["key"]) }, set: { v in edit { $0["key"] = v } }))
                case "type": MiniField(placeholder: "text", text: Binding(get: { StateDoc.text(s["text"]) }, set: { v in edit { $0["text"] = v } }))
                case "goto": MiniField(placeholder: "/route", text: Binding(get: { StateDoc.text(s["route"]) }, set: { v in edit { $0["route"] = v } }))
                case "wait": MiniField(placeholder: "ms", text: Binding(get: { StateDoc.text(s["ms"]) }, set: { v in edit { $0["ms"] = Int(v) } }), width: 80)
                default: EmptyView()
                }
            }
            .padding(7).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
        }
    }

    private func arrow(_ name: String, _ d: Int) -> some View {
        Button {
            var all = doc.steps
            guard all.indices.contains(index + d) else { return }
            all.swapAt(index, index + d)
            doc.steps = all
        } label: { Image(systemName: name).font(.system(size: 10)) }.buttonStyle(.plain).foregroundStyle(T.muted)
    }

    private func edit(_ f: (inout [String: Any]) -> Void) {
        var all = doc.steps
        guard index < all.count else { return }
        f(&all[index])
        doc.steps = all
    }
}
