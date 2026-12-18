import Foundation

/// The Robodev project hooks behind the workspace buttons (moved here from the Boards hooks): the workspace's database, its
/// `DATABASE_URL` in the dev server's environment, the logs, Share's preview.
extension AppModel {
    func isRobodev(_ pid: String) -> Bool {
        if let c = robodevRoots[pid] { return c }
        guard let path = projects.first(where: { $0.id == pid })?.path else { return false }
        let yes = FileManager.default.fileExists(atPath: path + "/robodev/.robodev") || FileManager.default.fileExists(atPath: path + "/.robodev")
        robodevRoots[pid] = yes
        return yes
    }

    /// Start, open and resume: the workspace's local database, then the dev server with `DATABASE_URL` in its environment.
    func robodevPrepare(_ w: Workspace, startDevServer: Bool) async {
        guard let path = projects.first(where: { $0.id == w.project })?.path, let dir = w.path else { return }
        let backend = backendModel.core, core = core
        let base = list.first(where: { $0.kind == .base })
        let pid = w.project, wid = w.id, baseId = base?.id ?? "main", baseDir = base?.path ?? path
        do {
            let vars = try await offMain {
                _ = try backend.prepareWorkspace(root: path, projectKey: pid, workspace: wid, baseWorkspace: baseId, workspaceDir: dir, baseDir: baseDir)
                let v = try backend.devServerEnv(projectKey: pid, workspace: wid)
                core.setDevEnv(project: pid, workspace: wid, names: v.map(\.name), values: v.map(\.value))
                return v.map(\.name)
            }
            if startDevServer { _ = try await doDev(w, .start) }
            say("Local database ready (\(vars.joined(separator: ", ")))")
            if backendModel.ctx?.wid == wid { await backendModel.refreshAll() }
        } catch {
            say("No local database: \(boardsWords(error))")
            if startDevServer { _ = try? await doDev(w, .start) }
        }
    }

    func robodevDiscard(_ w: Workspace) async {
        let backend = backendModel.core, pid = w.project, wid = w.id
        _ = try? await offMain { try backend.discardWorkspace(projectKey: pid, workspace: wid) }
    }

    func robodevLogs(_ pid: String, _ wid: String, _ lines: [String]) {
        guard isRobodev(pid) else { return }
        let backend = backendModel.core
        DispatchQueue.global().async { backend.pushLocalLogs(projectKey: pid, workspace: wid, lines: lines) }
        backendModel.localLogsPushed(wid)
    }

    /// After Share, when a pull request exists: the preview environment and its migration result.
    func robodevShare(_ w: Workspace, _ pr: PullRequest, wait: UInt32 = 120) async {
        guard isRobodev(w.project), let root = projects.first(where: { $0.id == w.project })?.path, pr.number > 0 else { return }
        let backend = backendModel.core, wid = w.id, branch = w.branch, n = UInt64(pr.number)
        do {
            let r = J(text: try await offMain { try backend.sharePreview(root: root, workspace: wid, pullRequest: n, branch: branch, createFrom: nil, waitSeconds: wait) })
            backendModel.previews[wid] = r
            syncPreview()
            backendModel.shareProgress = nil
            say(r["url"].exists ? "Preview ready: \(r["url"].s)" : r["message"].s)
        } catch { say("No Robodev preview: \(boardsWords(error))") }
    }
}
