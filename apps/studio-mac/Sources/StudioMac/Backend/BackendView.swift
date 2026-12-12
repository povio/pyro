import SwiftUI

/// Backend mode: the Robodev project of this workspace. An environment switcher on top, six sections below.
struct BackendView: View {
    @ObservedObject var model: AppModel
    @ObservedObject var b: BackendModel

    var body: some View {
        Group {
            if model.current == nil {
                Empty(title: "Backend", text: "Open a workspace to see its backend.")
            } else if !(model.projectId.map(model.isRobodev) ?? false) {
                NotRobodev(model: model, b: b)
            } else {
                VStack(spacing: 0) {
                    BackendHeader(b: b)
                    Divider().overlay(T.line)
                    if b.readOnly { ReadOnlyBanner(text: b.readOnlyReason) }
                    if let e = b.error { ErrorStrip(text: e) { b.error = nil } }
                    if !b.postgres && b.isLocal { ErrorStrip(text: "PostgreSQL is not installed, so there is no local database. Install it (brew install postgresql@17).") {} }
                    switch b.section {
                    case .schema: SchemaSection(b: b)
                    case .data: DataSection(b: b)
                    case .apis: ApisSection(b: b)
                    case .environments: EnvironmentsSection(b: b, model: model)
                    case .logs: LogsSection(b: b)
                    case .settings: SettingsSection(b: b, model: model)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .sheet(isPresented: $b.showToken) { PasteTokenSheet(model: b) }
        .task(id: model.current?.id) { await b.refreshAll() }
        .onChange(of: b.section) { _ in Task { await b.refreshAll() } }
    }
}

struct Empty: View {
    let title: String, text: String
    var body: some View {
        VStack(spacing: 6) { Text(title).font(.system(size: 16, weight: .semibold)); Text(text).font(T.sm).foregroundStyle(T.muted) }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct ErrorStrip: View {
    let text: String
    var dismiss: () -> Void
    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle").foregroundStyle(T.warnInk)
            Text(text).font(T.xs).foregroundStyle(T.ink).textSelection(.enabled)
            Spacer()
            Button("Dismiss", action: dismiss).buttonStyle(.shellGhost)
        }
        .padding(.horizontal, 14).padding(.vertical, 7).background(T.warnSoft).overlay(alignment: .bottom) { Rectangle().fill(T.warnLine).frame(height: 1) }
    }
}

struct ReadOnlyBanner: View {
    let text: String
    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "lock.fill").foregroundStyle(T.blueInk)
            Text("Read-only").font(.system(size: 12, weight: .semibold)).foregroundStyle(T.blueInk)
            Text(text).font(T.xs).foregroundStyle(T.muted)
            Spacer()
        }
        .padding(.horizontal, 14).padding(.vertical, 7).background(T.blueSoft).overlay(alignment: .bottom) { Rectangle().fill(T.blueLine).frame(height: 1) }
    }
}

struct BackendHeader: View {
    @ObservedObject var b: BackendModel
    var body: some View {
        HStack(spacing: 12) {
            Menu {
                ForEach(b.envRows, id: \.id) { r in
                    Button { Task { await b.select(env: r["name"].s) } } label: { Text(label(r)) }
                }
            } label: {
                HStack(spacing: 6) {
                    Dot(tone: tone(b.envClass))
                    Text(b.isLocal ? "Local · this workspace" : b.env).font(.system(size: 13, weight: .medium))
                    if b.readOnly { Image(systemName: "lock.fill").font(.system(size: 10)).foregroundStyle(T.blueInk) }
                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 9)).foregroundStyle(T.faint)
                }
                .padding(.horizontal, 10).frame(height: 28).background(RoundedRectangle(cornerRadius: 6).fill(T.panel2)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
            }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            if b.readOnly { Pill(text: "read-only", tone: .info, icon: "lock.fill") }
            HStack(spacing: 2) {
                ForEach(BackendSection.allCases) { s in
                    Button { b.section = s } label: {
                        Label(s.rawValue, systemImage: s.icon).font(.system(size: 12.5, weight: b.section == s ? .semibold : .regular)).labelStyle(.titleAndIcon)
                            .foregroundStyle(b.section == s ? T.ink : T.muted).padding(.horizontal, 9).frame(height: 28)
                            .background(RoundedRectangle(cornerRadius: 6).fill(b.section == s ? T.panel3 : Color.clear))
                    }.buttonStyle(.plain)
                }
            }
            Spacer()
            if b.loading > 0 { ProgressView().controlSize(.small) }
            if !b.signedIn { Button("Sign in to Robodev") { b.showToken = true }.buttonStyle(.shell) }
            Button { Task { await b.refreshAll() } } label: { Image(systemName: "arrow.clockwise") }.buttonStyle(.shellGhost)
        }
        .padding(.horizontal, 14).frame(height: 46).background(T.panel)
    }

    func label(_ r: J) -> String {
        let n = r["name"].s
        switch r["class"].s {
        case "local": return "Local · this workspace"
        case "production", "staging": return "\(n)  (read-only)"
        default: return "\(n)  (preview, read-only)"
        }
    }
    func tone(_ c: String) -> Tone { switch c { case "local": .ok; case "production": .bad; case "staging": .warn; default: .info } }
}

/// Not a Robodev project: say what Backend is for, and offer the two ways in.
struct NotRobodev: View {
    @ObservedObject var model: AppModel
    @ObservedObject var b: BackendModel
    @State private var newName = ""
    @State private var picking = false

    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: "server.rack").font(.system(size: 28)).foregroundStyle(T.faint)
            Text("This project has no Robodev backend").font(.system(size: 16, weight: .semibold))
            Text("Backend mode shows a Robodev project's database, its migrations, the API, environments and logs. Link this repository to a Robodev project, or create a new one.")
                .font(T.sm).foregroundStyle(T.muted).multilineTextAlignment(.center).frame(maxWidth: 460)
            if !b.signedIn { Button("Sign in to Robodev first") { b.showToken = true }.buttonStyle(.shell) }
            HStack {
                Button("Link a Robodev project") { picking = true; Task { await b.listProjects() } }.buttonStyle(.shellPrimary).disabled(!b.signedIn)
                ShellTextField(placeholder: "New project name", text: $newName).frame(width: 190)
                Button("Create one") { Task { _ = await b.createProject(name: newName, confirm: false) } }.buttonStyle(.shell).disabled(!b.signedIn || newName.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            if picking {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(b.projectsList, id: \.id) { p in
                        HStack { Text(p["name"].s).font(T.sm); Spacer(); Button("Link") { Task { await b.link(projectId: p["id"].s, apiUrl: p["apiUrl"].opt); picking = false } }.buttonStyle(.shellSmall) }
                            .padding(8).background(RoundedRectangle(cornerRadius: 6).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 6).stroke(T.line))
                    }
                }.frame(width: 380)
            }
            if let e = b.error { Text(e).font(T.xs).foregroundStyle(T.warnInk) }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

// MARK: Environments

struct EnvironmentsSection: View {
    @ObservedObject var b: BackendModel
    @ObservedObject var model: AppModel
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if let w = b.ctx.flatMap({ c in b.previews[c.wid] }) { PreviewCard(report: w) }
                else if let step = b.shareProgress { HStack { ProgressView().controlSize(.small); Text(step).font(T.sm) }.padding(12).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)) }
                Text("Environments").font(.system(size: 14, weight: .semibold))
                Text("Robodev deploys when a pull request merges, so Studio has no promote button. Staging and production are read-only here.").font(T.xs).foregroundStyle(T.muted)
                ForEach(b.envRows, id: \.id) { r in
                    HStack(spacing: 12) {
                        Dot(tone: r["class"].s == "production" ? .bad : r["class"].s == "staging" ? .warn : r["class"].s == "local" ? .ok : .info)
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text(r["class"].s == "local" ? "Local · this workspace" : r["name"].s).font(.system(size: 13, weight: .semibold))
                                Pill(text: r["class"].s)
                                if r["read_only"].b || r["class"].s != "local" { Pill(text: "read-only", tone: .info, icon: "lock.fill") }
                                if r["pull_request"].exists { Pill(text: "PR #\(r["pull_request"].i)", mono: true) }
                                if r["preview_status"].exists { Pill(text: r["preview_status"].s, tone: r["preview_status"].s == "ready" ? .ok : .warn) }
                            }
                            Text(r["url"].s.isEmpty ? "No dev server running" : r["url"].s).font(T.mono).foregroundStyle(T.muted)
                            HStack(spacing: 10) {
                                if let br = r["branch"].opt { Text("branch \(br)").font(T.xs).foregroundStyle(T.faint) }
                                if let at = r["last_deploy_at"].opt { Text("last deploy \(at) \(r["last_deploy_status"].s)").font(T.xs).foregroundStyle(T.faint) }
                                if r["databases"].a.count > 0 { Text("databases: \(r["databases"].a.map(\.s).joined(separator: ", "))").font(T.xs).foregroundStyle(T.faint) }
                            }
                        }
                        Spacer()
                        Button("Open") { Task { await b.select(env: r["name"].s); b.section = .schema } }.buttonStyle(.shellSmall)
                    }
                    .padding(12).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
                }
            }.padding(18).frame(maxWidth: 860, alignment: .leading)
        }
    }
}

struct PreviewCard: View {
    let report: J
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack { Image(systemName: "eye").foregroundStyle(T.okInk); Text("This workspace's pull request preview").font(.system(size: 13, weight: .semibold)); Pill(text: report["name"].s, mono: true); Pill(text: report["state"].s, tone: report["state"].s == "ready" ? .ok : .warn) }
            if let u = report["url"].opt, let url = URL(string: u) { Link(u, destination: url).font(T.mono) }
            Text(report["message"].s).font(T.xs).foregroundStyle(T.muted)
            let rows = report["migrations"]["rows"].a
            if !rows.isEmpty {
                Text("Migrations on the preview").font(.system(size: 12, weight: .medium)).padding(.top, 4)
                ForEach(rows, id: \.id) { r in HStack { Dot(tone: r["status"].s == "applied" ? .ok : .warn); Text(r["name"].s).font(T.mono); Text(r["status"].s).font(T.xs).foregroundStyle(T.muted) } }
            }
            if let f = report["migration_failure"].opt { Text(f).font(T.xs).foregroundStyle(T.badInk) }
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 8).fill(T.okSoft)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.okLine))
    }
}

// MARK: Logs

struct LogsSection: View {
    @ObservedObject var b: BackendModel
    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Picker("Level", selection: $b.logLevel) { Text("All levels").tag(""); Text("Info").tag("info"); Text("Warnings").tag("warn"); Text("Errors").tag("error") }.labelsHidden().frame(width: 120)
                ShellTextField(placeholder: "Function or route", text: $b.logFunction).frame(width: 170)
                ShellTextField(placeholder: "Search", text: $b.logText).frame(width: 200)
                Button("Query") { Task { await b.loadLogs() } }.buttonStyle(.shell)
                Spacer()
                Pill(text: b.isLocal ? "live: dev server" : (b.following ? "live: \(b.env)" : b.env), tone: .ok)
                Text("\(b.logLines.count) lines").font(T.xs).foregroundStyle(T.faint)
            }.padding(10)
            Divider().overlay(T.line)
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(b.logLines.enumerated()), id: \.offset) { i, l in
                            HStack(alignment: .top, spacing: 8) {
                                Text(time(l["at_ms"].v)).font(T.mono).foregroundStyle(T.faint).frame(width: 74, alignment: .leading)
                                Text(l["level"].s.uppercased()).font(.system(size: 10, weight: .semibold, design: .monospaced)).foregroundStyle(color(l["level"].s)).frame(width: 44, alignment: .leading)
                                Text(l["source"].s).font(T.mono).foregroundStyle(T.faint).frame(width: 52, alignment: .leading)
                                if let f = l["function"].opt { Text(f).font(T.mono).foregroundStyle(T.blueInk) }
                                Text(l["message"].s).font(T.mono).foregroundStyle(T.ink).textSelection(.enabled)
                                Spacer(minLength: 0)
                            }.padding(.horizontal, 12).padding(.vertical, 2).id(i)
                        }
                    }
                }
                .onChange(of: b.logLines.count) { n in if n > 0 { proxy.scrollTo(n - 1, anchor: .bottom) } }
            }
        }
        .background(T.canvas)
    }
    func time(_ v: Any?) -> String {
        guard let ms = (v as? NSNumber)?.doubleValue else { return "" }
        let f = DateFormatter(); f.dateFormat = "HH:mm:ss"
        return f.string(from: Date(timeIntervalSince1970: ms / 1000))
    }
    func color(_ l: String) -> Color { l == "error" ? T.badInk : l == "warn" ? T.warnInk : T.muted }
}

// MARK: Settings

struct SettingsSection: View {
    @ObservedObject var b: BackendModel
    @ObservedObject var model: AppModel
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                card("Project link") {
                    let p = b.project
                    row("Project", p["project_id"].s)
                    row("API", p["api_url"].opt ?? "the Robodev service")
                    row("Backend folder", p["backend_dir"].s)
                    row("Database", p["database_kind"].s + (p["databases"][0]["name"].exists ? " · \(p["databases"][0]["name"].s)" : ""))
                    HStack {
                        Button("Unlink") { model.dialog = .confirm(Confirm(title: "Unlink this Robodev project?", message: "Studio forgets the link in this repository (robodev/.robodev). Nothing in Robodev changes.", label: "Unlink", destructive: true) { await b.unlink() }) }.buttonStyle(.shell)
                        if b.signedIn { Button("Sign out of Robodev") { b.tokens.signOut(); b.signedIn = false }.buttonStyle(.shell) } else { Button("Paste a token") { b.showToken = true }.buttonStyle(.shellPrimary) }
                    }
                }
                card("Secrets (\(b.env == "local" ? "production" : b.env))") {
                    Text("Names only. Studio never shows or fetches a secret's value.").font(T.xs).foregroundStyle(T.muted)
                    if b.secrets.a.isEmpty { Text(b.signedIn ? "No secrets." : "Sign in to see secret names.").font(T.xs).foregroundStyle(T.faint) }
                    ForEach(b.secrets.a, id: \.id) { s in HStack { Image(systemName: "key").foregroundStyle(T.faint); Text(s["name"].s).font(T.mono); Spacer(); Text(s["updated_at"].opt ?? s["updatedAt"].opt ?? "").font(T.xs).foregroundStyle(T.faint) } }
                }
                card("Backups") {
                    if let n = b.applyNote { Text(n).font(T.xs).foregroundStyle(T.okInk) }
                    if b.backups["backups"].a.isEmpty { Text(b.signedIn ? "No backups." : "Sign in to see backups.").font(T.xs).foregroundStyle(T.faint) }
                    ForEach(b.backups["backups"].a, id: \.id) { k in
                        HStack(spacing: 10) {
                            Dot(tone: k["status"].s == "succeeded" ? .ok : .warn)
                            VStack(alignment: .leading) { Text(k["id"].s).font(T.mono); Text("\(k["trigger"].s) · \(k["started_at"].opt ?? k["startedAt"].s) · \(k["size_bytes"].i + k["sizeBytes"].i) bytes").font(T.xs).foregroundStyle(T.faint) }
                            Spacer()
                            if b.envClass == "production" { Pill(text: "restore is off on production", tone: .info, icon: "lock.fill") }
                            else { Button("Restore…") { b.askRestore(k) }.buttonStyle(.shellSmall) }
                        }
                    }
                    Text("A restore always goes into a new project; the existing one is not changed. Restore is off while production is selected. Pick an environment other than Local or production to restore from here.").font(T.xs).foregroundStyle(T.muted)
                }
            }.padding(18).frame(maxWidth: 860, alignment: .leading)
        }
        .task(id: b.env) { await b.loadSettings() }
    }
    func card<C: View>(_ title: String, @ViewBuilder _ c: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 8) { Text(title).font(.system(size: 13, weight: .semibold)); c() }
            .padding(14).frame(maxWidth: .infinity, alignment: .leading).background(RoundedRectangle(cornerRadius: 8).fill(T.panel)).overlay(RoundedRectangle(cornerRadius: 8).stroke(T.line))
    }
    func row(_ k: String, _ v: String) -> some View { HStack(alignment: .top) { Text(k).font(T.xs).foregroundStyle(T.muted).frame(width: 110, alignment: .leading); Text(v).font(T.mono).textSelection(.enabled) } }
}
