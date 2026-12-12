import SwiftUI

func plural(_ n: Int, _ one: String, _ many: String? = nil) -> String { "\(n) \(n == 1 ? one : many ?? one + "s")" }

struct StripItem: Identifiable {
    let id: String
    var tone: Tone
    var icon: String
    var text: String
    var action: (String, () -> Void)?
}

struct SyncStrip: View {
    @ObservedObject var model: AppModel
    let ws: Workspace

    private var items: [StripItem] {
        var out: [StripItem] = []
        let base = ws.base
        if ws.status == .parked {
            out.append(StripItem(id: "parked", tone: .warn, icon: "pause.circle", text: "Parked. The branch is kept; its worktree and running app are freed.", action: ("Resume", { Task { await model.resume(ws) } })))
            return out
        }
        if ws.updateInProgress {
            out.append(StripItem(id: "conflict", tone: .warn, icon: "exclamationmark.triangle", text: "An update stopped on \(plural(ws.conflicts.count, "conflict")). Nothing is lost.", action: ("Resolve", { model.openConflicts(ws) })))
        }
        if ws.kind == .base {
            if ws.changedFiles.isEmpty {
                out.append(StripItem(id: "base", tone: .neutral, icon: "lock", text: "\(base) is read-only. Your first change starts a branch.", action: ("Start work", { model.dialog = .startWork(carryBase: false) })))
            } else {
                out.append(StripItem(id: "base-edits", tone: .warn, icon: "lock", text: "\(base) is read-only, and has \(plural(ws.changedFiles.count, "unsaved change")).", action: ("Move to a new branch", { model.dialog = .startWork(carryBase: true) })))
            }
        }
        if ws.behind > 0 && ws.kind != .base {
            out.append(StripItem(id: "behind", tone: .info, icon: "arrow.down.to.line", text: "\(base) moved: \(plural(Int(ws.behind), "new commit")).", action: ("Update from \(base)", { Task { await model.updateFromBase(ws) } })))
        }
        if ws.incoming > 0 {
            out.append(StripItem(id: "incoming", tone: .info, icon: "person.2", text: "A teammate pushed \(plural(Int(ws.incoming), "commit")) to this branch.", action: ("Pull", { Task { await model.pull(ws) } })))
        }
        if let pr = ws.pullRequest, pr.state == .merged {
            out.append(StripItem(id: "merged", tone: .ok, icon: "checkmark.circle", text: "Merged into \(base) as #\(pr.number).", action: nil))
        }
        return out
    }

    var body: some View {
        let items = items
        let tone = items.map(\.tone).max { rank($0) < rank($1) } ?? .neutral
        HStack(spacing: 12) {
            Pill(text: ws.kind == .base ? ws.base : ws.branch, mono: true, icon: "arrow.triangle.branch").help(ws.branch)
            counts
            ForEach(items.prefix(2)) { item in
                HStack(spacing: 6) {
                    Image(systemName: item.icon).font(.system(size: 11)).foregroundStyle(item.tone == .neutral ? T.muted : item.tone.ink)
                    Text(item.text).font(T.xs).foregroundStyle(item.tone == .neutral ? T.muted : T.ink).lineLimit(1)
                    if let (label, run) = item.action {
                        Button(label, action: run).buttonStyle(.shellSmall)
                    }
                }
            }
            Spacer(minLength: 8)
            if let step = model.progress { Text(step + "…").font(T.xs).foregroundStyle(T.muted).lineLimit(1) }
            else if let p = model.problems.first { Text(p).font(T.xs).foregroundStyle(T.warnInk).lineLimit(1).help(model.problems.joined(separator: "\n")) }
            else if let t = model.lastRefresh { Text("Checked \(t.formatted(date: .omitted, time: .shortened))").font(T.xxs).foregroundStyle(T.faint) }
            if model.busy > 0 { ProgressView().controlSize(.small).scaleEffect(0.7) }
            Button { Task { await model.refresh() } } label: { Image(systemName: "arrow.clockwise") }
                .buttonStyle(.shellSmall).help("Ask GitHub: fetch, and look up the pull request")
            Button { model.drawerOpen.toggle() } label: {
                HStack(spacing: 4) { Image(systemName: "sidebar.right"); Text("Changes") }
            }.buttonStyle(.shellSmall)
        }
        .padding(.horizontal, 12).frame(height: 32)
        .background(tone == .neutral ? T.panel2 : tone.soft)
        .overlay(alignment: .bottom) { Rectangle().fill(tone == .neutral ? T.line : tone.line).frame(height: 1) }
    }

    private func rank(_ t: Tone) -> Int { switch t { case .neutral: 0; case .ok: 1; case .info: 2; default: 3 } }

    private var counts: some View {
        HStack(spacing: 8) {
            chip("arrow.up", Int(ws.ahead), "commits ahead of \(ws.base)")
            chip("arrow.down", Int(ws.behind), "commits behind \(ws.base)")
            chip("person.2", Int(ws.incoming), "teammate commits waiting")
            chip("pencil", ws.changedFiles.count, "unsaved changes", tone: .accent)
        }
    }

    private func chip(_ icon: String, _ n: Int, _ help: String, tone: Tone = .neutral) -> some View {
        HStack(spacing: 3) {
            Image(systemName: icon).font(.system(size: 9, weight: .semibold))
            Text("\(n)").font(.system(size: 11, weight: .medium)).monospacedDigit()
        }
        .foregroundStyle(n == 0 ? T.faint : tone == .neutral ? T.ink : tone.ink)
        .help("\(n) \(help)")
    }
}

struct ChangesDrawer: View {
    @ObservedObject var model: AppModel
    let ws: Workspace

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Changes").font(.system(size: 13, weight: .semibold))
                Text("\(ws.changedFiles.count + (ws.current ? model.pendingEdits : 0))").font(T.xs).foregroundStyle(T.muted)
                Spacer()
                if !ws.changedFiles.isEmpty {
                    Button("Discard all") { model.askDiscardChanges(ws, paths: []) }.buttonStyle(.shellSmall)
                }
                Button { model.drawerOpen = false } label: { Image(systemName: "xmark") }.buttonStyle(.shellGhost)
            }
            .padding(.horizontal, 12).frame(height: 40)
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    if ws.current, model.pendingEdits > 0 {
                        HStack(spacing: 8) {
                            Image(systemName: "paintbrush.pointed").foregroundStyle(T.accentInk)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(plural(model.pendingEdits, "edit") + " on the canvas").font(T.sm)
                                Text("On the page only: Save writes them to your code.").font(T.xs).foregroundStyle(T.muted)
                            }
                        }.padding(12)
                        Divider().overlay(T.line)
                    }
                    if ws.changedFiles.isEmpty && !(ws.current && model.pendingEdits > 0) {
                        Text(ws.status == .parked ? "Parked: nothing is checked out." : "No unsaved changes.").font(T.xs).foregroundStyle(T.faint).padding(12)
                    }
                    ForEach(ws.changedFiles, id: \.path) { f in FileRow(model: model, ws: ws, file: f) }
                    if let pr = ws.pullRequest { PullRequestBox(pr: pr).padding(12) }
                    else if ws.kind != .base {
                        Text(ws.published ? "On GitHub. No pull request yet." : "Not on GitHub yet: Save pushes the branch.").font(T.xs).foregroundStyle(T.faint).padding(12)
                    }
                }
            }
        }
        .background(T.panel)
    }
}

struct FileRow: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    let file: ChangedFile
    @State private var hover = false

    private var letter: (String, Tone) {
        switch file.status {
        case .added: ("A", .ok)
        case .modified: ("M", .warn)
        case .deleted: ("D", .bad)
        case .renamed: ("R", .info)
        case .conflicted: ("!", .bad)
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            Text(letter.0).font(.system(size: 10.5, weight: .bold, design: .monospaced)).foregroundStyle(letter.1.ink).frame(width: 14)
            VStack(alignment: .leading, spacing: 0) {
                Text((file.path as NSString).lastPathComponent).font(T.sm).lineLimit(1)
                let dir = (file.path as NSString).deletingLastPathComponent
                if !dir.isEmpty { Text(dir).font(T.xxs).foregroundStyle(T.faint).lineLimit(1).truncationMode(.head) }
            }
            Spacer()
            Button("Discard") { model.askDiscardChanges(ws, paths: [file.path]) }.buttonStyle(.shellSmall).opacity(hover ? 1 : 0)
        }
        .padding(.horizontal, 12).padding(.vertical, 5)
        .background(hover ? T.hover : Color.clear)
        .onHover { hover = $0 }
    }
}

struct PullRequestBox: View {
    let pr: PullRequest
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Pull request #\(pr.number)\(pr.draft ? " · draft" : "")").font(T.xxs).foregroundStyle(T.muted)
            Text(pr.title).font(.system(size: 13, weight: .semibold))
            HStack(spacing: 6) {
                Pill(text: pr.state == .open ? "open" : pr.state == .merged ? "merged" : "closed", tone: pr.state == .open ? .ok : pr.state == .merged ? .accent : .neutral)
                Pill(text: checks, tone: checkTone(pr.checks))
                Pill(text: review.0, tone: review.1)
            }
            Button("Open on GitHub") { if let u = URL(string: pr.url) { NSWorkspace.shared.open(u) } }.buttonStyle(.shellSmall)
        }
        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 8).fill(T.panel2)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
    }
    private var checks: String { switch pr.checks { case .none: "no checks"; case .pending: "checks running"; case .pass: "checks pass"; case .fail: "a check fails" } }
    private var review: (String, Tone) {
        switch pr.review { case .none: ("no review asked", .neutral); case .requested: ("review requested", .info); case .approved: ("approved", .ok); case .changesRequested: ("asked for changes", .bad) }
    }
}
