import Foundation

/// The hooks the cores asked for, behind the workspace buttons: the card moves of Boards, Build's events, and the
/// Robodev project hooks of Backend. A failure here never blocks the workspace action: it becomes a toast at most.
extension AppModel {
    /// Runs a hook off the button's path; the tests wait for them with `settleHooks`.
    func hook(_ work: @escaping @MainActor () async -> Void) {
        hookTasks.removeAll { $0.isCancelled }
        hookTasks.append(Task { @MainActor in await work() })
    }

    func settleHooks() async {
        while let t = hookTasks.popLast() { await t.value }
    }

    /// The project is linked to a board (its shared `.pyro-studio/project.json` says so), or the board model is running.
    func boardLinked(_ pid: String) -> Bool {
        if boardsStarted, boards.isLinked { return true }
        guard let path = projects.first(where: { $0.id == pid })?.path,
              let d = FileManager.default.contents(atPath: path + "/.pyro-studio/project.json"),
              let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return false }
        return o["boards"] != nil
    }

    func startBoards() -> BoardsModel {
        boardsStarted = true
        boards.attachIfNeeded()
        return boards
    }

    func sayUndo(_ text: String, undo: @escaping () -> Void) {
        toast = text
        toastAction = ("Undo", undo)
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 9_000_000_000)
            if self?.toast == text { self?.toast = nil; self?.toastAction = nil }
        }
    }

    // MARK: Card moves

    /// After a button succeeded: the card moves (when the project is linked and moves are on). The first time per board
    /// the answer is "Studio will move cards on <board> when you use these buttons"; `confirm: true` goes only on yes.
    /// Returns the move record when a card moved.
    @discardableResult
    func moveCard(_ trigger: String, _ w: Workspace, confirm: Bool = false) async -> UInt64? {
        guard w.ticket != nil, boardLinked(w.project) else { return nil }
        let b = startBoards()
        guard b.signedIn else { return nil }
        do {
            let text = try await assistant.perform("boards.move_card", ["project": w.project, "workspace": w.id, "trigger": trigger, "confirm": confirm])
            let r = J(text: text)
            if r["moved"].b {
                b.toastMove(r)
                await b.reload()
                return UInt64(r["record"].i)
            }
            if r["queued"].b { say("Boards cannot be reached; the card move is queued.") }
            return nil
        } catch {
            if boardsCode(error) == "ConsentNeeded" {
                dialog = .confirm(Confirm(title: "Move cards on this board?", message: actionWords(error), label: "Yes, move cards") { [weak self] in await self?.moveCard(trigger, w, confirm: true) })
            } else {
                say("The card was not moved: \(actionWords(error))")
            }
            return nil
        }
    }

    // MARK: Build events

    func studioEvent(_ w: Workspace, _ kind: String, _ text: String) async {
        guard let ticket = w.ticket, boardLinked(w.project) else { return }
        let b = startBoards().build, pid = w.project
        _ = try? await offMain { try b.recordEvent(project: pid, card: ticket, kind: kind, text: text) }
        if boards.selected == ticket { await boards.loadItem(ticket) }
    }

    /// Check results change: one event per change.
    func noteChecks(_ list: [Workspace]) {
        for w in list {
            guard let t = w.ticket, let pr = w.pullRequest else { continue }
            let state = "\(pr.checks)"
            let k = "\(w.project)/\(w.id)"
            defer { lastChecks[k] = state }
            guard let before = lastChecks[k], before != state, pr.checks != .none else { continue }
            let word = pr.checks == .pass ? "passed" : pr.checks == .fail ? "failed" : "are running"
            _ = t
            hook { await self.studioEvent(w, "checks", "Checks \(word) on pull request #\(pr.number)") }
        }
    }

    // MARK: Robodev projects

    func isRobodev(_ pid: String) -> Bool {
        if let c = robodevRoots[pid] { return c }
        guard let path = projects.first(where: { $0.id == pid })?.path else { return false }
        let yes = FileManager.default.fileExists(atPath: path + "/robodev/.robodev")
        robodevRoots[pid] = yes
        return yes
    }

    /// Start, open and resume: the workspace's local database, its `DATABASE_URL` in the dev server's environment, then
    /// the dev server (which the button left stopped so the variable is there when it starts).
    func robodevPrepare(_ w: Workspace, startDevServer: Bool) async {
        guard let path = projects.first(where: { $0.id == w.project })?.path, let dir = w.path else { return }
        let backend = startBoards().backend, core = core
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
        } catch {
            say("No local database: \(boardsWords(error))")
            if startDevServer { _ = try? await doDev(w, .start) }
        }
    }

    func robodevDiscard(_ w: Workspace) async {
        let backend = startBoards().backend, pid = w.project, wid = w.id
        _ = try? await offMain { try backend.discardWorkspace(projectKey: pid, workspace: wid) }
    }

    func robodevLogs(_ pid: String, _ wid: String, _ lines: [String]) {
        guard boardsStarted, isRobodev(pid) else { return }
        let backend = boards.backend
        DispatchQueue.global().async { backend.pushLocalLogs(projectKey: pid, workspace: wid, lines: lines) }
    }

    /// After Share, when a pull request exists: the preview environment and its migration.
    func robodevShare(_ w: Workspace, _ pr: PullRequest) async {
        guard isRobodev(w.project), let root = projects.first(where: { $0.id == w.project })?.path, pr.number > 0 else { return }
        let backend = startBoards().backend, wid = w.id, branch = w.branch, n = UInt64(pr.number)
        do {
            let r = J(text: try await offMain { try backend.sharePreview(root: root, workspace: wid, pullRequest: n, branch: branch, createFrom: nil, waitSeconds: 120) })
            say(r["url"].exists ? "Preview ready: \(r["url"].s)" : "Preview requested")
        } catch { say("No Robodev preview: \(boardsWords(error))") }
    }
}
