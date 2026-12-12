import SwiftUI

/// The local-agent lane of Build's Chat: the threads of this workspace on the left, the open thread on the right.
struct ThreadsPane: View {
    @ObservedObject var model: AppModel
    @ObservedObject var threads: ThreadsModel
    let workspace: Workspace?

    var body: some View {
        if let core = threads.startError, threads.core == nil {
            Text("Agent threads could not start: \(core)").font(T.sm).foregroundStyle(T.badInk).padding(24).frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if let w = workspace {
            let key = threads.workspaceKey(w)
            HStack(spacing: 0) {
                ThreadList(model: model, threads: threads, workspaceKey: key).frame(width: 250)
                Divider().overlay(T.line)
                Group {
                    if let id = threads.selected, !threads.creating, let s = threads.summary(id), s.workspace == key {
                        ThreadDetail(model: model, threads: threads, id: id).id(id)
                    } else if threads.creating || threads.threads(in: key).isEmpty {
                        NewThreadView(threads: threads, workspace: w)
                    } else {
                        Text("Pick a thread, or start a new one.").font(T.sm).foregroundStyle(T.muted).frame(maxWidth: .infinity, maxHeight: .infinity)
                    }
                }
            }
            .onAppear { if threads.selected == nil, let first = threads.threads(in: key).first(where: { !$0.archived }) { threads.selected = first.id } }
        } else {
            Text("Start work in Design to talk to an agent here.").font(T.sm).foregroundStyle(T.muted).frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

/// One reading column for everything in an open thread, at every window size: the transcript, the pinned request and the composer.
enum TLayout {
    static let column: CGFloat = 860
    static let gutter: CGFloat = 16
}

/// An open thread: header, transcript, the pending request, and the composer.
struct ThreadDetail: View {
    @ObservedObject var model: AppModel
    @ObservedObject var threads: ThreadsModel
    let id: String
    @ObservedObject private var store: ThreadStore

    init(model: AppModel, threads: ThreadsModel, id: String) {
        self.model = model; self.threads = threads; self.id = id
        _store = ObservedObject(wrappedValue: threads.store(id))
    }

    var body: some View {
        GeometryReader { geo in detail(paneHeight: geo.size.height) }
    }

    private func detail(paneHeight: CGFloat) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text(store.title.isEmpty ? "New thread" : store.title).font(.system(size: 14, weight: .semibold)).lineLimit(1)
                Pill(text: threads.provider(store.provider)?.name ?? store.provider)
                Pill(text: statusWords(store.status), tone: store.status == "waiting_for_user" ? .accent : store.status == "failed" ? .bad : store.status == "running" ? .info : .neutral)
                Spacer()
            }.padding(.horizontal, 16).padding(.vertical, 9)
            Divider().overlay(T.line)
            if store.loaded {
                TranscriptView(ctx: TCtx(threads: threads, store: store, app: model), store: store)
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            Divider().overlay(T.line)
            VStack(spacing: 10) {
                if let p = store.pending.first {
                    RequestCard(threads: threads, thread: id, pending: p, more: store.pending.count - 1, maxHeight: paneHeight * 0.55).id(p.id)
                }
                ThreadComposer(threads: threads, store: store)
            }
            .padding(.vertical, 12).padding(.horizontal, TLayout.gutter).frame(maxWidth: TLayout.column).frame(maxWidth: .infinity).background(T.bg)
        }
    }
}

// MARK: The list

struct ThreadList: View {
    @ObservedObject var model: AppModel
    @ObservedObject var threads: ThreadsModel
    let workspaceKey: String
    @State private var showArchived = false
    @State private var renaming: TSummary?

    private var mine: [TSummary] { threads.threads(in: workspaceKey) }
    private var waiting: [TSummary] { mine.filter { !$0.archived && ($0.status == "waiting_for_user" || $0.pending > 0) } }
    private var running: [TSummary] { mine.filter { !$0.archived && $0.status == "running" && $0.pending == 0 } }
    private var idle: [TSummary] { mine.filter { !$0.archived && $0.status != "running" && $0.status != "waiting_for_user" && $0.pending == 0 } }
    private var archived: [TSummary] { mine.filter(\.archived) }
    /// Threads of other workspaces that are waiting for you stay one click away.
    private var elsewhere: Int { threads.all.filter { !$0.archived && $0.pending > 0 && $0.workspace != workspaceKey }.count }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Threads").font(.system(size: 13, weight: .semibold))
                Spacer()
                Button { threads.creating = true } label: { Label("New thread", systemImage: "plus") }.buttonStyle(.shellSmall)
            }.padding(.horizontal, 12).frame(height: 40)
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    section("Waiting for you", waiting, tone: .accent)
                    section("Running", running, tone: .info)
                    section("Idle", idle, tone: .neutral)
                    if !archived.isEmpty {
                        Button { showArchived.toggle() } label: {
                            HStack(spacing: 4) {
                                Image(systemName: showArchived ? "chevron.down" : "chevron.right").font(.system(size: 9))
                                Text("ARCHIVED").font(.system(size: 10.5, weight: .semibold)); Text("\(archived.count)").font(T.xxs)
                            }.foregroundStyle(T.faint).padding(.top, 10).padding(.horizontal, 4)
                        }.buttonStyle(.plain)
                        if showArchived { ForEach(archived) { row($0) } }
                    }
                    if mine.isEmpty { Text("No threads in this workspace yet.").font(T.xs).foregroundStyle(T.faint).padding(8) }
                    if elsewhere > 0 { Text("\(elsewhere) more \(elsewhere == 1 ? "thread is" : "threads are") waiting for you in other workspaces.").font(T.xxs).foregroundStyle(T.accentInk).padding(8) }
                }.padding(8)
            }
        }
        .background(T.bg)
        .sheet(item: $renaming) { s in RenameSheet(threads: threads, summary: s) { renaming = nil } }
    }

    @ViewBuilder private func section(_ title: String, _ rows: [TSummary], tone: Tone) -> some View {
        if !rows.isEmpty {
            HStack(spacing: 5) {
                Text(title.uppercased()).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(tone == .accent ? T.accentInk : T.faint)
                Text("\(rows.count)").font(T.xxs).foregroundStyle(T.faint)
            }.padding(.top, 10).padding(.horizontal, 4).padding(.bottom, 2)
            ForEach(rows) { row($0) }
        }
    }

    private func row(_ s: TSummary) -> some View {
        let on = threads.selected == s.id && !threads.creating
        return Button { threads.selected = s.id; threads.creating = false } label: {
            HStack(alignment: .top, spacing: 8) {
                ProviderMark(id: s.provider)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 5) {
                        Text(s.title.isEmpty ? "New thread" : s.title).font(T.sm.weight(.medium)).lineLimit(1)
                        Spacer(minLength: 4)
                        if s.pending > 0 { Text("\(s.pending)").font(T.xxs.weight(.semibold)).foregroundStyle(.white).padding(.horizontal, 6).frame(height: 16).background(Capsule().fill(T.accent)).help("Waiting for your answer") }
                        else if s.status == "running" { ProgressView().controlSize(.mini).scaleEffect(0.7) }
                        else if s.status == "failed" { Dot(tone: .bad) }
                    }
                    if !s.preview.isEmpty { Text(s.preview.replacingOccurrences(of: "**", with: "").replacingOccurrences(of: "`", with: "")).font(T.xxs).foregroundStyle(T.muted).lineLimit(2).multilineTextAlignment(.leading) }
                    HStack(spacing: 6) {
                        Text(relativeTime(ms: s.updatedAt)).font(T.xxs).foregroundStyle(T.faint)
                        if s.queued > 0 { Text("\(s.queued) queued").font(T.xxs).foregroundStyle(T.faint) }
                    }
                }
            }
            .padding(8).frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 7).fill(on ? T.press : Color.clear))
            .overlay(RoundedRectangle(cornerRadius: 7).stroke(on ? T.lineStrong : Color.clear))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button("Rename…") { renaming = s }
            Button(s.archived ? "Restore" : "Archive") { threads.archive(s.id, !s.archived) }
            Divider()
            Button("Delete…", role: .destructive) { askDelete(s) }
        }
    }

    private func askDelete(_ s: TSummary) {
        let t = threads
        model.dialog = .confirm(Confirm(title: "Delete \u{201C}\(s.title)\u{201D}?", message: "The thread and its saved points are removed. Files the agent already changed stay as they are. This cannot be undone.", label: "Delete", destructive: true) {
            t.delete(s.id)
        })
    }
}

struct ProviderMark: View {
    let id: String
    var body: some View {
        let (letter, ink, soft): (String, Color, Color) = switch id {
        case "claude_code": ("C", T.accentInk, T.accentSoft)
        case "codex": ("X", T.blueInk, T.blueSoft)
        case "antigravity": ("A", T.violetInk, T.panel3)
        default: ("?", T.muted, T.panel2)
        }
        Text(letter).font(.system(size: 11, weight: .bold)).foregroundStyle(ink).frame(width: 22, height: 22).background(RoundedRectangle(cornerRadius: 6).fill(soft))
    }
}

struct RenameSheet: View {
    let threads: ThreadsModel
    let summary: TSummary
    let done: () -> Void
    @State private var title = ""
    var body: some View {
        DialogFrame(title: "Rename thread", width: 420) {
            ShellTextField(placeholder: "Thread name", text: $title)
        } buttons: {
            Button("Cancel", action: done).buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button("Rename") { threads.rename(summary.id, title.trimmingCharacters(in: .whitespaces)); done() }.buttonStyle(.shellPrimary).disabled(title.trimmingCharacters(in: .whitespaces).isEmpty).keyboardShortcut(.defaultAction)
        }.onAppear { title = summary.title }
    }
}

func relativeTime(ms: Int) -> String {
    guard ms > 0 else { return "" }
    let s = Date().timeIntervalSince(Date(timeIntervalSince1970: Double(ms) / 1000))
    if s < 45 { return "just now" }
    let f = RelativeDateTimeFormatter()
    f.unitsStyle = .short
    return f.localizedString(for: Date(timeIntervalSince1970: Double(ms) / 1000), relativeTo: Date())
}

// MARK: Waiting for you everywhere

/// The count of requests waiting across threads, in the top bar. Click: the first thread that waits.
struct PendingBadge: View {
    @ObservedObject var model: AppModel
    @ObservedObject var threads: ThreadsModel
    var body: some View {
        let n = threads.pendingCount
        if n > 0 {
            Button {
                if let first = threads.waiting.first { Task { await threads.open(thread: first["thread"].s) } }
            } label: {
                HStack(spacing: 4) { Image(systemName: "hand.raised.fill").font(.system(size: 10)); Text("\(n) waiting") }
            }
            .buttonStyle(.shellSmall).foregroundStyle(T.accentInk).help("Agents are waiting for your answer. Click to open the first one.")
        }
    }
}
