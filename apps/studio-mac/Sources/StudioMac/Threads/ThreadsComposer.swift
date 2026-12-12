import AppKit
import SwiftUI

/// A small menu with a caption and the current value: the pickers of the composer.
struct OptionMenu: View {
    struct Option: Identifiable { let id: String; let label: String; var note: String = ""; var enabled = true }
    let caption: String
    let value: String
    let options: [Option]
    let select: (String) -> Void
    var body: some View {
        Menu {
            ForEach(options) { o in
                Button { select(o.id) } label: { Text(o.label + (o.note.isEmpty ? "" : " — " + o.note)) }.disabled(!o.enabled)
            }
        } label: {
            Text(caption.isEmpty ? value : "\(caption): \(value)").font(T.xs).foregroundStyle(T.ink)
        }
        .menuStyle(.borderlessButton).menuIndicator(.visible).fixedSize()
    }
}

/// The text box: Enter sends, Shift+Enter starts a new line at the caret. A real text view (not a SwiftUI field), because a field
/// gives no caret and a newline added to the bound text would always land at the end.
struct MessageField: View {
    @Binding var text: String
    let placeholder: String
    let send: () -> Void
    @State private var height: CGFloat = 18
    var body: some View {
        ComposerTextView(text: $text, placeholder: placeholder, send: send, height: $height)
            .frame(height: height)
            .padding(10)
            .background(RoundedRectangle(cornerRadius: 8).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
    }
}

final class ComposerNSTextView: NSTextView {
    var onSend: (() -> Void)?
    var placeholder = ""

    /// Enter sends; Shift+Enter (and Option+Enter) puts a line break where the caret is, replacing a selection.
    override func keyDown(with event: NSEvent) {
        if (event.keyCode == 36 || event.keyCode == 76), !hasMarkedText() {
            if event.modifierFlags.intersection([.shift, .option]).isEmpty { onSend?() } else { insertText("\n", replacementRange: selectedRange()) }
            return
        }
        super.keyDown(with: event)
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard string.isEmpty, !placeholder.isEmpty else { return }
        let pad = textContainer?.lineFragmentPadding ?? 0
        (placeholder as NSString).draw(at: NSPoint(x: textContainerInset.width + pad, y: textContainerInset.height), withAttributes: [.font: font ?? NSFont.systemFont(ofSize: 13), .foregroundColor: NSColor(T.faint)])
    }
}

struct ComposerTextView: NSViewRepresentable {
    @Binding var text: String
    let placeholder: String
    let send: () -> Void
    @Binding var height: CGFloat
    static let lineHeight: CGFloat = 17

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> NSScrollView {
        let tv = ComposerNSTextView()
        tv.isRichText = false; tv.allowsUndo = true
        tv.drawsBackground = false
        tv.font = NSFont.systemFont(ofSize: 13)
        tv.textColor = NSColor(T.ink)
        tv.insertionPointColor = NSColor(T.ink)
        tv.textContainerInset = .zero
        tv.textContainer?.lineFragmentPadding = 0
        tv.isVerticallyResizable = true; tv.isHorizontallyResizable = false
        tv.autoresizingMask = [.width]
        tv.textContainer?.widthTracksTextView = true
        tv.isAutomaticQuoteSubstitutionEnabled = false; tv.isAutomaticDashSubstitutionEnabled = false
        tv.delegate = context.coordinator
        tv.string = text
        tv.onSend = { context.coordinator.parent.send() }
        tv.placeholder = placeholder
        let sv = NSScrollView()
        sv.documentView = tv
        sv.drawsBackground = false; sv.hasVerticalScroller = false; sv.borderType = .noBorder
        context.coordinator.view = tv
        DispatchQueue.main.async { context.coordinator.measure() }
        return sv
    }

    func updateNSView(_ sv: NSScrollView, context: Context) {
        context.coordinator.parent = self
        guard let tv = sv.documentView as? ComposerNSTextView else { return }
        tv.placeholder = placeholder
        if tv.string != text {
            let sel = tv.selectedRange()
            tv.string = text
            tv.setSelectedRange(NSRange(location: min(sel.location, (text as NSString).length), length: 0))
        }
        tv.needsDisplay = true
        context.coordinator.measure()
    }

    @MainActor final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: ComposerTextView
        weak var view: ComposerNSTextView?
        init(_ p: ComposerTextView) { parent = p }
        func textDidChange(_ n: Notification) {
            guard let tv = view else { return }
            if parent.text != tv.string { parent.text = tv.string }
            tv.needsDisplay = true
            measure()
        }
        /// One line up to eight, then it scrolls.
        func measure() {
            guard let tv = view, let lm = tv.layoutManager, let tc = tv.textContainer else { return }
            if tv.frame.width < 1 { return }
            lm.ensureLayout(for: tc)
            let lines = max(1, min(8, Int((lm.usedRect(for: tc).height / ComposerTextView.lineHeight).rounded())))
            let h = CGFloat(lines) * ComposerTextView.lineHeight + 1
            if abs(h - parent.height) > 0.5 { DispatchQueue.main.async { self.parent.height = h } }
        }
    }
}

/// Messages waiting behind the run in progress, in the order they will start.
struct QueueList: View {
    let threads: ThreadsModel
    @ObservedObject var store: ThreadStore
    var body: some View {
        if !store.queue.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text("Waiting to be sent after this run").font(T.xxs).foregroundStyle(T.faint)
                ForEach(Array(store.queue.enumerated()), id: \.element.id) { i, q in
                    HStack(spacing: 6) {
                        Image(systemName: "clock").font(.system(size: 10)).foregroundStyle(T.faint)
                        Text(q.text).font(T.xs).lineLimit(1).truncationMode(.tail)
                        Spacer(minLength: 6)
                        Button { move(i, -1) } label: { Image(systemName: "chevron.up") }.buttonStyle(.shellGhost).disabled(i == 0).help("Send earlier")
                        Button { move(i, 1) } label: { Image(systemName: "chevron.down") }.buttonStyle(.shellGhost).disabled(i == store.queue.count - 1).help("Send later")
                        Button { threads.queueRemove(store.id, q.id) } label: { Image(systemName: "xmark") }.buttonStyle(.shellGhost).help("Remove")
                    }
                    .padding(.horizontal, 8).frame(height: 28)
                    .background(RoundedRectangle(cornerRadius: 6).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
                    .draggable(q.id)
                    .dropDestination(for: String.self) { ids, _ in
                        guard let from = ids.first, let a = store.queue.firstIndex(where: { $0.id == from }), a != i else { return false }
                        var order = store.queue.map(\.id); let m = order.remove(at: a); order.insert(m, at: i)
                        threads.queueReorder(store.id, order); return true
                    }
                }
            }
        }
    }

    private func move(_ i: Int, _ by: Int) {
        var order = store.queue.map(\.id)
        let m = order.remove(at: i); order.insert(m, at: i + by)
        threads.queueReorder(store.id, order)
    }
}

/// The composer of an open thread: pickers for its model, effort and mode; the text box; Send, or Queue and Steer and Stop while a run is going.
struct ThreadComposer: View {
    @ObservedObject var threads: ThreadsModel
    @ObservedObject var store: ThreadStore

    private var draft: Binding<String> { Binding(get: { threads.drafts[store.id] ?? "" }, set: { threads.drafts[store.id] = $0 }) }
    private var empty: Bool { draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    private var provider: TProvider? { threads.provider(store.provider) }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            QueueList(threads: threads, store: store)
            MessageField(text: draft, placeholder: store.running ? "Write a follow-up. It waits until this run is done, or steer the run now." : "Message the agent", send: { send(steer: false) })
            HStack(spacing: 12) {
                if let p = provider {
                    OptionMenu(caption: "Model", value: p.models.first { $0.key == store.model }?.name ?? store.model ?? "Default",
                               options: p.models.map { .init(id: $0.id, label: $0.name, note: $0.note) }) { id in threads.setModel(store.id, p.models.first { $0.id == id }?.key) }
                    if !p.efforts.isEmpty {
                        OptionMenu(caption: "Effort", value: (store.effort ?? "default").capitalized,
                                   options: [.init(id: "default", label: "Default")] + p.efforts.map { .init(id: $0, label: $0.capitalized) }) { threads.setEffort(store.id, $0 == "default" ? nil : $0) }
                    }
                    OptionMenu(caption: "Mode", value: modeWords(store.mode).name,
                               options: p.modes.map { .init(id: $0, label: modeWords($0).name) }) { threads.setMode(store.id, $0) }
                }
                Spacer()
                if store.running { Button { threads.interrupt(store.id) } label: { Label("Stop", systemImage: "stop.fill") }.buttonStyle(.shell) }
                if store.running { Button("Steer") { send(steer: true) }.buttonStyle(.shell).disabled(empty).help("Put this into the run in progress") }
                Button(store.running ? "Queue" : "Send") { send(steer: false) }.buttonStyle(.shellPrimary).disabled(empty)
            }
            if store.mode == "full_access" { ModeWarning(mode: store.mode) }
        }
    }

    private func send(steer: Bool) {
        let t = draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty else { return }
        if threads.send(store.id, t, steer: steer) != nil { threads.drafts[store.id] = "" }
    }
}

struct ModeWarning: View {
    let mode: String
    var body: some View {
        if mode == "full_access" {
            HStack(alignment: .top, spacing: 6) {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(T.warnInk).font(.system(size: 11))
                Text(modeWords(mode).note).font(T.xxs).foregroundStyle(T.warnInk).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// A new thread: who works on it, how it may act, and the first message.
struct NewThreadView: View {
    @ObservedObject var threads: ThreadsModel
    let workspace: Workspace
    @State private var provider = ""
    @State private var model = "default"
    @State private var effort = "default"
    @State private var mode = "approval_required"
    @State private var busy = false

    private var current: TProvider? { threads.provider(provider) ?? threads.providers.first { $0.installed } }
    private var draft: Binding<String> { Binding(get: { threads.drafts["new"] ?? "" }, set: { threads.drafts["new"] = $0 }) }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("New thread").font(.system(size: 16, weight: .semibold))
            Text("Pick who works on it and how much it may do on its own. You can change the model, effort and mode later.").font(T.sm).foregroundStyle(T.muted)
            VStack(alignment: .leading, spacing: 6) {
                FieldLabel(text: "Agent")
                HStack(spacing: 8) {
                    ForEach(threads.providers) { p in
                        Button { provider = p.id; model = "default"; effort = "default"; if !p.modes.contains(mode) { mode = p.modes.first ?? "approval_required" } } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(p.name).font(T.sm.weight(.medium))
                                Text(p.installed ? "Ready" : "Not installed").font(T.xxs).foregroundStyle(p.installed ? T.okInk : T.faint)
                            }
                            .padding(.horizontal, 12).padding(.vertical, 8).frame(minWidth: 130, alignment: .leading)
                            .background(RoundedRectangle(cornerRadius: 8).fill(current?.id == p.id ? T.accentSoft : T.panel))
                            .overlay(RoundedRectangle(cornerRadius: 8).stroke(current?.id == p.id ? T.accentLine : T.line))
                            .opacity(p.installed ? 1 : 0.5)
                        }.buttonStyle(.plain).disabled(!p.installed)
                    }
                }
            }
            if let p = current {
                HStack(alignment: .top, spacing: 24) {
                    VStack(alignment: .leading, spacing: 4) {
                        FieldLabel(text: "Model")
                        OptionMenu(caption: "", value: p.models.first { $0.id == model }?.name ?? "Default", options: p.models.map { .init(id: $0.id, label: $0.name, note: $0.note) }) { model = $0 }
                    }
                    if !p.efforts.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            FieldLabel(text: "Effort")
                            OptionMenu(caption: "", value: effort.capitalized, options: [.init(id: "default", label: "Default")] + p.efforts.map { .init(id: $0, label: $0.capitalized) }) { effort = $0 }
                        }
                    }
                    VStack(alignment: .leading, spacing: 4) {
                        FieldLabel(text: "What it may do")
                        OptionMenu(caption: "", value: modeWords(mode).name, options: p.modes.map { .init(id: $0, label: modeWords($0).name, note: modeWords($0).note) }) { mode = $0 }
                    }
                }
                ModeWarning(mode: mode)
                if mode != "full_access" { Text(modeWords(mode).note).font(T.xxs).foregroundStyle(T.faint) }
            } else {
                Text("None of the agents is installed on this Mac. Install Claude Code, Codex or Antigravity and come back.").font(T.sm).foregroundStyle(T.warnInk)
            }
            MessageField(text: draft, placeholder: "What should the agent do?", send: start)
            HStack {
                Spacer()
                if !threads.threads(in: threads.workspaceKey(workspace)).isEmpty { Button("Cancel") { threads.creating = false }.buttonStyle(.shell) }
                Button(busy ? "Starting…" : "Start") { start() }.buttonStyle(.shellPrimary).disabled(current == nil || busy)
            }
            Spacer(minLength: 0)
        }
        .padding(24).frame(maxWidth: 640, alignment: .topLeading).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .onAppear { if provider.isEmpty { provider = threads.providers.first { $0.installed }?.id ?? "" } }
    }

    func start() {
        guard let p = current, !busy else { return }
        let text = draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines)
        busy = true
        let m = p.models.first { $0.id == model }?.key
        let e = effort == "default" ? nil : effort
        Task {
            defer { busy = false }
            guard let id = await threads.create(workspace: workspace, provider: p.id, model: m, effort: e, mode: mode) else { return }
            if !text.isEmpty { _ = threads.send(id, text); threads.drafts["new"] = "" }
        }
    }
}
