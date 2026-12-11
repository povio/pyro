import SwiftUI

/// Design mode: the canvas of live frames and its panel, on the workspace's dev server.
struct DesignMode: View {
    @ObservedObject var model: AppModel
    let studio: StudioModel
    var body: some View {
        HStack(spacing: 0) {
            LayersView(model: studio).frame(width: 240)
            Divider().overlay(T.line)
            CanvasView(model: studio)
            Divider().overlay(T.line)
            InspectorPanel(model: studio).frame(width: 330)
        }
    }
}

/// What Design shows when there is no running server to point the canvas at.
struct DesignPrompt: View {
    @ObservedObject var model: AppModel
    var body: some View {
        if let w = model.current {
            let s = w.devServer
            VStack(spacing: 12) {
                switch s.status {
                case .installing, .starting:
                    ProgressView().controlSize(.regular)
                    Text(s.status == .installing ? "Installing dependencies" : "Starting the dev server").font(.system(size: 15, weight: .semibold))
                    Text(model.output[model.key(w.project, w.id)]?.last ?? "Design opens when it is running.").font(T.mono).foregroundStyle(T.muted).lineLimit(1).frame(maxWidth: 520)
                case .failed:
                    Text("The dev server failed").font(.system(size: 15, weight: .semibold))
                    Text(s.message ?? "See its output.").font(T.sm).foregroundStyle(T.badInk).frame(maxWidth: 520)
                    Button("Start again") { Task { await model.dev(w, .start) } }.buttonStyle(.shellPrimary)
                default:
                    if w.status == .parked {
                        Text("\(w.title) is parked").font(.system(size: 15, weight: .semibold))
                        Text("Resume it to bring back its worktree and dev server.").font(T.sm).foregroundStyle(T.muted)
                        Button("Resume") { Task { await model.resume(w) } }.buttonStyle(.shellPrimary)
                    } else {
                        Text("No dev server is running").font(.system(size: 15, weight: .semibold))
                        Text(w.kind == .base ? "Start \(w.base)'s server to look at it and click through." : "Design shows this workspace's app live once its server runs.").font(T.sm).foregroundStyle(T.muted)
                        Button("Start") { Task { await model.dev(w, .start) } }.buttonStyle(.shellPrimary)
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity).background(T.canvas)
        }
    }
}
