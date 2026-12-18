import SwiftUI

/// The left sidebar's States tab: every State, bases with what derives from them indented.
struct StatesPanel: View {
    @ObservedObject var states: StatesController
    @State private var renaming: String?
    @State private var renameText = ""
    @State private var askDelete: StateInfo?
    @State private var creating = false
    @State private var newName = ""
    @State private var newBase: String?

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("States").font(.system(size: 12, weight: .semibold))
                Spacer()
                Text("\(states.states.count)").font(T.xxs).foregroundStyle(T.faint)
                Button { newBase = nil; newName = ""; creating = true } label: { Image(systemName: "plus") }
                    .buttonStyle(.plain).help("New State")
                Menu {
                    Button("Paste as new State") { states.paste(onto: nil) }
                } label: { Image(systemName: "ellipsis") }.menuStyle(.borderlessButton).fixedSize()
            }
            .padding(.horizontal, 12).frame(height: 34)
            Divider().overlay(T.line)
            if states.core == nil {
                Text("Open a workspace to see its States").font(T.xs).foregroundStyle(T.faint).padding(14)
            } else if states.states.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text("No States yet").font(T.sm)
                    Text("A State is a situation of your app: empty, error, signed in, dark. Make one, then show it in a frame.").font(T.xs).foregroundStyle(T.muted)
                    Button("New State") { newBase = nil; newName = "Home"; creating = true }.buttonStyle(.shellPrimary)
                }.padding(14)
            }
            ScrollView {
                LazyVStack(spacing: 1) {
                    ForEach(states.tree, id: \.info.id) { item in row(item.info, depth: item.depth) }
                }.padding(.vertical, 4)
            }
            if let n = states.notice {
                Text(n).font(T.xxs).foregroundStyle(T.muted).padding(8).frame(maxWidth: .infinity, alignment: .leading)
                    .background(T.panel2).onTapGesture { states.notice = nil }
            }
            serverLine
        }
        .background(T.panel).foregroundStyle(T.ink)
        .sheet(isPresented: $creating) { newSheet }
        .alert(item: $askDelete) { s in
            Alert(title: Text("Delete \(s.name)?"),
                  message: Text("\(states.descendants(of: s.id).count) States derive from it. They keep what they inherited and move to its base."),
                  primaryButton: .destructive(Text("Delete")) { states.delete(s.id) }, secondaryButton: .cancel())
        }
    }

    private var serverLine: some View {
        HStack(spacing: 5) {
            let phase = states.server?.phase
            Circle().fill(phase == .running ? T.okInk : phase == .starting ? T.warnInk : T.faint).frame(width: 6, height: 6)
            Text(phase == .running ? "Fork server running" : phase == .starting ? "Fork server starting" : "Fork server idle").font(T.xxs).foregroundStyle(T.muted)
            Spacer()
        }.padding(.horizontal, 12).frame(height: 26)
    }

    private func row(_ s: StateInfo, depth: Int) -> some View {
        let st = states.status[s.id]
        let tone: Tone = st == nil ? .neutral : st!.phase == .ready ? .ok : st!.phase == .building ? .warn : .bad
        return HStack(spacing: 6) {
            Dot(tone: tone)
            if renaming == s.id {
                TextField("Name", text: $renameText, onCommit: { states.rename(s.id, to: renameText); renaming = nil })
                    .textFieldStyle(.plain).font(T.sm)
            } else {
                Text(s.name).font(T.sm).lineLimit(1)
            }
            Spacer(minLength: 2)
            if s.base != nil { Image(systemName: "arrow.turn.down.right").font(.system(size: 9)).foregroundStyle(T.faint) }
        }
        .padding(.leading, 12 + CGFloat(depth) * 16).padding(.trailing, 10).frame(height: 28)
        .background(RoundedRectangle(cornerRadius: 5).fill(states.selected == s.id ? T.panel3 : Color.clear))
        .padding(.horizontal, 4)
        .contentShape(Rectangle())
        .onTapGesture { states.selected = s.id; states.focusedFrame = nil }
        .help(st.map { $0.phase == .failed ? "Failed in \($0.part): \($0.message)" : $0.phase == .building ? "Building" : "Ready" } ?? "")
        .contextMenu {
            Button("New State from this") { newBase = s.id; newName = s.name + ", "; creating = true }
            Button("Duplicate") { states.duplicate(s.id) }
            Button("Rename") { renameText = s.name; renaming = s.id }
            Divider()
            Button("Copy State") { states.copy(s.id) }
            Menu("Copy part") {
                ForEach([("Mocks", ["network"]), ("Storage and auth", ["storage", "auth"]), ("Environment", ["environment"]), ("UI", ["ui"]), ("Steps", ["steps"])], id: \.0) { title, parts in
                    Button(title) { states.copy(s.id, parts: parts) }
                }
            }
            Button("Copy resolved (standalone)") { states.copy(s.id, resolved: true) }
            Button("Paste onto this State") { states.paste(onto: s.id) }
            Divider()
            if states.activePage != livePageId {
                Button("Add to this page") { states.addRow(s.id) }
            }
            Button("Delete…", role: .destructive) {
                if states.descendants(of: s.id).isEmpty { states.delete(s.id) } else { askDelete = s }
            }
        }
    }

    private var newSheet: some View {
        DialogFrame(title: newBase == nil ? "New State" : "New State from \(states.name(newBase!))", width: 380) {
            FieldLabel(text: "Name")
            ShellTextField(placeholder: "Home, empty", text: $newName)
            Text(newBase == nil ? "A base State: other States can derive from it." : "Derived: it stores only what differs from \(states.name(newBase!)).").font(T.xs).foregroundStyle(T.muted)
        } buttons: {
            Button("Cancel") { creating = false }.buttonStyle(.shell)
            Button("Create") {
                if let s = states.create(name: newName.trimmingCharacters(in: .whitespaces), base: newBase) {
                    if states.activePage != livePageId { states.addRow(s.id) }
                    states.rebuild(ids: [])
                }
                creating = false
            }.buttonStyle(.shellPrimary).disabled(newName.trimmingCharacters(in: .whitespaces).isEmpty)
        }
    }
}

extension StateInfo: Identifiable {}

/// Pages and the grid's rows and columns: above the canvas.
struct PageBar: View {
    @ObservedObject var states: StatesController
    @ObservedObject var model: StudioModel
    @State private var newPageName = ""
    @State private var naming = false
    @State private var addingSize = false
    @State private var size = CanvasSize(name: "", width: 1024, height: 768, mobile: false)
    @State private var creatingState = false
    @State private var stateName = ""
    @State private var namingFlow = false
    @State private var flowName = ""

    var body: some View {
        HStack(spacing: 8) {
            Menu {
                Button("Live") { states.showPage(livePageId) }
                ForEach(states.pages) { p in Button(p.name) { states.showPage(p.id) } }
                Divider()
                Button("New page…") { newPageName = ""; naming = true }
                Button("New flow…") { flowName = ""; namingFlow = true }
                if let p = states.page { Button("Delete page “\(p.name)”", role: .destructive) { states.removePage(p.id) } }
            } label: {
                HStack(spacing: 4) { Image(systemName: "square.grid.3x2"); Text(states.page?.name ?? "Live") }.font(.system(size: 12, weight: .medium))
            }.menuStyle(.borderlessButton).fixedSize()
            if let p = states.page, p.flow != nil {
                Divider().frame(height: 16).overlay(T.line)
                Text("\(p.sizes[0].name) \(p.sizes[0].width)×\(p.sizes[0].height)").font(T.xxs).foregroundStyle(T.muted)
            } else if let p = states.page {
                Divider().frame(height: 16).overlay(T.line)
                ForEach(p.sizes) { s in
                    HStack(spacing: 3) {
                        Text("\(s.name) \(s.width)×\(s.height)").font(T.xxs).foregroundStyle(T.muted)
                        if p.sizes.count > 1 { Button { states.removeSize(s.name) } label: { Image(systemName: "xmark").font(.system(size: 8)) }.buttonStyle(.plain).foregroundStyle(T.faint) }
                    }
                    .padding(.horizontal, 6).frame(height: 20).background(Capsule().fill(T.panel2))
                }
                Button { size = CanvasSize(name: "", width: 1024, height: 768, mobile: false); addingSize = true } label: { Image(systemName: "plus") }.buttonStyle(.plain).help("Add a size")
                    .popover(isPresented: $addingSize) { sizeForm }
                Divider().frame(height: 16).overlay(T.line)
                Menu {
                    ForEach(states.tree.map(\.info).filter { !p.rows.contains($0.id) }) { s in Button(s.name) { states.addRow(s.id) } }
                    Divider()
                    Button("New State…") { stateName = ""; creatingState = true }
                } label: { Label("Add State row", systemImage: "plus.rectangle.on.rectangle").font(.system(size: 12)) }.menuStyle(.borderlessButton).fixedSize()
                Menu {
                    ForEach(p.rows, id: \.self) { id in
                        Menu(states.name(id)) {
                            Button("Move up") { states.moveRow(id, by: -1) }
                            Button("Move down") { states.moveRow(id, by: 1) }
                            Button("Remove from page", role: .destructive) { states.removeRow(id) }
                        }
                    }
                } label: { Text("Rows (\(p.rows.count))").font(.system(size: 12)) }.menuStyle(.borderlessButton).fixedSize().disabled(p.rows.isEmpty)
            } else {
                Text("The workspace's live app").font(T.xxs).foregroundStyle(T.muted)
            }
            Spacer()
            if let n = states.notice { Text(n).font(T.xxs).foregroundStyle(T.warnInk).lineLimit(1) }
            Button { model.canvas?.fitAll() } label: { Label("Fit", systemImage: "arrow.up.left.and.down.right.magnifyingglass").font(.system(size: 12)) }.buttonStyle(.plain).help(states.selected != nil && states.activePage != livePageId ? "Zoom to the selected State's row (double-click a frame to zoom to it)" : "Zoom to fit")
            if states.selected != nil && states.activePage != livePageId {
                Button { model.canvas?.fitAll(page: true) } label: { Text("Fit page").font(.system(size: 12)) }.buttonStyle(.plain).help("Zoom to the whole page")
            }
            Button { states.resetFocused() } label: { Label("Reset to state", systemImage: "arrow.counterclockwise").font(.system(size: 12)) }
                .buttonStyle(.plain).help("Reset the frame you last used to its State (⇧⌘R)")
        }
        .padding(.horizontal, 12).frame(height: 32).background(T.panel).foregroundStyle(T.ink)
        .sheet(isPresented: $naming) {
            DialogFrame(title: "New page", width: 340) { ShellTextField(placeholder: "Home screens", text: $newPageName) } buttons: {
                Button("Cancel") { naming = false }.buttonStyle(.shell)
                Button("Create") { states.addPage(name: newPageName); naming = false }.buttonStyle(.shellPrimary).disabled(newPageName.isEmpty)
            }
        }
        .sheet(isPresented: $namingFlow) {
            DialogFrame(title: "New flow", width: 340) { ShellTextField(placeholder: "Add an item", text: $flowName) } buttons: {
                Button("Cancel") { namingFlow = false }.buttonStyle(.shell)
                Button("Create") { states.addFlowPage(name: flowName); namingFlow = false }.buttonStyle(.shellPrimary).disabled(flowName.isEmpty)
            }
        }
        .sheet(isPresented: $creatingState) {
            DialogFrame(title: "New State", width: 340) { ShellTextField(placeholder: "Home, empty", text: $stateName) } buttons: {
                Button("Cancel") { creatingState = false }.buttonStyle(.shell)
                Button("Create") {
                    if let s = states.create(name: stateName, base: states.selected) { states.addRow(s.id); states.rebuild(ids: []) }
                    creatingState = false
                }.buttonStyle(.shellPrimary).disabled(stateName.isEmpty)
            }
        }
    }

    private var sizeForm: some View {
        VStack(alignment: .leading, spacing: 8) {
            MiniField(placeholder: "Name (Watch)", text: $size.name)
            HStack {
                MiniField(placeholder: "Width", text: Binding(get: { "\(size.width)" }, set: { size.width = Int($0) ?? size.width }), width: 70)
                MiniField(placeholder: "Height", text: Binding(get: { "\(size.height)" }, set: { size.height = Int($0) ?? size.height }), width: 70)
            }
            Toggle("Mobile", isOn: $size.mobile).font(T.xs)
            Button("Add") { if !size.name.isEmpty { states.addSize(size); addingSize = false } }.buttonStyle(.shellPrimary)
        }.padding(12).frame(width: 200).background(T.panel).foregroundStyle(T.ink)
    }
}
