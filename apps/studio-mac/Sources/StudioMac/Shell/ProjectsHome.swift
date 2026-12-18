import AppKit
import SwiftUI

struct ProjectsHome: View {
    @ObservedObject var model: AppModel
    @ObservedObject private var chrome = WindowChrome.shared
    @State private var openRobodev = false
    @State private var newRobodev = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Logo()
                Text("Pyro Studio").font(.system(size: 15, weight: .semibold))
                Spacer()
                Button { openRobodev = true } label: { Label("Open a Robodev project", systemImage: "server.rack") }.buttonStyle(.shell)
                Button { newRobodev = true } label: { Label("New Robodev project", systemImage: "plus.square") }.buttonStyle(.shell)
                Button { model.dialog = .cloneRepo } label: { Label("Clone from GitHub", systemImage: "arrow.down.circle") }.buttonStyle(.shell)
                Button { model.openFolderPanel() } label: { Label("Open folder", systemImage: "folder") }.buttonStyle(.shellPrimary)
            }
            .padding(.leading, 20 + chrome.trafficLights).padding(.trailing, 20).frame(height: 52)
            .background(WindowDragRegion())
            Divider().overlay(T.line)
            if model.projects.isEmpty {
                VStack(spacing: 8) {
                    Text("No projects yet").font(.system(size: 16, weight: .semibold))
                    Text("Open a folder inside a git repository, or clone one from GitHub.").font(T.sm).foregroundStyle(T.muted)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("Projects").font(.system(size: 20, weight: .semibold)).padding(.bottom, 4)
                        ForEach(model.projects, id: \.id) { p in ProjectRow(model: model, project: p) }
                    }
                    .padding(24).frame(maxWidth: 820, alignment: .leading)
                }
                .frame(maxWidth: .infinity)
            }
        }
        .sheet(isPresented: $openRobodev) { OpenRobodevSheet(model: model, b: model.backendModel, shown: $openRobodev) }
        .sheet(isPresented: $newRobodev) { NewRobodevSheet(b: model.backendModel, shown: $newRobodev) }
    }
}

struct ProjectRow: View {
    @ObservedObject var model: AppModel
    let project: Project
    @State private var hover = false

    var body: some View {
        HStack(spacing: 12) {
            RoundedRectangle(cornerRadius: 8).fill(T.accentSoft).frame(width: 36, height: 36)
                .overlay(Text(String(project.name.prefix(1)).uppercased()).font(.system(size: 15, weight: .bold)).foregroundStyle(T.accentInk))
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Text(project.name).font(.system(size: 14, weight: .semibold))
                    if let gh = project.github { Pill(text: gh, mono: true, icon: "chevron.left.forwardslash.chevron.right") }
                    Pill(text: project.baseBranch, mono: true, icon: "arrow.triangle.branch")
                }
                Text(project.path).font(T.mono).foregroundStyle(T.faint).lineLimit(1).truncationMode(.head)
            }
            Spacer()
            Button("Remove") { model.dialog = .confirm(Confirm(title: "Remove \(project.name)?", message: "It leaves this list and its dev servers stop. The folder, its branches and its worktrees stay on disk.", label: "Remove", destructive: true) { await model.removeProject(project.id) }) }
                .buttonStyle(.shellGhost).opacity(hover ? 1 : 0)
            Button("Open") { Task { await model.open(project: project.id) } }.buttonStyle(.shell)
        }
        .padding(12)
        .background(RoundedRectangle(cornerRadius: 10).fill(hover ? T.panel2 : T.panel))
        .overlay(RoundedRectangle(cornerRadius: 10).stroke(T.line))
        .onHover { hover = $0 }
        .onTapGesture { Task { await model.open(project: project.id) } }
    }
}

struct Logo: View {
    var body: some View {
        RoundedRectangle(cornerRadius: 6).fill(T.accent).frame(width: 22, height: 22)
            .overlay(Text("P").font(.system(size: 13, weight: .heavy)).foregroundStyle(.white))
    }
}
