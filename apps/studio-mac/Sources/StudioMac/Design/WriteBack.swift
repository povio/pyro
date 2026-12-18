import AppKit
import SwiftUI

/// Write-back from the app's side: what Apply to code would write (a plan per change), the diff
/// preview, the scope choice for shared components, and the apply itself (core: `writeback`).
extension StudioModel {
    /// Tokens whose CSS file the Tokens tab knows, as `name=file` for the core.
    var tokenFiles: [String] {
        tokens.compactMap { t in t.file.map { "\(t.name)=\(shortPath($0))" } }
    }

    /// Plans the pending changes against the workspace folder (writes nothing).
    func refreshWritePlan() {
        guard let studio, let root = writeRoot else { writePlan = nil; return }
        let choices = Array(writeChoices.values), files = tokenFiles
        commands.async { [self] in
            let plan = studio.writebackPlan(root: root, choices: choices, tokenFiles: files)
            DispatchQueue.main.async { [self] in writePlan = plan }
        }
    }

    /// The plan against the current choices, once computed (the Save flow waits for it).
    func planAsync() async -> WritePlanInfo? {
        await withCheckedContinuation { cont in
            guard let studio, let root = writeRoot else { cont.resume(returning: nil); return }
            let choices = Array(writeChoices.values), files = tokenFiles
            commands.async {
                let plan = studio.writebackPlan(root: root, choices: choices, tokenFiles: files)
                DispatchQueue.main.async { [self] in writePlan = plan }
                cont.resume(returning: plan)
            }
        }
    }

    /// Apply to code, and the result when it is done (nil when it could not start).
    func applyAsync(timeoutMs: UInt32 = 20000) async -> WriteResultInfo? {
        await withCheckedContinuation { cont in
            DispatchQueue.main.async { [self] in
                if writeBusy || writeRoot == nil { cont.resume(returning: nil); return }
                applyToCode(timeoutMs: timeoutMs) { cont.resume(returning: $0) }
            }
        }
    }

    func chooseScope(_ change: UInt64, all: Bool, place: PlaceInfo?) {
        writeChoices[change] = ChoiceInfo(change: change, all: all, place: place)
        refreshWritePlan()
    }

    /// Writes the plan, formats, waits for HMR and drops the overrides now in the code.
    func applyToCode(timeoutMs: UInt32 = 15000, done: ((WriteResultInfo) -> Void)? = nil) {
        guard let studio, let root = writeRoot, !writeBusy else { return }
        writeBusy = true
        writeMessage = "Writing to code…"
        let choices = Array(writeChoices.values), files = tokenFiles
        commands.async { [self] in
            let r = studio.writebackApply(root: root, choices: choices, tokenFiles: files, timeoutMs: timeoutMs)
            let p = studio.editPending()
            DispatchQueue.main.async { [self] in
                writeBusy = false
                pending = p
                editInfo = studio.editState()
                writeMessage = summary(r)
                refreshWritePlan()
                if !r.written.isEmpty { states.appChanged() }
                done?(r)
            }
        }
    }

    func summary(_ r: WriteResultInfo) -> String {
        if let e = r.error { return e }
        let files = r.written.count
        var s = "Wrote \(files) file\(files == 1 ? "" : "s")"
        if let f = r.formatter { s += ", formatted with \(f)" }
        if !r.kept.isEmpty { s += "; \(r.kept.count) edit\(r.kept.count == 1 ? "" : "s") stay as live overrides (not saved)" }
        return s
    }
}

/// The status line of one change in the list: where it will be written, or why not.
struct WriteStatus: View {
    @ObservedObject var model: StudioModel
    let change: ChangeInfo

    var body: some View {
        if let plan = model.writePlan {
            if let r = plan.refusals.first(where: { $0.change == change.id }) {
                VStack(alignment: .leading, spacing: 6) {
                    if model.keptLive.contains(change.id) {
                        Label("Only this one: stays a live override on this page, not written to code", systemImage: "pin").font(.system(size: 10.5)).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
                        Button("Change all items instead") { model.keptLive.remove(change.id); model.chooseScope(change.id, all: true, place: nil) }.buttonStyle(.shellSmall)
                    } else {
                        Label("Not saved: \(r.reason)", systemImage: "exclamationmark.triangle").font(.system(size: 10.5)).foregroundStyle(T.warnInk).fixedSize(horizontal: false, vertical: true)
                        if r.kind == "repeated" {
                            HStack(spacing: 6) {
                                Button("Change all items") { model.chooseScope(change.id, all: true, place: nil) }.buttonStyle(.shellSmall)
                                Button("Only this one") { model.keptLive.insert(change.id) }.buttonStyle(.shellSmall)
                            }
                        } else if r.kind == "shared" {
                            HStack(spacing: 6) {
                                Button("All \(max(2, r.choices.count)) places") { model.chooseScope(change.id, all: true, place: nil) }.buttonStyle(.shellSmall)
                                Menu("This instance") {
                                    ForEach(Array(r.choices.enumerated()), id: \.offset) { _, p in
                                        Button("\(p.file):\(p.line)") { model.chooseScope(change.id, all: false, place: p) }
                                    }
                                }.menuStyle(.button).buttonStyle(.shellSmall).fixedSize()
                            }
                        }
                    }
                }
            } else if let n = plan.notes.first(where: { $0.change == change.id }) {
                Label("Will write\(n.at.map { " to \($0.file):\($0.line)" } ?? ""): \(n.text)", systemImage: "checkmark.circle").font(.system(size: 10.5)).foregroundStyle(T.okInk).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// The diff of every file Apply to code would touch.
struct DiffSheet: View {
    @ObservedObject var model: StudioModel
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Changes to your code").font(.system(size: 13, weight: .semibold))
                Spacer()
                Button("Close") { dismiss() }.buttonStyle(.shellSmall)
            }.padding(12)
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(model.writePlan?.edits ?? [], id: \.file) { e in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(model.shortPath(e.file)).font(.system(size: 11, weight: .semibold, design: .monospaced))
                            ForEach(Array(e.diff.split(separator: "\n", omittingEmptySubsequences: false).enumerated()), id: \.offset) { _, line in
                                Text(String(line)).font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(line.hasPrefix("+") && !line.hasPrefix("+++") ? T.okInk : line.hasPrefix("-") && !line.hasPrefix("---") ? T.warnInk : T.muted)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                    }
                    if (model.writePlan?.edits ?? []).isEmpty { Text("Nothing can be written yet.").foregroundStyle(T.muted) }
                }.padding(12)
            }
        }
        .frame(width: 720, height: 460).background(T.panel).environment(\.colorScheme, .dark)
    }
}
