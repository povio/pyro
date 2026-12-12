//! The projector: facts in, thread out. Pure; replaying a log gives the same projection as
//! applying events live.

use super::model::*;

fn find_mut<'a>(items: &'a mut [Item], id: &str) -> Option<&'a mut Item> {
    for item in items {
        if item.id == id {
            return Some(item);
        }
        if let ItemBody::Subagent { items, .. } = &mut item.body {
            if let Some(found) = find_mut(items, id) {
                return Some(found);
            }
        }
    }
    None
}

fn collect_ids(items: &[Item], out: &mut Vec<String>) {
    for item in items {
        out.push(item.id.clone());
        if let ItemBody::Subagent { items, .. } = &item.body {
            collect_ids(items, out);
        }
    }
}

/// Whether an item with this id exists (at any depth).
pub fn has_item(p: &ThreadProjection, id: &str) -> bool {
    let mut ids = Vec::new();
    collect_ids(&p.items, &mut ids);
    ids.iter().any(|i| i == id)
}

/// Applies a stored event: its position and time, then its content.
pub fn apply_stored(p: &mut ThreadProjection, s: &Stored) {
    p.last_seq = s.seq;
    p.updated_at = s.at;
    apply(p, &s.event);
}

pub fn apply(p: &mut ThreadProjection, event: &Event) {
    match event {
        Event::ThreadCreated { workspace, cwd, provider, title, model, effort, mode } => {
            p.exists = true;
            p.workspace = workspace.clone();
            p.cwd = cwd.clone();
            p.provider = provider.clone();
            p.model = model.clone();
            p.effort = effort.clone();
            p.mode = *mode;
            match title {
                Some(t) => {
                    p.title = t.clone();
                    p.title_locked = true;
                    p.title_user = true;
                }
                None => p.title = "New thread".into(),
            }
        }
        Event::UserMessage { message_id, text, run, steer } => {
            p.queue.retain(|q| &q.message_id != message_id);
            p.items.push(Item { id: message_id.clone(), run: run.clone(), body: ItemBody::UserMessage { text: text.clone(), steer: *steer } });
            if !p.title_locked {
                let line = text.lines().next().unwrap_or("").trim();
                p.title = line.chars().take(60).collect();
                p.title_locked = true;
            }
        }
        Event::MessageQueued { message_id, text } => p.queue.push(QueuedMessage { message_id: message_id.clone(), text: text.clone() }),
        Event::MessageUnqueued { message_id } => p.queue.retain(|q| &q.message_id != message_id),
        Event::QueueReordered { order } => {
            let mut old = std::mem::take(&mut p.queue);
            for id in order {
                if let Some(i) = old.iter().position(|q| &q.message_id == id) {
                    p.queue.push(old.remove(i));
                }
            }
            p.queue.extend(old);
        }
        Event::RunStarted { run, message_id } => {
            p.session_failed = false;
            p.runs.push(Run { id: run.clone(), message_id: message_id.clone(), status: RunStatus::Running, error: None, usage: None, checkpoint: None });
        }
        Event::CheckpointRecorded { run, number, git_ref } => {
            p.checkpoints.push(CheckpointInfo { number: *number, run: run.clone(), git_ref: git_ref.clone() });
            if let Some(r) = p.runs.iter_mut().find(|r| &r.id == run) {
                r.checkpoint = Some(*number);
            }
        }
        Event::ProviderSessionStarted { session_id } => p.provider_session_id = Some(session_id.clone()),
        Event::ItemStarted { run, item, parent, kind } => {
            let body = match kind {
                ItemKind::AssistantText => ItemBody::AssistantText { text: String::new(), done: false },
                ItemKind::Reasoning => ItemBody::Reasoning { text: String::new(), done: false },
                ItemKind::ToolCall { name, input } => ItemBody::ToolCall { name: name.clone(), input: input.clone(), status: ItemStatus::Running, output: String::new() },
                ItemKind::FileChange { path, summary } => ItemBody::FileChange { path: path.clone(), summary: summary.clone() },
                ItemKind::Subagent { name } => ItemBody::Subagent { name: name.clone(), status: ItemStatus::Running, items: Vec::new() },
                ItemKind::Error { message } => ItemBody::Error { message: message.clone() },
                ItemKind::Plan { text } => ItemBody::Plan { text: text.clone(), done: false },
                ItemKind::Notice { text } => ItemBody::Notice { text: text.clone() },
            };
            let new = Item { id: item.clone(), run: run.clone(), body };
            match parent.as_ref().and_then(|pid| find_mut(&mut p.items, pid)) {
                Some(Item { body: ItemBody::Subagent { items, .. }, .. }) => items.push(new),
                _ => p.items.push(new),
            }
        }
        Event::ItemDelta { item, text } => {
            if let Some(it) = find_mut(&mut p.items, item) {
                match &mut it.body {
                    ItemBody::AssistantText { text: t, .. } | ItemBody::Reasoning { text: t, .. } | ItemBody::Plan { text: t, .. } => t.push_str(text),
                    ItemBody::ToolCall { output, .. } => output.push_str(text),
                    _ => {}
                }
            }
        }
        Event::ItemCompleted { item, status, output } => {
            if let Some(it) = find_mut(&mut p.items, item) {
                match &mut it.body {
                    ItemBody::AssistantText { done, .. } | ItemBody::Reasoning { done, .. } | ItemBody::Plan { done, .. } => *done = true,
                    ItemBody::ToolCall { status: s, output: o, .. } => {
                        *s = *status;
                        if let Some(out) = output {
                            *o = out.clone();
                        }
                    }
                    ItemBody::Subagent { status: s, .. } => *s = *status,
                    _ => {}
                }
            }
        }
        Event::RuntimeRequestOpened { run, request_id, request } => {
            p.pending.push(PendingRequest { request_id: request_id.clone(), run: run.clone(), request: request.clone() });
            p.items.push(Item { id: format!("request-{request_id}"), run: run.clone(), body: ItemBody::Request { request_id: request_id.clone(), request: request.clone(), response: None, auto: false } });
        }
        Event::RuntimeRequestResolved { request_id, response, auto } => {
            if let Some(i) = p.pending.iter().position(|r| &r.request_id == request_id) {
                let pending = p.pending.remove(i);
                if !auto && matches!(response, RequestResponse::Decision { decision: Decision::AcceptForSession }) {
                    let key = pending.request.grant_key().to_string();
                    if !p.grants.contains(&key) {
                        p.grants.push(key);
                    }
                }
            }
            if let Some(Item { body: ItemBody::Request { response: r, auto: a, .. }, .. }) = find_mut(&mut p.items, &format!("request-{request_id}")) {
                *r = Some(response.clone());
                *a = *auto;
            }
        }
        Event::RunCompleted { run, usage } => end_run(p, run, RunStatus::Completed, None, Some(*usage)),
        Event::RunFailed { run, message } => {
            end_run(p, run, RunStatus::Failed, Some(message.clone()), None);
            p.items.push(Item { id: format!("error-{run}"), run: run.clone(), body: ItemBody::Error { message: message.clone() } });
        }
        Event::SessionFailed { message, resume_rejected } => {
            p.session_failed = true;
            let already = p.runs.last().is_some_and(|r| r.status == RunStatus::Failed && r.error.as_deref() == Some(message.as_str()));
            if !already {
                p.items.push(Item { id: format!("session-error-{}", p.last_seq), run: p.runs.last().map(|r| r.id.clone()).unwrap_or_default(), body: ItemBody::Error { message: message.clone() } });
            }
            if *resume_rejected {
                p.provider_session_id = None;
                p.items.push(Item { id: format!("session-notice-{}", p.last_seq), run: p.runs.last().map(|r| r.id.clone()).unwrap_or_default(), body: ItemBody::Notice { text: "The earlier conversation could not be continued. The next message starts a new one.".into() } });
            }
        }
        Event::RunInterrupted { run, .. } => end_run(p, run, RunStatus::Interrupted, None, None),
        Event::ModelSet { model } => p.model = model.clone(),
        Event::EffortSet { effort } => p.effort = effort.clone(),
        Event::RuntimeModeSet { mode } => p.mode = *mode,
        Event::Renamed { title } => {
            p.title = title.clone();
            p.title_locked = true;
            p.title_user = true;
        }
        Event::ProviderTitle { title } => {
            if !p.title_user {
                p.title = title.clone();
                p.title_locked = true;
            }
        }
        Event::Archived { archived } => p.archived = *archived,
        Event::RolledBack { checkpoint, run } => {
            if let Some(at) = p.runs.iter().position(|r| &r.id == run) {
                let dropped: Vec<String> = p.runs.drain(at..).map(|r| r.id).collect();
                p.items.retain(|i| !dropped.contains(&i.run));
                p.pending.retain(|r| !dropped.contains(&r.run));
            }
            p.checkpoints.retain(|c| c.number < *checkpoint);
        }
        Event::ThreadDeleted => p.deleted = true,
        Event::Unknown => p.skipped_events += 1,
    }
    p.status = status_of(p);
}

fn end_run(p: &mut ThreadProjection, run: &str, status: RunStatus, error: Option<String>, usage: Option<Usage>) {
    if let Some(r) = p.runs.iter_mut().find(|r| r.id == run) {
        r.status = status;
        r.error = error;
        r.usage = usage;
    }
    p.pending.retain(|r| r.run != run);
}

fn status_of(p: &ThreadProjection) -> ThreadStatus {
    if p.active_run().is_some() {
        if p.pending.is_empty() { ThreadStatus::Running } else { ThreadStatus::WaitingForUser }
    } else if p.session_failed || p.runs.last().is_some_and(|r| r.status == RunStatus::Failed) {
        ThreadStatus::Failed
    } else {
        ThreadStatus::Idle
    }
}

/// Rebuilds a thread from its log.
pub fn replay(id: &str, log: &[Stored]) -> ThreadProjection {
    let mut p = ThreadProjection::new(id);
    for s in log {
        apply_stored(&mut p, s);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn created() -> Event {
        Event::ThreadCreated { workspace: "w".into(), cwd: "/tmp".into(), provider: "fake".into(), title: None, model: None, effort: None, mode: RuntimeMode::ApprovalRequired }
    }

    #[test]
    fn subagent_items_nest_and_text_streams() {
        let mut p = ThreadProjection::new("t");
        apply(&mut p, &created());
        apply(&mut p, &Event::RunStarted { run: "run-1".into(), message_id: "m".into() });
        apply(&mut p, &Event::ItemStarted { run: "run-1".into(), item: "s".into(), parent: None, kind: ItemKind::Subagent { name: "explore".into() } });
        apply(&mut p, &Event::ItemStarted { run: "run-1".into(), item: "a".into(), parent: Some("s".into()), kind: ItemKind::AssistantText });
        apply(&mut p, &Event::ItemDelta { item: "a".into(), text: "he".into() });
        apply(&mut p, &Event::ItemDelta { item: "a".into(), text: "llo".into() });
        apply(&mut p, &Event::ItemCompleted { item: "a".into(), status: ItemStatus::Completed, output: None });
        let ItemBody::Subagent { items, .. } = &p.items[0].body else { panic!() };
        assert_eq!(items[0].body, ItemBody::AssistantText { text: "hello".into(), done: true });
        assert!(has_item(&p, "a"));
        assert_eq!(p.status, ThreadStatus::Running);
    }

    #[test]
    fn first_message_titles_the_thread_once() {
        let mut p = ThreadProjection::new("t");
        apply(&mut p, &created());
        apply(&mut p, &Event::UserMessage { message_id: "m1".into(), text: "Fix the header\nplease".into(), run: "run-1".into(), steer: false });
        apply(&mut p, &Event::UserMessage { message_id: "m2".into(), text: "later".into(), run: "run-1".into(), steer: true });
        assert_eq!(p.title, "Fix the header");
    }

    #[test]
    fn unknown_events_are_skipped_and_counted() {
        let line = r#"{"seq":2,"at":5,"event":{"type":"from_the_future","x":1}}"#;
        let s: Stored = serde_json::from_str(line).unwrap();
        assert_eq!(s.event, Event::Unknown);
        let mut p = ThreadProjection::new("t");
        apply(&mut p, &created());
        apply_stored(&mut p, &s);
        assert_eq!(p.skipped_events, 1);
        assert_eq!(p.last_seq, 2);
    }

    #[test]
    fn event_json_is_tagged_snake_case() {
        let v = serde_json::to_value(Event::RunCompleted { run: "run-1".into(), usage: Usage::tokens(1, 2) }).unwrap();
        assert_eq!(v["type"], "run_completed");
        let v = serde_json::to_value(Command::SetRuntimeMode { mode: RuntimeMode::AutoAcceptEdits }).unwrap();
        assert_eq!(v["type"], "set_runtime_mode");
        assert_eq!(v["mode"], "auto_accept_edits");
    }
}
