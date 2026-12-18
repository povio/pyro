import SwiftUI

struct BriefForm: Equatable {
    var title = ""
    var problem = ""
    var criteria: [(text: String, done: Bool)] = []
    var outOfScope: [String] = []
    var links: [String] = []
    var extra: [(title: String, lines: [String])] = []

    static func == (a: BriefForm, b: BriefForm) -> Bool { a.markdown == b.markdown }

    init() {}
    init(_ j: J) {
        title = j["title"].s; problem = j["problem"].s
        criteria = j["criteria"].a.map { ($0["text"].s, $0["done"].b) }
        outOfScope = j["out_of_scope"].a.map(\.s); links = j["links"].a.map(\.s)
        extra = j["extra"].a.map { ($0["title"].s, $0["lines"].a.map(\.s)) }
    }

    var markdown: String {
        var m = "# \(title)\n"
        func sec(_ t: String, _ body: String) { if !body.isEmpty { m += "\n## \(t)\n\(body)" } }
        sec("Problem", problem.isEmpty ? "" : problem + "\n")
        sec("Acceptance criteria", criteria.filter { !$0.text.isEmpty }.map { "- [\($0.done ? "x" : " ")] \($0.text)\n" }.joined())
        sec("Out of scope", outOfScope.filter { !$0.isEmpty }.map { "- \($0)\n" }.joined())
        sec("Links", links.filter { !$0.isEmpty }.map { "- \($0)\n" }.joined())
        for e in extra { sec(e.title, e.lines.map { $0 + "\n" }.joined()) }
        return m
    }
}

/// `brief.md` as a form: problem, acceptance criteria, out of scope, links to States and flows; synced with the card.
struct BriefTab: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let key: String
    @State private var form = BriefForm()
    @State private var loaded = BriefForm()
    @State private var confirmSync = false
    @State private var result: String?
    private var hasCard: Bool { boards.hasCard(key) }

    var body: some View {
        ScrollView {
            if !boards.brief.exists {
                Text(boards.workspace(of: key) == nil ? "Start work on this card to get a brief." : hasCard ? "No brief yet. Sync with the card to seed it." : "No brief yet. Write what this work is for and how you will know it is done.").font(T.sm).foregroundStyle(T.muted).padding(30)
                if boards.workspace(of: key) != nil {
                    if hasCard { Button("Sync with card") { Task { _ = await boards.syncBrief() } }.buttonStyle(.shell) }
                    else { Button("Start a brief") { Task { await boards.saveBrief("# \(boards.workspace(of: key)?.title ?? key)\n\n## Acceptance criteria\n- [ ] \n") } }.buttonStyle(.shellPrimary) }
                }
            } else {
                VStack(alignment: .leading, spacing: 16) {
                    HStack {
                        Text(form.title).font(.system(size: 16, weight: .semibold))
                        Spacer()
                        if let r = result { Text(r).font(T.xs).foregroundStyle(T.muted) }
                        Button("Save") { Task { await boards.saveBrief(form.markdown); result = "Saved to brief.md" } }.buttonStyle(.shell).disabled(form == loaded)
                        if hasCard { Button("Sync with card") { confirmSync = true }.buttonStyle(.shellPrimary) }
                    }
                    field("Problem") { TextEditor(text: $form.problem).font(T.sm).scrollContentBackground(.hidden).frame(minHeight: 70).padding(6).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line)) }
                    field("Acceptance criteria  (\(form.criteria.filter(\.done).count) of \(form.criteria.count))") {
                        ForEach(form.criteria.indices, id: \.self) { i in
                            HStack {
                                Toggle("", isOn: Binding(get: { form.criteria[i].done }, set: { form.criteria[i].done = $0 })).labelsHidden()
                                TextField("Criterion", text: Binding(get: { form.criteria[i].text }, set: { form.criteria[i].text = $0 })).textFieldStyle(.roundedBorder)
                                Button { form.criteria.remove(at: i) } label: { Image(systemName: "minus.circle") }.buttonStyle(.shellGhost)
                            }
                        }
                        Button("Add criterion") { form.criteria.append(("", false)) }.buttonStyle(.shellSmall)
                    }
                    list("Out of scope", $form.outOfScope)
                    field("Links to States and flows") {
                        ForEach(form.links.indices, id: \.self) { i in
                            HStack { TextField("state:pricing-annual or flow:checkout", text: Binding(get: { form.links[i] }, set: { form.links[i] = $0 })).textFieldStyle(.roundedBorder).font(T.mono)
                                Button { form.links.remove(at: i) } label: { Image(systemName: "minus.circle") }.buttonStyle(.shellGhost) }
                        }
                        Menu("Link a State or flow") {
                            let states = (model.design?.states.states ?? []).map(\.id), flows = (model.design?.states.flows.list ?? []).map(\.id)
                            if !states.isEmpty { Section("States") { ForEach(states, id: \.self) { n in Button(n) { form.links.append("state:\(n)") } } } }
                            if !flows.isEmpty { Section("Flows") { ForEach(flows, id: \.self) { n in Button(n) { form.links.append("flow:\(n)") } } } }
                            Button("Type one") { form.links.append("") }
                        }.menuStyle(.borderlessButton).fixedSize()
                    }
                }.padding(20).frame(maxWidth: 780, alignment: .leading).frame(maxWidth: .infinity)
            }
        }
        .onChange(of: boards.brief["markdown"].s) { _, _ in reset() }
        .onAppear { reset() }
        .alert("Sync the brief with the card?", isPresented: $confirmSync) {
            Button("Sync") { Task { if form != loaded { await boards.saveBrief(form.markdown) }; result = await boards.syncBrief() } }
            Button("Cancel", role: .cancel) {}
        } message: { Text("If the brief changed here, the card's description on Boards is replaced by it. If the card changed, the brief takes the card's text. When both changed you choose.") }
        .sheet(isPresented: Binding(get: { boards.syncConflict != nil }, set: { if !$0 { boards.syncConflict = nil } })) {
            if let c = boards.syncConflict {
                DialogFrame(title: "The brief and the card both changed", width: 700) {
                    HStack(alignment: .top, spacing: 12) {
                        column("Mine (brief.md)", c.ours); column("Theirs (the card)", c.theirs)
                    }
                } buttons: {
                    Button("Keep mine") { Task { await boards.resolveBrief("mine") } }.buttonStyle(.shellPrimary)
                    Button("Take theirs") { Task { await boards.resolveBrief("theirs") } }.buttonStyle(.shell)
                    Button("Cancel") { boards.syncConflict = nil }.buttonStyle(.shellGhost)
                }
            }
        }
    }

    private func reset() { let f = BriefForm(boards.brief["brief"]); form = f; loaded = f }
    private func column(_ t: String, _ body: String) -> some View {
        VStack(alignment: .leading, spacing: 4) { Text(t).font(T.xs).foregroundStyle(T.muted); ScrollView { Text(body).font(T.mono).frame(maxWidth: .infinity, alignment: .leading) }.frame(height: 220).padding(8).background(RoundedRectangle(cornerRadius: 6).fill(T.field)) }.frame(maxWidth: .infinity)
    }
    private func field<C: View>(_ t: String, @ViewBuilder _ c: () -> C) -> some View { VStack(alignment: .leading, spacing: 6) { Text(t).font(.system(size: 12, weight: .semibold)).foregroundStyle(T.muted); c() } }
    private func list(_ t: String, _ b: Binding<[String]>) -> some View {
        field(t) {
            ForEach(b.wrappedValue.indices, id: \.self) { i in
                HStack { TextField("Item", text: Binding(get: { b.wrappedValue[i] }, set: { b.wrappedValue[i] = $0 })).textFieldStyle(.roundedBorder)
                    Button { b.wrappedValue.remove(at: i) } label: { Image(systemName: "minus.circle") }.buttonStyle(.shellGhost) }
            }
            Button("Add") { b.wrappedValue.append("") }.buttonStyle(.shellSmall)
        }
    }
}
