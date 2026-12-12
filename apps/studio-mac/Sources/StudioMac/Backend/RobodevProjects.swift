import SwiftUI

extension AppModel {
    /// Clones the project's repository through the existing clone path, opens it, and links it to the Robodev project when
    /// the clone has no link file yet.
    func openRobodevProject(_ p: J, repo: String) async {
        await clone(repo: repo)
        guard let pid = projectId, !isRobodev(pid) else { return }
        await backendModel.link(projectId: p["id"].s, apiUrl: p["apiUrl"].opt)
    }
}

/// "Open a Robodev project": the signed-in account's projects, then the repository to clone.
struct OpenRobodevSheet: View {
    @ObservedObject var model: AppModel
    @ObservedObject var b: BackendModel
    @Binding var shown: Bool
    @State private var repo = ""
    @State private var chosen: J?

    var body: some View {
        DialogFrame(title: "Open a Robodev project", width: 520, content: {
            if !b.signedIn {
                Text("Sign in to Robodev to see your projects.").font(T.sm).foregroundStyle(T.muted)
                Button("Paste a token") { b.showToken = true }.buttonStyle(.shellPrimary)
            } else if b.projectsList.isEmpty {
                Text(b.error ?? "Loading your projects…").font(T.sm).foregroundStyle(T.muted)
            } else {
                ForEach(b.projectsList, id: \.id) { p in
                    HStack {
                        Image(systemName: chosen?["id"].s == p["id"].s ? "largecircle.fill.circle" : "circle").foregroundStyle(T.accentInk)
                        Text(p["name"].s).font(T.sm)
                        Text(p["id"].s).font(T.mono).foregroundStyle(T.faint)
                        Spacer()
                    }.padding(8).background(RoundedRectangle(cornerRadius: 6).fill(chosen?["id"].s == p["id"].s ? T.panel3 : T.panel2)).onTapGesture { chosen = p; repo = p["repo"].opt ?? p["repository"].opt ?? repo }
                }
                FieldLabel(text: "GitHub repository to clone")
                ShellTextField(placeholder: "owner/name", text: $repo, mono: true)
                Text("Robodev's project list does not name the repository, so type it once; Studio then links the clone to the project.").font(T.xs).foregroundStyle(T.faint)
            }
        }, buttons: {
            Button("Cancel") { shown = false }.buttonStyle(.shell)
            Button("Clone and open") { let p = chosen; shown = false; if let p { Task { await model.openRobodevProject(p, repo: repo) } } }.buttonStyle(.shellPrimary).disabled(chosen == nil || repo.trimmingCharacters(in: .whitespaces).isEmpty)
        })
        .task { await b.listProjects() }
        .sheet(isPresented: $b.showToken) { PasteTokenSheet(model: b) }
    }
}

/// "New Robodev project": creating one changes the account, so it asks first.
struct NewRobodevSheet: View {
    @ObservedObject var b: BackendModel
    @Binding var shown: Bool
    @State private var name = ""
    var body: some View {
        DialogFrame(title: "New Robodev project", content: {
            FieldLabel(text: "Name")
            ShellTextField(placeholder: "Acme", text: $name)
            Text("This creates the project in your Robodev account after you confirm. Then clone or link a repository to it.").font(T.xs).foregroundStyle(T.muted)
            if !b.signedIn { Button("Paste a token") { b.showToken = true }.buttonStyle(.shell) }
        }, buttons: {
            Button("Cancel") { shown = false }.buttonStyle(.shell)
            Button("Create…") { let n = name; shown = false; Task { _ = await b.createProject(name: n, confirm: false) } }.buttonStyle(.shellPrimary).disabled(name.trimmingCharacters(in: .whitespaces).isEmpty || !b.signedIn)
        })
        .sheet(isPresented: $b.showToken) { PasteTokenSheet(model: b) }
    }
}
