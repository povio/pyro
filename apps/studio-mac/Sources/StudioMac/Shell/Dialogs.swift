import SwiftUI

struct DialogHost: View {
    @ObservedObject var model: AppModel
    let dialog: ShellDialog

    var body: some View {
        switch dialog {
        case .startWork(let carry): StartWorkDialog(model: model, carryBase: carry)
        case .share(let w): ShareDialog(model: model, ws: w)
        case .unsavedPark(let w, let n): UnsavedParkDialog(model: model, ws: w, count: n)
        case .confirm(let c): ConfirmDialog(model: model, confirm: c)
        case .conflicts(let w, let c, let fromBase): ConflictDialog(model: model, ws: w, conflicts: c, fromBase: fromBase)
        case .pullFirst(let w, let n): PullFirstDialog(model: model, ws: w, incoming: n)
        case .cloneRepo: CloneDialog(model: model)
        case .saveEdits(let w): if let d = model.design { SaveEditsDialog(model: model, studio: d, ws: w) }
        }
    }
}

struct StartWorkDialog: View {
    @ObservedObject var model: AppModel
    @ObservedObject var boards: BoardsModel
    @State var carryBase: Bool
    @State private var title = ""
    @State private var ticket = ""
    @State private var parent = ""
    @State private var runDev = true
    @State private var working = false

    init(model: AppModel, carryBase: Bool, title: String = "", ticket: String = "", parent: String = "") {
        self.model = model; self.boards = model.boards; _carryBase = State(initialValue: carryBase)
        _title = State(initialValue: title); _ticket = State(initialValue: ticket); _parent = State(initialValue: parent)
    }

    private var baseEdits: Int { model.list.first { $0.kind == .base }?.changedFiles.count ?? 0 }

    /// The workspaces a variant can branch from: any that is not the base.
    static func parentChoices(_ list: [Workspace]) -> [Workspace] { list.filter { $0.kind != .base } }

    /// Cards of the linked board that match what was typed (key or title), best first, at most `limit`.
    static func ticketMatches(_ cards: [J], _ query: String, limit: Int = 6) -> [J] {
        let q = query.trimmingCharacters(in: .whitespaces)
        let hit = cards.filter { q.isEmpty || $0["key"].s.localizedCaseInsensitiveContains(q) || $0["title"].s.localizedCaseInsensitiveContains(q) }
        return Array(hit.sorted { $0["key"].s.lowercased().hasPrefix(q.lowercased()) && !$1["key"].s.lowercased().hasPrefix(q.lowercased()) }.prefix(limit))
    }

    private var suggestions: [J] {
        guard boards.isLinked, parent.isEmpty, !ticket.isEmpty, !boards.overview["cards"].a.contains(where: { $0["key"].s.caseInsensitiveCompare(ticket) == .orderedSame }) else { return [] }
        return Self.ticketMatches(boards.overview["cards"].a, ticket)
    }

    var body: some View {
        DialogFrame(title: "Start work") {
            VStack(alignment: .leading, spacing: 4) {
                FieldLabel(text: "What are you working on?")
                ShellTextField(placeholder: "Onboarding checklist", text: $title)
            }
            VStack(alignment: .leading, spacing: 4) {
                FieldLabel(text: boards.isLinked ? "Ticket (optional): search the board's cards" : "Ticket (optional)")
                ShellTextField(placeholder: boards.isLinked ? "ACME-160 or part of a title" : "ACME-160", text: $ticket, mono: true).disabled(!parent.isEmpty).opacity(parent.isEmpty ? 1 : 0.5)
                if !suggestions.isEmpty {
                    VStack(spacing: 0) {
                        ForEach(suggestions, id: \.id) { c in
                            Button { ticket = c["key"].s; if title.isEmpty { title = c["title"].s } } label: {
                                HStack(spacing: 8) { Text(c["key"].s).font(T.mono).foregroundStyle(T.accentInk); Text(c["title"].s).font(T.sm).lineLimit(1); Spacer(); Text(c["column"].s).font(T.xxs).foregroundStyle(T.muted) }
                                    .padding(.horizontal, 8).padding(.vertical, 5).contentShape(Rectangle())
                            }.buttonStyle(.plain)
                        }
                    }.background(RoundedRectangle(cornerRadius: 6).fill(T.panel2)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
                }
            }
            VStack(alignment: .leading, spacing: 4) {
                FieldLabel(text: "A variant of (optional)")
                Picker("", selection: $parent) {
                    Text("Nothing: new work from \(model.project?.baseBranch ?? "main")").tag("")
                    ForEach(Self.parentChoices(model.list), id: \.id) { Text($0.title + ($0.ticket.map { "  (\($0))" } ?? "")).tag($0.id) }
                }.labelsHidden().frame(maxWidth: .infinity, alignment: .leading)
            }
            Toggle("Start the dev server", isOn: $runDev).toggleStyle(.checkbox).font(T.sm)
            if baseEdits > 0 && parent.isEmpty {
                Toggle("Carry the \(plural(baseEdits, "unsaved change")) in \(model.project?.baseBranch ?? "main") into it", isOn: $carryBase).toggleStyle(.checkbox).font(T.sm)
            }
            Text(parent.isEmpty ? "A new branch from \(model.project?.baseBranch ?? "main") as GitHub has it, in its own worktree." : "A variant branches from that workspace's branch; keep it or discard it later.").font(T.xs).foregroundStyle(T.muted)
        } buttons: {
            Button("Cancel") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button(working ? "Starting…" : "Start work") {
                working = true
                let input = StartWork(title: title.trimmingCharacters(in: .whitespaces), ticket: ticket.isEmpty || !parent.isEmpty ? nil : ticket.trimmingCharacters(in: .whitespaces), parent: parent.isEmpty ? nil : parent, carryBaseEdits: carryBase && baseEdits > 0 && parent.isEmpty, startDevServer: runDev)
                Task { model.dialog = nil; await model.start(input) }
            }
            .buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction).disabled(title.trimmingCharacters(in: .whitespaces).isEmpty || working)
        }
    }
}

struct ShareDialog: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    @State private var title = ""
    @State private var text = ""
    @State private var draft = false
    @State private var working = false
    @State private var includeCaptures = true
    @State private var attachImages = false

    private var unsaved: Int { model.ws(ws.id, in: ws.project)?.changedFiles.count ?? ws.changedFiles.count }

    var body: some View {
        DialogFrame(title: unsaved > 0 ? "Save and share" : "Share for review", width: 480) {
            VStack(alignment: .leading, spacing: 4) {
                FieldLabel(text: "Title")
                ShellTextField(placeholder: ws.title, text: $title)
            }
            VStack(alignment: .leading, spacing: 4) {
                FieldLabel(text: "Description")
                TextEditor(text: $text).font(T.sm).scrollContentBackground(.hidden).padding(4).frame(height: 110)
                    .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            }
            Toggle("Open as a draft", isOn: $draft).toggleStyle(.checkbox).font(T.sm)
            if model.pendingEdits > 0 {
                VStack(alignment: .leading, spacing: 6) {
                    Toggle("Include before/after captures", isOn: $includeCaptures).toggleStyle(.checkbox).font(T.sm)
                    Text("Adds a summary of which screens changed, and by how much, to the description.").font(T.xs).foregroundStyle(T.muted)
                    Toggle("Attach images (pushes them to the `pyro-studio-review` branch)", isOn: $attachImages).toggleStyle(.checkbox).font(T.sm).disabled(!includeCaptures)
                }
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("What happens").font(.system(size: 12, weight: .semibold))
                if unsaved > 0 { Text("Your \(plural(unsaved, "unsaved change")) are saved first.").font(T.xs).foregroundStyle(T.muted) }
                Text("The branch is pushed and a pull request opens into \(ws.kind == .variant ? ws.parent ?? ws.base : ws.base). If one is open already, you get that one.").font(T.xs).foregroundStyle(T.muted)
            }
            .padding(10).frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 8).fill(T.panel2)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
        } buttons: {
            Button("Cancel") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button(working ? "Sharing…" : "Share") {
                working = true
                Task {
                    model.dialog = nil
                    await model.attempt("Could not share") { _ in
                        // The captures come from the edit session, which Save ends: take them first.
                        let body = await model.shareBody(ws, text: text, includeCaptures: includeCaptures, attachImages: attachImages)
                        if unsaved > 0 {
                            let r = try await model.doSave(ws, message: nil)
                            if r.push == .pullFirst { model.dialog = .pullFirst(ws, incoming: Int(ws.incoming)); return }
                        }
                        let pr = try await model.doShare(ws, title: title.isEmpty ? nil : title, body: body.isEmpty ? nil : body, draft: draft)
                        model.say("Pull request #\(pr.number) is open")
                    }
                }
            }.buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction).disabled(working)
        }
    }
}

struct UnsavedParkDialog: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    let count: Int
    var body: some View {
        DialogFrame(title: count == 1 ? "Save your change before parking?" : "Save your \(count) changes before parking?") {
            Text("Parking keeps the branch and frees its worktree and dev server. Unsaved changes would not survive without a save.").font(T.sm).foregroundStyle(T.muted)
            VStack(alignment: .leading, spacing: 0) {
                ForEach((model.ws(ws.id, in: ws.project) ?? ws).changedFiles.prefix(8), id: \.path) { f in
                    Text(f.path).font(T.mono).foregroundStyle(T.muted).padding(.horizontal, 8).padding(.vertical, 3)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        } buttons: {
            Button("Cancel") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button("Discard and park") { model.dialog = nil; Task { await model.park(ws, .discard) } }.buttonStyle(.shell)
            Button("Save and park") { model.dialog = nil; Task { await model.park(ws, .save) } }.buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction)
        }
    }
}

struct ConfirmDialog: View {
    @ObservedObject var model: AppModel
    let confirm: Confirm
    var body: some View {
        DialogFrame(title: confirm.title) {
            Text(confirm.message).font(T.sm).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
        } buttons: {
            Button("Cancel") { model.dialog = nil; if let c = confirm.onCancel { Task { await c() } } }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button(confirm.label) { model.dialog = nil; Task { await confirm.run() } }
                .buttonStyle(confirm.destructive ? ShellButtonStyle(kind: .danger) : ShellButtonStyle(kind: .primary)).keyboardShortcut(.defaultAction)
        }
    }
}

struct PullFirstDialog: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    let incoming: Int
    var body: some View {
        DialogFrame(title: "A teammate pushed to this branch") {
            Text("Your changes are saved here. GitHub has \(incoming > 0 ? plural(incoming, "commit") : "commits") of someone else on this branch, so your save was not pushed. Pull them in first, then Save again.")
                .font(T.sm).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
        } buttons: {
            Button("Not now") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button("Pull") { model.dialog = nil; Task { await model.pull(ws) } }.buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction)
        }
    }
}

struct CloneDialog: View {
    @ObservedObject var model: AppModel
    @State private var repo = ""
    @State private var working = false
    var body: some View {
        DialogFrame(title: "Clone from GitHub") {
            VStack(alignment: .leading, spacing: 4) {
                FieldLabel(text: "Repository")
                ShellTextField(placeholder: "owner/name or a URL", text: $repo, mono: true)
            }
            Text("Uses the GitHub CLI (gh), signed in. The clone goes into Studio's own projects folder.").font(T.xs).foregroundStyle(T.muted)
        } buttons: {
            Button("Cancel") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button(working ? "Cloning…" : "Clone") {
                working = true
                let r = repo.trimmingCharacters(in: .whitespaces)
                Task { model.dialog = nil; await model.clone(repo: r) }
            }.buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction).disabled(repo.trimmingCharacters(in: .whitespaces).isEmpty || working)
        }
    }
}

struct ConflictDialog: View {
    @ObservedObject var model: AppModel
    let ws: Workspace
    @State var conflicts: [Conflict]
    let fromBase: Bool
    @State private var choice: [String: Resolution] = [:]
    @State private var working = false

    init(model: AppModel, ws: Workspace, conflicts: [Conflict], fromBase: Bool) {
        self.model = model; self.ws = ws; self.fromBase = fromBase
        _conflicts = State(initialValue: conflicts)
    }

    private func kind(_ k: ConflictKind) -> String {
        switch k { case .bothChanged: "both changed"; case .bothAdded: "both added"; case .deletedByYou: "you deleted it"; case .deletedByThem: "they deleted it"; case .other: "needs a decision" }
    }

    var body: some View {
        DialogFrame(title: fromBase ? "Conflicts with \(ws.base)" : "Conflicts with what was pushed", width: 560) {
            Text("Nothing is lost. Pick what to keep in each file, then continue, or abort to leave the branch as it was.").font(T.sm).foregroundStyle(T.muted)
            VStack(spacing: 0) {
                ForEach(conflicts, id: \.path) { c in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text(c.path).font(T.mono).lineLimit(1).truncationMode(.middle)
                            Pill(text: kind(c.kind), tone: .warn)
                            Spacer()
                        }
                        Text(c.description).font(T.xs).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
                        Picker("", selection: Binding(get: { choice[c.path] ?? .keepMine }, set: { choice[c.path] = $0 })) {
                            Text("Keep mine").tag(Resolution.keepMine)
                            Text(fromBase ? "Take \(ws.base)'s" : "Take theirs").tag(Resolution.takeTheirs)
                            Text("As edited").tag(Resolution.asEdited)
                        }.pickerStyle(.segmented).labelsHidden()
                    }
                    .padding(10)
                    if c.path != conflicts.last?.path { Divider().overlay(T.line) }
                }
            }
            .background(RoundedRectangle(cornerRadius: 8).fill(T.panel2)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
            Text("As edited uses the file as it is in the folder now, after you or an agent edited it. It is refused while conflict markers remain.").font(T.xxs).foregroundStyle(T.faint)
        } buttons: {
            Button("Abort update") {
                working = true
                Task { model.dialog = nil; await model.attempt("Could not abort") { _ in try await model.doAbort(ws); model.say("Update given up; the branch is as it was") } }
            }.buttonStyle(.shell).disabled(working)
            Button("Decide later") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button(working ? "Continuing…" : "Continue") {
                working = true
                let picks = conflicts.map { ($0.path, choice[$0.path] ?? .keepMine) }
                Task {
                    model.dialog = nil
                    await model.attempt("Could not continue the update") { _ in
                        let r = try await model.doResolve(ws, picks)
                        await model.reload(ws.project)
                        if r.outcome == .conflicts { model.dialog = .conflicts(ws, r.conflicts, fromBase: fromBase) } else { model.say("Update finished") }
                    }
                }
            }.buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction).disabled(working)
        }
    }
}
