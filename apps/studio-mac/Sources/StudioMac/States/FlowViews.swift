import SwiftUI

// MARK: Linking from the selection (Select mode)

extension FlowsController {
    /// "Link to State…": the element selected in a node's frame leads to `to` (an existing State), or to a new State derived
    /// from the node's ("New State from here") when `to` is nil. `done` hears of the link's id.
    func linkSelection(model: StudioModel, to: String?, name: String? = nil, done: ((String?) -> Void)? = nil) {
        guard let h = model.selection, let frame = model.selectionFrame, let from = states?.stateSlots.first(where: { $0.id == frame })?.state else {
            notice = "Select an element in one of the flow's nodes first."
            done?(nil)
            return
        }
        let (cx, cy) = (h.x + h.width / 2, h.y + h.height / 2)
        states?.inputQueue.async { [weak self] in
            guard let self else { return }
            let locator = self.locate(frame: frame, x: cx, y: cy)
            DispatchQueue.main.async {
                guard let locator else { self.notice = "That element cannot be named for a test."; done?(nil); return }
                var target = to
                if target == nil {
                    let label = describeTarget((try? JSONSerialization.jsonObject(with: Data(locator.utf8))) as? [String: Any] ?? [:])
                    target = self.states?.create(name: name ?? "\(self.states?.name(from) ?? from), after \(label)", base: from)?.id
                    self.states?.rebuild(ids: [])
                }
                guard let target else { done?(nil); return }
                done?(self.link(from: from, to: target, element: locator))
            }
        }
    }
}

// MARK: The flow bar (under the page bar of a Flow page)

struct FlowBar: View {
    @ObservedObject var model: StudioModel
    @ObservedObject var states: StatesController
    @ObservedObject var flows: FlowsController
    @State private var showIssues = false
    @State private var exporting = false
    @State private var newStateName = ""
    @State private var askNewState = false

    private var selectedInNode: Bool {
        guard model.selection != nil, let f = model.selectionFrame else { return false }
        return states.stateSlots.contains { $0.id == f }
    }

    var body: some View {
        if let doc = flows.doc {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.branch").font(.system(size: 11)).foregroundStyle(T.accentInk)
                    Text(doc.name).font(.system(size: 12, weight: .semibold))
                    Text("\(doc.nodes.count) nodes · \(doc.links.count) links").font(T.xxs).foregroundStyle(T.muted)
                    Divider().frame(height: 16).overlay(T.line)
                    Menu {
                        ForEach(states.tree.map(\.info).filter { s in !doc.nodes.contains { n in n.state == s.id } }) { s in Button(s.name) { flows.addNode(s.id) } }
                    } label: { Label("Add State", systemImage: "plus.rectangle").font(.system(size: 12)) }.menuStyle(.borderlessButton).fixedSize()
                    Menu {
                        ForEach(doc.nodes, id: \.state) { n in Button(states.name(n.state)) { flows.linkSelection(model: model, to: n.state) } }
                        Divider()
                        ForEach(states.tree.map(\.info).filter { s in !doc.nodes.contains { $0.state == s.id } }) { s in Button(s.name) { flows.linkSelection(model: model, to: s.id) } }
                        Divider()
                        Button("New State from here") { flows.linkSelection(model: model, to: nil) }
                    } label: { Label("Link to State…", systemImage: "arrow.right").font(.system(size: 12)) }
                        .menuStyle(.borderlessButton).fixedSize().disabled(!selectedInNode)
                        .help(selectedInNode ? "The selected element leads to a State" : "Select an element in one of the nodes (Select mode)")
                    Menu {
                        ForEach(doc.nodes, id: \.state) { n in Menu(states.name(n.state)) { Button("Remove from flow", role: .destructive) { flows.removeNode(n.state) } } }
                        Divider()
                        Button("Auto layout") { flows.autoLayout() }
                        Divider()
                        ForEach(doc.links) { l in Button("Remove link: \(states.name(l.from)) → \(states.name(l.to)), \(l.label)", role: .destructive) { flows.removeLink(l.id) } }
                    } label: { Text("Edit").font(.system(size: 12)) }.menuStyle(.borderlessButton).fixedSize()
                    Spacer()
                    if !flows.issues.isEmpty {
                        Button { showIssues.toggle() } label: {
                            Label("\(flows.issues.count) problem\(flows.issues.count == 1 ? "" : "s")", systemImage: "exclamationmark.triangle.fill").font(.system(size: 12)).foregroundStyle(T.badInk)
                        }.buttonStyle(.plain).popover(isPresented: $showIssues) { issuesList }
                    }
                    if flows.playing {
                        Button { flows.stopPlaying() } label: { Label("Stop", systemImage: "stop.fill").font(.system(size: 12)) }.buttonStyle(.shellSmall)
                    } else {
                        Button { flows.play(flow: doc.id) } label: { Label("Play", systemImage: "play.fill").font(.system(size: 12)) }.buttonStyle(.shellSmall).disabled(doc.nodes.isEmpty)
                    }
                    Button { flows.previewExport(flow: doc.id); exporting = true } label: { Label("Export as Playwright tests", systemImage: "square.and.arrow.up").font(.system(size: 12)) }.buttonStyle(.shellSmall).disabled(doc.nodes.isEmpty)
                }
                .padding(.horizontal, 12).frame(height: 34)
                if flows.playing || !flows.playLog.isEmpty { PlayStrip(flows: flows, states: states) }
            }
            .background(T.panel).foregroundStyle(T.ink)
            .sheet(isPresented: $exporting) { ExportSheet(flows: flows, flow: doc.id, open: $exporting) }
        }
    }

    private var issuesList: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(flows.issues.enumerated()), id: \.offset) { _, i in
                VStack(alignment: .leading, spacing: 2) {
                    Text(i.kind).font(T.xxs).foregroundStyle(T.badInk)
                    Text(i.message).font(T.xs).fixedSize(horizontal: false, vertical: true)
                }
            }
        }.padding(12).frame(width: 320, alignment: .leading).background(T.panel).foregroundStyle(T.ink)
    }
}

/// While a flow plays and after it: the node, the step being run, mismatches and failures.
struct PlayStrip: View {
    @ObservedObject var flows: FlowsController
    @ObservedObject var states: StatesController

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Divider().overlay(T.line)
            HStack(spacing: 8) {
                if flows.playing { ProgressView().controlSize(.small) } else {
                    Image(systemName: flows.playResult?.ok == true ? "checkmark.circle.fill" : "exclamationmark.triangle.fill").foregroundStyle(flows.playResult?.ok == true ? T.okInk : T.badInk)
                }
                Text(flows.playing ? "Playing" + (flows.currentNode.map { " · at \(states.name($0))" } ?? "") : summary).font(.system(size: 12, weight: .medium))
                Spacer()
                if !flows.playing { Button("Clear") { flows.playLog = []; flows.playResult = nil; flows.currentNode = nil; states.model?.canvas?.updateOverlays() }.buttonStyle(.shellSmall) }
            }.padding(.horizontal, 12).frame(height: 26)
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(flows.playLog) { r in
                        HStack(spacing: 6) {
                            Image(systemName: icon(r.kind)).font(.system(size: 9)).foregroundStyle(tone(r.kind))
                            Text(r.text).font(T.mono).foregroundStyle(r.kind == "step" ? T.muted : tone(r.kind)).lineLimit(1)
                        }
                    }
                }.padding(.horizontal, 12).padding(.bottom, 6).frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 70)
        }
        .background(T.panel2)
    }

    private var summary: String {
        guard let r = flows.playResult else { return "Stopped" }
        return r.ok ? "Played \(r.linksPlayed.count) links, \(r.stepsRun) steps: every node matched" : "\(r.mismatches.count) mismatch\(r.mismatches.count == 1 ? "" : "es"), \(r.failures.count) failure\(r.failures.count == 1 ? "" : "s")"
    }
    private func icon(_ k: String) -> String { k == "node" ? "square.dashed" : k == "step" ? "chevron.right" : k == "done" ? "flag.checkered" : "exclamationmark.circle.fill" }
    private func tone(_ k: String) -> Color { k == "mismatch" ? T.warnInk : k == "failed" ? T.badInk : k == "done" ? T.okInk : k == "node" ? T.accentInk : T.muted }
}

/// The generated files, then Write and Export baselines.
struct ExportSheet: View {
    @ObservedObject var flows: FlowsController
    let flow: String
    @Binding var open: Bool

    var body: some View {
        DialogFrame(title: "Export as Playwright tests", width: 720) {
            Text("This is the test file Write puts in your project under .pyro-studio/playwright/. It shows in the changes like any other unsaved file.").font(T.xs).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
            ScrollView {
                Text(flows.exportText ?? "").font(T.mono).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading).padding(10)
            }.frame(height: 320).background(RoundedRectangle(cornerRadius: 6).fill(T.field)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            if !flows.exported.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Written").font(T.xxs).foregroundStyle(T.okInk)
                    ForEach(flows.exported, id: \.self) { Text(($0 as NSString).lastPathComponent).font(T.mono).foregroundStyle(T.muted) }
                }
            }
        } buttons: {
            Button("Close") { open = false }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Button("Export baselines") { flows.exportBaselines(flow: flow) }.buttonStyle(.shell).help("Writes a picture of each node as the visual baseline")
            Button("Write files") { flows.writeExport(flow: flow) }.buttonStyle(.shellPrimary)
        }
    }
}

// MARK: Recording

/// A Record button for the State frame in use (Interact mode), the steps so far while recording, and what to do with them.
struct RecorderBar: View {
    @ObservedObject var model: StudioModel
    @ObservedObject var states: StatesController
    @ObservedObject var flows: FlowsController
    @State private var naming = false
    @State private var stateName = ""

    private var frame: UInt32? { flows.recording ?? states.focusedFrame.flatMap { f in states.isStateFrame(f) && states.stateSlots.contains { s in s.id == f } ? f : nil } }

    var body: some View {
        if model.mode == .interact, states.core != nil, let f = frame {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    if flows.recording != nil {
                        Circle().fill(Color.red).frame(width: 8, height: 8)
                        Text("Recording on \(states.name(states.stateSlots.first { $0.id == f }?.state ?? ""))").font(.system(size: 12, weight: .medium))
                        Text("\(flows.steps.count) step\(flows.steps.count == 1 ? "" : "s")").font(T.xxs).foregroundStyle(T.muted)
                        Spacer()
                        Button("Cancel") { flows.cancelRecording() }.buttonStyle(.shellSmall)
                        Button("Stop") { flows.stopRecording() }.buttonStyle(.shellSmall)
                    } else {
                        Image(systemName: "record.circle").font(.system(size: 12)).foregroundStyle(T.badInk)
                        Text("Click through the page, then save what you did as a State or an arrow.").font(T.xxs).foregroundStyle(T.muted)
                        Spacer()
                        Button { flows.startRecording(frame: f) } label: { Label("Record", systemImage: "circle.fill").font(.system(size: 12)).foregroundStyle(T.badInk) }.buttonStyle(.shellSmall)
                    }
                }.padding(.horizontal, 12).frame(height: 30)
                if flows.recording != nil {
                    stepList
                }
            }
            .background(T.panel).foregroundStyle(T.ink)
            .overlay(alignment: .top) { Divider().overlay(T.line) }
        }
    }

    var stepList: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 2) {
                if flows.steps.isEmpty { Text("Nothing yet: click or type in the frame.").font(T.xxs).foregroundStyle(T.faint) }
                ForEach(flows.steps) { s in
                    HStack(spacing: 6) {
                        Text("\(s.id + 1)").font(T.xxs).foregroundStyle(T.faint).frame(width: 18, alignment: .trailing)
                        Text(s.text).font(T.mono).lineLimit(1)
                    }
                }
            }.padding(.horizontal, 12).padding(.bottom, 6).frame(maxWidth: .infinity, alignment: .leading)
        }.frame(maxHeight: 86).background(T.panel2)
    }
}

/// After Stop: the steps, and Save as State / Link to… / Cancel.
struct RecordedSheet: View {
    @ObservedObject var states: StatesController
    @ObservedObject var flows: FlowsController
    let done: RecordingDone
    @State private var name = ""

    var body: some View {
        DialogFrame(title: "What you did", width: 460) {
            ScrollView {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(done.rows) { r in
                        HStack(spacing: 6) {
                            Text("\(r.id + 1)").font(T.xxs).foregroundStyle(T.faint).frame(width: 18, alignment: .trailing)
                            Text(r.text).font(T.mono).lineLimit(2)
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 150)
            FieldLabel(text: "Save as State, derived from \(states.name(done.state))")
            ShellTextField(placeholder: "Home, after search", text: $name)
        } buttons: {
            Button("Cancel") { flows.discardRecorded() }.buttonStyle(.shell).keyboardShortcut(.cancelAction)
            Menu("Link to…") {
                ForEach(states.tree.map(\.info).filter { $0.id != done.state }) { s in Button(s.name) { flows.linkRecorded(to: s.id) } }
            }.menuStyle(.borderlessButton).fixedSize().disabled(flows.doc == nil)
            Button("Save as State") {
                if let id = flows.saveRecordedAsState(name: name.trimmingCharacters(in: .whitespaces)), states.activePage != livePageId {
                    if states.page?.flow != nil { flows.addNode(id) } else { states.addRow(id) }
                }
            }.buttonStyle(.shellPrimary).disabled(name.trimmingCharacters(in: .whitespaces).isEmpty)
        }
    }
}
