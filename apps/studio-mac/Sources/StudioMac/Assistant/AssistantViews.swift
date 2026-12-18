import AppKit
import SwiftUI

// MARK: Cmd K spotlight

struct Spotlight: View {
    @ObservedObject var model: AppModel
    @ObservedObject var ai: AssistantModel
    nonisolated(unsafe) static var testQuery = ""
    @State private var text = Spotlight.testQuery
    @State private var provider: ProviderKind = .claudeCode
    @State private var variants = false
    @State private var count = 2
    @State private var busy = false
    @State private var message: String?
    @State private var listening = false
    @StateObject private var voice = Voice()
    @FocusState private var focused: Bool

    private var matching: [ActionInfo] {
        let q = text.trimmingCharacters(in: .whitespaces).lowercased()
        guard q.count >= 2 else { return [] }
        return ai.actions.filter { !$0.host && ($0.name.replacingOccurrences(of: "_", with: " ").contains(q) || $0.name.contains(q)) }.prefix(6).map { $0 }
    }

    /// In Overview and Build the context is the selected card or work item, not an element.
    private var cardContext: (key: String, title: String)? {
        guard model.boardsStarted, model.tab == .overview || model.tab == .build, let k = model.boards.selected else { return nil }
        let title = (model.boards.overview["cards"].a.first { $0["key"].s == k })?["title"].s ?? ""
        return (k, title)
    }

    private var cardCommands: [CardCommand] { model.boardsStarted ? model.boards.commands(text) : [] }

    private var recent: [ThreadInfo] {
        guard let wid = model.current?.id else { return [] }
        let mine: [ThreadInfo] = ai.threads.filter { $0.workspace == wid }
        return Array(mine.prefix(4))
    }

    var body: some View {
        ZStack(alignment: .top) {
            Color.black.opacity(0.45).ignoresSafeArea().onTapGesture { close() }
            VStack(alignment: .leading, spacing: 0) {
                if let k = cardContext?.key {
                    HStack(spacing: 6) {
                        Image(systemName: "rectangle.stack").font(.system(size: 11)).foregroundStyle(T.accentInk)
                        Text(k).font(T.mono)
                        Text(cardContext?.title ?? "").font(T.xs).foregroundStyle(T.muted).lineLimit(1)
                        Spacer()
                        Text("work item").font(T.xxs).foregroundStyle(T.faint)
                    }
                    .padding(.horizontal, 10).padding(.vertical, 5).background(Capsule().fill(T.accentSoft)).overlay(Capsule().stroke(T.accentLine))
                    .padding(.horizontal, 14).padding(.top, 12)
                } else if let h = model.design?.selection {
                    HStack(spacing: 6) {
                        Image(systemName: "scope").font(.system(size: 11)).foregroundStyle(T.accentInk)
                        Text(ai.describe(h)).font(T.mono)
                        if let s = model.design?.inspection?.source { Text("\(shortName(s.file)):\(s.line)").font(T.mono).foregroundStyle(T.muted) }
                        Spacer()
                        Text("selected").font(T.xxs).foregroundStyle(T.faint)
                    }
                    .padding(.horizontal, 10).padding(.vertical, 5).background(Capsule().fill(T.accentSoft)).overlay(Capsule().stroke(T.accentLine))
                    .padding(.horizontal, 14).padding(.top, 12)
                }
                HStack(spacing: 8) {
                    Image(systemName: "sparkles").foregroundStyle(T.accentInk)
                    TextField(cardContext != nil || model.tab == .overview ? "Ask about a card, open one, start work, approve a plan" : "Ask Claude Code to change something, or type an action", text: $text, axis: .vertical)
                        .textFieldStyle(.plain).font(.system(size: 15)).lineLimit(1...4).focused($focused)
                        .onSubmit { go() }
                    if voice.available {
                        Button { toggleVoice() } label: { Image(systemName: listening ? "mic.fill" : "mic").foregroundStyle(listening ? T.badInk : T.muted) }.buttonStyle(.shellGhost).help("Dictate")
                    }
                }
                .padding(14)
                Divider().overlay(T.line)
                HStack(spacing: 8) {
                    Menu {
                        ForEach([ProviderKind.claudeCode, .codex], id: \.self) { k in
                            let why = ai.unavailable(k)
                            Button { provider = k } label: { Text(name(k) + (why.map { " — \($0)" } ?? "")) }.disabled(why != nil)
                        }
                    } label: {
                        HStack(spacing: 4) { Text(name(provider)).font(T.sm); Image(systemName: "chevron.up.chevron.down").font(.system(size: 8)) }
                    }.menuStyle(.borderlessButton).fixedSize()
                    if let why = ai.unavailable(provider) { Text(why).font(T.xs).foregroundStyle(T.warnInk).lineLimit(1) }
                    Spacer()
                    Picker("", selection: $variants) { Text("One answer").tag(false); Text("Try as variants").tag(true) }.pickerStyle(.segmented).labelsHidden().fixedSize()
                    if variants { Stepper("\(count)", value: $count, in: 2...4).font(T.sm).fixedSize() }
                    Button(busy ? "Starting…" : variants ? "Try as \(count) variants" : "Run here") { go() }
                        .buttonStyle(.shellPrimary).disabled(busy || text.trimmingCharacters(in: .whitespaces).isEmpty || ai.unavailable(provider) != nil)
                }
                .padding(.horizontal, 14).padding(.vertical, 8)
                if let m = message { Text(m).font(T.xs).foregroundStyle(T.badInk).padding(.horizontal, 14).padding(.bottom, 8).fixedSize(horizontal: false, vertical: true) }
                if !cardCommands.isEmpty {
                    Divider().overlay(T.line)
                    Text("CARDS").font(.system(size: 10, weight: .semibold)).foregroundStyle(T.faint).padding(.horizontal, 14).padding(.top, 8)
                    ForEach(cardCommands, id: \.title) { c in
                        Button { close(); Task { await c.run() } } label: {
                            HStack { Image(systemName: c.icon).foregroundStyle(T.accentInk).frame(width: 18); Text(c.title).font(T.sm).lineLimit(1); Spacer() }
                                .padding(.horizontal, 14).padding(.vertical, 6).contentShape(Rectangle())
                        }.buttonStyle(.plain)
                    }
                }
                if !matching.isEmpty {
                    Divider().overlay(T.line)
                    ForEach(matching, id: \.name) { a in
                        Button { run(a) } label: {
                            HStack { Text(a.name.replacingOccurrences(of: "_", with: " ")).font(T.sm); Spacer(); Text(a.description).font(T.xs).foregroundStyle(T.faint).lineLimit(1) }
                                .padding(.horizontal, 14).padding(.vertical, 6).contentShape(Rectangle())
                        }.buttonStyle(.plain)
                    }
                } else if text.isEmpty && !recent.isEmpty {
                    Divider().overlay(T.line)
                    Text("RECENT THREADS").font(.system(size: 10, weight: .semibold)).foregroundStyle(T.faint).padding(.horizontal, 14).padding(.top, 8)
                    ForEach(recent, id: \.id) { t in
                        Button { ai.openThread = t.id; ai.panelOpen = true; close() } label: {
                            HStack { StatusDot(status: t.status); Text(t.title).font(T.sm).lineLimit(1); Spacer() }
                                .padding(.horizontal, 14).padding(.vertical, 5).contentShape(Rectangle())
                        }.buttonStyle(.plain)
                    }
                }
            }
            .frame(width: 640).background(RoundedRectangle(cornerRadius: 12).fill(T.panel))
            .overlay(RoundedRectangle(cornerRadius: 12).stroke(T.lineStrong))
            .shadow(color: .black.opacity(0.5), radius: 30, y: 10)
            .padding(.top, 90)
        }
        .onAppear { focused = true; if ai.unavailable(.claudeCode) != nil, ai.unavailable(.codex) == nil { provider = .codex } }
        .onExitCommand { close() }
        .onChange(of: voice.transcript) { _, t in if listening { text = t } }
    }

    private func close() { voice.stop(); ai.spotlight = false }
    private func name(_ k: ProviderKind) -> String { k == .claudeCode ? "Claude Code" : "Codex" }
    private func shortName(_ p: String) -> String { (p as NSString).lastPathComponent }

    private func toggleVoice() {
        if listening { voice.stop(); listening = false } else { voice.start { ok, why in listening = ok; if !ok { message = why } } }
    }

    private func run(_ a: ActionInfo) {
        if a.needsConfirmation || a.destructive { message = "\(a.name.replacingOccurrences(of: "_", with: " ")) asks first: use its button in the top bar."; return }
        close()
        ai.user(a.name)
    }

    private func go() {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty, !busy, ai.unavailable(provider) == nil else { return }
        if let a = matching.first(where: { $0.name.replacingOccurrences(of: "_", with: " ") == t.lowercased() }) { run(a); return }
        if let c = cardCommands.first(where: { $0.title.lowercased() == t.lowercased() }) { close(); Task { await c.run() }; return }
        let ask = cardContext.map { "Context: work item \($0.key) \($0.title).\n" + t } ?? t
        guard model.current?.kind != .base else { message = "\(model.current?.base ?? "main") is read-only. Start work first, then ask."; return }
        busy = true; message = nil
        Task {
            do {
                if variants { _ = try await ai.askVariants(provider: provider, text: ask, n: count) } else { _ = try await ai.askHere(provider: provider, text: ask) }
                busy = false; close()
            } catch { busy = false; message = actionWords(error) }
        }
    }
}

struct StatusDot: View {
    let status: ThreadStatus
    var body: some View {
        switch status {
        case .running: ProgressView().controlSize(.mini).scaleEffect(0.7).frame(width: 10, height: 10)
        case .waitingForApproval: Dot(tone: .warn)
        case .failed: Dot(tone: .bad)
        case .idle: Dot(tone: .ok)
        }
    }
}

// MARK: Thread panel

struct ThreadPanel: View {
    @ObservedObject var model: AppModel
    @ObservedObject var ai: AssistantModel

    private var here: [ThreadInfo] { ai.threads.filter { $0.workspace == model.current?.id } }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Assistant").font(.system(size: 13, weight: .semibold))
                Spacer()
                Button { ai.spotlight = true } label: { Label("Ask", systemImage: "sparkles") }.buttonStyle(.shellSmall)
                Button { ai.panelOpen = false } label: { Image(systemName: "xmark") }.buttonStyle(.shellGhost)
            }.padding(.horizontal, 12).frame(height: 40)
            Divider().overlay(T.line)
            if !here.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(here, id: \.id) { t in
                            Button { ai.openThread = t.id } label: {
                                HStack(spacing: 5) { StatusDot(status: t.status); Text(t.title).font(T.xs).lineLimit(1).frame(maxWidth: 130) }
                                    .padding(.horizontal, 8).frame(height: 24)
                                    .background(Capsule().fill(ai.openThread == t.id ? T.press : T.panel2)).overlay(Capsule().stroke(T.line))
                            }.buttonStyle(.plain)
                        }
                    }.padding(8)
                }
                Divider().overlay(T.line)
            }
            if let t = ai.thread(ai.openThread) ?? here.first { ThreadView(model: model, ai: ai, thread: t) }
            else { Text("No threads in this workspace yet. Press \u{2318}K to ask.").font(T.xs).foregroundStyle(T.faint).padding(16).frame(maxHeight: .infinity, alignment: .top) }
        }
        .background(T.panel)
    }
}

struct ThreadView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var ai: AssistantModel
    let thread: ThreadInfo

    private var mine: [Approval] { ai.approvals.filter { $0.thread == thread.id } }

    var body: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        ForEach(thread.messages, id: \.id) { m in MessageRow(model: model, m: m, workspace: model.ws(thread.workspace, in: thread.project)).id(m.id) }
                        ForEach(mine, id: \.id) { a in
                            VStack(alignment: .leading, spacing: 6) {
                                Label("Waiting for you: \(a.action.replacingOccurrences(of: "_", with: " "))", systemImage: "hand.raised").font(T.sm).foregroundStyle(T.warnInk)
                                Text(a.description).font(T.xs).foregroundStyle(T.muted)
                                Text(a.paramsJson).font(T.mono).foregroundStyle(T.faint).lineLimit(3)
                                HStack { Button("Approve") { ai.approve(a) }.buttonStyle(.shellPrimary); Button("Deny") { ai.deny(a) }.buttonStyle(.shell) }
                            }.padding(10).background(RoundedRectangle(cornerRadius: 8).fill(T.warnSoft)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.warnLine))
                        }
                        if let e = thread.error, thread.status == .failed { Text(e).font(T.xs).foregroundStyle(T.badInk) }
                        Color.clear.frame(height: 1).id("end")
                    }.padding(12)
                }
                .onChange(of: thread.messages.count) { _, _ in proxy.scrollTo("end") }
                .onChange(of: thread.messages.last?.text) { _, _ in proxy.scrollTo("end") }
            }
            Divider().overlay(T.line)
            HStack(spacing: 8) {
                StatusDot(status: thread.status)
                Text(statusText).font(T.xs).foregroundStyle(T.muted)
                Spacer()
                if thread.costUsd > 0 { Text(String(format: "$%.3f", thread.costUsd)).font(T.xs).foregroundStyle(T.muted).help("What the provider reported") }
                if thread.status == .running || thread.status == .waitingForApproval { Button("Stop") { ai.stop(thread.id) }.buttonStyle(.shellSmall) }
                Button { ai.delete(thread.id) } label: { Image(systemName: "trash") }.buttonStyle(.shellGhost).help("Delete the thread")
            }.padding(.horizontal, 12).frame(height: 34)
        }
    }

    private var statusText: String {
        switch thread.status {
        case .running: "Working"
        case .waitingForApproval: "Waiting for you"
        case .failed: "Failed"
        case .idle: thread.messages.isEmpty ? "Ready" : "Done"
        }
    }
}

struct MessageRow: View {
    @ObservedObject var model: AppModel
    let m: ThreadMessage
    let workspace: Workspace?
    nonisolated(unsafe) static var expandForTest = false
    @State private var open = MessageRow.expandForTest

    var body: some View {
        switch m.role {
        case .user:
            Text(m.text).font(T.sm).padding(8).frame(maxWidth: .infinity, alignment: .trailing).textSelection(.enabled)
                .background(RoundedRectangle(cornerRadius: 8).fill(T.panel3))
        case .assistant:
            Text(m.text).font(T.sm).frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
        case .note:
            Text(m.text).font(T.xs).foregroundStyle(m.isError ? T.badInk : T.faint)
        case .tool:
            DisclosureGroup(isExpanded: $open) {
                VStack(alignment: .leading, spacing: 4) {
                    if let p = m.toolParamsJson { Text(p).font(T.mono).foregroundStyle(T.muted).textSelection(.enabled) }
                    if let r = m.toolResult { Text(r.count > 1200 ? String(r.prefix(1200)) + "…" : r).font(T.mono).foregroundStyle(m.isError ? T.badInk : T.faint).textSelection(.enabled) }
                }.padding(.top, 4)
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: m.isError ? "exclamationmark.triangle" : "wrench.and.screwdriver").font(.system(size: 10)).foregroundStyle(T.muted)
                    Text(m.toolName ?? "tool").font(T.mono)
                    if let f = m.editedPath {
                        Button(f) { if let p = workspace?.path { NSWorkspace.shared.open(URL(fileURLWithPath: p).appendingPathComponent(f)) } }
                            .buttonStyle(.plain).font(T.mono).foregroundStyle(T.blueInk).underline()
                    } else if m.text != m.toolName { Text(m.text).font(T.xs).foregroundStyle(T.faint).lineLimit(1) }
                }
            }
            .font(T.xs).padding(8).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        }
    }
}
