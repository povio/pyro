import Combine
import SwiftUI

/// What a row needs to act on its thread.
struct TCtx {
    let threads: ThreadsModel
    let store: ThreadStore
    let app: AppModel?
}

/// Where the transcript was drawn, for the offscreen test to look at its pixels.
enum TranscriptProbe { nonisolated(unsafe) static var frame: CGRect? }

/// The transcript of one thread. A lazy stack of rows; each row watches its own item, so a text delta redraws one row.
struct TranscriptView: View {
    let ctx: TCtx
    @ObservedObject var store: ThreadStore
    @State private var distance: CGFloat = 0
    @State private var viewport: CGFloat = 0
    private let bottom = "transcript-bottom"

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(store.rows) { row in TRowView(ctx: ctx, row: row) }
                    if store.rows.isEmpty && store.loaded { Text("Nothing here yet. Write a message below to get the agent going.").font(T.sm).foregroundStyle(T.muted).padding(.top, 8) }
                    Color.clear.frame(height: 1).id(bottom)
                        .background(GeometryReader { g in Color.clear.preference(key: BottomKey.self, value: g.frame(in: .named("transcript")).maxY) })
                }
                .padding(.vertical, 16).padding(.horizontal, TLayout.gutter).frame(maxWidth: TLayout.column, alignment: .leading).frame(maxWidth: .infinity)
            }
            .defaultScrollAnchor(.bottom)
            .coordinateSpace(name: "transcript")
            .background(GeometryReader { g in Color.clear.onAppear { viewport = g.size.height; TranscriptProbe.frame = g.frame(in: .global) }.onChange(of: g.size.height) { _, h in viewport = h; TranscriptProbe.frame = g.frame(in: .global) } })
            .onPreferenceChange(BottomKey.self) { y in distance = y - viewport }
            .onAppear {
                for d in [0.05, 0.3] { DispatchQueue.main.asyncAfter(deadline: .now() + d) { proxy.scrollTo(bottom, anchor: .bottom) } }
            }
            .onReceive(store.tick) { _ in
                // The distance is still the one from before this batch grew the content: follow only when the person was at the bottom.
                if distance < 120 { DispatchQueue.main.async { proxy.scrollTo(bottom, anchor: .bottom) } }
            }
        }
    }
}

private struct BottomKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value = nextValue() }
}

struct TRowView: View {
    let ctx: TCtx
    let row: TRow
    var body: some View {
        switch row {
        case .item(let item): ItemView(ctx: ctx, item: item)
        case .block(let block): BlockRow(block: block)
        case .footer(let run): RunFooter(ctx: ctx, store: ctx.store, run: run)
        }
    }
}

struct ItemView: View {
    let ctx: TCtx
    @ObservedObject var item: TItem

    var body: some View {
        switch item.type {
        case .user: UserRow(item: item)
        case .assistant:
            // Inside a helper: the blocks of the message, in a plain stack (a top-level message has a row per block instead).
            VStack(alignment: .leading, spacing: 8) { ForEach(item.blocks) { BlockRow(block: $0) } }
        case .reasoning: ReasoningRow(item: item)
        case .tool: ToolRow(item: item)
        case .file: TFileRow(item: item)
        case .subagent: SubagentRow(ctx: ctx, item: item)
        case .request: RequestRecord(item: item)
        case .error:
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(T.badInk).font(.system(size: 12))
                Text(item.text).font(T.sm).foregroundStyle(T.ink).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
            .padding(10).background(RoundedRectangle(cornerRadius: 8).fill(T.badSoft)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.badLine))
        case .plan: TPlanRow(item: item)
        case .notice:
            HStack(spacing: 6) {
                Image(systemName: "info.circle").font(.system(size: 11)).foregroundStyle(T.faint)
                Text(item.text).font(T.xs).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// One block of assistant text; only this row redraws while the block is the one being written.
struct BlockRow: View {
    @ObservedObject var block: TBlock
    var body: some View {
        HStack(alignment: .bottom, spacing: 6) {
            if !block.text.isEmpty { MarkdownText(text: block.text) }
            if block.streaming { ProgressView().controlSize(.mini).scaleEffect(0.7) }
            if block.text.isEmpty && !block.streaming { Color.clear.frame(height: 1) }
        }
    }
}

struct UserRow: View {
    @ObservedObject var item: TItem
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(item.steer ? "You, to the run in progress" : "You").font(T.xxs).foregroundStyle(T.blueInk)
            Text(item.text).font(T.sm).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        }
        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 8).fill(T.blueSoft)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.blueLine))
    }
}

struct ReasoningRow: View {
    @ObservedObject var item: TItem
    @State private var open = false
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button { open.toggle() } label: {
                HStack(spacing: 5) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 9)).frame(width: 10)
                    Text(item.done ? "Thought about it" : "Thinking…").font(T.xs).italic()
                }.foregroundStyle(T.muted)
            }.buttonStyle(.plain)
            if open { Text(item.text).font(T.xs).foregroundStyle(T.muted).textSelection(.enabled).fixedSize(horizontal: false, vertical: true).padding(.leading, 15) }
        }
    }
}

/// A collapsible one-line row: icon, title, trailing detail; the body shows when open.
struct FoldRow<Body: View, Trailing: View>: View {
    let icon: String
    var tone: Color = T.muted
    let title: String
    var subtitle = ""
    var mono = false
    @ViewBuilder var trailing: Trailing
    @ViewBuilder var content: Body
    @State private var open = false
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { open.toggle() } label: {
                HStack(spacing: 8) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 9)).foregroundStyle(T.faint).frame(width: 10)
                    Image(systemName: icon).font(.system(size: 11)).foregroundStyle(tone).frame(width: 14)
                    Text(title).font(T.xs.weight(.medium)).foregroundStyle(T.ink).lineLimit(1)
                    if !subtitle.isEmpty { Text(subtitle).font(mono ? T.mono : T.xs).foregroundStyle(T.muted).lineLimit(1).truncationMode(.middle) }
                    Spacer(minLength: 8)
                    trailing
                }
                .padding(.horizontal, 8).frame(minHeight: 28).contentShape(Rectangle())
            }.buttonStyle(.plain)
            if open { Divider().overlay(T.line); content.padding(8) }
        }
        .background(RoundedRectangle(cornerRadius: 6).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
    }
}

struct ToolRow: View {
    @ObservedObject var item: TItem
    var body: some View {
        FoldRow(icon: "wrench.and.screwdriver", title: item.name, subtitle: item.input.components(separatedBy: "\n").first ?? "", mono: true) {
            switch item.status {
            case "running": ProgressView().controlSize(.mini).scaleEffect(0.7)
            case "failed": Image(systemName: "xmark.circle.fill").foregroundStyle(T.badInk).font(.system(size: 12))
            default: Image(systemName: "checkmark.circle.fill").foregroundStyle(T.okInk).font(.system(size: 12))
            }
        } content: {
            VStack(alignment: .leading, spacing: 6) {
                if !item.input.isEmpty { labelled("Input", item.input) }
                if !item.output.isEmpty { labelled("Output", item.output) } else if item.status != "running" { Text("No output").font(T.xxs).foregroundStyle(T.faint) }
            }
        }
    }
    private func labelled(_ label: String, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label).font(T.xxs).foregroundStyle(T.faint)
            ScrollView { Text(text.count > 20_000 ? String(text.prefix(20_000)) + "\n… (cut)" : text).font(T.mono).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading) }.frame(maxHeight: 180)
        }
    }
}

struct TFileRow: View {
    @ObservedObject var item: TItem
    var body: some View {
        let c = item.changeCounts
        FoldRow(icon: "doc.text", tone: T.blueInk, title: item.path, mono: true) {
            HStack(spacing: 6) {
                if c.added + c.removed > 0 {
                    Text("+\(c.added)").font(T.mono).foregroundStyle(T.okInk)
                    Text("-\(c.removed)").font(T.mono).foregroundStyle(T.badInk)
                } else if !item.summary.isEmpty { Text(item.summary).font(T.xxs).foregroundStyle(T.muted).lineLimit(1) }
            }
        } content: {
            if item.summary.isEmpty { Text("The agent gave no details of this change.").font(T.xs).foregroundStyle(T.muted) }
            else if c.added + c.removed > 0 { ScrollView { DiffText(text: item.summary) }.frame(maxHeight: 260) }
            else { Text(item.summary).font(T.mono).textSelection(.enabled) }
        }
    }
}

struct SubagentRow: View {
    let ctx: TCtx
    @ObservedObject var item: TItem
    @State private var open = true
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { open.toggle() } label: {
                HStack(spacing: 8) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 9)).foregroundStyle(T.faint).frame(width: 10)
                    Image(systemName: "person.2").font(.system(size: 11)).foregroundStyle(T.violetInk).frame(width: 14)
                    Text("Helper: \(item.name)").font(T.xs.weight(.medium)).foregroundStyle(T.ink)
                    Text("\(item.children.count) \(item.children.count == 1 ? "step" : "steps")").font(T.xxs).foregroundStyle(T.faint)
                    Spacer()
                    if item.status == "running" { ProgressView().controlSize(.mini).scaleEffect(0.7) }
                    else { Image(systemName: item.status == "failed" ? "xmark.circle.fill" : "checkmark.circle.fill").font(.system(size: 12)).foregroundStyle(item.status == "failed" ? T.badInk : T.okInk) }
                }.padding(.horizontal, 8).frame(minHeight: 28).contentShape(Rectangle())
            }.buttonStyle(.plain)
            if open {
                VStack(alignment: .leading, spacing: 8) { ForEach(item.children) { ItemView(ctx: ctx, item: $0) } }
                    .padding(.leading, 12).padding(.trailing, 8).padding(.bottom, 8)
                    .overlay(alignment: .leading) { Rectangle().fill(T.lineStrong).frame(width: 2).padding(.leading, 5) }
            }
        }
        .background(RoundedRectangle(cornerRadius: 6).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
    }
}

struct TPlanRow: View {
    @ObservedObject var item: TItem
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) { Image(systemName: "checklist").foregroundStyle(T.accentInk); Text("Plan").font(T.xs.weight(.semibold)); if !item.done { ProgressView().controlSize(.mini).scaleEffect(0.7) } }
            ForEach(Array(lines.enumerated()), id: \.offset) { _, l in
                HStack(alignment: .firstTextBaseline, spacing: 7) {
                    Image(systemName: l.done ? "checkmark.square.fill" : "square").font(.system(size: 11)).foregroundStyle(l.done ? T.okInk : T.faint)
                    Text(inlineMarkdown(l.text)).font(T.sm).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 8).fill(T.accentSoft.opacity(0.5))).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.accentLine))
    }

    private var lines: [(text: String, done: Bool)] {
        item.text.components(separatedBy: "\n").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }.map { l in
            var s = l, done = false
            for p in ["- [x] ", "- [X] ", "* [x] "] where s.hasPrefix(p) { s = String(s.dropFirst(p.count)); done = true }
            for p in ["- [ ] ", "* [ ] ", "- ", "* "] where s.hasPrefix(p) && !done { s = String(s.dropFirst(p.count)); break }
            return (s, done)
        }
    }
}

// MARK: Run footer

struct RunFooter: View {
    let ctx: TCtx
    @ObservedObject var store: ThreadStore
    @ObservedObject var run: TRun
    @State private var diffOpen = false
    @State private var diff = ""
    @State private var loading = false
    /// Whether the run changed any file (asked of git once the run is over); nil until known.
    @State private var changed: Bool?

    private var isLatest: Bool { store.runs.last?.id == run.id }
    private var canView: Bool { Self.offers(checkpoint: run.checkpoint != nil, changed: changed, latest: isLatest, failed: run.status == "failed").view }
    private var canRollBack: Bool { Self.offers(checkpoint: run.checkpoint != nil, changed: changed, latest: isLatest, failed: run.status == "failed").rollBack }

    /// Which buttons a finished run's footer shows. Viewing needs changes. Going back needs changes too, or a later run (which
    /// the rollback would remove too); a run that failed without changing anything offers neither.
    static func offers(checkpoint: Bool, changed: Bool?, latest: Bool, failed: Bool) -> (view: Bool, rollBack: Bool) {
        guard checkpoint, let changed else { return (false, false) }
        return (changed, changed || (!latest && !failed))
    }

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: icon).font(.system(size: 11)).foregroundStyle(tone)
            Text(words).font(T.xxs).foregroundStyle(T.muted).lineLimit(1)
            Spacer(minLength: 8)
            if canView { Button("View changes") { open() }.buttonStyle(.shellSmall) }
            if canRollBack { Button("Roll back to here") { askRollBack() }.buttonStyle(.shellSmall).disabled(store.running).help(store.running ? "Stop the run first" : "") }
        }
        .task(id: "\(run.status)-\(run.checkpoint ?? -1)-\(store.runs.count)-\(store.status)") {
            guard run.checkpoint != nil, run.status != "running" else { changed = nil; return }
            let d = await ctx.threads.turnDiff(ctx.store.id, run: run.id)
            changed = !d.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }
        .padding(.horizontal, 2).padding(.top, 2)
        .overlay(alignment: .top) { Rectangle().fill(T.line).frame(height: 1).offset(y: -4) }
        .sheet(isPresented: $diffOpen) { TDiffSheet(title: "What this run changed", diff: diff, loading: loading) { diffOpen = false } }
    }

    private var icon: String { run.status == "completed" ? "checkmark.circle" : run.status == "interrupted" ? "stop.circle" : "xmark.circle" }
    private var tone: Color { run.status == "completed" ? T.okInk : run.status == "interrupted" ? T.warnInk : T.badInk }
    private var words: String {
        switch run.status {
        case "interrupted": return "Stopped"
        case "failed": return "Failed" + (run.error.map { ": " + String($0.prefix(80)) } ?? "")
        default:
            var parts = ["Done"]
            if let u = run.usage, u["input_tokens"].i + u["output_tokens"].i > 0 { parts.append("\(u["input_tokens"].i) tokens in, \(u["output_tokens"].i) out") }
            if let c = run.usage?["cost_usd"], c.exists, let d = c.v as? Double { parts.append(String(format: "$%.2f", d)) }
            return parts.joined(separator: " · ")
        }
    }

    func open() {
        diffOpen = true; loading = true; diff = ""
        let (threads, id, runId) = (ctx.threads, ctx.store.id, run.id)
        Task { diff = await threads.turnDiff(id, run: runId); loading = false }
    }

    private func askRollBack() {
        let (threads, id, runId) = (ctx.threads, ctx.store.id, run.id)
        ctx.app?.dialog = .confirm(Confirm(title: "Roll back to here?", message: "Your files go back to how they were before this run started, and this run and everything after it are removed from the thread. This cannot be undone.", label: "Roll back", destructive: true) {
            threads.rollback(id, run: runId)
        })
    }
}

struct TDiffSheet: View {
    let title: String
    let diff: String
    let loading: Bool
    let close: () -> Void
    var body: some View {
        VStack(spacing: 0) {
            HStack { Text(title).font(.system(size: 15, weight: .semibold)); Spacer(); Button("Close", action: close).buttonStyle(.shell).keyboardShortcut(.cancelAction) }.padding(14)
            Divider().overlay(T.line)
            if loading { ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity) }
            else if diff.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { Text("No file changes were recorded for this run.").font(T.sm).foregroundStyle(T.muted).frame(maxWidth: .infinity, maxHeight: .infinity) }
            else { ScrollView { DiffText(text: diff).padding(.vertical, 8) } }
        }
        .frame(width: 760, height: 520).background(T.panel).foregroundStyle(T.ink).preferredColorScheme(.dark)
    }
}
