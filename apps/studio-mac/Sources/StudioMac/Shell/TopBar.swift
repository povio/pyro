import AppKit
import SwiftUI

/// The top bar adapts to its width. Priorities, first to last to give way:
/// 0 everything; 1 icon-only Update and Sign off; 2 mode tabs become a menu, the dev server chip is its dot and port, and the
/// secondary actions (Update, Sign off) move into an overflow menu; 3 the switcher shrinks to its icon. Save and Share keep their labels.
/// Whether the window is full screen: its close, minimise and zoom buttons are gone then, and so is the gap kept for them.
@MainActor
final class WindowChrome: ObservableObject {
    static let shared = WindowChrome()
    @Published private(set) var fullScreen = false
    private init() {
        let nc = NotificationCenter.default
        nc.addObserver(forName: NSWindow.didEnterFullScreenNotification, object: nil, queue: .main) { [weak self] _ in MainActor.assumeIsolated { self?.fullScreen = true } }
        nc.addObserver(forName: NSWindow.didExitFullScreenNotification, object: nil, queue: .main) { [weak self] _ in MainActor.assumeIsolated { self?.fullScreen = false } }
    }
    /// The room the bar leaves at its left for the traffic lights.
    var trafficLights: CGFloat { fullScreen ? 0 : TopBar.trafficLights }
}

/// An empty stretch of the bar that moves the window (the title bar is hidden, so the bar is what a person drags); a double click zooms it.
struct WindowDragRegion: NSViewRepresentable {
    final class V: NSView {
        override var mouseDownCanMoveWindow: Bool { true }
        override func mouseDown(with event: NSEvent) {
            if event.clickCount == 2 { window?.zoom(nil) } else { window?.performDrag(with: event) }
        }
    }
    func makeNSView(context: Context) -> NSView { V() }
    func updateNSView(_ view: NSView, context: Context) {}
}

struct TopBar: View {
    @ObservedObject var model: AppModel
    @ObservedObject private var chrome = WindowChrome.shared
    /// The window's close, minimise and zoom buttons sit in the top left of the bar.
    static let trafficLights: CGFloat = 70

    var body: some View {
        ViewThatFits(in: .horizontal) {
            bar(level: 0)
            bar(level: 1)
            bar(level: 2)
            bar(level: 3)
        }
        .padding(.leading, 12 + chrome.trafficLights).padding(.trailing, 12).frame(height: 44)
        .background(WindowDragRegion())
        .background(T.panel)
        .overlay(alignment: .bottom) { Rectangle().fill(T.line).frame(height: 1) }
    }

    private func bar(level: Int) -> some View {
        HStack(spacing: 6) {
            Button { model.goHome() } label: { Logo() }.buttonStyle(.plain).help("All projects")
            ProjectMenu(model: model)
            Rectangle().fill(T.line).frame(width: 1, height: 18)
            if let w = model.current { SwitcherButton(model: model, ws: w, maxWidth: level >= 3 ? 120 : 220) }
            Spacer(minLength: 8)
            if level >= 2 { ModeMenu(model: model) } else { ModeTabs(model: model) }
            Spacer(minLength: 8)
            Button { model.assistant.spotlight = true } label: {
                if level >= 2 { Image(systemName: "sparkles") } else { Label("\u{2318}K", systemImage: "sparkles") }
            }.buttonStyle(.shellSmall).help("Ask the assistant (\u{2318}K)")
            PendingBadge(model: model, threads: model.threads)
            Button { model.assistant.panelOpen.toggle() } label: { Image(systemName: "sidebar.right") }.buttonStyle(.shellGhost).help("Threads")
            if let w = model.current {
                DevChip(model: model, ws: w, compact: level >= 2).fixedSize()
                ActionButtons(model: model, ws: w, compact: level >= 1, overflow: level >= 2).fixedSize()
            }
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// The mode tabs when there is no room for them: the current mode, and the others in a menu.
struct ModeMenu: View {
    @ObservedObject var model: AppModel
    var body: some View {
        Menu {
            ForEach(StudioTab.allCases) { t in
                Button { model.assistant.user("set_mode", ["mode": t.rawValue.lowercased()]) } label: { Label(t.rawValue, systemImage: model.tab == t ? "checkmark" : "") }
            }
        } label: {
            Text(model.tab.rawValue).font(.system(size: 13, weight: .medium))
        }
        .menuStyle(.borderlessButton).menuIndicator(.visible).fixedSize()
        .padding(.horizontal, 8).frame(height: 28)
        .background(RoundedRectangle(cornerRadius: 6).fill(T.press))
        .help("Mode")
    }
}

struct ProjectMenu: View {
    @ObservedObject var model: AppModel
    var body: some View {
        Menu {
            Section("Projects") {
                ForEach(model.projects, id: \.id) { p in
                    Button { Task { await model.open(project: p.id) } } label: { Label(p.name, systemImage: p.id == model.projectId ? "checkmark" : "folder") }
                }
            }
            if let stack = model.stackSummary {
                Divider()
                Text("Stack: \(stack)")
            }
            Divider()
            Button("All projects") { model.goHome() }
        } label: {
            Text(model.project?.name ?? "").font(.system(size: 13, weight: .semibold)).lineLimit(1)
        }
        .menuStyle(.borderlessButton).menuIndicator(.visible).frame(maxWidth: 160).fixedSize()
    }
}

struct ModeTabs: View {
    @ObservedObject var model: AppModel
    var body: some View {
        HStack(spacing: 2) {
            ForEach(StudioTab.allCases) { t in
                Button { model.assistant.user("set_mode", ["mode": t.rawValue.lowercased()]) } label: {
                    Text(t.rawValue).font(.system(size: 13, weight: .medium))
                        .foregroundStyle(model.tab == t ? T.ink : T.muted)
                        .padding(.horizontal, 9).frame(height: 28)
                        .background(RoundedRectangle(cornerRadius: 6).fill(model.tab == t ? T.press : Color.clear))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .fixedSize()
    }
}

// MARK: Switcher

private func kindIcon(_ w: Workspace) -> String {
    switch w.kind {
    case .base: "lock"
    case .ticket: "ticket"
    case .scratch: "square.and.pencil"
    case .variant: "arrow.triangle.branch"
    }
}

private func name(_ w: Workspace) -> String {
    w.kind == .base ? w.base : (w.ticket.map { "\($0)  " } ?? "") + w.title
}

struct SwitcherButton: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    var maxWidth: CGFloat = 220
    @State private var open = false
    var body: some View {
        Button { open.toggle() } label: {
            HStack(spacing: 6) {
                Image(systemName: kindIcon(ws)).font(.system(size: 11)).foregroundStyle(T.muted)
                Text(name(ws)).font(.system(size: 13, weight: .medium)).lineLimit(1)
                if ws.status == .parked { Pill(text: "parked", tone: .warn) }
                Image(systemName: "chevron.down").font(.system(size: 9, weight: .bold)).foregroundStyle(T.muted)
            }
            .padding(.horizontal, 8).frame(height: 28).frame(maxWidth: maxWidth)
            .background(RoundedRectangle(cornerRadius: 6).fill(open ? T.press : T.panel2))
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        }
        .buttonStyle(.plain)
        .popover(isPresented: $open, arrowEdge: .bottom) { Switcher(model: model, close: { open = false }) }
    }
}

struct Switcher: View {
    @ObservedObject var model: AppModel
    var close: () -> Void

    private var live: [Workspace] { model.list.filter { $0.status == .active && $0.kind != .base } }
    private var roots: [Workspace] { live.filter { w in w.kind != .variant || !live.contains(where: { p in p.id == w.parent }) } }
    private var parked: [Workspace] { model.list.filter { $0.status == .parked } }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    header("Base")
                    ForEach(model.list.filter { $0.kind == .base }, id: \.id) { row($0, indent: 0) }
                    header("Work")
                    if roots.isEmpty { Text("Nothing started. Start work to make a workspace.").font(T.xs).foregroundStyle(T.faint).padding(.horizontal, 8).padding(.vertical, 4) }
                    ForEach(roots, id: \.id) { r in
                        row(r, indent: 0)
                        ForEach(live.filter { $0.kind == .variant && $0.parent == r.id }, id: \.id) { row($0, indent: 1) }
                    }
                    if !parked.isEmpty {
                        Divider().overlay(T.line).padding(.vertical, 4)
                        header("Parked")
                        ForEach(parked, id: \.id) { row($0, indent: 0) }
                    }
                }
                .padding(6)
            }
            .frame(maxHeight: 380)
            Divider().overlay(T.line)
            Button { close(); model.dialog = .startWork(carryBase: false) } label: {
                Label("Start work", systemImage: "plus").frame(maxWidth: .infinity, alignment: .leading)
            }
            .buttonStyle(.shellGhost).padding(6)
        }
        .frame(width: 340)
        .background(T.panel)
        .preferredColorScheme(.dark)
    }

    private func header(_ t: String) -> some View {
        Text(t.uppercased()).font(.system(size: 10, weight: .semibold)).foregroundStyle(T.faint).padding(.horizontal, 8).padding(.top, 6).padding(.bottom, 2)
    }

    private func row(_ w: Workspace, indent: Int) -> some View {
        SwitcherRow(model: model, ws: w, indent: indent, close: close)
    }
}

struct SwitcherRow: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    let indent: Int
    var close: () -> Void
    @State private var hover = false

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: kindIcon(ws)).font(.system(size: 11)).foregroundStyle(T.muted).frame(width: 14)
            VStack(alignment: .leading, spacing: 1) {
                Text(name(ws)).font(T.sm).lineLimit(1)
                Text(ws.kind == .base ? "read-only" : ws.branch).font(T.mono).foregroundStyle(T.faint).lineLimit(1).truncationMode(.middle)
            }
            Spacer(minLength: 4)
            if ws.kind == .variant, let t = model.assistant.threads(of: ws.id).first { StatusDot(status: t.status).help("Thread: \(t.title)") }
            if !ws.changedFiles.isEmpty && ws.status == .active { Pill(text: "\(ws.changedFiles.count) unsaved", tone: .accent) }
            if ws.devServer.status == .running { Dot(tone: .ok).help("Dev server running") }
            if ws.current { Image(systemName: "checkmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(T.accentInk) }
            if ws.kind != .base {
                Menu {
                    if ws.status == .parked { Button("Resume") { close(); Task { await model.resume(ws) } } }
                    else { Button("Park") { close(); Task { await model.park(ws) } } }
                    if ws.kind == .variant {
                        Button("Keep this variant") { close(); Task { await model.assistant.keep(ws) } }
                        if let t = model.assistant.threads(of: ws.id).first { Button("Open its thread") { close(); model.assistant.openThread = t.id; model.assistant.panelOpen = true } }
                    }
                    Button("Discard…", role: .destructive) { close(); if ws.kind == .variant { Task { await model.assistant.discard(ws) } } else { model.askDiscard(ws) } }
                } label: { Image(systemName: "ellipsis").foregroundStyle(T.muted).frame(width: 20, height: 20) }
                    .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize().opacity(hover ? 1 : 0.35)
            }
        }
        .padding(.leading, 8 + CGFloat(indent) * 18).padding(.trailing, 6).padding(.vertical, 5)
        .background(RoundedRectangle(cornerRadius: 6).fill(hover ? T.hover : Color.clear))
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture {
            close()
            if ws.status == .parked { Task { await model.resume(ws) } } else { Task { await model.select(ws) } }
        }
    }
}

// MARK: Dev server

struct DevChip: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    var compact = false
    @State private var open = false

    private var parts: (String, Tone) {
        let s = ws.devServer
        switch s.status {
        case .running: return ("Running" + (s.port.map { " :\($0)" } ?? ""), .ok)
        case .starting: return ("Starting…", .warn)
        case .installing: return ("Installing…", .warn)
        case .failed: return ("Failed", .bad)
        case .stopped: return ("Dev server off", .neutral)
        }
    }

    var body: some View {
        Button { open.toggle(); Task { await model.loadOutput(ws) } } label: {
            HStack(spacing: 5) {
                Dot(tone: parts.1)
                Text(compact ? (ws.devServer.port.map { ":\($0)" } ?? "") : parts.0).font(T.xs).foregroundStyle(T.ink).lineLimit(1)
            }
            .padding(.horizontal, 8).frame(height: 26)
            .background(Capsule().fill(T.panel2)).overlay(Capsule().stroke(T.line))
        }
        .buttonStyle(.plain).disabled(ws.status == .parked).help(parts.0)
        .popover(isPresented: $open, arrowEdge: .bottom) { DevPopover(model: model, ws: ws) }
    }
}

struct DevPopover: View {
    @ObservedObject var model: AppModel
    let ws: Workspace

    private var live: Workspace { model.ws(ws.id, in: ws.project) ?? ws }

    var body: some View {
        let s = live.devServer
        let lines = model.output[model.key(ws.project, ws.id)] ?? []
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Dev server").font(.system(size: 13, weight: .semibold))
                Spacer()
                switch s.status {
                case .stopped, .failed:
                    Button("Start") { Task { await model.dev(live, .start) } }.buttonStyle(.shellPrimary)
                default:
                    Button("Restart") { Task { await model.dev(live, .restart) } }.buttonStyle(.shell)
                    Button("Stop") { Task { await model.dev(live, .stop) } }.buttonStyle(.shell)
                }
            }
            if let url = s.url { Text(url).font(T.mono).foregroundStyle(T.blueInk).textSelection(.enabled) }
            if let m = s.message { Text(m).font(T.xs).foregroundStyle(s.status == .failed ? T.badInk : T.muted) }
            if let c = s.command { Text(c).font(T.mono).foregroundStyle(T.faint) }
            ScrollViewReader { proxy in
                ScrollView {
                    Text(lines.isEmpty ? "No output yet." : lines.suffix(200).joined(separator: "\n"))
                        .font(.system(size: 10.5, design: .monospaced)).foregroundStyle(lines.isEmpty ? T.faint : T.muted)
                        .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled).id("end")
                }
                .frame(height: 200).padding(8)
                .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
                .onChange(of: lines.count) { _, _ in proxy.scrollTo("end", anchor: .bottom) }
            }
        }
        .padding(12).frame(width: 440).background(T.panel).preferredColorScheme(.dark)
    }
}

// MARK: Buttons

struct ActionButtons: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    let compact: Bool
    var overflow = false

    var body: some View {
        let unsaved = ws.changedFiles.count + (ws.current ? model.pendingEdits : 0)
        let isBase = ws.kind == .base
        let live = ws.status == .active
        let open = ws.pullRequest.flatMap { $0.state == .open ? $0 : nil }
        let canShare = live && !isBase && ws.kind != .variant && (unsaved > 0 || ws.ahead > 0 || ws.unpushed > 0)
        HStack(spacing: 6) {
            if !overflow {
            Button { Task { await model.updateFromBase(ws) } } label: {
                if compact { Image(systemName: "arrow.down.to.line") }
                else { Label("Update from \(ws.base)", systemImage: "arrow.down.to.line") }
            }
            .buttonStyle(.shell).disabled(isBase || !live)
            .help(ws.behind > 0 ? "\(ws.base) has \(ws.behind) new changes" : "Bring \(ws.base) into this workspace")
            }

            // One accent button per screen: while an agent action waits for Approve, or Build has its own primary (Approve plan, Save plan), those are the primary ones.
            let quiet = model.assistant.approvals.isEmpty && model.tab != .build
            Button { Task { await model.save(ws) } } label: {
                HStack(spacing: 5) {
                    Text("Save")
                    if unsaved > 0 { Text("\(unsaved)").font(.system(size: 11)).padding(.horizontal, 5).background(Capsule().fill(.white.opacity(0.25))) }
                }
            }
            .buttonStyle(unsaved > 0 && quiet ? ShellButtonStyle(kind: .primary) : ShellButtonStyle()).disabled(unsaved == 0 && ws.unpushed == 0 || isBase || !live)
            .help(isBase ? "\(ws.base) is read-only" : unsaved > 0 ? "Save your changes" : "Nothing to save")

            if let pr = open {
                Button { if let u = URL(string: pr.url) { NSWorkspace.shared.open(u) } } label: {
                    HStack(spacing: 5) { Image(systemName: "arrow.triangle.pull"); Text("#\(pr.number)"); Dot(tone: checkTone(pr.checks)) }
                }.buttonStyle(.shell).help("Open the review on GitHub")
            } else {
                Button("Share") { model.dialog = .share(ws) }
                    .buttonStyle(unsaved == 0 && canShare && quiet ? ShellButtonStyle(kind: .primary) : ShellButtonStyle()).disabled(!canShare)
                    .help(canShare ? "Share this workspace for review" : isBase ? "\(ws.base) is what everyone already has" : "Nothing is saved in this workspace yet")
            }
            if !overflow {
            Button { model.askSignOff(ws) } label: {
                if compact { Image(systemName: "checkmark.seal") } else { Label("Sign off", systemImage: "checkmark.seal") }
            }
                .buttonStyle(.shell).disabled(open == nil)
                .help(open == nil ? "Share first: you can sign off once it is shared" : "Approve and bring into \(ws.base)")
            } else {
                Menu {
                    Button("Update from \(ws.base)") { Task { await model.updateFromBase(ws) } }.disabled(isBase || !live)
                    Button("Sign off") { model.askSignOff(ws) }.disabled(open == nil)
                } label: { Image(systemName: "ellipsis") }
                    .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize().help("Update from \(ws.base), Sign off")
            }
        }
    }
}

func checkTone(_ c: ChecksState) -> Tone { switch c { case .pass: .ok; case .fail: .bad; case .pending: .warn; case .none: .neutral } }
