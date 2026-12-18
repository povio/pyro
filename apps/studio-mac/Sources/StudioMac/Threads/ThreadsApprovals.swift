import SwiftUI

/// What a request is, in words for a person.
func requestTitle(_ r: J) -> String {
    switch r["type"].s {
    case "command_approval": "The agent wants to run a command"
    case "file_change_approval": "The agent wants to change a file"
    case "permission": "The agent asks for permission"
    default: r["questions"].a.count > 1 ? "The agent has \(r["questions"].a.count) questions" : "The agent has a question"
    }
}

func requestSummary(_ r: J) -> String {
    switch r["type"].s {
    case "command_approval": "Run: \(r["command"].s)"
    case "file_change_approval": "Change \(r["path"].s)"
    case "permission": r["what"].s
    default: r["questions"][0]["question"].s
    }
}

/// How an answered request reads as one line in the transcript.
func requestRecord(_ response: J?, auto: Bool) -> (text: String, tone: Tone) {
    guard let r = response else { return ("Waiting for your answer", .accent) }
    if r["type"].s == "answers" {
        let parts = r["answers"].keys.map { k in r["answers"][k].a.map(\.s).joined(separator: ", ") }
        return ("Answered: " + parts.joined(separator: " · "), .ok)
    }
    switch r["decision"].s {
    case "accept": return (auto ? "Allowed automatically" : "Accepted", .ok)
    case "accept_for_session": return ("Accepted for this thread", .ok)
    case "decline": return ("Declined", .warn)
    default: return ("Run cancelled", .warn)
    }
}

/// The transcript's record of a request: details while it waits (the buttons are in the card above the composer), one line after.
struct RequestRecord: View {
    @ObservedObject var item: TItem
    var body: some View {
        let rec = requestRecord(item.response, auto: item.auto)
        let waiting = item.response == nil
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Image(systemName: waiting ? "hand.raised.fill" : "checkmark.circle").font(.system(size: 11)).foregroundStyle(rec.tone.ink)
                Text(rec.text).font(T.xs.weight(.medium)).foregroundStyle(rec.tone.ink)
                Text(requestSummary(item.request)).font(T.xs).foregroundStyle(T.muted).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 0)
            }
            if waiting, item.request["type"].s == "command_approval" { Text(item.request["command"].s).font(T.mono).textSelection(.enabled).padding(8).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.field)) }
        }
        .padding(.horizontal, 10).padding(.vertical, waiting ? 8 : 5)
        .background(RoundedRectangle(cornerRadius: 8).fill(waiting ? T.accentSoft.opacity(0.6) : Color.clear))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(waiting ? T.accentLine : T.line.opacity(0.6)))
    }
}

/// The request that waits, pinned above the composer: what is asked and the buttons. Several waiting: the first shows, the count says so.
struct RequestCard: View {
    let threads: ThreadsModel
    let thread: String
    let pending: PendingItem
    var more = 0
    /// The card never takes more than this (a share of the pane); a long list of questions scrolls inside it.
    var maxHeight: CGFloat = 10_000
    @State private var picked: [String: Set<String>] = [:]
    @State private var typed: [String: String] = [:]
    @FocusState private var focused: Bool

    private var r: J { pending.request }
    private var isQuestion: Bool { r["type"].s == "user_question" }
    private var questions: [J] { r["questions"].a }
    private var complete: Bool {
        questions.allSatisfy { q in
            let id = q["id"].s
            return q["options"].a.isEmpty ? !(typed[id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty : !(picked[id] ?? []).isEmpty
        }
    }

    /// Questions with no answer yet, by their heading (or number).
    private var missing: [String] {
        questions.enumerated().compactMap { i, q in
            let id = q["id"].s
            let answered = q["options"].a.isEmpty ? !(typed[id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty : !(picked[id] ?? []).isEmpty
            return answered ? nil : (q["header"].s.isEmpty ? "question \(i + 1)" : q["header"].s)
        }
    }

    /// What is left of the card's height for the questions once the header, buttons and hints are counted. Never less than one question.
    private var questionsHeight: CGFloat { max(190, maxHeight - 150) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: isQuestion ? "questionmark.bubble.fill" : "hand.raised.fill").foregroundStyle(T.accentInk)
                Text(requestTitle(r)).font(.system(size: 13, weight: .semibold))
                Spacer()
                if more > 0 { Text("+\(more) more waiting").font(T.xxs).foregroundStyle(T.muted) }
            }
            content
            buttons
            if isQuestion, !complete { Text("Still to answer: " + missing.joined(separator: ", ")).font(T.xxs).foregroundStyle(T.warnInk) }
            Text(isQuestion ? "Press \u{2318}\u{21A9} to send your answers when this card is selected." : "Press \u{2318}\u{21A9} to accept, Esc to decline, when this card is selected.").font(T.xxs).foregroundStyle(T.faint)
        }
        .padding(12)
        .background(RoundedRectangle(cornerRadius: 10).fill(T.panel2))
        .overlay(RoundedRectangle(cornerRadius: 10).stroke(focused ? T.accent : T.accentLine, lineWidth: focused ? 1.5 : 1))
        .focusable().focused($focused).focusEffectDisabled()
        .onTapGesture { focused = true }
        .onKeyPress(.return, phases: .down) { press in
            guard press.modifiers.contains(.command) else { return .ignored }
            if isQuestion { if complete { send() } } else { decide("accept") }
            return .handled
        }
        .onKeyPress(.escape, phases: .down) { _ in
            // A question has no "decline", and Esc must never stop a run by accident while someone types an answer.
            if isQuestion { return .ignored }
            decide("decline"); return .handled
        }
    }

    @ViewBuilder private var content: some View {
        switch r["type"].s {
        case "command_approval":
            Text(r["command"].s).font(T.mono).textSelection(.enabled).padding(10).frame(maxWidth: .infinity, alignment: .leading)
                .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        case "file_change_approval":
            VStack(alignment: .leading, spacing: 6) {
                Text(r["path"].s).font(T.mono).foregroundStyle(T.blueInk)
                if !r["summary"].s.isEmpty {
                    ScrollView { DiffText(text: r["summary"].s) }.frame(maxHeight: 140)
                        .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
                }
            }
        case "permission":
            Text(r["what"].s).font(T.sm).fixedSize(horizontal: false, vertical: true)
        default:
            FadingScroll(maxHeight: questionsHeight, fade: T.panel2) {
                VStack(alignment: .leading, spacing: 12) { ForEach(questions, id: \.id) { question($0) } }.padding(.trailing, 10)
            }
        }
    }

    private func question(_ q: J) -> some View {
        let id = q["id"].s, multi = q["multi_select"].b
        return VStack(alignment: .leading, spacing: 6) {
            if !q["header"].s.isEmpty { Text(q["header"].s.uppercased()).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(T.faint) }
            Text(q["question"].s).font(T.sm).fixedSize(horizontal: false, vertical: true)
            if q["options"].a.isEmpty {
                TextField("Your answer", text: Binding(get: { typed[id] ?? "" }, set: { typed[id] = $0 })).textFieldStyle(.plain).font(T.sm)
                    .padding(8).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            } else {
                ForEach(q["options"].a, id: \.id) { o in
                    let label = o["label"].s, on = picked[id]?.contains(label) == true
                    Button {
                        var s = picked[id] ?? []
                        if multi { if on { s.remove(label) } else { s.insert(label) } } else { s = [label] }
                        picked[id] = s
                    } label: {
                        HStack(alignment: .top, spacing: 8) {
                            Image(systemName: multi ? (on ? "checkmark.square.fill" : "square") : (on ? "largecircle.fill.circle" : "circle")).foregroundStyle(on ? T.accentInk : T.faint)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(label).font(T.sm)
                                if !o["description"].s.isEmpty { Text(o["description"].s).font(T.xxs).foregroundStyle(T.muted) }
                            }
                            Spacer(minLength: 0)
                        }
                        .padding(.horizontal, 8).padding(.vertical, 5).frame(maxWidth: .infinity, alignment: .leading)
                        .background(RoundedRectangle(cornerRadius: 6).fill(on ? T.accentSoft : T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(on ? T.accentLine : T.line))
                    }.buttonStyle(.plain)
                }
                if multi { Text("Pick as many as you like.").font(T.xxs).foregroundStyle(T.faint) }
            }
        }
    }

    private var buttons: some View {
        HStack(spacing: 8) {
            if isQuestion {
                Button("Send answers") { send() }.buttonStyle(.shellPrimary).disabled(!complete)
            } else {
                Button("Accept") { decide("accept") }.buttonStyle(.shellPrimary)
                Button("Accept for this thread") { decide("accept_for_session") }.buttonStyle(.shell)
                Button("Decline") { decide("decline") }.buttonStyle(.shell)
            }
            Spacer()
            Button("Cancel run") { decide("cancel") }.buttonStyle(.shell)
        }
    }

    private func decide(_ d: String) { threads.respond(thread, request: pending.id, decision: d) }

    private func send() {
        var answers: [String: [String]] = [:]
        for q in questions {
            let id = q["id"].s
            if q["options"].a.isEmpty { answers[id] = [(typed[id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)] }
            else { answers[id] = q["options"].a.map { $0["label"].s }.filter { picked[id]?.contains($0) == true } }
        }
        threads.respond(thread, request: pending.id, decision: "accept", answers: answers)
    }
}

private struct ScrollMetrics: Equatable { var content: CGFloat = 0; var offset: CGFloat = 0 }
private struct ScrollMetricsKey: PreferenceKey {
    static let defaultValue = ScrollMetrics()
    static func reduce(value: inout ScrollMetrics, nextValue: () -> ScrollMetrics) { value = nextValue() }
}

/// A scroll view that is as tall as its content up to `maxHeight`; when there is more below, the bottom fades and a hint says so.
struct FadingScroll<Content: View>: View {
    let maxHeight: CGFloat
    let fade: Color
    @ViewBuilder var content: Content
    @State private var contentH: CGFloat = 0
    @State private var offset: CGFloat = 0
    @State private var viewport: CGFloat = 0

    private var more: Bool { contentH > viewport + 2 && offset + viewport < contentH - 4 }

    var body: some View {
        ScrollView {
            content.background(GeometryReader { g in
                Color.clear
                    .onAppear { contentH = g.size.height }
                    .onChange(of: g.size.height) { _, h in contentH = h }
                    .preference(key: ScrollMetricsKey.self, value: ScrollMetrics(content: g.size.height, offset: -g.frame(in: .named("fading-scroll")).minY))
            })
        }
        .coordinateSpace(name: "fading-scroll")
        .scrollIndicators(.visible)
        .onPreferenceChange(ScrollMetricsKey.self) { offset = $0.offset }
        .frame(maxHeight: maxHeight)
        .fixedSize(horizontal: false, vertical: true)
        .background(GeometryReader { g in Color.clear.onAppear { viewport = g.size.height }.onChange(of: g.size.height) { _, h in viewport = h } })
        .overlay(alignment: .bottom) {
            if more {
                ZStack(alignment: .bottom) {
                    LinearGradient(colors: [fade.opacity(0), fade], startPoint: .top, endPoint: .bottom).frame(height: 34)
                    HStack(spacing: 4) { Image(systemName: "chevron.down").font(.system(size: 9, weight: .bold)); Text("More below").font(T.xxs) }
                        .foregroundStyle(T.muted).padding(.bottom, 2)
                }.allowsHitTesting(false)
            }
        }
    }
}
