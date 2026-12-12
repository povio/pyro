//! A fake Boards: realistic data, every operation, and an in-process MCP-over-HTTP server for the
//! client. All tests use it; Studio never talks to the real service in a test.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::api::{BoardsApi, BoardsError, Result};
use super::model::*;

const T0: u64 = 1_800_000_000_000;

struct State {
    board: Board,
    columns: Vec<Column>,
    cards: Vec<Card>,
    comments: BTreeMap<String, Vec<Comment>>,
    runs: BTreeMap<String, AgentRun>,
    members: Vec<Member>,
    fields: Vec<FieldDef>,
    envs: Vec<Environment>,
    me: Member,
    clock: u64,
    next: u32,
    /// Mutations, as `tool key detail`.
    writes: Vec<String>,
    reads: u32,
    offline: bool,
    fail_next: Option<BoardsError>,
    fail_write: Option<BoardsError>,
}

pub struct FakeBoards {
    s: Mutex<State>,
}

pub fn person(id: &str, name: &str) -> Member {
    Member { id: id.into(), name: name.into(), email: format!("{}@povio.com", name.to_lowercase().replace(' ', ".")) }
}

impl Default for FakeBoards {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeBoards {
    /// Board `PYRO` with the columns To do, In progress, In review, Done (group in_progress), a
    /// Paused column is not there; cards PYRO-1..PYRO-5; me = Ana Novak.
    pub fn new() -> FakeBoards {
        let col = |id: &str, title: &str, pos: u32, g: StatusGroup| Column { id: id.into(), title: title.into(), position: pos, color: None, status_group: g, card_count: 0 };
        let columns = vec![
            col("c-todo", "To do", 1, StatusGroup::Todo),
            col("c-doing", "In progress", 2, StatusGroup::InProgress),
            col("c-review", "In review", 3, StatusGroup::InProgress),
            col("c-done", "Done", 4, StatusGroup::Done),
        ];
        let me = person("u-me", "Ana Novak");
        let bob = person("u-bob", "Bob Kranjc");
        let card = |n: u32, title: &str, col: &str, desc: &str, who: Vec<Member>| Card {
            id: format!("card-{n}"),
            key: format!("PYRO-{n}"),
            title: title.into(),
            description_html: desc.into(),
            column_id: col.into(),
            assignees: who,
            updated_at: T0 + n as u64,
            workflow_type: Some("feature".into()),
            ..Card::default()
        };
        let cards = vec![
            card(1, "Pricing page: annual toggle", "c-todo", "<h2>Problem</h2><p>People cannot see the annual price.</p><h2>Acceptance criteria</h2><ul><li>Toggle switches monthly and annual</li><li>Annual shows 20% off</li></ul><h2>Out of scope</h2><ul><li>Coupons</li></ul>", vec![]),
            card(2, "Checkout: save card for later", "c-todo", "<p>Offer to save the card.</p>", vec![me.clone()]),
            card(3, "Header: new logo", "c-doing", "<p>Swap the logo.</p>", vec![bob.clone()]),
            card(4, "Footer links broken", "c-review", "<p>Two links 404.</p>", vec![me.clone()]),
            card(5, "Old banner", "c-done", "<p>Removed.</p>", vec![bob.clone()]),
        ];
        let mut state = State {
            board: Board { id: "board-pyro".into(), key: "PYRO".into(), title: "Pyro".into() },
            columns,
            cards,
            comments: BTreeMap::new(),
            runs: BTreeMap::new(),
            members: vec![me.clone(), bob],
            fields: vec![FieldDef { id: "f-assignee".into(), name: "Assignee".into(), kind: "person".into() }, FieldDef { id: "f-branch".into(), name: "Branch".into(), kind: "text".into() }, FieldDef { id: "f-pr".into(), name: "Pull request".into(), kind: "url".into() }],
            envs: vec![Environment { id: "env-prod".into(), name: "production".into(), branch: Some("main".into()) }, Environment { id: "env-stg".into(), name: "staging".into(), branch: Some("staging".into()) }],
            me,
            clock: T0 + 100,
            next: 100,
            writes: vec![],
            reads: 0,
            offline: false,
            fail_next: None,
            fail_write: None,
        };
        state.recount();
        FakeBoards { s: Mutex::new(state) }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.s.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ───────── test controls ─────────
    pub fn set_offline(&self, offline: bool) {
        self.st().offline = offline;
    }
    pub fn fail_next(&self, e: BoardsError) {
        self.st().fail_next = Some(e);
    }
    /// The next mutation fails (reads are not affected).
    pub fn fail_next_write(&self, e: BoardsError) {
        self.st().fail_write = Some(e);
    }
    pub fn writes(&self) -> Vec<String> {
        self.st().writes.clone()
    }
    pub fn reads(&self) -> u32 {
        self.st().reads
    }
    pub fn clear_writes(&self) {
        self.st().writes.clear();
    }
    /// Gives the board a "Paused" column (status group in_progress).
    pub fn add_paused_column(&self) {
        let mut s = self.st();
        s.columns.push(Column { id: "c-paused".into(), title: "Paused".into(), position: 5, status_group: StatusGroup::Todo, ..Column::default() });
    }
    pub fn column_of(&self, key: &str) -> String {
        let s = self.st();
        s.cards.iter().find(|c| c.key == key).map(|c| c.column_id.clone()).unwrap_or_default()
    }
    pub fn card_now(&self, key: &str) -> Card {
        self.st().cards.iter().find(|c| c.key == key).cloned().unwrap()
    }
    /// A teammate edits the card description (not through Studio).
    pub fn teammate_edits_description(&self, key: &str, html: &str) {
        let mut s = self.st();
        let t = s.tick();
        if let Some(c) = s.cards.iter_mut().find(|c| c.key == key) {
            c.description_html = html.into();
            c.updated_at = t;
        }
    }
    pub fn teammate_comments(&self, key: &str, who: &str, html: &str) {
        let mut s = self.st();
        let m = s.members.iter().find(|m| m.name == who).cloned().unwrap_or_else(|| person("u-x", who));
        s.push_comment(key, m, html, None);
    }
    /// The agent posts its plan on the card and waits.
    pub fn agent_posts_plan(&self, key: &str, plan: &str) {
        let mut s = self.st();
        let t = s.tick();
        let id = format!("run-{key}");
        let mut run = s.runs.get(key).cloned().unwrap_or_else(|| AgentRun { id: id.clone(), card_key: key.into(), status: AgentStatus::Working, status_text: String::new(), plan_revision: 0, pr_url: None, wait: None, messages: vec![] });
        run.plan_revision += 1;
        run.status = AgentStatus::WaitingOnMe;
        run.status_text = "Robodev posted a plan and waits for a go-ahead.".into();
        run.wait = Some(AgentWait::PlanApproval { revision: run.plan_revision });
        run.messages.push(AgentMessage { id: format!("m{t}"), kind: AgentMessageKind::Plan, text: plan.into(), at_ms: t });
        s.set_run(key, run);
    }
    pub fn agent_asks(&self, key: &str, question: &str) {
        let mut s = self.st();
        let t = s.tick();
        let Some(mut run) = s.runs.get(key).cloned() else { return };
        run.status = AgentStatus::WaitingOnMe;
        run.status_text = "Robodev asked a question.".into();
        run.wait = Some(AgentWait::Question { text: question.into() });
        run.messages.push(AgentMessage { id: format!("m{t}"), kind: AgentMessageKind::Question, text: question.into(), at_ms: t });
        s.set_run(key, run);
    }
    pub fn agent_opens_pr(&self, key: &str, url: &str) {
        let mut s = self.st();
        let t = s.tick();
        let Some(mut run) = s.runs.get(key).cloned() else { return };
        run.status = AgentStatus::Completed;
        run.status_text = "Robodev opened a pull request.".into();
        run.wait = None;
        run.pr_url = Some(url.into());
        run.messages.push(AgentMessage { id: format!("m{t}"), kind: AgentMessageKind::Result, text: format!("Opened {url}"), at_ms: t });
        s.set_run(key, run);
    }
}

impl State {
    fn tick(&mut self) -> u64 {
        self.clock += 1000;
        self.clock
    }
    fn recount(&mut self) {
        for c in &mut self.columns {
            c.card_count = self.cards.iter().filter(|k| k.column_id == c.id).count() as u32;
        }
    }
    fn push_comment(&mut self, key: &str, author: Member, html: &str, parent: Option<&str>) -> Comment {
        let t = self.tick();
        self.next += 1;
        let c = Comment { id: format!("cm-{}", self.next), card_key: key.into(), author, html: html.into(), parent_id: parent.map(String::from), created_at: t };
        self.comments.entry(key.into()).or_default().push(c.clone());
        // A comment is activity on the card (assumed to be true of Boards too).
        if let Some(k) = self.cards.iter_mut().find(|k| k.key == key) {
            k.updated_at = t;
        }
        c
    }
    fn set_run(&mut self, key: &str, run: AgentRun) {
        let status = run.status;
        self.runs.insert(key.into(), run);
        let t = self.tick();
        if let Some(c) = self.cards.iter_mut().find(|c| c.key == key) {
            c.agent_status = Some(status);
            c.updated_at = t;
        }
    }
    fn find(&self, card: &str) -> Result<usize> {
        self.cards.iter().position(|c| c.key.eq_ignore_ascii_case(card) || c.id == card).ok_or_else(|| BoardsError::NotFound { message: format!("There is no card {card}.") })
    }
    fn run_by_id(&self, id: &str) -> Result<String> {
        self.runs.iter().find(|(_, r)| r.id == id).map(|(k, _)| k.clone()).ok_or_else(|| BoardsError::NotFound { message: format!("There is no run {id}.") })
    }
    fn person(&self, who: &str) -> Option<Member> {
        self.members.iter().find(|m| m.id == who || m.email == who || m.name == who).cloned()
    }
    fn gate(&mut self, read: bool, what: &str) -> Result<()> {
        if self.offline {
            return Err(BoardsError::Offline { message: "Boards cannot be reached: offline.".into() });
        }
        if let Some(e) = self.fail_next.take() {
            return Err(e);
        }
        if !read {
            if let Some(e) = self.fail_write.take() {
                return Err(e);
            }
        }
        if read {
            self.reads += 1;
        } else {
            self.writes.push(what.to_string());
        }
        Ok(())
    }
}

impl BoardsApi for FakeBoards {
    fn current_user(&self) -> Result<Member> {
        Ok(self.st().me.clone())
    }
    fn list_boards(&self, _search: Option<&str>) -> Result<Vec<Board>> {
        let mut s = self.st();
        s.gate(true, "")?;
        Ok(vec![s.board.clone()])
    }
    fn board_overview(&self, _board: &str) -> Result<BoardOverview> {
        let mut s = self.st();
        s.gate(true, "")?;
        s.recount();
        Ok(BoardOverview { board: s.board.clone(), columns: s.columns.clone(), cards: s.cards.clone(), members: s.members.clone(), fields: s.fields.clone() })
    }
    fn get_card(&self, card: &str) -> Result<CardDetail> {
        let mut s = self.st();
        s.gate(true, "")?;
        let i = s.find(card)?;
        let c = s.cards[i].clone();
        Ok(CardDetail { comments: s.comments.get(&c.key).cloned().unwrap_or_default(), attachments: vec![], card: c })
    }
    fn search_cards(&self, _board: &str, q: &CardQuery) -> Result<Vec<Card>> {
        let mut s = self.st();
        s.gate(true, "")?;
        Ok(s.cards
            .iter()
            .filter(|c| q.search.as_deref().is_none_or(|t| c.title.to_lowercase().contains(&t.to_lowercase()) || c.key.eq_ignore_ascii_case(t)))
            .filter(|c| q.assignee.as_deref().is_none_or(|a| c.assignees.iter().any(|m| m.id == a || m.email == a || m.name == a)))
            .filter(|c| q.agent_status.is_none_or(|a| c.agent_status == Some(a)))
            .cloned()
            .collect())
    }
    fn create_card(&self, _board: &str, n: &NewCard) -> Result<Card> {
        let mut s = self.st();
        s.gate(false, &format!("create_card {}", n.title))?;
        s.next += 1;
        let t = s.tick();
        let num = s.cards.len() as u32 + 1;
        let c = Card { id: format!("card-{num}"), key: format!("PYRO-{num}"), title: n.title.clone(), description_html: n.description_html.clone().unwrap_or_default(), column_id: n.column_id.clone().unwrap_or_else(|| "c-todo".into()), updated_at: t, ..Card::default() };
        s.cards.push(c.clone());
        s.recount();
        Ok(c)
    }
    fn update_card(&self, card: &str, u: &CardUpdate) -> Result<Card> {
        let mut s = self.st();
        let i = s.find(card)?;
        let key = s.cards[i].key.clone();
        let mut what = format!("update_card {key}");
        if let Some(c) = &u.column_id {
            what += &format!(" column={c}");
        }
        if let Some(a) = &u.assignees {
            what += &format!(" assignees={}", a.join(","));
        }
        if u.description_html.is_some() {
            what += " description";
        }
        s.gate(false, &what)?;
        let t = s.tick();
        let people: Option<Vec<Member>> = u.assignees.as_ref().map(|a| a.iter().filter_map(|w| s.person(w)).collect());
        if let Some(c) = &u.column_id {
            if !s.columns.iter().any(|k| &k.id == c) {
                return Err(BoardsError::Invalid { message: format!("There is no column {c}.") });
            }
        }
        let card = &mut s.cards[i];
        if let Some(v) = &u.title {
            card.title = v.clone();
        }
        if let Some(v) = &u.description_html {
            card.description_html = v.clone();
        }
        if let Some(v) = &u.column_id {
            card.column_id = v.clone();
        }
        if let Some(v) = &u.priority {
            card.priority = Some(v.clone());
        }
        if let Some(p) = people {
            for m in p {
                if !card.assignees.iter().any(|a| a.id == m.id) {
                    card.assignees.push(m);
                }
            }
        }
        card.updated_at = t;
        let out = card.clone();
        s.recount();
        Ok(out)
    }
    fn set_field_value(&self, card: &str, field: &str, value: Value) -> Result<()> {
        let mut s = self.st();
        let i = s.find(card)?;
        let key = s.cards[i].key.clone();
        s.gate(false, &format!("set_field_value {key} {field}"))?;
        let t = s.tick();
        let name = s.fields.iter().find(|f| f.id == field || f.name == field).map(|f| f.name.clone()).ok_or_else(|| BoardsError::Invalid { message: format!("There is no property {field}.") })?;
        let c = &mut s.cards[i];
        match name.as_str() {
            "Branch" => c.branch = value.as_str().map(String::from),
            "Pull request" => c.pr_url = value.as_str().map(String::from),
            _ => {}
        }
        c.custom_fields.insert(name, value);
        c.updated_at = t;
        Ok(())
    }
    fn list_comments(&self, card: &str) -> Result<Vec<Comment>> {
        let mut s = self.st();
        s.gate(true, "")?;
        let i = s.find(card)?;
        let key = s.cards[i].key.clone();
        Ok(s.comments.get(&key).cloned().unwrap_or_default())
    }
    fn create_comment(&self, card: &str, html: &str, parent: Option<&str>) -> Result<Comment> {
        let mut s = self.st();
        let i = s.find(card)?;
        let key = s.cards[i].key.clone();
        s.gate(false, &format!("create_comment {key}"))?;
        let me = s.me.clone();
        let c = s.push_comment(&key, me, html, parent);
        let t = s.clock;
        s.cards[i].updated_at = t;
        Ok(c)
    }
    fn list_members(&self, _board: &str) -> Result<Vec<Member>> {
        let mut s = self.st();
        s.gate(true, "")?;
        Ok(s.members.clone())
    }
    fn list_environments(&self, _board: &str) -> Result<Vec<Environment>> {
        let mut s = self.st();
        s.gate(true, "")?;
        Ok(s.envs.clone())
    }
    fn card_environments(&self, _card: &str) -> Result<Vec<Environment>> {
        let mut s = self.st();
        s.gate(true, "")?;
        Ok(s.envs.iter().take(1).cloned().collect())
    }
    fn agent_run(&self, card: &str) -> Result<Option<AgentRun>> {
        let mut s = self.st();
        s.gate(true, "")?;
        let i = s.find(card)?;
        let key = s.cards[i].key.clone();
        Ok(s.runs.get(&key).cloned())
    }
    fn start_agent_run(&self, card: &str) -> Result<AgentRun> {
        let mut s = self.st();
        let i = s.find(card)?;
        let key = s.cards[i].key.clone();
        s.gate(false, &format!("start_agent_run {key}"))?;
        if s.runs.get(&key).is_some_and(|r| matches!(r.status, AgentStatus::Working | AgentStatus::WaitingOnMe | AgentStatus::Waiting)) {
            return Err(BoardsError::Invalid { message: "Robodev is already working on this card.".into() });
        }
        let run = AgentRun { id: format!("run-{key}"), card_key: key.clone(), status: AgentStatus::Working, status_text: "Robodev is reading the repository.".into(), plan_revision: 0, pr_url: None, wait: None, messages: vec![] };
        s.set_run(&key, run.clone());
        Ok(run)
    }
    fn approve_plan(&self, run: &str, version: u32) -> Result<()> {
        let mut s = self.st();
        let key = s.run_by_id(run)?;
        s.gate(false, &format!("approve_plan {key} v{version}"))?;
        let mut r = s.runs[&key].clone();
        if !matches!(r.wait, Some(AgentWait::PlanApproval { .. })) || r.plan_revision != version {
            return Err(BoardsError::Invalid { message: "No plan of that revision waits for approval.".into() });
        }
        let t = s.tick();
        r.wait = None;
        r.status = AgentStatus::Working;
        r.status_text = "Robodev is writing the code.".into();
        r.messages.push(AgentMessage { id: format!("m{t}"), kind: AgentMessageKind::Status, text: "Plan approved.".into(), at_ms: t });
        s.set_run(&key, r);
        Ok(())
    }
    fn request_plan_changes(&self, run: &str, feedback: &str) -> Result<()> {
        let mut s = self.st();
        let key = s.run_by_id(run)?;
        s.gate(false, &format!("request_plan_changes {key}"))?;
        let mut r = s.runs[&key].clone();
        let t = s.tick();
        r.wait = None;
        r.status = AgentStatus::Working;
        r.messages.push(AgentMessage { id: format!("m{t}"), kind: AgentMessageKind::Feedback, text: feedback.into(), at_ms: t });
        s.set_run(&key, r);
        Ok(())
    }
    fn answer_agent_question(&self, run: &str, text: &str) -> Result<()> {
        let mut s = self.st();
        let key = s.run_by_id(run)?;
        s.gate(false, &format!("answer_agent_question {key}"))?;
        let mut r = s.runs[&key].clone();
        if !matches!(r.wait, Some(AgentWait::Question { .. })) {
            return Err(BoardsError::Invalid { message: "Robodev is not waiting for an answer.".into() });
        }
        let t = s.tick();
        r.wait = None;
        r.status = AgentStatus::Working;
        r.messages.push(AgentMessage { id: format!("m{t}"), kind: AgentMessageKind::Answer, text: text.into(), at_ms: t });
        s.set_run(&key, r);
        Ok(())
    }
    fn cancel_agent_run(&self, run: &str) -> Result<()> {
        let mut s = self.st();
        let key = s.run_by_id(run)?;
        s.gate(false, &format!("cancel_agent_run {key}"))?;
        let mut r = s.runs[&key].clone();
        r.wait = None;
        r.status = AgentStatus::Stopped;
        s.set_run(&key, r);
        Ok(())
    }
    fn sign_off(&self, run: &str, revision: &str) -> Result<()> {
        let mut s = self.st();
        let key = s.run_by_id(run)?;
        s.gate(false, &format!("sign_off {key} {revision}"))?;
        let mut r = s.runs[&key].clone();
        r.wait = None;
        r.status = AgentStatus::Working;
        s.set_run(&key, r);
        Ok(())
    }
    fn send_back(&self, run: &str, _feedback: &str) -> Result<()> {
        let mut s = self.st();
        let key = s.run_by_id(run)?;
        s.gate(false, &format!("send_back {key}"))?;
        let mut r = s.runs[&key].clone();
        r.wait = None;
        r.status = AgentStatus::Working;
        s.set_run(&key, r);
        Ok(())
    }
}

// ───────────────────────────── the HTTP face ─────────────────────────────

fn arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

/// One MCP tool call against any `BoardsApi`: tool name and arguments as the real server
/// documents them, the answer as JSON.
pub fn dispatch(api: &dyn BoardsApi, tool: &str, a: &Value) -> Result<Value> {
    let j = |v: &dyn erased::Ser| v.to_value();
    let card = || arg(a, "cardId").map(String::from).ok_or_else(|| BoardsError::Invalid { message: "cardId is required".into() });
    let run = || arg(a, "runId").map(String::from).ok_or_else(|| BoardsError::Invalid { message: "runId is required".into() });
    let board = || arg(a, "boardId").unwrap_or("").to_string();
    Ok(match tool {
        "list_boards" => json!({"boards": j(&api.list_boards(arg(a, "search"))?)}),
        "get_board_overview" => j(&api.board_overview(&board())?),
        "get_card" => j(&api.get_card(&card()?)?),
        "search_cards" => {
            let q = CardQuery { search: arg(a, "search").map(String::from), assignee: arg(a, "assignee").map(String::from), ..CardQuery::default() };
            json!({"cards": j(&api.search_cards(&board(), &q)?)})
        }
        "create_card" => json!({"card": j(&api.create_card(&board(), &NewCard { title: arg(a, "title").unwrap_or("").into(), description_html: arg(a, "description").map(String::from), column_id: arg(a, "columnId").map(String::from), ..NewCard::default() })?)}),
        "update_card" => {
            let u = CardUpdate {
                title: arg(a, "title").map(String::from),
                description_html: arg(a, "description").map(String::from),
                column_id: arg(a, "columnId").map(String::from),
                assignees: a.get("assignees").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
                priority: arg(a, "priority").map(String::from),
            };
            json!({"card": j(&api.update_card(&card()?, &u)?)})
        }
        "set_field_value" => {
            api.set_field_value(&card()?, arg(a, "fieldId").unwrap_or(""), a.get("value").cloned().unwrap_or(Value::Null))?;
            json!({"ok": true})
        }
        "list_card_comments" => json!({"comments": j(&api.list_comments(&card()?)?)}),
        "create_comment" => json!({"comment": j(&api.create_comment(&card()?, arg(a, "content").unwrap_or(""), arg(a, "parentCommentId"))?)}),
        "list_assignable_members" => json!({"members": j(&api.list_members(&board())?)}),
        "list_environments" => json!({"environments": j(&api.list_environments(&board())?)}),
        "get_card_environments" => json!({"assigned": j(&api.card_environments(&card()?)?)}),
        "get_agent_run" => match api.agent_run(&card()?)? {
            Some(r) => json!({"run": j(&r)}),
            None => json!({"run": null}),
        },
        "start_agent_run" => json!({"run": j(&api.start_agent_run(&card()?)?)}),
        "approve_plan" => {
            api.approve_plan(&run()?, a.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32)?;
            json!({"ok": true})
        }
        "request_plan_changes" => {
            api.request_plan_changes(&run()?, arg(a, "feedback").unwrap_or(""))?;
            json!({"ok": true})
        }
        "answer_agent_question" => {
            api.answer_agent_question(&run()?, arg(a, "text").unwrap_or(""))?;
            json!({"ok": true})
        }
        "cancel_agent_run" => {
            api.cancel_agent_run(&run()?)?;
            json!({"ok": true})
        }
        "sign_off" => {
            api.sign_off(&run()?, arg(a, "revision").unwrap_or(""))?;
            json!({"ok": true})
        }
        "send_back" => {
            api.send_back(&run()?, arg(a, "feedback").unwrap_or(""))?;
            json!({"ok": true})
        }
        other => return Err(BoardsError::NotFound { message: format!("Unknown tool {other}.") }),
    })
}

mod erased {
    pub trait Ser {
        fn to_value(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn to_value(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
        }
    }
}

/// An MCP server on a local port over `api`. Needs the token `test-token`.
pub struct FakeServer {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    pub fn start(api: Arc<dyn BoardsApi>) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (stop2, seen2) = (stop.clone(), seen.clone());
        std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        let _ = conn.set_nonblocking(false);
                        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let reply = serve_one(&mut conn, api.as_ref(), &seen2);
                        let _ = conn.write_all(reply.as_bytes());
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        FakeServer { addr, stop, seen }
    }

    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    /// Method names (and tool names) the server was asked for.
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn http(status: u16, extra: &str, body: &str) -> String {
    format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len())
}

fn serve_one(conn: &mut std::net::TcpStream, api: &dyn BoardsApi, seen: &Mutex<Vec<String>>) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_end, len) = loop {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return http(400, "", "");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
            let len = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
            break (p + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    if !head.to_lowercase().contains("authorization: bearer test-token") {
        return http(401, "", "{}");
    }
    let body: Value = serde_json::from_slice(&buf[head_end..head_end + len.min(buf.len() - head_end)]).unwrap_or(Value::Null);
    let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
    seen.lock().unwrap_or_else(|e| e.into_inner()).push(method.clone());
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let result = match method.as_str() {
        "initialize" => json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake-boards", "version": "0"}}),
        m if m.starts_with("notifications/") => return http(202, "", ""),
        "tools/call" => {
            let params = body.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            seen.lock().unwrap_or_else(|e| e.into_inner()).push(format!("tool:{name}"));
            match dispatch(api, name, params.get("arguments").unwrap_or(&Value::Null)) {
                Ok(v) => json!({"content": [{"type": "text", "text": v.to_string()}], "isError": false}),
                Err(BoardsError::RateLimited { retry_after_ms }) => return http(429, &format!("Retry-After: {}\r\n", retry_after_ms / 1000), "{}"),
                Err(e) => json!({"content": [{"type": "text", "text": e.message()}], "isError": true}),
            }
        }
        _ => return http(200, "", &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown method"}}).to_string()),
    };
    http(200, "Mcp-Session-Id: fake-session\r\n", &json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
}
