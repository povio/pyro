import SwiftUI

/// Design mode's three columns, with the toolbar over the canvas.
struct DesignWorkbench: View {
    @ObservedObject var studio: StudioModel
    @ObservedObject private var states: StatesController
    @ObservedObject private var flows: FlowsController
    /// What the shell puts above the canvas (the variants' bar).
    var above: AnyView?

    init(studio: StudioModel, above: AnyView? = nil) {
        self.studio = studio
        self.above = above
        _states = ObservedObject(wrappedValue: studio.states)
        _flows = ObservedObject(wrappedValue: studio.states.flows)
    }

    var body: some View {
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                HStack(spacing: 2) {
                    ForEach([("layers", "Layers"), ("insert", "Insert"), ("states", "States")], id: \.0) { tab in
                        Button { states.leftTab = tab.0 } label: {
                            Text(tab.1).font(.system(size: 12, weight: .medium))
                                .foregroundStyle(states.leftTab == tab.0 ? T.ink : T.muted)
                                .padding(.horizontal, 12).frame(height: 26)
                                .background(RoundedRectangle(cornerRadius: 6).fill(states.leftTab == tab.0 ? T.panel3 : Color.clear))
                        }.buttonStyle(.plain)
                    }
                    Spacer()
                }.padding(.horizontal, 8).frame(height: 38).background(T.panel)
                Divider().overlay(T.line)
                switch states.leftTab {
                case "layers": LayersView(model: studio)
                case "insert": InsertPanel(model: studio)
                default: StatesPanel(states: states)
                }
            }.frame(width: 240)
            Divider().overlay(T.line)
            VStack(spacing: 0) {
                DesignToolbar(model: studio)
                Divider().overlay(T.line)
                PageBar(states: states, model: studio)
                Divider().overlay(T.line)
                if let above, states.activePage == livePageId { above }
                if states.page?.flow != nil { FlowBar(model: studio, states: states, flows: flows); Divider().overlay(T.line) }
                RecorderBar(model: studio, states: states, flows: flows)
                CanvasView(model: studio)
                    .overlay(alignment: .bottom) { StructureToast(model: studio) }
            }
            Divider().overlay(T.line)
            Group {
                if states.leftTab == "states" { StateEditor(states: states) } else { RightPanel(model: studio) }
            }.frame(width: 330)
        }
        .background(T.panel)
        .environment(\.colorScheme, .dark)
        .onAppear { StudioModel.active = studio }
        .sheet(item: $studio.extractRequest) { ExtractSheet(model: studio, request: $0) }
        .sheet(isPresented: $studio.reviewOpen) { ReviewSheet(model: studio) }
        .sheet(item: $flows.recorded) { RecordedSheet(states: states, flows: flows, done: $0) }
        // The panel's fields use ⌘Z for their own text; these are the session's.
        .background(
            Group {
                Button("") { studio.editUndo() }.keyboardShortcut("z", modifiers: .command)
                Button("") { studio.editRedo() }.keyboardShortcut("z", modifiers: [.command, .shift])
            }.opacity(0).allowsHitTesting(false)
        )
    }
}

/// Design, Tokens and Code (the inspector's computed and matched view).
struct RightPanel: View {
    @ObservedObject var model: StudioModel
    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 2) {
                ForEach(PanelTab.allCases) { t in
                    Button { model.panelTab = t; if t == .tokens { model.refreshTokens() } } label: {
                        Text(t.rawValue).font(.system(size: 12, weight: .medium))
                            .foregroundStyle(model.panelTab == t ? T.ink : T.muted)
                            .padding(.horizontal, 12).frame(height: 26)
                            .background(RoundedRectangle(cornerRadius: 6).fill(model.panelTab == t ? T.panel3 : Color.clear))
                    }.buttonStyle(.plain)
                }
                Spacer()
            }
            .padding(.horizontal, 8).frame(height: 38)
            Divider().overlay(T.line)
            switch model.panelTab {
            case .design: DesignTab(model: model)
            case .tokens: TokensTab(model: model)
            case .code: InspectorPanel(model: model, embedded: true)
            }
        }
        .background(T.panel)
    }
}

/// Undo and redo, Before/After/Split, the pending changes, Select or Interact, and the forced
/// states of the selection per frame.
struct DesignToolbar: View {
    @ObservedObject var model: StudioModel

    var body: some View {
        VStack(spacing: 0) {
            // Wide: every control. Narrow: the view choice and Review fold into menus.
            ViewThatFits(in: .horizontal) {
                row(compact: false)
                row(compact: true)
            }
            .padding(.horizontal, 12).frame(height: 40)
            if !model.selectedPaths.isEmpty {
                Divider().overlay(T.line)
                statesStrip
            }
        }
        .background(T.panel)
        .foregroundStyle(T.ink)
    }

    private func row(compact: Bool) -> some View {
        HStack(spacing: 10) {
            Picker("Mode", selection: $model.mode) { ForEach(Mode.allCases) { Text($0.rawValue).tag($0) } }
                .pickerStyle(.segmented).labelsHidden().frame(width: 150)
            Divider().frame(height: 18).overlay(T.line)
            iconButton("arrow.uturn.backward", help: "Undo (⌘Z)", enabled: model.editInfo.canUndo) { model.editUndo() }
            iconButton("arrow.uturn.forward", help: "Redo (⇧⌘Z)", enabled: model.editInfo.canRedo) { model.editRedo() }
            if compact {
                Menu {
                    Picker("View", selection: Binding(get: { model.viewChoice }, set: { model.viewChoice = $0 })) {
                        ForEach(ViewChoice.allCases) { Text($0.rawValue).tag($0) }
                    }
                    Divider()
                    Button("Review…") { model.reviewOpen = true; model.refreshDiffs() }
                } label: { Text(model.viewChoice.rawValue).font(.system(size: 12, weight: .medium)) }
                    .menuStyle(.borderlessButton).fixedSize().disabled(model.editInfo.changes == 0)
                    .help("View: Before, After, Split, Diff; Review")
            } else {
                Picker("View", selection: Binding(get: { model.viewChoice }, set: { model.viewChoice = $0 })) {
                    ForEach(ViewChoice.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented).labelsHidden().frame(width: 250)
                .disabled(model.editInfo.changes == 0)
                .help("Before: the page as it was. After: with your edits. Split: both, per frame. Diff: what changed, boxed, with the percentage.")
                Button("Review") { model.reviewOpen = true; model.refreshDiffs() }.buttonStyle(.shellSmall).disabled(model.editInfo.changes == 0)
                    .help("Every State and size on this page: before, after and diff")
            }
            Spacer(minLength: 4)
            Button { model.changesOpen.toggle() } label: {
                HStack(spacing: 5) {
                    Circle().fill(model.editInfo.changes > 0 ? T.accent : T.faint).frame(width: 7, height: 7)
                    Text(model.editInfo.changes == 0 ? "No changes" : "\(model.editInfo.changes) change\(model.editInfo.changes == 1 ? "" : "s")")
                        .font(.system(size: 12, weight: .medium)).lineLimit(1).fixedSize()
                }
                .padding(.horizontal, 10).frame(height: 26)
                .background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            }
            .buttonStyle(.plain).disabled(model.editInfo.changes == 0)
            .popover(isPresented: $model.changesOpen, arrowEdge: .bottom) { ChangesList(model: model) }
        }
    }

    private func iconButton(_ name: String, help: String, enabled: Bool, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: name).font(.system(size: 12, weight: .medium)).frame(width: 26, height: 26)
                .background(RoundedRectangle(cornerRadius: 6).fill(T.panel2))
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
        }
        .buttonStyle(.plain).disabled(!enabled).opacity(enabled ? 1 : 0.35).help(help)
    }

    private var statesStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) { statesRow }.frame(height: 30)
    }

    private var statesRow: some View {
        HStack(spacing: 12) {
            Text("States").font(.system(size: 11, weight: .semibold)).foregroundStyle(T.muted).textCase(.uppercase)
            ForEach(model.slots) { slot in
                HStack(spacing: 4) {
                    Text(slot.name.split(separator: " ").first.map(String.init) ?? "").font(T.xxs).foregroundStyle(T.muted).lineLimit(1).fixedSize()
                    ForEach([("hover", StateForce.hover), ("focus", .focus), ("focus-visible", .focusVisible), ("active", .active)], id: \.0) { name, state in
                        chip(short[name] ?? name, help: name, on: model.forcing[slot.id]?.state == name) {
                            model.toggleForce(frame: slot.id, state, active: model.forcing[slot.id]?.state == name)
                        }
                    }
                    chip("D", help: "dark", on: model.forcing[slot.id]?.dark == true) { model.toggleDark(frame: slot.id) }
                }
            }
            Spacer()
        }
        .padding(.horizontal, 12).frame(height: 30)
    }

    private let short = ["hover": "H", "focus": "F", "focus-visible": "FV", "active": "A"]

    private func chip(_ text: String, help: String, on: Bool, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(text).font(.system(size: 10.5, weight: .medium))
                .foregroundStyle(on ? T.accentInk : T.muted)
                .padding(.horizontal, 6).frame(height: 18)
                .background(RoundedRectangle(cornerRadius: 4).fill(on ? T.accentSoft : T.panel2))
                .overlay(RoundedRectangle(cornerRadius: 4).stroke(on ? T.accentLine : T.line))
        }.buttonStyle(.plain).help(help)
    }
}

/// What Save would write: each change, old to new, with where its element is in source.
struct ChangesList: View {
    @ObservedObject var model: StudioModel
    @State private var showDiff = false
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("\(model.pending.count) pending change\(model.pending.count == 1 ? "" : "s")").font(.system(size: 13, weight: .semibold))
                Spacer()
                Button("Revert all") { model.editClearAll() }.buttonStyle(.shellSmall)
                if model.writeRoot != nil {
                    Button("Preview diff") { showDiff = true }.buttonStyle(.shellSmall).disabled((model.writePlan?.edits ?? []).isEmpty)
                    Button(model.writeBusy ? "Writing…" : "Apply to code") { model.applyToCode() }.buttonStyle(.shellSmall).disabled(model.writeBusy || (model.writePlan?.edits ?? []).isEmpty)
                }
            }
            .padding(12)
            .onAppear { model.refreshWritePlan() }
            .sheet(isPresented: $showDiff) { DiffSheet(model: model) }
            if let m = model.writeMessage {
                Text(m).font(.system(size: 11)).foregroundStyle(T.muted).padding(.horizontal, 12).padding(.bottom, 8).fixedSize(horizontal: false, vertical: true)
            }
            Divider().overlay(T.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(model.pending, id: \.id) { c in
                        HStack(alignment: .top, spacing: 8) {
                            VStack(alignment: .leading, spacing: 2) {
                              if let words = model.describe(c) {
                                HStack(spacing: 6) {
                                    Text("structure").font(T.xxs).foregroundStyle(T.faint)
                                    Text(words).font(.system(size: 11.5, weight: .medium)).fixedSize(horizontal: false, vertical: true)
                                }
                                if model.isComponentInsert(c) {
                                    Text("Shown as a dashed placeholder until Save writes it and the page reloads with the real component.").font(.system(size: 10.5)).foregroundStyle(T.muted).fixedSize(horizontal: false, vertical: true)
                                }
                              } else {
                                HStack(spacing: 6) {
                                    Text(c.kind).font(T.xxs).foregroundStyle(T.faint)
                                    Text(c.target.isEmpty ? c.property : "\(c.target)  \(c.property)").font(.system(size: 11.5, weight: .medium, design: .monospaced)).lineLimit(1)
                                }
                                HStack(spacing: 4) {
                                    Text(c.old ?? "unset").foregroundStyle(T.faint).strikethrough()
                                    Text("→").foregroundStyle(T.faint)
                                    Text(c.new.isEmpty ? "unset" : c.new).foregroundStyle(T.okInk)
                                }
                                .font(.system(size: 11, design: .monospaced)).lineLimit(1).truncationMode(.middle)
                              }
                                if let f = c.file, let l = c.line {
                                    Text("\(model.shortPath(f)):\(l)").font(.system(size: 10, design: .monospaced)).foregroundStyle(T.blueInk)
                                }
                                WriteStatus(model: model, change: c)
                            }
                            Spacer(minLength: 4)
                            Button { model.editRevert(c.id) } label: { Image(systemName: "arrow.uturn.backward.circle").font(.system(size: 13)) }
                                .buttonStyle(.plain).foregroundStyle(T.muted).help("Revert this change")
                        }
                        .padding(.horizontal, 12).padding(.vertical, 8)
                        Divider().overlay(T.line)
                    }
                }
            }
            .frame(maxHeight: 360)
        }
        .frame(width: 400)
        .background(T.panel)
        .environment(\.colorScheme, .dark)
    }
}
