import SwiftUI

/// The window: Projects home, or an open project (top bar, sync strip, mode area).
struct ShellRoot: View {
    @ObservedObject var model: AppModel

    var body: some View {
        ZStack(alignment: .bottom) {
            T.bg
            if model.projectId == nil || model.project == nil {
                ProjectsHome(model: model)
            } else {
                ProjectWindow(model: model)
            }
            if let t = model.toast {
                HStack(spacing: 10) {
                    Text(t).font(T.sm)
                    if let a = model.toastAction { Button(a.label) { a.run(); model.toast = nil; model.toastAction = nil }.buttonStyle(.shellSmall) }
                }
                .padding(.horizontal, 12).padding(.vertical, 7)
                    .background(Capsule().fill(T.panel3)).overlay(Capsule().stroke(T.lineStrong))
                    .padding(.bottom, 16).transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.15), value: model.toast)
        .foregroundStyle(T.ink)
        .preferredColorScheme(.dark)
        .frame(minWidth: 1100 + (model.assistant.panelOpen && model.projectId != nil ? 360 : 0) + (model.drawerOpen ? 330 : 0), minHeight: 700)
        .sheet(item: $model.dialog) { d in DialogHost(model: model, dialog: d) }
        .alert(item: $model.alert) { a in Alert(title: Text(a.title), message: Text(a.message), dismissButton: .default(Text("OK"))) }
        .onAppear { model.startTimers() }
        .overlay { if model.projectId != nil { SpotlightLayer(model: model, ai: model.assistant) } }
        .background { Button("") { model.assistant.spotlight.toggle() }.keyboardShortcut("k", modifiers: .command).opacity(0).frame(width: 0, height: 0) }
    }
}

struct ProjectWindow: View {
    @ObservedObject var model: AppModel

    var body: some View {
        VStack(spacing: 0) {
            TopBar(model: model)
            if let w = model.current { SyncStrip(model: model, ws: w) }
            HStack(spacing: 0) {
                ModeArea(model: model)
                if model.assistant.panelOpen {
                    Divider().overlay(T.line)
                    ThreadPanel(model: model, ai: model.assistant).frame(width: 360)
                }
                if model.drawerOpen, let w = model.current {
                    Divider().overlay(T.line)
                    ChangesDrawer(model: model, ws: w).frame(width: 330)
                }
            }
        }
    }
}

struct ModeArea: View {
    @ObservedObject var model: AppModel

    var body: some View {
        ZStack {
            // Kept alive once made, so the canvas does not lose its frames when you look at another mode.
            if let design = model.design {
                DesignMode(model: model, studio: design).opacity(model.tab == .design ? 1 : 0).allowsHitTesting(model.tab == .design)
            }
            if model.tab == .design {
                if model.design == nil || model.current?.devServer.status != .running {
                    DesignPrompt(model: model)
                }
            } else if model.tab == .test, let t = model.testMode {
                TestMode(m: t)
            } else if model.tab == .demo, let d = model.demoMode {
                DemoMode(m: d)
            } else if model.tab == .test || model.tab == .demo {
                NeedsApp(tab: model.tab)
            } else if model.tab == .overview {
                OverviewView(model: model, boards: model.boards)
            } else if model.tab == .build {
                BuildView(model: model, boards: model.boards)
            } else if model.tab == .backend {
                BackendView(model: model, b: model.backendModel)
            } else {
                NotBuilt(tab: model.tab)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(T.canvas)
    }
}

struct NotBuilt: View {
    let tab: StudioTab
    var body: some View {
        VStack(spacing: 6) {
            Text(tab.rawValue).font(.system(size: 16, weight: .semibold))
            Text("Not built yet in the Mac app. Design is the mode that works today.").font(T.sm).foregroundStyle(T.muted)
        }
    }
}

/// Test and Demo run against the app on the canvas: they wait for a dev server.
struct NeedsApp: View {
    let tab: StudioTab
    var body: some View {
        VStack(spacing: 6) {
            Text(tab.rawValue).font(.system(size: 16, weight: .semibold))
            Text("Start the workspace's dev server in Design first; \(tab.rawValue) uses the same running app.").font(T.sm).foregroundStyle(T.muted)
        }
    }
}

struct SpotlightLayer: View {
    @ObservedObject var model: AppModel
    @ObservedObject var ai: AssistantModel
    var body: some View {
        if ai.spotlight { Spotlight(model: model, ai: ai) }
    }
}
