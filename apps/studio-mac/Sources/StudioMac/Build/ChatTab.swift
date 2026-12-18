import SwiftUI

enum ChatLane: String, CaseIterable, Identifiable { case agents = "Agent threads", timeline = "Card timeline"; var id: String { rawValue } }

enum Recipient: String, CaseIterable, Identifiable {
    case local = "Local agent", robodev = "Robodev agent", comment = "Comment on the card"
    var id: String { rawValue }
}

/// Messaging first: the card's comments, the local agent threads, Robodev's plan, questions and results, and Studio's
/// own events in one timeline, and a composer that picks who the message goes to.
struct ChatTab: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    let key: String
    let card: J
    @ObservedObject private var ai: AssistantModel
    @State private var text = ""
    @State private var to: Recipient = .robodev
    @State private var lane: ChatLane = .agents
    @State private var provider: ProviderKind = .claudeCode
    @State private var feedback = ""
    @State private var asking = false
    @State private var sending = false

    init(model: AppModel, boards: BoardsModel, key: String, card: J) {
        self.model = model; self.boards = boards; self.key = key; self.card = card
        _ai = ObservedObject(wrappedValue: model.assistant)
    }

    /// Work without a Boards card talks to local agents only.
    private var hasCard: Bool { boards.hasCard(key) }
    /// The local agent is the Agent threads lane now; this composer writes to the card's other readers.
    private var recipients: [Recipient] { [.robodev, .comment] }
    private var waiting: [String] { card["waiting"].a.map(\.s) }
    private var agentStatus: String { card["agent"]["status"].s }
    private var signature: String { ai.threads.map { "\($0.id)\($0.messages.count)\($0.status)" }.joined() }

    var body: some View {
        VStack(spacing: 0) {
            if hasCard {
                HStack(spacing: 2) {
                    ForEach(ChatLane.allCases) { l in
                        Button { lane = l } label: {
                            Text(l.rawValue).font(.system(size: 12, weight: .medium)).padding(.horizontal, 10).padding(.vertical, 4)
                                .foregroundStyle(lane == l ? T.ink : T.muted).background(RoundedRectangle(cornerRadius: 6).fill(lane == l ? T.press : Color.clear))
                        }.buttonStyle(.plain)
                    }
                    Spacer()
                    PendingBadge(model: model, threads: model.threads)
                }.padding(.horizontal, 12).padding(.vertical, 6)
                Divider().overlay(T.line)
            }
            if !hasCard || lane == .agents { ThreadsPane(model: model, threads: model.threads, workspace: boards.workspace(of: key)) } else { timelineLane }
        }
    }

    private var timelineLane: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        ForEach(Array(boards.timeline.enumerated()), id: \.offset) { i, e in entry(e, last: i == boards.timeline.count - 1).id(i) }
                        if boards.timeline.isEmpty { Text("Nothing here yet. Write to the local agent\(hasCard ? ", to Robodev, or comment on the card" : "") to get going.").font(T.sm).foregroundStyle(T.muted) }
                    }.padding(16).frame(maxWidth: 820, alignment: .leading).frame(maxWidth: .infinity)
                }
                .onChange(of: boards.timeline.count) { _, n in if n > 0 { proxy.scrollTo(n - 1, anchor: .bottom) } }
            }
            Divider().overlay(T.line)
            if hasCard { runControls }
            composer
        }
        .onChange(of: signature) { _, _ in Task { await boards.loadItem(key) } }
    }

    // MARK: Entries

    @ViewBuilder private func entry(_ e: J, last: Bool) -> some View {
        let source = e["source"].s, kind = e["kind"].s
        let mineMsg = e["author"].s == "You"
        let tone: Tone = source == "robodev" ? .accent : source == "studio" ? .neutral : source == "comment" ? .info : .ok
        if source == "studio" {
            HStack(spacing: 6) {
                Image(systemName: icon(kind)).font(.system(size: 10)).foregroundStyle(T.faint)
                Text(e["text"].s).font(T.xs).foregroundStyle(T.muted)
                Text(time(e["at_ms"].i)).font(T.xxs).foregroundStyle(T.faint)
            }.frame(maxWidth: .infinity)
        } else {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Pill(text: source == "robodev" ? "Robodev" : source == "comment" ? "Card comment" : "Local agent", tone: tone)
                    Text(e["author"].s).font(T.xs).foregroundStyle(T.muted)
                    if kind != "message" && kind != "comment" { Text(kind).font(T.xxs).foregroundStyle(T.faint) }
                    Spacer()
                    Text(time(e["at_ms"].i)).font(T.xxs).foregroundStyle(T.faint)
                }
                Text(plain(e["text"].s)).font(T.sm).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if source == "robodev", kind == "plan", last || waiting.contains("plan_approval") { planActions }
                if source == "robodev", kind == "question", waiting.contains("agent_question") { questionActions }
            }
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 10).fill(mineMsg ? T.blueSoft : T.panel))
            .overlay(RoundedRectangle(cornerRadius: 10).stroke(source == "robodev" && (kind == "plan" || kind == "question") ? T.accentLine : T.line))
        }
    }

    @ViewBuilder private var planActions: some View {
        if waiting.contains("plan_approval") {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Button("Approve plan") { Task { await boards.agent("approve_plan") } }.buttonStyle(.shellPrimary)
                    Button("Request changes") { asking.toggle() }.buttonStyle(.shell)
                    Text("Waiting for your approval").font(T.xs).foregroundStyle(T.accentInk)
                }
                if asking {
                    HStack { ShellTextField(placeholder: "What should change in the plan?", text: $feedback)
                        Button("Send") { let f = feedback; feedback = ""; asking = false; Task { await boards.agent("request_changes", text: f) } }.buttonStyle(.shell).disabled(feedback.trimmingCharacters(in: .whitespaces).isEmpty) }
                }
            }
        }
    }

    @ViewBuilder private var questionActions: some View {
        HStack { ShellTextField(placeholder: "Your answer", text: $feedback)
            Button("Answer") { let f = feedback; feedback = ""; Task { await boards.agent("answer", text: f) } }.buttonStyle(.shellPrimary).disabled(feedback.trimmingCharacters(in: .whitespaces).isEmpty) }
    }

    private var runControls: some View {
        HStack(spacing: 8) {
            Image(systemName: "sparkle").foregroundStyle(T.accentInk)
            Text(card["agent"].exists ? "Robodev: \(card["agent"]["text"].s)" : "Robodev has not run on this card").font(T.xs).foregroundStyle(T.muted).lineLimit(1)
            Spacer()
            if !card["agent"].exists || ["completed", "stopped", "problem"].contains(agentStatus) { Button("Start Robodev") { Task { await boards.agent("start") } }.buttonStyle(.shellSmall) }
            if ["working", "pending", "waiting", "waiting_on_me"].contains(agentStatus) { Button("Cancel run") { Task { await boards.agent("cancel") } }.buttonStyle(.shellSmall) }
        }.padding(.horizontal, 16).padding(.vertical, 6)
    }

    private var composer: some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                Text("To").font(T.xs).foregroundStyle(T.muted)
                Picker("", selection: $to) { ForEach(recipients) { Text($0.rawValue).tag($0) } }.labelsHidden().fixedSize().disabled(recipients.count == 1)
                if to == .local {
                    Menu {
                        ForEach([ProviderKind.claudeCode, .codex], id: \.self) { k in
                            let why = ai.unavailable(k)
                            Button { provider = k } label: { Text((k == .claudeCode ? "Claude Code" : "Codex") + (why.map { " — \($0)" } ?? "")) }.disabled(why != nil)
                        }
                    } label: { Text(provider == .claudeCode ? "Claude Code" : "Codex").font(T.sm) }.menuStyle(.borderlessButton).fixedSize()
                }
                Spacer()
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField(placeholder, text: $text, axis: .vertical).textFieldStyle(.plain).font(T.sm).lineLimit(1...5)
                    .padding(8).background(RoundedRectangle(cornerRadius: 8).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
                    .onSubmit { send() }
                Button(sending ? "Sending…" : "Send") { send() }.buttonStyle(.shellPrimary).disabled(text.trimmingCharacters(in: .whitespaces).isEmpty || sending)
            }
        }.padding(12).background(T.bg)
    }

    private var placeholder: String {
        switch to { case .local: "Ask the local agent to work on \(key)"; case .robodev: "Write to Robodev on \(key)"; case .comment: "Comment on \(key)" }
    }

    private func send() {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty else { return }
        text = ""
        sending = true
        Task {
            defer { sending = false }
            switch to {
            case .comment: await boards.send(to: ["to": "comment"], text: t)
            case .robodev: await boards.send(to: ["to": "robodev"], text: t)
            case .local:
                if let th = boards.threads.first(where: { $0["kind"].s == "local" }) { await boards.send(to: ["to": "local", "thread": th["id"].s], text: t) }
                else { do { _ = try await ai.askHere(provider: provider, text: t); await boards.loadItem(key) } catch { model.alert = AlertInfo(title: "Could not ask the agent", message: actionWords(error)) } }
            }
        }
    }

    private func icon(_ kind: String) -> String { kind == "saved" ? "square.and.arrow.down" : kind == "shared" ? "arrow.up.forward.circle" : kind == "checks" ? "checkmark.seal" : "circle" }
    private func time(_ ms: Int) -> String { ms <= 0 ? "" : Date(timeIntervalSince1970: Double(ms) / 1000).formatted(date: .omitted, time: .shortened) }
    private func plain(_ html: String) -> String {
        guard html.contains("<") else { return html }
        var s = html.replacingOccurrences(of: "</p>", with: "\n").replacingOccurrences(of: "<br>", with: "\n").replacingOccurrences(of: "</li>", with: "\n").replacingOccurrences(of: "<li>", with: "• ")
        s = s.replacingOccurrences(of: "<[^>]+>", with: "", options: .regularExpression)
        return s.replacingOccurrences(of: "&amp;", with: "&").replacingOccurrences(of: "&lt;", with: "<").replacingOccurrences(of: "&gt;", with: ">").trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
