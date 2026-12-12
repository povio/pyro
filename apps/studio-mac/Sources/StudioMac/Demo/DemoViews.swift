import AppKit
import SwiftUI

struct DemoMode: View {
    @ObservedObject var m: DemoModel
    @State private var newDemo = false
    @State private var title = ""
    @State private var folder = ""
    var body: some View {
        HStack(spacing: 0) {
            if !m.fullWindow {
                DemoLibrary(m: m, newDemo: $newDemo).frame(width: 270)
                Divider().overlay(T.line)
            }
            if m.selected == nil { DemoEmpty() }
            else if m.playing { PlaybackView(m: m) }
            else { DemoEditor(m: m) }
        }
        .background(T.canvas)
        .sheet(isPresented: $newDemo) {
            DialogFrame(title: "New demo") {
                FieldLabel(text: "Title"); ShellTextField(placeholder: "Add a panda", text: $title)
                FieldLabel(text: "Folder"); ShellTextField(placeholder: "Onboarding", text: $folder)
            } buttons: {
                Button("Cancel") { newDemo = false }.buttonStyle(.shell)
                Button("Create") { m.create(title: title, folder: folder); newDemo = false; title = "" }.buttonStyle(.shellPrimary).disabled(title.isEmpty)
            }
        }
    }
}

struct DemoEmpty: View {
    var body: some View {
        VStack(spacing: 6) {
            Text("Guided walkthroughs and feature videos").font(.system(size: 16, weight: .semibold))
            Text("A demo is a list of steps over your States. Play it live, or turn it into a video.").font(T.sm).foregroundStyle(T.muted)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct DemoLibrary: View {
    @ObservedObject var m: DemoModel
    @Binding var newDemo: Bool
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack { Button("New demo") { newDemo = true }.buttonStyle(.shellPrimary); Spacer()
                if m.rows.contains(where: { $0.status == "stale" }) { Button("Re-render stale") { Task { await m.renderStale() } }.buttonStyle(.shell).disabled(m.busy != nil) } }.padding(10)
            ShellTextField(placeholder: "Search demos", text: $m.query).padding(.horizontal, 10).padding(.bottom, 8).onChange(of: m.query) { _, _ in m.reload() }
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(Dictionary(grouping: m.rows, by: \.folder).keys.sorted()), id: \.self) { f in
                        Text(f.isEmpty ? "No folder" : f).font(T.xxs).foregroundStyle(T.faint).textCase(.uppercase).padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 4)
                        ForEach((Dictionary(grouping: m.rows, by: \.folder)[f] ?? []), id: \.id) { r in DemoRowView(m: m, r: r) }
                    }
                    if m.rows.isEmpty { Text("No demos yet.").font(T.xs).foregroundStyle(T.faint).padding(12) }
                }
            }
        }.background(T.panel)
    }
}

struct DemoRowView: View {
    @ObservedObject var m: DemoModel
    let r: DemoRow
    var body: some View {
        let (words, tone) = m.statusWords(r)
        Button { m.open(r.id) } label: {
            VStack(alignment: .leading, spacing: 3) {
                HStack { Text(r.title).font(T.sm).lineLimit(1); Spacer(); Pill(text: words, tone: tone) }
                HStack(spacing: 6) {
                    Text("\(r.steps) steps").font(T.xxs).foregroundStyle(T.faint)
                    ForEach(r.lengths, id: \.self) { l in
                        let p = l.split(separator: "="); Text("\(p.first ?? "") \(String(format: "%.0f", Double(p.last ?? "0") ?? 0)) s").font(T.xxs).foregroundStyle(T.muted)
                    }
                }
                if r.status == "stale" { Text(r.statusDetail.split(separator: "\n").first.map(String.init) ?? "").font(T.xxs).foregroundStyle(T.warnInk).lineLimit(2) }
            }
            .padding(.horizontal, 12).padding(.vertical, 6).frame(maxWidth: .infinity, alignment: .leading)
            .background(m.selected == r.id ? T.accentSoft : Color.clear).contentShape(Rectangle())
        }.buttonStyle(.plain)
        .contextMenu { Button("Duplicate") { m.duplicate(r.id) }; Button("Delete", role: .destructive) { m.delete(r.id) } }
    }
}

// MARK: Editor

struct DemoEditor: View {
    @ObservedObject var m: DemoModel
    var body: some View {
        HStack(spacing: 0) {
            StepsList(m: m).frame(width: 230)
            Divider().overlay(T.line)
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Text(m.title).font(.system(size: 14, weight: .semibold))
                    Spacer()
                    Button("Play") { m.play() }.buttonStyle(.shellPrimary).disabled(m.steps.isEmpty)
                    Button("Check for changes") { Task { await m.runCheck() } }.buttonStyle(.shell).disabled(m.busy != nil)
                }.padding(10).background(T.panel)
                Divider().overlay(T.line)
                if let f = m.stageFrame, let s = m.studio {
                    StageView(studio: s, frame: f, css: m.cssSize, overlay: stageOverlay, picking: m.picking, onPick: { m.pick(at: $0) }).padding(10).background(Color.black.opacity(0.25))
                } else { Text("This step has no State yet.").font(T.sm).foregroundStyle(T.muted).frame(maxWidth: .infinity, maxHeight: .infinity) }
                Divider().overlay(T.line)
                ExportPanel(m: m)
            }
            Divider().overlay(T.line)
            StepFields(m: m).frame(width: 340)
        }
        .onAppear { m.ensureStage() }
        .onChange(of: m.stepIndex) { _, _ in m.ensureStage(); m.publishContext() }
        .onChange(of: m.selected) { _, _ in m.ensureStage() }
    }
    var stageOverlay: OverlayModel {
        guard let s = m.step else { return OverlayModel() }
        let kind = (s["overlay"] as? String) ?? (m.doc["overlay"] as? String) ?? "none"
        let boxes = (s["focus"] as? [JSON] ?? []).compactMap { f -> CGRect? in (f["box"] as? [Double]).flatMap { $0.count == 4 ? CGRect(x: $0[0], y: $0[1], width: $0[2], height: $0[3]) : nil } }
        return OverlayModel(kind: kind, boxes: boxes)
    }
}

struct StepsList: View {
    @ObservedObject var m: DemoModel
    @State private var addState = ""
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Steps").font(T.xs).foregroundStyle(T.muted).textCase(.uppercase).padding(10)
            List {
                ForEach(Array(m.steps.enumerated()), id: \.offset) { i, s in
                    HStack(spacing: 6) {
                        Text("\(i + 1)").font(T.mono).foregroundStyle(T.faint)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(s["label"] as? String ?? "").font(T.sm).lineLimit(1)
                            Text(m.states.first { $0.id == (s["state"] as? String ?? "") }?.name ?? (s["state"] as? String ?? "")).font(T.xxs).foregroundStyle(T.muted)
                        }
                        Spacer()
                        if !(s["focus"] as? [JSON] ?? []).isEmpty { Image(systemName: "scope").font(.system(size: 10)).foregroundStyle(T.accentInk) }
                        if !(s["action"] as? [JSON] ?? []).isEmpty { Image(systemName: "cursorarrow.click").font(.system(size: 10)).foregroundStyle(T.blueInk) }
                    }
                    .padding(.vertical, 3).listRowBackground(m.stepIndex == i ? T.accentSoft : Color.clear)
                    .contentShape(Rectangle()).onTapGesture { m.stepIndex = i }
                    .contextMenu { Button("Delete step", role: .destructive) { m.removeStep(i) } }
                }.onMove { m.moveStep(from: $0, to: $1) }
            }.listStyle(.plain).scrollContentBackground(.hidden)
            Divider().overlay(T.line)
            HStack {
                Picker("", selection: $addState) { Text("State\u{2026}").tag(""); ForEach(m.states, id: \.id) { Text($0.name).tag($0.id) } }.labelsHidden()
                Button("Add step") { m.addStep(state: addState.isEmpty ? (m.states.first?.id ?? "") : addState) }.buttonStyle(.shell).disabled(m.states.isEmpty)
            }.padding(10)
        }.background(T.panel)
    }
}

extension DemoModel { var states: [StateInfo] { studio?.states.states ?? [] } }

struct StepFields: View {
    @ObservedObject var m: DemoModel
    @State private var newLang = ""
    var body: some View {
        ScrollView {
            if let s = m.step {
                VStack(alignment: .leading, spacing: 12) {
                    FieldLabel(text: "Label")
                    BoundField(text: s["label"] as? String ?? "") { v in m.editStep { $0["label"] = v } }
                    HStack {
                        VStack(alignment: .leading) { FieldLabel(text: "State"); Picker("", selection: Binding(get: { s["state"] as? String ?? "" }, set: { v in m.editStep { $0["state"] = v }; m.ensureStage() })) { ForEach(m.states, id: \.id) { Text($0.name).tag($0.id) } }.labelsHidden() }
                        VStack(alignment: .leading) { FieldLabel(text: "Overlay"); Picker("", selection: Binding(get: { s["overlay"] as? String ?? "none" }, set: { v in m.editStep { $0["overlay"] = v } })) { Text("None").tag("none"); Text("Highlight").tag("highlight"); Text("Spotlight").tag("spotlight") }.labelsHidden() }
                    }
                    focusSection(s)
                    actionSection(s)
                    narrationSection()
                    FieldLabel(text: "Page group (steps on one screen share a page)")
                    BoundField(text: s["page"] as? String ?? "") { v in m.editStep { if v.isEmpty { $0.removeValue(forKey: "page") } else { $0["page"] = v } } }
                    HStack { FieldLabel(text: "Internal notes"); Pill(text: "not exported", tone: .warn) }
                    BoundEditor(text: s["notes"] as? String ?? "", height: 60) { v in m.editStep { $0["notes"] = v } }
                }.padding(12)
            } else { Text("Add a step to start.").font(T.sm).foregroundStyle(T.muted).padding(12) }
        }.background(T.panel)
    }

    @ViewBuilder func focusSection(_ s: JSON) -> some View {
        HStack { FieldLabel(text: "Focus"); Spacer()
            Button(m.picking ? "Click an element on the stage\u{2026}" : "Pick element") { m.picking.toggle() }.buttonStyle(.shellSmall) }
        let chips = m.chips[m.stepIndex] ?? []
        if (s["focus"] as? [JSON] ?? []).isEmpty { Text("Nothing is highlighted. Pick the element this step is about.").font(T.xs).foregroundStyle(T.faint) }
        ForEach(Array((s["focus"] as? [JSON] ?? []).enumerated()), id: \.offset) { i, f in
            let c = chips.first { $0.id == i }
            HStack(spacing: 6) {
                Image(systemName: "scope").foregroundStyle(T.accentInk)
                Text(m.focusTitle(f)).font(T.xs).lineLimit(1)
                if let c { Pill(text: c.outcome, tone: c.outcome == "same" ? .ok : c.outcome == "lost" ? .bad : .warn) }
                Spacer()
                if let c, c.outcome == "moved" || c.outcome == "renamed" { Button("Re-tag") { m.retag(i) }.buttonStyle(.shellSmall) }
                Button { m.removeFocus(i) } label: { Image(systemName: "xmark") }.buttonStyle(.shellGhost)
            }.padding(6).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
            if let c, c.outcome != "same" { Text(c.detail).font(T.xxs).foregroundStyle(T.warnInk) }
        }
    }

    @ViewBuilder func actionSection(_ s: JSON) -> some View {
        FieldLabel(text: "Action")
        let actions = s["action"] as? [JSON] ?? []
        if actions.isEmpty { Text("None. The step just shows the State.").font(T.xs).foregroundStyle(T.faint) }
        ForEach(Array(actions.enumerated()), id: \.offset) { _, a in
            Text("\(a["do"] as? String ?? "") \(describeTarget(a["target"] as? JSON ?? [:]))").font(T.xs).padding(6).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
        }
        HStack {
            Menu("Add action") {
                Button("Click\u{2026}") { m.picking = true; m.pickAction = "click" }
                Button("Wait 500 ms") { m.editStep { var l = $0["action"] as? [JSON] ?? []; l.append(["do": "wait", "ms": 500]); $0["action"] = l } }
            }.menuStyle(.borderlessButton).fixedSize()
            if !actions.isEmpty { Button("Clear") { m.editStep { $0.removeValue(forKey: "action") } }.buttonStyle(.shellSmall) }
        }
    }

    @ViewBuilder func narrationSection() -> some View {
        HStack { FieldLabel(text: "Narration"); Spacer()
            ForEach(m.languages, id: \.self) { l in Button(l) { m.lang = l }.buttonStyle(.shellSmall).opacity(m.lang == l ? 1 : 0.55) }
            TextField("+ lang", text: $newLang, onCommit: { m.addLanguage(newLang); newLang = "" }).textFieldStyle(.plain).font(T.xs).frame(width: 48)
        }
        BoundEditor(text: m.narrationText(m.lang), height: 90) { v in m.setNarration(v, lang: m.lang) }
        let secs = m.seconds(m.narrationText(m.lang))
        HStack(spacing: 6) {
            Text(String(format: "about %.0f s spoken", secs)).font(T.xs).foregroundStyle(T.muted)
            if secs > 20 { Pill(text: "over 20 s: too long for the video", tone: .warn) }
        }
    }
}

struct BoundField: View {
    let text: String
    let commit: (String) -> Void
    @State private var value = ""
    var body: some View {
        ShellTextField(placeholder: "", text: $value).onAppear { value = text }.onChange(of: text) { _, n in if n != value { value = n } }
            .onSubmit { commit(value) }.onChange(of: value) { _, v in if v != text { commit(v) } }
    }
}

struct BoundEditor: View {
    let text: String
    var height: CGFloat = 70
    let commit: (String) -> Void
    @State private var value = ""
    var body: some View {
        TextEditor(text: $value).font(T.sm).scrollContentBackground(.hidden).padding(4).frame(height: height)
            .background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            .onAppear { value = text }.onChange(of: text) { _, n in if n != value { value = n } }
            .onChange(of: value) { _, v in if v != text { commit(v) } }
    }
}

// MARK: Export, render, record

struct ExportPanel: View {
    @ObservedObject var m: DemoModel
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Button("Export for feature-video") { Task { await m.runExport() } }.buttonStyle(.shell)
                Button("Render video") { Task { await m.runRender() } }.buttonStyle(.shellPrimary).disabled(!m.skillFound)
                Button("Record motion clip") { Task { await m.runRecord() } }.buttonStyle(.shell)
                Spacer()
                if let b = m.busy { ProgressView().controlSize(.small); Text("\(b)\(m.progress.map { " \u{2014} \($0.stage) \($0.done)/\($0.total)" } ?? "")").font(T.xs).foregroundStyle(T.muted) }
            }
            HStack(spacing: 10) {
                Picker("Narration", selection: $m.narration) {
                    Text("Default voice (sends the narration text to an online speech service)").tag("skill")
                    Text("Silent (no network)").tag("silent")
                    Text("My own command").tag("command")
                }.font(T.xs).frame(maxWidth: 520)
                if m.narration == "command" { ShellTextField(placeholder: "program {text_file} {out}", text: $m.commandLine, mono: true) }
            }
            if !m.skillFound { Text("The feature-video skill was not found, so rendering is off. Export still works.").font(T.xs).foregroundStyle(T.warnInk) }
            if let c = m.check {
                HStack { Pill(text: c.stale ? "stale" : "up to date", tone: c.stale ? .warn : .ok); Text(c.reasons.joined(separator: "; ")).font(T.xs).foregroundStyle(T.muted).lineLimit(2) }
            }
            if let e = m.exported {
                HStack { Text("Wrote").font(T.xs).foregroundStyle(T.muted); Text(e.script).font(T.mono).lineLimit(1).truncationMode(.middle)
                    Button("Open in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: e.script)]) }.buttonStyle(.shellSmall) }
                ForEach(e.warnings, id: \.self) { Text($0).font(T.xxs).foregroundStyle(T.warnInk) }
            }
            if let r = m.rendered {
                ForEach(r.outputs, id: \.self) { o in HStack { Image(systemName: "film"); Text(o).font(T.mono).lineLimit(1).truncationMode(.middle); Button("Open in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: o)]) }.buttonStyle(.shellSmall) } }
            }
            if let r = m.recorded { Text("Motion clip: \(r.file) (\(r.frames) frames, \(r.width)x\(r.height), \(r.encoder))").font(T.xs).foregroundStyle(T.muted).lineLimit(1) }
            Text("For CI: \(m.cliLine)").font(T.mono).foregroundStyle(T.faint).lineLimit(1).textSelection(.enabled)
        }.padding(10).background(T.panel)
    }
}

// MARK: Live playback

struct PlaybackView: View {
    @ObservedObject var m: DemoModel
    var body: some View {
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Button { m.closePlay() } label: { Label("End", systemImage: "xmark") }.buttonStyle(.shell)
                    Button { m.previous() } label: { Image(systemName: "backward.end.fill") }.buttonStyle(.shell)
                    Button { m.next() } label: { Image(systemName: "forward.end.fill") }.buttonStyle(.shell)
                    Button("Autoplay") { m.autoplay() }.buttonStyle(.shell)
                    Button("Stop") { m.stopPlay() }.buttonStyle(.shell)
                    Picker("Overlay", selection: Binding(get: { m.overlayOverride ?? m.current?.overlay ?? "none" }, set: { m.overlayOverride = $0 })) { Text("None").tag("none"); Text("Highlight").tag("highlight"); Text("Spotlight").tag("spotlight") }.frame(width: 190).font(T.xs)
                    Spacer()
                    Button(m.fullWindow ? "Show library" : "Full window") { m.fullWindow.toggle() }.buttonStyle(.shell)
                    Text(m.current.map { "Step \($0.index + 1) of \(m.steps.count)" } ?? "Starting\u{2026}").font(T.xs).foregroundStyle(T.muted)
                }.padding(10).background(T.panel)
                Divider().overlay(T.line)
                if let e = m.current, let s = m.studio {
                    StageView(studio: s, frame: e.frame, css: CGSize(width: Double(e.width), height: Double(e.height)), overlay: m.overlay, onInteract: { m.refocus() }).padding(10).background(Color.black.opacity(0.25))
                } else { ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity) }
                if let e = m.current { Text(e.narration).font(.system(size: 15)).padding(12).frame(maxWidth: .infinity, alignment: .leading).background(T.panel) }
            }
            Divider().overlay(T.line)
            VStack(alignment: .leading, spacing: 8) {
                Text("Speaker notes").font(T.xs).foregroundStyle(T.muted).textCase(.uppercase)
                Text(m.current?.notes.isEmpty == false ? m.current!.notes : "No notes for this step.").font(T.sm).foregroundStyle(m.current?.notes.isEmpty == false ? T.ink : T.faint)
                Divider().overlay(T.line)
                Text("Steps").font(T.xs).foregroundStyle(T.muted).textCase(.uppercase)
                ForEach(Array(m.steps.enumerated()), id: \.offset) { i, s in
                    Button { m.jump(i) } label: { HStack { Text("\(i + 1)").font(T.mono).foregroundStyle(T.faint); Text(s["label"] as? String ?? "").font(T.sm); Spacer() }.padding(6).background(RoundedRectangle(cornerRadius: 5).fill(m.stepIndex == i ? T.accentSoft : Color.clear)) }.buttonStyle(.plain)
                }
                ForEach(m.events.filter { $0.kind == "focus-problem" || $0.kind == "failed" }.suffix(3), id: \.message) { Text($0.message).font(T.xxs).foregroundStyle(T.warnInk) }
                Spacer()
            }.padding(12).frame(width: 280).background(T.panel)
        }
    }
}
