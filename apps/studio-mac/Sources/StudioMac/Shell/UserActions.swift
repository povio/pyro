import Foundation

/// The shell's buttons go through the action bus as the user, so they appear in the shared action log next to what
/// agents do. The bus answers in JSON; these helpers turn the answers back into the typed results the dialogs use,
/// and the bus's failures back into the `WorkspaceError`s the dialogs react to.
extension AppModel {
    func act(_ name: String, _ params: [String: Any], count: UInt32 = 0) async throws -> [String: Any] {
        do {
            let text = try await assistant.perform(name, params, actor: .user)
            return (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any] ?? [:]
        } catch let e as ActionError {
            if case .Failed(let code, let message) = e {
                switch code {
                case "ConfirmationNeeded": throw WorkspaceError.ConfirmationNeeded(message: message, unsaved: count, unpushed: 0)
                case "UnsavedChanges": throw WorkspaceError.UnsavedChanges(message: message, count: count)
                case "Conflicts": throw WorkspaceError.Conflicts(message: message, files: [])
                case "PullFirst": throw WorkspaceError.PullFirst(message: message, incoming: count)
                case "Invalid": throw WorkspaceError.Invalid(message: message)
                default: throw WorkspaceError.Git(message: message)
                }
            }
            throw WorkspaceError.Invalid(message: actionWords(e))
        }
    }

    static func pr(_ o: [String: Any]) -> PullRequest {
        let state: PullRequestState = (o["state"] as? String) == "Merged" ? .merged : (o["state"] as? String) == "Closed" ? .closed : .open
        let checks: ChecksState = { switch o["checks"] as? String { case "Pending": return .pending; case "Pass": return .pass; case "Fail": return .fail; default: return .none } }()
        let review: ReviewState = { switch o["review"] as? String { case "Requested": return .requested; case "Approved": return .approved; case "ChangesRequested": return .changesRequested; default: return .none } }()
        return PullRequest(number: (o["number"] as? NSNumber)?.uint32Value ?? 0, url: o["url"] as? String ?? "", title: o["title"] as? String ?? "", state: state, draft: o["draft"] as? Bool ?? false, checks: checks, review: review)
    }

    static func update(_ o: [String: Any]) -> UpdateResult {
        let outcome: UpdateOutcome = { switch o["outcome"] as? String { case "Updated": return .updated; case "Conflicts": return .conflicts; default: return .upToDate } }()
        let conflicts: [Conflict] = (o["conflicts"] as? [[String: Any]] ?? []).map { c in
            let kind: ConflictKind = { switch c["kind"] as? String { case "BothChanged": return .bothChanged; case "BothAdded": return .bothAdded; case "DeletedByYou": return .deletedByYou; case "DeletedByThem": return .deletedByThem; default: return .other } }()
            return Conflict(path: c["path"] as? String ?? "", kind: kind, description: c["description"] as? String ?? "", places: (c["places"] as? NSNumber)?.uint32Value ?? 0)
        }
        return UpdateResult(outcome: outcome, commits: (o["commits"] as? NSNumber)?.uint32Value ?? 0, conflicts: conflicts, pushed: o["pushed"] as? Bool ?? false)
    }
}
