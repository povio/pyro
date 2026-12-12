import SwiftUI

/// Save with edits that are only on the page: write them to code (plan, format, HMR round trip), then commit and push.
extension AppModel {
    /// Live edits of the canvas that are not in code yet.
    var pendingEdits: Int { design?.pending.count ?? 0 }

    /// The pull request's description: the person's text and, with captures on and edits on the canvas, the review section
    /// (a text summary of which screens changed; with `attachImages` the pictures are pushed to the review branch first).
    func shareBody(_ ws: Workspace, text: String, includeCaptures: Bool, attachImages: Bool) async -> String {
        guard includeCaptures, pendingEdits > 0, let d = design, let path = ws.path,
              let md = await d.reviewMarkdown(worktree: path, key: ws.id, attachImages: attachImages) else { return text }
        return text.isEmpty ? md : text + "\n\n" + md
    }

    /// Save: with canvas edits pending the plan comes first; refusals stop in the Save sheet.
    func save(_ w: Workspace) async {
        guard w.id == current?.id, pendingEdits > 0, let d = design else { await commitAndPush(w); return }
        busy += 1
        let plan = await d.planAsync()
        busy -= 1
        if let plan, !plan.refusals.isEmpty { dialog = .saveEdits(w); return }
        await writeThenSave(w)
    }

    /// The Save sheet's button: write what can be written, then save. What was refused stays on the page.
    func writeThenSave(_ w: Workspace) async {
        dialog = nil
        guard let d = design else { await commitAndPush(w); return }
        busy += 1
        progress = "Writing edits to code…"
        let r = await d.applyAsync()
        busy -= 1
        progress = nil
        if let r, let e = r.error { alert = AlertInfo(title: "Could not write the edits to code", message: e); return }
        if let r, !r.kept.isEmpty { say("\(r.kept.count) \(r.kept.count == 1 ? "edit was" : "edits were") not saved and stay on the page") }
        await reload(w.project)
        await commitAndPush(w)
    }

    /// Park, switch and discard lose the canvas edits that were never saved: ask first. True when it asked (the caller stops).
    func askAboutEdits(_ verb: String, _ go: @escaping @MainActor () async -> Void) async -> Bool {
        let n = pendingEdits
        guard n > 0, let d = design else { return false }
        dialog = .confirm(Confirm(title: "\(plural(n, "edit")) on the canvas not saved", message: "\(n == 1 ? "It is" : "They are") only on the page, not in your code yet. Save writes \(n == 1 ? "it" : "them") to your code; \(verb.lowercased()) without saving loses \(n == 1 ? "it" : "them").", label: "\(verb) and lose \(n == 1 ? "it" : "them")", destructive: true) {
            d.editClearAll()
            try? await Task.sleep(nanoseconds: 400_000_000)
            await go()
        })
        return true
    }
}

/// The Save sheet when some canvas edits cannot be written: each refusal with its reason and the scope choices.
struct SaveEditsDialog: View {
    @ObservedObject var model: AppModel
    @ObservedObject var studio: StudioModel
    let ws: Workspace

    private var refused: Int { studio.writePlan?.refusals.count ?? 0 }
    private var writable: Int { studio.pending.count - refused }

    var body: some View {
        DialogFrame(title: "Save with edits from the canvas", width: 520) {
            Text("\(plural(studio.pending.count, "edit")) on the canvas \(studio.pending.count == 1 ? "is" : "are") not in your code yet. \(refused == 1 ? "One" : "\(refused)") cannot be written as it is.")
                .font(T.sm).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(studio.pending, id: \.id) { c in
                        VStack(alignment: .leading, spacing: 3) {
                            Text("\(c.target.isEmpty ? c.property : c.target)  \(c.property) \u{2192} \(c.new)").font(T.mono).lineLimit(2)
                            WriteStatus(model: studio, change: c)
                        }
                        .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                        .background(RoundedRectangle(cornerRadius: 6).fill(T.field))
                    }
                }
            }.frame(maxHeight: 260)
        } buttons: {
            Button("Cancel") { model.dialog = nil }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button(writable > 0 ? "Save the rest" : "Save without the edits") { Task { await model.writeThenSave(ws) } }
                .buttonStyle(.shellPrimary).keyboardShortcut(.defaultAction)
        }
    }
}
