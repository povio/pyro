import SwiftUI

/// Overview: the linked board's cards joined with Studio's state, "Waiting for you" first.
struct OverviewView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    /// Redraws the list when a thread's request opens or closes.
    @State private var threadTick = 0

    var body: some View {
        VStack(spacing: 0) {
            if boards.isLinked && !boards.online { OfflineBanner(message: boards.offlineMessage) }
            if boards.signedIn && boards.isLinked { content } else { localContent }
        }
        .task(id: model.projectId) { await boards.load() }
        .onReceive(model.threads.$waiting) { _ in threadTick += 1 }
        .onChange(of: workspaceSignature(model.list)) { _, _ in Task { await boards.loadLocal() } }
        .onChange(of: model.assistant.approvals.count) { _, _ in Task { await boards.loadLocal() } }
        .sheet(isPresented: $boards.linkSheet) { BoardsConnectSheet(boards: boards) }
    }

    private var localRows: [J] { boards.local["rows"].a }
    private var localWaiting: [J] { boards.local["waiting"].a.map { w in J(["kind": w["kind"].s, "text": w["text"].s, "workspace": w["workspace"].s, "approval": w["approval"].opt as Any, "local": true]) } }

    /// Overview without Boards: the workspaces and what waits for the person. A quiet row offers Boards; nothing is gated on it.
    /// Requests agent threads of this project wait on (the new runner), as rows of "Waiting for you".
    private var threadWaiting: [J] {
        model.threads.waiting.filter { $0["project"].s == model.projectId }.map { w in
            J(["kind": "thread_request", "text": "\(w["title"].s): \(w["summary"].s)", "thread": w["thread"].s, "workspace": w["workspace_name"].s])
        }
    }

    @ViewBuilder private var localContent: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                ConnectBoardsRow(boards: boards)
                WaitingSection(model: model, boards: boards, waiting: localWaiting + threadWaiting)
                workRows(localRows, title: "Work")
            }
            .padding(20).frame(maxWidth: 1100, alignment: .leading).frame(maxWidth: .infinity)
        }
    }

    @ViewBuilder private func workRows(_ rows: [J], title: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(title.uppercased()).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint)
                Text("\(rows.count)").font(T.xxs).foregroundStyle(T.faint)
            }
            ForEach(rows, id: \.id) { LocalRowView(model: model, boards: boards, row: $0) }
            if rows.isEmpty { Text("No work started. Start work from the top bar to get a workspace here.").font(T.sm).foregroundStyle(T.muted) }
        }
    }

    private var cards: [J] { boards.overview["cards"].a }
    private var waiting: [J] { boards.overview["waiting"].a }

    @ViewBuilder private var content: some View {
        Controls(boards: boards)
        Divider().overlay(T.line)
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                if let e = boards.error { Text(e).font(T.sm).foregroundStyle(T.badInk) }
                WaitingSection(model: model, boards: boards, waiting: waiting + localWaiting.filter { $0["kind"].s == "agent_approval" } + threadWaiting)
                let groups = boards.overview["groups"].a
                ForEach(groups.isEmpty ? [J(["name": "All cards", "cards": cards.map { $0["key"].s }])] : groups, id: \.id) { g in
                    let keys = g["cards"].a.map(\.s)
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: 6) {
                            Text(g["name"].s.uppercased()).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint)
                            Text("\(keys.count)").font(T.xxs).foregroundStyle(T.faint)
                        }
                        ForEach(keys, id: \.self) { k in
                            if let c = cards.first(where: { $0["key"].s == k }) { CardRow(model: model, boards: boards, card: c) }
                        }
                        if keys.isEmpty { Text("No cards").font(T.xs).foregroundStyle(T.faint) }
                    }
                }
                if cards.isEmpty && boards.loading == false { Text("No cards match.").font(T.sm).foregroundStyle(T.muted) }
                let cardKeys = Set(cards.map { $0["key"].s.uppercased() })
                let other = localRows.filter { !cardKeys.contains($0["key"].s.uppercased()) }
                if !other.isEmpty { workRows(other, title: "Work without a card") }
            }
            .padding(20).frame(maxWidth: 1100, alignment: .leading).frame(maxWidth: .infinity)
        }
    }
}

struct OfflineBanner: View {
    let message: String?
    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "wifi.slash")
            Text("Boards cannot be reached. You see the last copy; card moves wait in a queue and go out when it is back.").lineLimit(2)
            if let m = message { Text(m).foregroundStyle(T.faint).lineLimit(1) }
            Spacer()
        }
        .font(T.xs).foregroundStyle(T.warnInk).padding(.horizontal, 16).padding(.vertical, 7).background(T.warnSoft)
        .overlay(alignment: .bottom) { Rectangle().fill(T.warnLine).frame(height: 1) }
    }
}

struct SignInState: View {
    @ObservedObject var boards: BoardsModel
    var body: some View {
        VStack(spacing: 10) {
            Image(systemName: "person.crop.circle.badge.questionmark").font(.system(size: 28)).foregroundStyle(T.muted)
            Text("No Boards connection").font(.system(size: 16, weight: .semibold))
            Text("Sign in to Povio Boards to see your cards next to your work.").font(T.sm).foregroundStyle(T.muted)
            Button("Sign in") { Task { await boards.signIn() } }.buttonStyle(.shellPrimary)
            if let e = boards.error { Text(e).font(T.xs).foregroundStyle(T.badInk).frame(maxWidth: 420) }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct LinkBoardState: View {
    @ObservedObject var boards: BoardsModel
    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Link a board").font(.system(size: 16, weight: .semibold))
            Text("Pick the Povio Boards board this project reads. Teammates get the link with the project.").font(T.sm).foregroundStyle(T.muted)
            ForEach(boards.boardList, id: \.id) { b in
                Button { Task { await boards.linkBoard(b) } } label: {
                    HStack { Text(b["key"].s).font(T.mono).foregroundStyle(T.accentInk); Text(b["title"].s).font(T.sm); Spacer(); Text("Link").font(T.xs).foregroundStyle(T.muted) }
                        .padding(10).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
                }.buttonStyle(.plain)
            }
            if boards.boardList.isEmpty { Text("No boards found for your account.").font(T.sm).foregroundStyle(T.muted) }
            if let e = boards.error { Text(e).font(T.xs).foregroundStyle(T.badInk) }
        }.frame(maxWidth: 520, alignment: .leading).padding(30).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }
}

struct Controls: View {
    @ObservedObject var boards: BoardsModel
    var body: some View {
        HStack(spacing: 8) {
            Text(boards.link["title"].s).font(.system(size: 14, weight: .semibold))
            Text(boards.link["key"].s).font(T.mono).foregroundStyle(T.faint)
            Spacer().frame(width: 8)
            HStack(spacing: 5) { Image(systemName: "magnifyingglass").foregroundStyle(T.faint); TextField("Search cards", text: $boards.search).textFieldStyle(.plain).font(T.sm).onSubmit { Task { await boards.reload() } } }
                .padding(.horizontal, 8).frame(width: 220, height: 28).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            Toggle("Mine", isOn: $boards.mine).toggleStyle(.button).controlSize(.small).onChange(of: boards.mine) { _, _ in Task { await boards.reload() } }
            Toggle("Has workspace", isOn: $boards.hasWorkspace).toggleStyle(.button).controlSize(.small).onChange(of: boards.hasWorkspace) { _, _ in Task { await boards.reload() } }
            Picker("Agent", selection: $boards.agentFilter) {
                Text("Any agent").tag(""); Text("Working").tag("working"); Text("Waiting on me").tag("waiting_on_me"); Text("Completed").tag("completed")
            }.labelsHidden().fixedSize().onChange(of: boards.agentFilter) { _, _ in Task { await boards.reload() } }
            Spacer()
            Picker("Group by", selection: $boards.group) { ForEach(OverviewGroup.allCases) { Text($0.rawValue).tag($0) } }
                .pickerStyle(.segmented).labelsHidden().fixedSize().onChange(of: boards.group) { _, _ in Task { await boards.reload() } }
            Button { Task { await boards.reload() } } label: { Image(systemName: boards.loading ? "arrow.triangle.2.circlepath" : "arrow.clockwise") }.buttonStyle(.shellGhost).help("Refresh from Boards")
            Menu {
                Toggle("Studio moves cards on this board", isOn: Binding(get: { boards.movesEnabled }, set: { on in boards.project.map { boards.setMoves(project: $0, on: on) } }))
                Divider()
                Button("Unlink this board") { Task { await boards.unlink() } }
                Button("Sign out of Boards") { boards.signOut() }
            } label: { Image(systemName: "ellipsis") }.menuStyle(.borderlessButton).fixedSize()
        }.padding(.horizontal, 16).padding(.vertical, 8).background(T.bg)
    }
}

func waitingLabel(_ kind: String) -> (icon: String, tone: Tone, action: String) {
    switch kind {
    case "plan_approval": ("checklist", .accent, "Approve plan")
    case "agent_question": ("questionmark.bubble", .accent, "Answer")
    case "sign_off": ("signature", .accent, "Sign off")
    case "review_requested": ("eye", .info, "Review")
    case "checks_failing": ("xmark.octagon", .bad, "Open")
    case "changes_requested": ("arrow.uturn.left", .warn, "Open")
    case "conflicts": ("exclamationmark.triangle", .bad, "Resolve")
    case "variant_to_keep": ("square.on.square", .info, "Choose")
    case "agent_approval": ("hand.raised", .accent, "Approve")
    case "thread_request": ("bubble.left.and.text.bubble.right", .accent, "Answer")
    default: ("circle", .neutral, "Open")
    }
}

struct WaitingSection: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let waiting: [J]
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Text("Waiting for you").font(.system(size: 14, weight: .semibold))
                Text("\(waiting.count)").font(T.xxs).foregroundStyle(T.accentInk).padding(.horizontal, 6).background(Capsule().fill(T.accentSoft))
            }
            if waiting.isEmpty { Text("Nothing is waiting for you.").font(T.sm).foregroundStyle(T.muted) }
            ForEach(Array(waiting.enumerated()), id: \.offset) { i, w in
                let l = waitingLabel(w["kind"].s)
                HStack(spacing: 10) {
                    Image(systemName: l.icon).foregroundStyle(l.tone.ink).frame(width: 18)
                    if let k = w["card"].opt { Text(k).font(T.mono).foregroundStyle(T.faint) }
                    Text(w["text"].s).font(T.sm).lineLimit(2)
                    Spacer()
                    Button(l.action) { Task { await act(w) } }.buttonStyle(i == 0 ? .shellPrimary : .shell)
                }
                .padding(10).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
            }
        }
    }

    private func act(_ w: J) async {
        if w["kind"].s == "thread_request" { await model.threads.open(thread: w["thread"].s); return }
        if w["kind"].s == "agent_approval" {
            if let id = w["approval"].opt, let a = model.assistant.approvals.first(where: { $0.id == id }) { model.assistant.approve(a) }
            return
        }
        if w["kind"].s == "conflicts", w["card"].opt == nil, let id = w["workspace"].opt, let ws = model.list.first(where: { $0.id == id }) { await model.select(ws); model.openConflicts(ws); model.tab = .design; return }
        guard let key = w["card"].opt else { if let id = w["workspace"].opt, let ws = model.list.first(where: { $0.id == id }) { await model.select(ws); model.tab = .design }; return }
        switch w["kind"].s {
        case "plan_approval": boards.selected = key; await boards.agent("approve_plan"); await boards.open(card: key)
        case "sign_off": boards.selected = key; await boards.agent("sign_off")
        case "conflicts": if let id = w["workspace"].opt, let ws = model.list.first(where: { $0.id == id }) { await model.select(ws); model.openConflicts(ws); model.tab = .design }
        default: await boards.open(card: key)
        }
    }
}

struct CardRow: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let card: J

    var body: some View {
        let ws = card["workspace"], pr = card["pull_request"], agent = card["agent"]
        HStack(spacing: 10) {
            Text(card["key"].s).font(T.mono).foregroundStyle(T.accentInk).frame(width: 74, alignment: .leading)
            VStack(alignment: .leading, spacing: 3) {
                Text(card["title"].s).font(T.sm).lineLimit(1)
                HStack(spacing: 6) {
                    Pill(text: card["column"].s)
                    if !card["assignees"].a.isEmpty { Text(card["assignees"].a.map(\.s).joined(separator: ", ")).font(T.xxs).foregroundStyle(T.muted).lineLimit(1) }
                    if ws.exists { workspaceChip(ws) }
                    if pr.exists { prChip(pr) }
                    if agent.exists { Pill(text: agent["text"].s.isEmpty ? agent["status"].s : agent["text"].s, tone: agent["status"].s == "waiting_on_me" ? .accent : .neutral, icon: "sparkle") }
                    if let u = ws["preview_url"].opt, let url = URL(string: u) { Link(destination: url) { Pill(text: "Preview", tone: .info, icon: "arrow.up.right") } }
                }
            }
            Spacer()
            Button("Open") { Task { await boards.open(card: card["key"].s) } }.buttonStyle(.shellSmall)
            if !ws.exists, card["group"].s != "done" { Button("Start work") { Task { await boards.startWork(card: card["key"].s) } }.buttonStyle(.shellSmall) }
            if ws["parked"].b, let w = boards.workspace(of: card["key"].s) { Button("Resume") { Task { await model.resume(w) ; await boards.reload() } }.buttonStyle(.shellSmall) }
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
    }

    @ViewBuilder private func workspaceChip(_ ws: J) -> some View {
        if ws["parked"].b { Pill(text: "Parked", tone: .neutral, icon: "pause.circle") }
        else if ws["conflicts"].i > 0 { Pill(text: "\(ws["conflicts"].i) conflicts", tone: .bad, icon: "exclamationmark.triangle") }
        else if ws["unsaved_files"].i > 0 { Pill(text: "\(ws["unsaved_files"].i) unsaved", tone: .warn, icon: "pencil") }
        else { Pill(text: "Active" + aheadBehind(ws), tone: .ok, icon: "circle.fill") }
    }

    private func aheadBehind(_ ws: J) -> String {
        var s = ""
        if ws["ahead"].i > 0 { s += " ↑\(ws["ahead"].i)" }
        if ws["behind"].i > 0 { s += " ↓\(ws["behind"].i)" }
        return s
    }

    private func prChip(_ pr: J) -> some View {
        let checks = pr["checks"].s, review = pr["review"].s
        var text = "PR #\(pr["number"].i)"
        if checks == "Pass" { text += " · checks pass" } else if checks == "Fail" { text += " · checks fail" } else if checks == "Pending" { text += " · checks running" }
        if review == "Approved" { text += " · approved" } else if review == "ChangesRequested" { text += " · changes requested" } else if review == "Requested" { text += " · review asked" }
        return Pill(text: text, tone: checks == "Fail" || review == "ChangesRequested" ? .bad : checks == "Pass" ? .ok : .info, icon: "arrow.triangle.pull")
    }
}

func prChipView(_ pr: J) -> some View {
    let checks = pr["checks"].s, review = pr["review"].s
    var text = "PR #\(pr["number"].i)"
    if checks == "Pass" { text += " · checks pass" } else if checks == "Fail" { text += " · checks fail" } else if checks == "Pending" { text += " · checks running" }
    if review == "Approved" { text += " · approved" } else if review == "ChangesRequested" { text += " · changes requested" } else if review == "Requested" { text += " · review asked" }
    return Pill(text: text, tone: checks == "Fail" || review == "ChangesRequested" ? .bad : checks == "Pass" ? .ok : .info, icon: "arrow.triangle.pull")
}

/// A workspace as a row of Overview: its state in words (unsaved, ahead and behind, conflicts, pull request and checks, the agent's thread).
struct LocalRowView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let row: J

    var body: some View {
        let st = row["state"], pr = row["pull_request"], key = row["key"].s
        let ticket = row["ticket"].opt
        HStack(spacing: 10) {
            Text(ticket ?? (row["kind"].s == "variant" ? "Variant" : "Scratch")).font(ticket == nil ? T.xs : T.mono).foregroundStyle(T.accentInk).frame(width: 74, alignment: .leading)
            VStack(alignment: .leading, spacing: 3) {
                Text(row["title"].s).font(T.sm).lineLimit(1)
                HStack(spacing: 6) {
                    if st["parked"].b { Pill(text: "Parked", tone: .neutral, icon: "pause.circle") }
                    else { Pill(text: "Active", tone: .ok, icon: "circle.fill") }
                    if st["conflicts"].i > 0 { Pill(text: "\(st["conflicts"].i) conflicts", tone: .bad, icon: "exclamationmark.triangle") }
                    if st["unsaved_files"].i > 0 { Pill(text: "\(st["unsaved_files"].i) unsaved", tone: .warn, icon: "pencil") }
                    if st["ahead"].i > 0 { Pill(text: "↑\(st["ahead"].i) ahead", tone: .info) }
                    if st["behind"].i > 0 { Pill(text: "↓\(st["behind"].i) behind", tone: .neutral) }
                    if pr.exists { prChipView(pr) }
                    ForEach(row["threads"].a, id: \.id) { t in Pill(text: t["status"].s, tone: t["waiting"].b ? .accent : .neutral, icon: "sparkle") }
                    if let u = st["preview_url"].opt, let url = URL(string: u) { Link(destination: url) { Pill(text: "Preview", tone: .info, icon: "arrow.up.right") } }
                }
            }
            Spacer()
            Button("Open") { Task { await boards.open(card: key) } }.buttonStyle(.shellSmall)
            if st["parked"].b, let w = boards.workspace(of: key) { Button("Resume") { Task { await model.resume(w); await boards.loadLocal() } }.buttonStyle(.shellSmall) }
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
    }
}
