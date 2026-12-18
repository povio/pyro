//! The decider: a command and the thread as it is now in, the events that follow out (or a
//! refusal in plain words). Pure; nothing here touches a disk or a process.

use super::model::*;
use super::project::has_item;
use super::session::ProviderEvent;

fn refuse<T>(message: &str) -> Result<T, Refusal> {
    Err(Refusal::new(message))
}

/// Events that start a run for a message.
fn start_run(p: &ThreadProjection, message_id: &str, text: &str) -> Vec<Event> {
    let run = p.next_run_id();
    vec![Event::RunStarted { run: run.clone(), message_id: message_id.to_string() }, Event::UserMessage { message_id: message_id.to_string(), text: text.to_string(), run, steer: false }]
}

fn message_is_new(p: &ThreadProjection, id: &str) -> bool {
    !id.is_empty() && !p.queue.iter().any(|q| q.message_id == id) && !p.items.iter().any(|i| i.id == id)
}

pub fn decide(p: &ThreadProjection, command: Command) -> Result<Vec<Event>, Refusal> {
    if let Command::CreateThread { workspace, cwd, provider, title, model, effort, mode } = command {
        if p.exists {
            return refuse("This thread already exists.");
        }
        if workspace.trim().is_empty() || cwd.trim().is_empty() {
            return refuse("A thread needs a workspace and a folder to work in.");
        }
        if provider.trim().is_empty() {
            return refuse("Pick which agent this thread talks to.");
        }
        return Ok(vec![Event::ThreadCreated { workspace, cwd, provider, title: title.filter(|t| !t.trim().is_empty()), model, effort, mode }]);
    }
    if !p.exists || p.deleted {
        return refuse("This thread does not exist.");
    }
    let active = p.active_run().map(|r| r.id.clone());
    let archived_msg = "This thread is archived. Restore it before sending anything.";
    match command {
        Command::CreateThread { .. } => unreachable!("handled above"),
        Command::SendMessage { message_id, text } => {
            if p.archived {
                return refuse(archived_msg);
            }
            if text.trim().is_empty() {
                return refuse("The message is empty.");
            }
            if !message_is_new(p, &message_id) {
                return refuse("A message with this id is already in the thread.");
            }
            match (&active, p.queue.first()) {
                (Some(_), _) => Ok(vec![Event::MessageQueued { message_id, text }]),
                (None, None) => Ok(start_run(p, &message_id, &text)),
                // Earlier queued messages go first.
                (None, Some(head)) => {
                    let mut events = vec![Event::MessageQueued { message_id, text }];
                    events.extend(start_run(p, &head.message_id, &head.text));
                    Ok(events)
                }
            }
        }
        Command::Steer { message_id, text } => {
            if p.archived {
                return refuse(archived_msg);
            }
            if text.trim().is_empty() {
                return refuse("The message is empty.");
            }
            if !message_is_new(p, &message_id) {
                return refuse("A message with this id is already in the thread.");
            }
            match active {
                Some(run) => Ok(vec![Event::UserMessage { message_id, text, run, steer: true }]),
                None => decide(p, Command::SendMessage { message_id, text }),
            }
        }
        Command::QueueMessage { message_id, text } => {
            if p.archived {
                return refuse(archived_msg);
            }
            if text.trim().is_empty() {
                return refuse("The message is empty.");
            }
            if !message_is_new(p, &message_id) {
                return refuse("A message with this id is already in the thread.");
            }
            Ok(vec![Event::MessageQueued { message_id, text }])
        }
        Command::UnqueueMessage { message_id } => {
            if !p.queue.iter().any(|q| q.message_id == message_id) {
                return refuse("That message is not in the queue (it may have started already).");
            }
            Ok(vec![Event::MessageUnqueued { message_id }])
        }
        Command::ReorderQueue { order } => {
            let mut have: Vec<&str> = p.queue.iter().map(|q| q.message_id.as_str()).collect();
            let mut want: Vec<&str> = order.iter().map(String::as_str).collect();
            have.sort_unstable();
            want.sort_unstable();
            if have != want {
                return refuse("The new order must list exactly the queued messages.");
            }
            Ok(vec![Event::QueueReordered { order }])
        }
        Command::RunNext => {
            if p.archived {
                return refuse(archived_msg);
            }
            if active.is_some() {
                return refuse("A run is already in progress.");
            }
            match p.queue.first() {
                Some(head) => Ok(start_run(p, &head.message_id, &head.text)),
                None => refuse("The queue is empty."),
            }
        }
        Command::InterruptRun => {
            let Some(run) = active else { return refuse("Nothing is running.") };
            let mut events: Vec<Event> = p.pending.iter().map(|r| Event::RuntimeRequestResolved { request_id: r.request_id.clone(), response: RequestResponse::Decision { decision: Decision::Cancel }, auto: true }).collect();
            events.push(Event::RunInterrupted { run, reason: InterruptReason::User });
            Ok(events)
        }
        Command::RespondToRequest { request_id, response } => {
            let Some(pending) = p.pending.iter().find(|r| r.request_id == request_id) else { return refuse("That request is not waiting for an answer any more.") };
            let questions = match &pending.request {
                RuntimeRequestKind::UserQuestion { questions } => Some(questions.clone()),
                _ => None,
            };
            match (&response, questions) {
                (RequestResponse::Answers { answers }, Some(questions)) => {
                    if answers.keys().any(|k| !questions.iter().any(|q| &q.id == k)) {
                        return refuse("These answers do not match the questions asked.");
                    }
                    if questions.iter().any(|q| answers.get(&q.id).is_none_or(|a| a.iter().all(|x| x.trim().is_empty()))) {
                        return refuse(if questions.len() > 1 { "Answer every question." } else { "Give at least one answer." });
                    }
                }
                (RequestResponse::Decision { .. }, None) => {}
                (RequestResponse::Decision { .. }, Some(_)) => return refuse("This is a question: answer it rather than accepting or declining."),
                (RequestResponse::Answers { .. }, None) => return refuse("This asks for permission: accept or decline it."),
            }
            Ok(vec![Event::RuntimeRequestResolved { request_id, response, auto: false }])
        }
        Command::SetModel { model } => Ok(if model == p.model { vec![] } else { vec![Event::ModelSet { model }] }),
        Command::SetEffort { effort } => Ok(if effort == p.effort { vec![] } else { vec![Event::EffortSet { effort }] }),
        Command::SetRuntimeMode { mode } => Ok(if mode == p.mode { vec![] } else { vec![Event::RuntimeModeSet { mode }] }),
        Command::Rename { title } => {
            if title.trim().is_empty() {
                return refuse("A title cannot be empty.");
            }
            Ok(vec![Event::Renamed { title: title.trim().to_string() }])
        }
        Command::Archive { archived } => {
            if archived && active.is_some() {
                return refuse("Stop the run before archiving this thread.");
            }
            Ok(if archived == p.archived { vec![] } else { vec![Event::Archived { archived }] })
        }
        Command::Delete => {
            if active.is_some() {
                return refuse("Stop the run before deleting this thread.");
            }
            Ok(vec![Event::ThreadDeleted])
        }
        Command::RollBack { checkpoint } => {
            if active.is_some() {
                return refuse("Stop the run before going back to an earlier point.");
            }
            let Some(c) = p.checkpoints.iter().find(|c| c.number == checkpoint) else { return refuse("There is no saved point with that number.") };
            Ok(vec![Event::RolledBack { checkpoint, run: c.run.clone() }])
        }
    }
}

/// Whether the thread's mode accepts this kind of request without asking.
pub fn auto_decision(p: &ThreadProjection, request: &RuntimeRequestKind) -> Option<RequestResponse> {
    let accept = RequestResponse::Decision { decision: Decision::Accept };
    if matches!(request, RuntimeRequestKind::UserQuestion { .. }) {
        return None;
    }
    let by_mode = match (p.mode, request) {
        (RuntimeMode::ApprovalRequired, _) => false,
        (RuntimeMode::AutoAcceptEdits, RuntimeRequestKind::FileChangeApproval { .. }) => true,
        (RuntimeMode::AutoAcceptEdits, _) => false,
        (RuntimeMode::Auto, RuntimeRequestKind::FileChangeApproval { .. } | RuntimeRequestKind::CommandApproval { .. }) => true,
        (RuntimeMode::Auto, _) => false,
        (RuntimeMode::FullAccess, _) => true,
    };
    (by_mode || p.grants.iter().any(|g| g == request.grant_key())).then_some(accept)
}

/// What a provider event means for the thread.
pub struct Handled {
    pub events: Vec<Event>,
    /// A request the thread's mode answered itself: tell the session.
    pub auto_response: Option<(RequestId, RequestResponse)>,
    /// Whether the active run ended, and how.
    pub ended: Option<RunEnd>,
    /// The session is gone: drop it, the next message starts a new one.
    pub drop_session: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunEnd {
    Completed,
    Failed,
    Interrupted,
}

/// `started`: the provider had reported its session (so a failure is not "could not start").
pub fn handle_provider(p: &ThreadProjection, ev: ProviderEvent, started: bool) -> Handled {
    let mut h = Handled { events: Vec::new(), auto_response: None, ended: None, drop_session: false };
    let active = p.active_run().map(|r| r.id.clone());
    let is_active = |run: &str| active.as_deref() == Some(run);
    match ev {
        ProviderEvent::SessionStarted { session_id } => {
            if p.provider_session_id.as_deref() != Some(&session_id) {
                h.events.push(Event::ProviderSessionStarted { session_id });
            }
        }
        ProviderEvent::ItemStarted { run, item, parent, kind } if is_active(&run) && !has_item(p, &item) => h.events.push(Event::ItemStarted { run, item, parent, kind }),
        ProviderEvent::ItemDelta { run, item, text } if is_active(&run) && has_item(p, &item) => h.events.push(Event::ItemDelta { item, text }),
        ProviderEvent::ItemCompleted { run, item, status, output } if is_active(&run) && has_item(p, &item) => h.events.push(Event::ItemCompleted { item, status, output }),
        ProviderEvent::RequestOpened { run, request_id, request } if is_active(&run) && !p.pending.iter().any(|r| r.request_id == request_id) => {
            h.events.push(Event::RuntimeRequestOpened { run, request_id: request_id.clone(), request: request.clone() });
            if let Some(response) = auto_decision(p, &request) {
                h.events.push(Event::RuntimeRequestResolved { request_id: request_id.clone(), response: response.clone(), auto: true });
                h.auto_response = Some((request_id, response));
            }
        }
        ProviderEvent::RunCompleted { run, usage } if is_active(&run) => {
            h.events.extend(cancel_pending(p));
            h.events.push(Event::RunCompleted { run, usage });
            h.ended = Some(RunEnd::Completed);
        }
        ProviderEvent::RunFailed { run, message } if is_active(&run) => {
            h.events.extend(cancel_pending(p));
            h.events.push(Event::RunFailed { run, message });
            h.ended = Some(RunEnd::Failed);
        }
        ProviderEvent::RunInterrupted { run } if is_active(&run) => {
            h.events.extend(cancel_pending(p));
            h.events.push(Event::RunInterrupted { run, reason: InterruptReason::Agent });
            h.ended = Some(RunEnd::Interrupted);
        }
        ProviderEvent::SessionInfo { title, .. } => {
            let title: String = title.as_deref().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default().chars().take(80).collect();
            if !title.is_empty() && !p.title_user && p.title != title {
                h.events.push(Event::ProviderTitle { title });
            }
        }
        ProviderEvent::Notice { run, text } => {
            let run = run.or(active).or_else(|| p.runs.last().map(|r| r.id.clone())).unwrap_or_default();
            h.events.push(Event::ItemStarted { run, item: format!("notice-{}", p.last_seq + 1), parent: None, kind: ItemKind::Notice { text } });
        }
        ProviderEvent::SessionFailed { message, resume_rejected } => {
            let provider = provider_name(&p.provider);
            // A message that already names the agent ("Codex did not answer...") stands as it is.
            let message = if started || message.starts_with(&provider) { message } else { format!("{provider} could not start: {message}") };
            if let Some(run) = active {
                h.events.extend(cancel_pending(p));
                h.events.push(Event::RunFailed { run, message: message.clone() });
                h.ended = Some(RunEnd::Failed);
            }
            h.events.push(Event::SessionFailed { message, resume_rejected });
            h.drop_session = true;
        }
        // Late events of a run that is over, repeated items, unknown ids: dropped.
        _ => {}
    }
    h
}

/// The name of a provider in a sentence.
pub fn provider_name(id: &str) -> String {
    match id {
        "claude_code" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "antigravity" => "Antigravity".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

fn cancel_pending(p: &ThreadProjection) -> Vec<Event> {
    p.pending.iter().map(|r| Event::RuntimeRequestResolved { request_id: r.request_id.clone(), response: RequestResponse::Decision { decision: Decision::Cancel }, auto: true }).collect()
}

/// The events that end a run the process lost (the app was closed in the middle of it).
pub fn interrupted_by_restart(p: &ThreadProjection) -> Vec<Event> {
    let Some(run) = p.active_run().map(|r| r.id.clone()) else { return vec![] };
    let mut events = cancel_pending(p);
    events.push(Event::ItemStarted { run: run.clone(), item: format!("restart-{run}"), parent: None, kind: ItemKind::Error { message: "interrupted by restart".into() } });
    events.push(Event::RunInterrupted { run, reason: InterruptReason::Restart });
    events
}

#[cfg(test)]
mod tests {
    use super::super::project::apply;
    use super::*;

    fn thread() -> ThreadProjection {
        let mut p = ThreadProjection::new("t");
        for e in decide(&p, Command::CreateThread { workspace: "w".into(), cwd: "/tmp".into(), provider: "fake".into(), title: None, model: None, effort: None, mode: RuntimeMode::ApprovalRequired }).unwrap() {
            apply(&mut p, &e);
        }
        p
    }

    fn run(p: &mut ThreadProjection, c: Command) -> Result<Vec<Event>, Refusal> {
        let events = decide(p, c)?;
        for e in &events {
            apply(p, e);
        }
        Ok(events)
    }

    fn send(id: &str) -> Command {
        Command::SendMessage { message_id: id.into(), text: format!("text {id}") }
    }

    #[test]
    fn idle_sends_start_a_run_and_busy_sends_queue() {
        let mut p = thread();
        let events = run(&mut p, send("a")).unwrap();
        assert!(matches!(events[0], Event::RunStarted { .. }));
        assert_eq!(p.status, ThreadStatus::Running);
        let events = run(&mut p, send("b")).unwrap();
        assert!(matches!(events[0], Event::MessageQueued { .. }));
        assert_eq!(p.queue.len(), 1);
    }

    #[test]
    fn archived_threads_refuse_messages_in_plain_words() {
        let mut p = thread();
        run(&mut p, Command::Archive { archived: true }).unwrap();
        let err = run(&mut p, send("a")).unwrap_err();
        assert!(err.message.contains("archived"), "{err}");
    }

    #[test]
    fn send_after_interrupt_keeps_queue_order() {
        let mut p = thread();
        run(&mut p, send("a")).unwrap();
        run(&mut p, send("b")).unwrap();
        run(&mut p, Command::InterruptRun).unwrap();
        assert_eq!(p.status, ThreadStatus::Idle);
        assert_eq!(p.queue.len(), 1);
        // A new send goes behind the queue; the queue head starts.
        run(&mut p, send("c")).unwrap();
        assert_eq!(p.runs.last().unwrap().message_id, "b");
        assert_eq!(p.queue.iter().map(|q| q.message_id.as_str()).collect::<Vec<_>>(), vec!["c"]);
    }

    #[test]
    fn answers_must_match_the_request_kind() {
        let mut p = thread();
        run(&mut p, send("a")).unwrap();
        apply(&mut p, &Event::RuntimeRequestOpened { run: "run-1".into(), request_id: "r".into(), request: RuntimeRequestKind::question("?", &[]) });
        assert_eq!(p.status, ThreadStatus::WaitingForUser);
        assert!(run(&mut p, Command::RespondToRequest { request_id: "r".into(), response: RequestResponse::Decision { decision: Decision::Accept } }).is_err());
        assert!(run(&mut p, Command::RespondToRequest { request_id: "r".into(), response: RequestResponse::answer("yes") }).is_ok());
        assert_eq!(p.status, ThreadStatus::Running);
    }

    #[test]
    fn modes_decide_what_is_auto_accepted() {
        let file = RuntimeRequestKind::FileChangeApproval { path: "a".into(), summary: "s".into() };
        let cmd = RuntimeRequestKind::CommandApproval { command: "ls".into() };
        let perm = RuntimeRequestKind::Permission { what: "net".into() };
        let q = RuntimeRequestKind::question("?", &[]);
        let mut p = thread();
        let table = [
            (RuntimeMode::ApprovalRequired, [false, false, false, false]),
            (RuntimeMode::AutoAcceptEdits, [true, false, false, false]),
            (RuntimeMode::Auto, [true, true, false, false]),
            (RuntimeMode::FullAccess, [true, true, true, false]),
        ];
        for (mode, want) in table {
            p.mode = mode;
            let got: Vec<bool> = [&file, &cmd, &perm, &q].iter().map(|r| auto_decision(&p, r).is_some()).collect();
            assert_eq!(got, want, "{mode:?}");
        }
    }
}
