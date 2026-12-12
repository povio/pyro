import SwiftUI

/// Build: the work items on the left, the selected item's Chat, Brief, Plan, Compare and Map on the right.
struct BuildView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel

    var body: some View {
        VStack(spacing: 0) {
            if !boards.online { OfflineBanner(message: boards.offlineMessage) }
            if !boards.signedIn { SignInState(boards: boards) }
            else if !boards.isLinked { LinkBoardState(boards: boards) }
            else {
                HStack(spacing: 0) {
                    WorkList(model: model, boards: boards).frame(width: 290)
                    Divider().overlay(T.line)
                    if let k = boards.selected { ItemDetail(model: model, boards: boards, key: k) }
                    else { Text("Pick a work item, or start work on a card from Overview.").font(T.sm).foregroundStyle(T.muted).frame(maxWidth: .infinity, maxHeight: .infinity) }
                }
            }
        }
        .task(id: model.projectId) { await boards.load() }
    }
}

struct WorkList: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    @State private var query = ""

    private var withWork: [J] { boards.items.filter { $0["workspace"].exists && match($0) } }
    private var others: [J] {
        let have = Set(boards.items.map { $0["key"].s })
        return boards.overview["cards"].a.filter { $0["mine"].b && !have.contains($0["key"].s) && match($0) }
    }
    private func match(_ c: J) -> Bool { query.isEmpty || c["key"].s.localizedCaseInsensitiveContains(query) || c["title"].s.localizedCaseInsensitiveContains(query) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 5) { Image(systemName: "magnifyingglass").foregroundStyle(T.faint); TextField("Search work", text: $query).textFieldStyle(.plain).font(T.sm) }
                .padding(.horizontal, 8).frame(height: 28).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line)).padding(10)
            ScrollView {
                VStack(alignment: .leading, spacing: 4) {
                    section("WORK IN PROGRESS", withWork)
                    section("MY CARDS", others)
                }.padding(.horizontal, 10)
            }
        }.background(T.bg)
    }

    @ViewBuilder private func section(_ title: String, _ rows: [J]) -> some View {
        if !rows.isEmpty {
            Text(title).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint).padding(.top, 8).padding(.bottom, 2)
            ForEach(rows, id: \.id) { r in
                let k = r["key"].s
                Button { Task { await boards.open(card: k) } } label: {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack { Text(k).font(T.mono).foregroundStyle(T.accentInk); Spacer(); Text(r["column"].s).font(T.xxs).foregroundStyle(T.muted) }
                        Text(r["title"].s).font(T.sm).lineLimit(2).multilineTextAlignment(.leading)
                        if r["plan"].exists { Text("Plan \(r["plan"][0].i) of \(r["plan"][1].i) built").font(T.xxs).foregroundStyle(T.muted) }
                    }
                    .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                    .background(RoundedRectangle(cornerRadius: 7).fill(boards.selected == k ? T.press : Color.clear))
                    .overlay(RoundedRectangle(cornerRadius: 7).stroke(boards.selected == k ? T.lineStrong : Color.clear))
                }.buttonStyle(.plain)
            }
        }
    }
}

struct ItemDetail: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let key: String

    private var card: J { boards.overview["cards"].a.first { $0["key"].s == key } ?? J(nil) }
    private var item: J { boards.items.first { $0["key"].s == key } ?? J(nil) }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text(key).font(T.mono).foregroundStyle(T.accentInk)
                Text(card["title"].s.isEmpty ? item["title"].s : card["title"].s).font(.system(size: 15, weight: .semibold)).lineLimit(1)
                Pill(text: card["column"].s)
                Spacer()
                if boards.workspace(of: key) == nil { Button("Start work") { Task { await boards.startWork(card: key) } }.buttonStyle(.shellPrimary) }
                else if let w = boards.workspace(of: key) {
                    Button("Open in Design") { Task { await model.select(w); model.tab = .design } }.buttonStyle(.shell)
                }
            }.padding(.horizontal, 16).padding(.vertical, 10)
            HStack(spacing: 2) {
                ForEach(BuildTab.allCases) { t in
                    Button { boards.tab = t } label: {
                        Text(t.rawValue).font(.system(size: 12.5, weight: .medium)).padding(.horizontal, 12).padding(.vertical, 5)
                            .foregroundStyle(boards.tab == t ? T.ink : T.muted)
                            .background(RoundedRectangle(cornerRadius: 6).fill(boards.tab == t ? T.press : Color.clear))
                    }.buttonStyle(.plain)
                }
                Spacer()
            }.padding(.horizontal, 12).padding(.bottom, 8)
            Divider().overlay(T.line)
            Group {
                switch boards.tab {
                case .chat: ChatTab(model: model, boards: boards, key: key, card: card)
                case .brief: BriefTab(model: model, boards: boards, key: key)
                case .plan: PlanTab(model: model, boards: boards, key: key)
                case .compare: CompareTab(model: model, boards: boards, key: key)
                case .map: MapTab(model: model, boards: boards)
                }
            }
        }
        .task(id: key) { await boards.loadItem(key) }
    }
}
