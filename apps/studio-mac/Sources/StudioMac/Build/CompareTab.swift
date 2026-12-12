import SwiftUI

/// Now, Planned, Built per plan change, and the drift both ways.
struct CompareTab: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let key: String

    private var changes: [J] { boards.plan["changes"].a }
    private func verdict(_ id: String) -> J { boards.compare["verdicts"].a.first { $0["id"].s == id } ?? J(nil) }

    var body: some View {
        ScrollView {
            if !boards.compare.exists {
                Text(boards.plan.exists ? "Compare needs a workspace." : "Make a plan first; Compare sets it against what was built.").font(T.sm).foregroundStyle(T.muted).padding(30)
            } else {
                VStack(alignment: .leading, spacing: 14) {
                    HStack {
                        Text("\(boards.compare["done"].i) of \(boards.compare["total"].i) planned changes built").font(.system(size: 14, weight: .semibold))
                        Spacer()
                    }
                    HStack(alignment: .top, spacing: 0) {
                        head("Now", 150); head("Planned", 300); head("Built", 300)
                    }
                    ForEach(changes, id: \.id) { c in
                        let v = verdict(c["id"].s)
                        HStack(alignment: .top, spacing: 0) {
                            VStack(alignment: .leading, spacing: 4) { status(v["detected"].s); Text(v["declared"].s != v["detected"].s ? "plan says \(word(v["declared"].s))" : "").font(T.xxs).foregroundStyle(T.faint) }.frame(width: 150, alignment: .leading)
                            VStack(alignment: .leading, spacing: 3) { HStack { Pill(text: c["kind"].s); Text(c["target"].s).font(T.mono) }; Text(c["description"].s).font(T.xs).foregroundStyle(T.muted) }.frame(width: 300, alignment: .leading)
                            VStack(alignment: .leading, spacing: 3) {
                                ForEach(v["commits"].a.map(\.s), id: \.self) { Pill(text: String($0.prefix(8)), mono: true, icon: "arrow.triangle.branch") }
                                ForEach(v["files"].a.map(\.s), id: \.self) { Text($0).font(T.mono).foregroundStyle(T.muted) }
                                ForEach(v["reasons"].a.map(\.s), id: \.self) { Text($0).font(T.xxs).foregroundStyle(T.faint) }
                                if v["commits"].a.isEmpty && v["files"].a.isEmpty { Text("Nothing built yet").font(T.xs).foregroundStyle(T.faint) }
                            }.frame(width: 300, alignment: .leading)
                        }.padding(10).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
                    }
                    Text("Drift").font(.system(size: 14, weight: .semibold)).padding(.top, 8)
                    HStack(alignment: .top, spacing: 14) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("BUILT, NOT PLANNED").font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint)
                            ForEach(boards.compare["extra"].a, id: \.id) { x in
                                HStack { Image(systemName: "plus.circle").foregroundStyle(T.warnInk); VStack(alignment: .leading) { Text(x["path"].s).font(T.mono); Text(x["reason"].s).font(T.xxs).foregroundStyle(T.muted) }
                                    Spacer(); Button("Add to plan") { Task { await addToPlan(x) } }.buttonStyle(.shellSmall) }
                                    .padding(8).background(RoundedRectangle(cornerRadius: 7).fill(T.warnSoft)).overlay(RoundedRectangle(cornerRadius: 7).stroke(T.warnLine))
                            }
                            if boards.compare["extra"].a.isEmpty { Text("Nothing was built outside the plan.").font(T.xs).foregroundStyle(T.muted) }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                        VStack(alignment: .leading, spacing: 6) {
                            Text("PLANNED, NOT BUILT").font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint)
                            ForEach(boards.compare["missing"].a.map(\.s), id: \.self) { id in
                                let c = changes.first { $0["id"].s == id } ?? J(nil)
                                HStack { Image(systemName: "circle.dashed").foregroundStyle(T.blueInk); VStack(alignment: .leading) { Text(c["target"].s).font(T.mono); Text(c["description"].s).font(T.xxs).foregroundStyle(T.muted) }; Spacer() }
                                    .padding(8).background(RoundedRectangle(cornerRadius: 7).fill(T.blueSoft)).overlay(RoundedRectangle(cornerRadius: 7).stroke(T.blueLine))
                            }
                            if boards.compare["missing"].a.isEmpty { Text("Everything planned is built.").font(T.xs).foregroundStyle(T.muted) }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }.padding(20).frame(maxWidth: 900, alignment: .leading).frame(maxWidth: .infinity)
            }
        }
    }

    private func head(_ t: String, _ w: CGFloat) -> some View { Text(t.uppercased()).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint).frame(width: w, alignment: .leading).padding(.horizontal, 10) }
    private func word(_ s: String) -> String { s == "built" ? "Built" : s == "in_progress" ? "In progress" : "Planned" }
    private func status(_ s: String) -> some View { Pill(text: word(s), tone: s == "built" ? .ok : s == "in_progress" ? .warn : .neutral, icon: s == "built" ? "checkmark.circle.fill" : s == "in_progress" ? "circle.lefthalf.filled" : "circle.dashed") }

    private func addToPlan(_ x: J) async {
        var plan = boards.plan.v as? [String: Any] ?? [:]
        var ch = plan["changes"] as? [Any] ?? []
        let path = x["path"].s
        ch.append(["id": "c\(ch.count + 1)", "kind": path.contains("/api/") ? "api" : "component", "target": path, "description": x["reason"].s, "status": "built", "commits": [], "states": [], "criteria": [], "effects": []])
        plan["changes"] = ch
        await boards.savePlan(plan)
    }
}
