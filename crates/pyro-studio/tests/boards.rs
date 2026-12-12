//! Boards, Overview and Build against a fake Boards server (never the real service) and real git.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pyro_studio::assistant::actions::{ActionBus, ActionError, Actor};
use pyro_studio::boards::api::{BoardsApi, BoardsError};
use pyro_studio::boards::client::McpClient;
use pyro_studio::boards::fake::{FakeBoards, FakeServer};
use pyro_studio::boards::model::*;
use pyro_studio::boards::moves::{plan_move, MoveConfig, MoveContext, PlannedChange, Trigger};
use pyro_studio::boards::sync::{BoardCache, BoardsListener, CardChange, ChangeKind as SyncKind};
use pyro_studio::boards::BoardsHub;
use pyro_studio::build::brief::{resolve_brief, sync_brief, Brief, Side, SyncOutcome};
use pyro_studio::build::chat::{record_event, timeline, Source, StudioEvent};
use pyro_studio::build::compare::{compare, gather_evidence};
use pyro_studio::build::items::start_item;
use pyro_studio::build::map::{build_map, detect_routes};
use pyro_studio::build::plan::*;
use pyro_studio::overview::{build_overview, filter, group, Filter, GroupBy, WaitingKind};
use pyro_studio::workspace::{Conflict, ConflictKind, Manager, Options, StartWork};
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pyro-boards-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(dir).args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, file: &str, text: &str) {
    let p = dir.join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A repository with a bare remote, and a manager over it (optionally with a fake `gh`).
struct Repo {
    temp: Temp,
    manager: Arc<Manager>,
    project: String,
    repo: PathBuf,
}

const FAKE_GH: &str = r#"#!/bin/sh
state="$(dirname "$0")/pr-state"
case "$1 $2" in
  "pr view")
    if [ ! -f "$state" ]; then echo 'no pull requests found' >&2; exit 1; fi
    echo '{"number":7,"url":"https://github.com/acme/app/pull/7","title":"Pricing","state":"'"$(cat "$state")"'","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}]}' ;;
  "pr create") echo OPEN > "$state"; echo "https://github.com/acme/app/pull/7" ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#;

impl Repo {
    fn new(with_gh: bool) -> Repo {
        let temp = Temp::new();
        git(&temp.0, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        git(&temp.0, &["clone", "-q", "remote.git", "acme-app"]);
        let repo = temp.0.join("acme-app");
        write(&repo, "README.md", "# Acme\n");
        write(&repo, "src/app/page.tsx", "export default () => <a href=\"/pricing\">Pricing</a>;\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "First"]);
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["remote", "set-head", "origin", "main"]);
        let gh = if with_gh {
            use std::os::unix::fs::PermissionsExt;
            let p = temp.0.join("gh");
            std::fs::write(&p, FAKE_GH).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p.to_string_lossy().into_owned()
        } else {
            "gh-is-not-installed-here".into()
        };
        let manager = Arc::new(Manager::new(Options { data_dir: Some(temp.0.join("data")), git: None, gh: Some(gh) }));
        let project = manager.open_project(repo.to_string_lossy().into_owned()).unwrap().id;
        Repo { temp, manager, project, repo }
    }
}

fn overview_of(fake: &FakeBoards) -> BoardOverview {
    fake.board_overview("PYRO").unwrap()
}

// ───────────────────────────── client ─────────────────────────────

#[test]
fn client_speaks_mcp_to_the_fake_server() {
    let fake = Arc::new(FakeBoards::new());
    let server = FakeServer::start(fake.clone());
    let client = McpClient::with_transport(&server.url(), Box::new(|| Some("test-token".to_string())), Box::new(pyro_studio::boards::client::AutoTransport), std::time::Duration::ZERO);
    client.set_me(Some(fake.current_user().unwrap()));
    let boards = client.list_boards(None).unwrap();
    assert_eq!(boards[0].key, "PYRO");
    let o = client.board_overview("PYRO").unwrap();
    assert_eq!((o.columns.len(), o.cards.len()), (4, 5));
    assert_eq!(o.columns[1].status_group, StatusGroup::InProgress);
    let moved = client.update_card("PYRO-1", &CardUpdate { column_id: Some("c-doing".into()), ..Default::default() }).unwrap();
    assert_eq!(moved.column_id, "c-doing");
    assert_eq!(fake.column_of("PYRO-1"), "c-doing");
    // The agent: no run, start, plan, approve with the revision.
    assert_eq!(client.agent_run("PYRO-2").unwrap(), None);
    let run = client.start_agent_run("PYRO-2").unwrap();
    fake.agent_posts_plan("PYRO-2", "Plan: add the toggle");
    let run2 = client.agent_run("PYRO-2").unwrap().unwrap();
    assert_eq!((run2.id.as_str(), run2.plan_revision, run2.wait.clone()), (run.id.as_str(), 1, Some(AgentWait::PlanApproval { revision: 1 })));
    assert!(client.approve_plan(&run.id, 9).is_err());
    client.approve_plan(&run.id, 1).unwrap();
    // Search with a filter, comments, errors.
    assert_eq!(client.search_cards("PYRO", &CardQuery { search: Some("footer".into()), ..Default::default() }).unwrap().len(), 1);
    client.create_comment("PYRO-2", "<p>hi</p>", None).unwrap();
    assert_eq!(client.list_comments("PYRO-2").unwrap().len(), 1);
    assert!(matches!(client.get_card("PYRO-99"), Err(BoardsError::NotFound { .. })));
    let seen = server.seen();
    assert!(seen.iter().filter(|m| *m == "initialize").count() == 1 && seen.contains(&"tool:approve_plan".to_string()), "{seen:?}");
    // No token: not signed in.
    let anon = McpClient::new(&server.url(), Box::new(|| None));
    assert!(matches!(anon.list_boards(None), Err(BoardsError::Unauthorized { .. })));
    // A refused token is Unauthorized, a dead server is Offline.
    let wrong = McpClient::new(&server.url(), Box::new(|| Some("nope".to_string())));
    assert!(matches!(wrong.list_boards(None), Err(BoardsError::Unauthorized { .. })));
    let dead = McpClient::new("http://127.0.0.1:1/mcp", Box::new(|| Some("t".to_string())));
    assert!(dead.list_boards(None).unwrap_err().is_offline());
}

#[test]
fn rate_limit_answers_wait() {
    let fake = Arc::new(FakeBoards::new());
    let server = FakeServer::start(fake.clone());
    let client = McpClient::with_transport(&server.url(), Box::new(|| Some("test-token".to_string())), Box::new(pyro_studio::boards::client::AutoTransport), std::time::Duration::from_millis(40));
    client.list_boards(None).unwrap();
    let t = std::time::Instant::now();
    for _ in 0..3 {
        client.list_boards(None).unwrap();
    }
    assert!(t.elapsed() >= std::time::Duration::from_millis(80), "{:?}", t.elapsed());
    fake.fail_next(BoardsError::RateLimited { retry_after_ms: 2000 });
    assert!(matches!(client.list_boards(None), Err(BoardsError::RateLimited { retry_after_ms: 2000 })));
}

// ───────────────────────────── cache and sync ─────────────────────────────

#[derive(Default)]
struct Heard {
    changes: Mutex<Vec<CardChange>>,
    online: Mutex<Vec<bool>>,
}
impl BoardsListener for Heard {
    fn board_changed(&self, _b: &str, c: &[CardChange]) {
        self.changes.lock().unwrap().extend_from_slice(c);
    }
    fn connection_changed(&self, online: bool, _m: Option<String>) {
        self.online.lock().unwrap().push(online);
    }
}

#[test]
fn cache_refreshes_incrementally_and_survives_offline() {
    let t = Temp::new();
    let fake = Arc::new(FakeBoards::new());
    let cache = BoardCache::open(&t.0, "PYRO", fake.clone());
    let heard = Arc::new(Heard::default());
    cache.set_listener(Some(heard.clone()));
    let first = cache.refresh();
    assert_eq!(first.refetched.len(), 5);
    assert!(first.changes.iter().all(|c| c.kind == SyncKind::New));
    // Nothing changed: only the overview is read, no card is fetched again.
    let reads = fake.reads();
    let second = cache.refresh();
    assert!(second.refetched.is_empty() && second.changes.is_empty());
    assert_eq!(fake.reads() - reads, 1);
    // A comment and a move refetch exactly those cards.
    fake.teammate_comments("PYRO-3", "Bob Kranjc", "<p>Logo is in Figma</p>");
    fake.update_card("PYRO-5", &CardUpdate { column_id: Some("c-todo".into()), ..Default::default() }).unwrap();
    let third = cache.refresh();
    let mut kinds: Vec<_> = third.changes.iter().map(|c| (c.key.as_str(), c.kind)).collect();
    kinds.sort_by_key(|k| k.0);
    assert_eq!(kinds, vec![("PYRO-3", SyncKind::Commented), ("PYRO-5", SyncKind::Moved)]);
    assert_eq!(cache.detail("PYRO-3").unwrap().comments.len(), 1);
    // Offline: the snapshot stays, the listener hears once, coming back is heard too.
    fake.set_offline(true);
    let off = cache.refresh();
    assert!(off.offline && cache.snapshot().unwrap().overview.cards.len() == 5 && !cache.is_online());
    cache.refresh();
    fake.set_offline(false);
    assert!(!cache.refresh().offline && cache.is_online());
    assert_eq!(*heard.online.lock().unwrap(), vec![false, true]);
    // A new process starts from the file.
    fake.set_offline(true);
    let again = BoardCache::open(&t.0, "PYRO", fake.clone());
    assert_eq!(again.snapshot().unwrap().overview.cards.len(), 5);
}

// ───────────────────────────── moves ─────────────────────────────

fn ctx(fake: &FakeBoards) -> MoveContext {
    MoveContext { me: fake.current_user().unwrap(), branch: Some("studio/pyro-1-pricing".into()), pr_url: Some("https://github.com/acme/app/pull/7".into()) }
}

#[test]
fn moves_follow_status_groups() {
    let fake = FakeBoards::new();
    let cfg = MoveConfig::default();
    let o = overview_of(&fake);
    let card = |k: &str| o.card(k).unwrap().clone();
    let columns = |p: &pyro_studio::boards::moves::MovePlan| p.changes.iter().filter_map(|c| if let PlannedChange::Column { to_id, .. } = c { Some(to_id.clone()) } else { None }).collect::<Vec<_>>();
    // Start work: In progress, assign me, branch link (no Branch property on the board's cards yet: it has one).
    let p = plan_move(&cfg, &o, &card("PYRO-1"), Trigger::StartWork, &ctx(&fake));
    assert_eq!(columns(&p), vec!["c-doing"]);
    assert!(p.changes.iter().any(|c| matches!(c, PlannedChange::Assign { person } if person.id == "u-me")));
    assert!(p.changes.iter().any(|c| matches!(c, PlannedChange::Field { field_name, .. } if field_name == "Branch")));
    // Already assigned to me: no second assignment.
    let p = plan_move(&cfg, &o, &card("PYRO-2"), Trigger::StartWork, &ctx(&fake));
    assert!(!p.changes.iter().any(|c| matches!(c, PlannedChange::Assign { .. })));
    // Share: the "review" column of the in_progress group, and the PR link.
    let p = plan_move(&cfg, &o, &card("PYRO-3"), Trigger::Share, &ctx(&fake));
    assert_eq!(columns(&p), vec!["c-review"]);
    assert!(p.describe().iter().any(|l| l.contains("Pull request")), "{:?}", p.describe());
    // Sign off: Done. Park: To do (no Paused column yet), then Paused when the board has one.
    assert_eq!(columns(&plan_move(&cfg, &o, &card("PYRO-4"), Trigger::SignOff, &ctx(&fake))), vec!["c-done"]);
    assert_eq!(columns(&plan_move(&cfg, &o, &card("PYRO-4"), Trigger::Park, &ctx(&fake))), vec!["c-todo"]);
    fake.add_paused_column();
    let o2 = overview_of(&fake);
    assert_eq!(columns(&plan_move(&cfg, &o2, &o2.card("PYRO-4").unwrap().clone(), Trigger::Park, &ctx(&fake))), vec!["c-paused"]);
    // A board with only one In progress column and no review column: Share keeps the card where it is.
    let mut o3 = o.clone();
    o3.columns.retain(|c| c.id != "c-review");
    assert!(columns(&plan_move(&cfg, &o3, &card("PYRO-3"), Trigger::Share, &ctx(&fake))).is_empty());
    // Discard unlinks.
    let mut linked = card("PYRO-3");
    linked.custom_fields.insert("Branch".into(), json!("studio/x"));
    let p = plan_move(&cfg, &o, &linked, Trigger::Discard, &ctx(&fake));
    assert!(matches!(&p.changes[..], [PlannedChange::Field { to: None, .. }]), "{p:?}");
    // A board without link properties gets a comment instead.
    let mut bare = o.clone();
    bare.fields.clear();
    let p = plan_move(&cfg, &bare, &card("PYRO-1"), Trigger::StartWork, &ctx(&fake));
    assert!(p.changes.iter().any(|c| matches!(c, PlannedChange::Comment { .. })));
}

// ───────────────────────────── brief ─────────────────────────────

#[test]
fn brief_round_trips_and_syncs_with_conflicts() {
    let t = Temp::new();
    let fake = FakeBoards::new();
    let card = fake.get_card("PYRO-1").unwrap().card;
    let b = Brief::from_card(&card);
    assert_eq!(b.problem, "People cannot see the annual price.");
    assert_eq!(b.criteria.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["Toggle switches monthly and annual", "Annual shows 20% off"]);
    assert_eq!(b.out_of_scope, vec!["Coupons"]);
    assert_eq!(Brief::from_markdown(&b.to_markdown()), b);
    assert_eq!(Brief::from_html(&b.to_html()).criteria, b.criteria);

    // Seeded from the card; nothing differs afterwards.
    assert_eq!(sync_brief(&fake, &t.0, &card).unwrap(), SyncOutcome::Seeded);
    assert_eq!(sync_brief(&fake, &t.0, &card).unwrap(), SyncOutcome::InSync);
    let file = t.0.join(".pyro-studio/work/PYRO-1/brief.md");
    let md = std::fs::read_to_string(&file).unwrap();
    assert!(md.starts_with("# PYRO-1: Pricing page: annual toggle\n\n## Problem\n"), "{md}");

    // Ticking a criterion is not an edit of the card.
    std::fs::write(&file, md.replace("- [ ] Annual", "- [x] Annual")).unwrap();
    assert_eq!(sync_brief(&fake, &t.0, &card).unwrap(), SyncOutcome::InSync);

    // Only the file changed: pushed to the card as HTML.
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("## Out of scope", "- [ ] Works on phones\n\n## Out of scope")).unwrap();
    assert_eq!(sync_brief(&fake, &t.0, &card).unwrap(), SyncOutcome::Pushed);
    let pushed = fake.card_now("PYRO-1");
    assert!(pushed.description_html.contains("<li>Works on phones</li>") && pushed.description_html.starts_with("<h2>Problem</h2>"));

    // Only the card changed (a teammate): pulled, ticks kept.
    fake.teammate_edits_description("PYRO-1", &pushed.description_html.replace("20% off", "25% off"));
    let card = fake.card_now("PYRO-1");
    assert_eq!(sync_brief(&fake, &t.0, &card).unwrap(), SyncOutcome::Pulled);
    assert!(std::fs::read_to_string(&file).unwrap().contains("25% off"));

    // Both changed: a conflict, nothing written, then resolved either way.
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("People cannot see", "Shoppers cannot see")).unwrap();
    fake.teammate_edits_description("PYRO-1", &card.description_html.replace("People cannot see", "Visitors cannot see"));
    let card = fake.card_now("PYRO-1");
    let before = std::fs::read_to_string(&file).unwrap();
    match sync_brief(&fake, &t.0, &card).unwrap() {
        SyncOutcome::Conflict { ours, theirs } => assert_eq!((ours.problem.as_str(), theirs.problem.as_str()), ("Shoppers cannot see the annual price.", "Visitors cannot see the annual price.")),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    resolve_brief(&fake, &t.0, &card, Side::Theirs).unwrap();
    assert!(std::fs::read_to_string(&file).unwrap().contains("Visitors cannot see"));
    assert_eq!(sync_brief(&fake, &t.0, &card).unwrap(), SyncOutcome::InSync);
}

// ───────────────────────────── plan, SQL, quick screens ─────────────────────────────

fn col(name: &str, ty: &str, action: Action) -> ColumnPlan {
    ColumnPlan { name: name.into(), ty: ty.into(), action, nullable: false, default: None, primary_key: false, unique: false, references: None }
}

fn db_plan(dialect: Dialect) -> DatabasePlan {
    let mut id = col("id", "uuid", Action::Create);
    id.primary_key = true;
    let mut user = col("user_id", "uuid", Action::Create);
    user.references = Some(Reference { table: "users".into(), column: "id".into(), on_delete: Some("cascade".into()) });
    let mut total = col("total", "numeric(10,2)", Action::Create);
    total.default = Some("0".into());
    let mut paid = col("paid_at", "timestamp", Action::Create);
    paid.nullable = true;
    let mut uid = col("id", "uuid", Action::Create);
    uid.primary_key = true;
    let mut email = col("email", "varchar(120)", Action::Create);
    email.unique = true;
    let mut plan_col = col("plan", "text", Action::Create);
    plan_col.default = Some("'free'".into());
    DatabasePlan {
        dialect,
        tables: vec![
            TablePlan { name: "invoices".into(), action: Action::Create, columns: vec![id, user, total, paid] },
            TablePlan { name: "users".into(), action: Action::Create, columns: vec![uid, email] },
            TablePlan { name: "accounts".into(), action: Action::Alter, columns: vec![plan_col, col("flags", "json", Action::Create), col("legacy", "text", Action::Drop), col("seats", "bigint", Action::Alter)] },
            TablePlan { name: "old_things".into(), action: Action::Drop, columns: vec![] },
        ],
    }
}

fn golden(name: &str, actual: &str) {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/build").join(name);
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        std::fs::write(&file, actual).unwrap();
    }
    let want = std::fs::read_to_string(&file).unwrap_or_else(|_| panic!("missing golden {name}; run with UPDATE_GOLDEN=1"));
    assert_eq!(actual, want, "golden {name}");
}

#[test]
fn database_plan_previews_sql_per_dialect() {
    golden("migration.postgres.sql", &sql_preview(&db_plan(Dialect::Postgres)));
    golden("migration.mysql.sql", &sql_preview(&db_plan(Dialect::Mysql)));
    golden("migration.sqlite.sql", &sql_preview(&db_plan(Dialect::Sqlite)));
    // users is created before invoices although the plan lists it second.
    let sql = sql_preview(&db_plan(Dialect::Postgres));
    assert!(sql.find("CREATE TABLE \"users\"").unwrap() < sql.find("CREATE TABLE \"invoices\"").unwrap());
}

#[test]
fn dialect_comes_from_the_project() {
    let t = Temp::new();
    assert_eq!(detect_dialect(&t.0), Dialect::Postgres);
    write(&t.0, "package.json", "{\"dependencies\":{\"better-sqlite3\":\"^9\"}}");
    assert_eq!(detect_dialect(&t.0), Dialect::Sqlite);
    write(&t.0, "prisma/schema.prisma", "datasource db {\n  provider = \"mysql\"\n}\n");
    assert_eq!(detect_dialect(&t.0), Dialect::Mysql);
}

#[test]
fn plan_file_and_quick_screens() {
    let t = Temp::new();
    let mut plan = ChangePlan::new("PYRO-1");
    let c1 = plan.add_change(ChangeKind::Component, "PricingToggle", "A monthly/annual switch");
    let screen = QuickScreen {
        id: "pricing-annual".into(),
        route: "/pricing/annual".into(),
        title: "Annual pricing".into(),
        sections: vec![ScreenSection { name: "Hero".into(), components: vec![ScreenComponent { component: "Heading".into(), props: json!({"text": "Save 20%"}) }] }, ScreenSection { name: "Plans".into(), components: vec![ScreenComponent { component: "PricingCard".into(), props: Value::Null }] }],
        state: Some("pricing-annual".into()),
    };
    let c2 = plan.add_quick_screen(screen.clone());
    assert_eq!((c1.as_str(), c2.as_str()), ("c1", "c2"));
    assert!(plan.set_status("c1", ChangeStatus::InProgress));
    plan.changes[0].effects.push(Effect { path: vec!["routes".into(), "/pricing".into(), "toggle".into()], value: json!(true) });
    write_plan(&t.0, &plan).unwrap();
    assert_eq!(read_plan(&t.0, "PYRO-1").unwrap(), plan);
    let text = std::fs::read_to_string(t.0.join(".pyro-studio/work/PYRO-1/plan.json")).unwrap();
    assert!(text.contains("\"kind\": \"screen\"") && text.contains("\"status\": \"in_progress\""), "{text}");
    golden("screen-prompt.txt", &screen_prompt("PYRO-1", &screen));
    // The prototype's spec helpers.
    let now = json!({"routes": {"/pricing": {"title": "Pricing"}}});
    let planned = planned_spec(&now, &plan);
    assert_eq!(get_at(&planned, &["routes".into(), "/pricing".into(), "toggle".into()]), Some(&json!(true)));
    assert!(paths_overlap(&["a".into()], &["a".into(), "b".into()]) && !paths_overlap(&["a".into()], &["b".into()]));
}

// ───────────────────────────── compare and drift ─────────────────────────────

#[test]
fn compare_reports_built_missing_and_drift() {
    let r = Repo::new(false);
    let ws = r.manager.start_work(r.project.clone(), StartWork { title: "Pricing".into(), ticket: Some("PYRO-1".into()), ..Default::default() }).unwrap();
    let dir = PathBuf::from(ws.path.clone().unwrap());
    let mut plan = ChangePlan::new("PYRO-1");
    plan.add_change(ChangeKind::Screen, "/pricing", "Pricing screen");
    plan.add_change(ChangeKind::Component, "PricingToggle", "Toggle");
    plan.add_change(ChangeKind::Database, "invoices", "Invoices table");
    plan.add_change(ChangeKind::Copy, "src/copy/pricing.json", "Copy");
    plan.add_change(ChangeKind::Screen, "state:pricing-annual", "State for annual");
    write(&dir, "src/app/pricing/page.tsx", "export default () => <main>Pricing</main>;\n");
    write(&dir, "src/components/PricingToggle.tsx", "export const PricingToggle = () => null;\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "Pricing screen and toggle"]);
    write(&dir, "src/lib/unrelated.ts", "export const x = 1;\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "Unrelated"]);
    write(&dir, ".pyro-studio/states/pricing-annual.json", "{\"id\":\"pricing-annual\"}");
    write(&dir, "bun.lock", "x");
    let ev = gather_evidence(&dir, "main", vec![]);
    assert_eq!(ev.commits.len(), 2);
    let c = compare(&plan, &ev);
    let status = |id: &str| c.verdicts.iter().find(|v| v.id == id).unwrap().detected;
    assert_eq!((status("c1"), status("c2"), status("c3"), status("c4"), status("c5")), (ChangeStatus::Built, ChangeStatus::Built, ChangeStatus::Planned, ChangeStatus::Planned, ChangeStatus::Built));
    assert_eq!(c.missing, vec!["c3", "c4"]);
    assert_eq!((c.done, c.total), (3, 5));
    let v1 = c.verdicts.iter().find(|v| v.id == "c1").unwrap();
    assert_eq!(v1.commits.len(), 1);
    assert_eq!(c.extra.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), vec!["src/lib/unrelated.ts"]);
    // The database table appears in a migration: now built.
    write(&dir, "db/migrations/001_invoices.sql", "CREATE TABLE invoices (id uuid);\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "Invoices"]);
    let c = compare(&plan, &gather_evidence(&dir, "main", vec![]));
    assert_eq!(c.missing, vec!["c4"]);
}

// ───────────────────────────── map ─────────────────────────────

#[test]
fn map_detects_routes_and_who_touches_them() {
    let t = Temp::new();
    write(&t.0, "src/app/page.tsx", "<a href=\"/pricing\">p</a>");
    write(&t.0, "src/app/pricing/page.tsx", "x");
    write(&t.0, "src/app/(shop)/cart/[id]/page.tsx", "x");
    write(&t.0, "src/app/api/route.ts", "x");
    let routes: Vec<_> = detect_routes(&t.0).into_iter().map(|r| r.path).collect();
    assert_eq!(routes, vec!["/", "/cart/:id", "/pricing"]);
    write(&t.0, ".pyro-studio/states/pricing-empty.json", "{\"id\":\"pricing-empty\",\"route\":\"/pricing\"}");
    let mut plan = ChangePlan::new("PYRO-1");
    plan.add_change(ChangeKind::Screen, "/pricing", "x");
    plan.add_quick_screen(QuickScreen { id: "new".into(), route: "/checkout".into(), title: "Checkout".into(), sections: vec![], state: None });
    let map = build_map(&t.0, &[("PYRO-1".into(), Some(plan), vec![]), ("PYRO-2".into(), None, vec!["src/app/page.tsx".into()])]);
    assert_eq!(map.detected_by, "file-system");
    let node = |id: &str| map.nodes.iter().find(|n| n.id == id).unwrap();
    assert_eq!(node("/pricing").work_items, vec!["PYRO-1"]);
    assert_eq!(node("/").work_items, vec!["PYRO-2"]);
    assert_eq!(node("/checkout").work_items, vec!["PYRO-1"]);
    assert!(map.edges.iter().any(|e| (e.from.as_str(), e.to.as_str(), e.kind.as_str()) == ("/", "/pricing", "link")));
    assert!(map.edges.iter().any(|e| e.from == "state:pricing-empty" && e.to == "/pricing"));

    // A router configuration.
    let c = Temp::new();
    write(&c.0, "src/router.tsx", "export const router = createBrowserRouter([{ path: '/', element: <Home/> }, { path: \"/settings\", element: <S/> }]);");
    let routes: Vec<_> = detect_routes(&c.0).into_iter().map(|r| (r.path, r.source)).collect();
    assert_eq!(routes, vec![("/".to_string(), "router-config".to_string()), ("/settings".into(), "router-config".into())]);
    // Nothing detectable: States are the map.
    let n = Temp::new();
    write(&n.0, ".pyro-studio/states/home.json", "{}");
    assert_eq!(build_map(&n.0, &[]).detected_by, "states");
    assert_eq!(build_map(&Temp::new().0, &[]).detected_by, "none");
}

#[test]
fn map_of_the_prototype_does_not_panic() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/studio/src");
    if !src.is_dir() {
        return;
    }
    let map = build_map(&src, &[]);
    // The prototype routes with its own hash router: no file-system routes, so nothing is invented.
    assert!(["none", "router-config", "file-system"].contains(&map.detected_by.as_str()), "{}", map.detected_by);
}

// ───────────────────────────── overview and waiting ─────────────────────────────

fn conflict() -> Conflict {
    Conflict { path: "src/a.tsx".into(), kind: ConflictKind::BothChanged, description: "both".into(), places: 1 }
}

#[test]
fn waiting_for_you_rules() {
    let r = Repo::new(false);
    let fake = Arc::new(FakeBoards::new());
    let me = fake.current_user().unwrap();
    let w = r.manager.start_work(r.project.clone(), StartWork { title: "Footer".into(), ticket: Some("PYRO-4".into()), ..Default::default() }).unwrap();
    // A plan awaiting approval and a review requested of me.
    fake.start_agent_run("PYRO-3").unwrap();
    fake.agent_posts_plan("PYRO-3", "Plan");
    fake.start_agent_run("PYRO-1").unwrap();
    fake.agent_posts_plan("PYRO-1", "Plan");
    fake.agent_asks("PYRO-1", "Which currency?");
    fake.set_field_value("PYRO-3", "Reviewer", json!("u-me")).unwrap_err();
    let t = Temp::new();
    let cache = BoardCache::open(&t.0, "PYRO", fake.clone());
    cache.refresh();
    let mut snap = cache.snapshot().unwrap();
    snap.overview.cards.iter_mut().find(|c| c.key == "PYRO-3").unwrap().custom_fields.insert("Reviewer".into(), json!({"id": "u-me", "name": "Ana Novak"}));
    snap.overview.cards.iter_mut().find(|c| c.key == "PYRO-3").unwrap().pr_url = Some("https://github.com/acme/app/pull/3".into());
    // Failing checks and conflicts on my workspace for PYRO-4.
    let mut ws = r.manager.workspace(r.project.clone(), w.id.clone()).unwrap();
    ws.pull_request = Some(pyro_studio::workspace::PullRequest { number: 7, url: "u".into(), title: "t".into(), state: pyro_studio::workspace::PullRequestState::Open, draft: false, checks: pyro_studio::workspace::ChecksState::Fail, review: pyro_studio::workspace::ReviewState::None });
    ws.update_in_progress = true;
    ws.conflicts = vec![conflict()];
    let o = build_overview(&snap, &[ws.clone()], &[], &me);
    let kinds = |key: &str| o.cards.iter().find(|c| c.key == key).unwrap().waiting.clone();
    assert_eq!(kinds("PYRO-1"), vec![WaitingKind::AgentQuestion]);
    assert_eq!(kinds("PYRO-3"), vec![WaitingKind::PlanApproval, WaitingKind::ReviewRequested]);
    assert_eq!(kinds("PYRO-4"), vec![WaitingKind::Conflicts, WaitingKind::ChecksFailing]);
    assert!(kinds("PYRO-2").is_empty() && kinds("PYRO-5").is_empty());
    // The list is ordered by urgency: conflicts first.
    assert_eq!(o.waiting.iter().map(|w| w.kind).collect::<Vec<_>>(), vec![WaitingKind::Conflicts, WaitingKind::AgentQuestion, WaitingKind::PlanApproval, WaitingKind::ChecksFailing, WaitingKind::ReviewRequested]);
    assert_eq!(o.cards.iter().find(|c| c.key == "PYRO-4").unwrap().workspace.as_ref().unwrap().conflicts, 1);
    // Filters and grouping.
    assert_eq!(filter(&o, &Filter { waiting_only: true, ..Default::default() }).len(), 3);
    assert_eq!(filter(&o, &Filter { mine: true, ..Default::default() }).iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), vec!["PYRO-2", "PYRO-4"]);
    assert_eq!(filter(&o, &Filter { search: Some("footer".into()), ..Default::default() }).len(), 1);
    let all = filter(&o, &Filter::default());
    let by_status: Vec<_> = group(&all, GroupBy::StatusGroup, &snap.overview.columns).into_iter().map(|(n, v)| (n, v.len())).collect();
    assert_eq!(by_status, vec![("To do".to_string(), 2), ("In progress".into(), 2), ("Done".into(), 1)]);
    let by_who: Vec<_> = group(&all, GroupBy::Assignee, &snap.overview.columns).into_iter().map(|(n, v)| (n, v.len())).collect();
    assert_eq!(by_who, vec![("Ana Novak".to_string(), 2), ("Bob Kranjc".into(), 2), ("Unassigned".into(), 1)]);
}

// ───────────────────────────── chat ─────────────────────────────

struct Asked(Mutex<Vec<(String, String)>>);
impl pyro_studio::build::chat::LocalAsk for Asked {
    fn ask(&self, thread: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push((thread.into(), text.into()));
        Ok(())
    }
}

#[test]
fn chat_merges_sources_in_time_order_and_sends() {
    use pyro_studio::assistant::thread::*;
    let t = Temp::new();
    let fake = FakeBoards::new();
    fake.start_agent_run("PYRO-1").unwrap();
    fake.agent_posts_plan("PYRO-1", "Plan: toggle");
    fake.teammate_comments("PYRO-1", "Bob Kranjc", "<p>Use the shared <strong>Toggle</strong></p>");
    fake.agent_asks("PYRO-1", "Which currency?");
    let detail = fake.get_card("PYRO-1").unwrap();
    let run = fake.agent_run("PYRO-1").unwrap();
    let base = detail.comments[0].created_at;
    let thread = ThreadInfo {
        id: "th1".into(), title: "Claude".into(), provider: ProviderKind::ClaudeCode, project: "p".into(), workspace: "pyro-1".into(), status: ThreadStatus::Idle, permission: PermissionMode::Edit, model: None, session_id: None,
        messages: vec![ThreadMessage { id: 1, role: MessageRole::User, text: "Add the toggle".into(), tool_id: None, tool_name: None, tool_params_json: None, tool_result: None, is_error: false, edited_path: None, at_ms: base + 1 }],
        variant_of: None, error: None, cost_usd: 0.0, created_ms: 0, updated_ms: 0,
    };
    record_event(&t.0, "PYRO-1", &StudioEvent { at_ms: base + 2, kind: "saved".into(), text: "Saved: Add toggle".into() }).unwrap();
    record_event(&t.0, "PYRO-1", &StudioEvent { at_ms: base + 3, kind: "shared".into(), text: "Shared as pull request #7".into() }).unwrap();
    let events = pyro_studio::build::chat::read_events(&t.0, "PYRO-1");
    let tl = timeline(&detail, run.as_ref(), &[thread], &events);
    let flow: Vec<(Source, &str)> = tl.iter().map(|e| (e.source, e.kind.as_str())).collect();
    assert_eq!(flow, vec![(Source::Robodev, "plan"), (Source::Comment, "comment"), (Source::Local, "message"), (Source::Studio, "saved"), (Source::Studio, "shared"), (Source::Robodev, "question")]);
    assert_eq!(tl[1].text, "Use the shared Toggle");
    assert!(tl.windows(2).all(|w| w[0].at_ms <= w[1].at_ms));

    // Sending: to the agent while it waits for an answer, as a card comment, to a local thread.
    let asked = Asked(Mutex::new(vec![]));
    use pyro_studio::build::chat::{send, Recipient};
    send(&fake, &asked, "PYRO-1", &Recipient::Robodev, "Euro").unwrap();
    assert!(fake.writes().iter().any(|w| w == "answer_agent_question PYRO-1"));
    // Robodev is working again: a message becomes a comment on the card.
    let s = send(&fake, &asked, "PYRO-1", &Recipient::Robodev, "Thanks").unwrap();
    assert!(s.to.contains("card"), "{}", s.to);
    send(&fake, &asked, "PYRO-1", &Recipient::Comment, "Note <b>x</b>").unwrap();
    send(&fake, &asked, "PYRO-1", &Recipient::Local { thread: "th1".into() }, "Go on").unwrap();
    assert_eq!(*asked.0.lock().unwrap(), vec![("th1".to_string(), "Go on".to_string())]);
    assert!(send(&fake, &asked, "PYRO-1", &Recipient::Comment, "  ").is_err());
    let after = fake.get_card("PYRO-1").unwrap().comments;
    assert_eq!(after.last().unwrap().html, "<p>Note &lt;b>x&lt;/b></p>");
}

// ───────────────────────────── the whole thing ─────────────────────────────

fn perform(bus: &ActionBus, name: &str, params: Value, actor: Actor) -> Result<Value, ActionError> {
    bus.perform_value(name, params, actor)
}

#[test]
fn start_work_share_and_robodev_through_the_bus() {
    let r = Repo::new(true);
    let fake = Arc::new(FakeBoards::new());
    let hub = BoardsHub::new(fake.clone(), r.manager.clone(), &r.temp.0.join("data"));
    let bus = ActionBus::with_workspaces(r.manager.clone(), None);
    hub.register_actions(&bus);
    let me = fake.current_user().unwrap();

    // Link the board: stored in Studio's data and in .pyro-studio/project.json for teammates.
    assert!(hub.linked_board(&r.project).is_none());
    let board = fake.list_boards(None).unwrap().remove(0);
    hub.link_project(&r.project, &board).unwrap();
    let shared = std::fs::read_to_string(r.repo.join(".pyro-studio/project.json")).unwrap();
    assert!(shared.contains("\"board\": \"PYRO\""), "{shared}");
    assert_eq!(hub.linked_board(&r.project).unwrap().title, "Pyro");

    // Overview: every card, none with a workspace yet.
    let cache = hub.cache("PYRO");
    cache.refresh();
    let o = build_overview(&cache.snapshot().unwrap(), &r.manager.list_workspaces(r.project.clone()).unwrap(), &[], &me);
    assert_eq!(o.cards.len(), 5);
    assert!(o.cards.iter().all(|c| c.workspace.is_none()) && o.waiting.is_empty());

    // Start work: the workspace exists, the brief is seeded, but the card does not move before the person allows it.
    fake.clear_writes();
    let started = start_item(&bus, &hub, &r.project, "PYRO-1", false).unwrap();
    let ws_id = started["workspace"]["id"].as_str().unwrap().to_string();
    assert_eq!(ws_id, "pyro-1");
    assert!(started["consent_needed"].as_str().unwrap().contains("Studio will move cards on Pyro when you use these buttons"), "{started}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert_eq!(fake.column_of("PYRO-1"), "c-todo");
    let worktree = PathBuf::from(started["workspace"]["path"].as_str().unwrap());
    assert!(worktree.join(".pyro-studio/work/PYRO-1/brief.md").is_file());
    // Fake brief sync wrote nothing to the card (seeding is local).
    // Dry run: says what would change, still writes nothing, needs no consent.
    let dry = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": ws_id, "trigger": "start_work", "dry_run": true}), Actor::User).unwrap();
    assert!(dry["would"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("\"To do\" to \"In progress\"")), "{dry}");
    assert!(fake.writes().is_empty());
    // An agent cannot allow it; the person can, and the move is logged on the bus.
    let agent = Actor::Agent { thread: "t".into() };
    assert!(matches!(perform(&bus, "boards.allow_moves", json!({"board": "PYRO", "allow": true}), agent), Err(ActionError::Denied { .. })));
    // With the off switch the buttons do nothing.
    perform(&bus, "boards.set_moves_enabled", json!({"board": "PYRO", "enabled": false}), Actor::User).unwrap();
    let off = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": ws_id, "trigger": "start_work", "confirm": true}), Actor::User).unwrap();
    assert_eq!(off["skipped"], json!(true));
    assert!(fake.writes().is_empty());
    perform(&bus, "boards.set_moves_enabled", json!({"board": "PYRO", "enabled": true}), Actor::User).unwrap();
    let moved = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": ws_id, "trigger": "start_work", "confirm": true}), Actor::User).unwrap();
    assert_eq!(moved["moved"], json!(true), "{moved}");
    assert_eq!(fake.column_of("PYRO-1"), "c-doing");
    let writes = fake.writes();
    assert!(writes.contains(&"update_card PYRO-1 column=c-doing".to_string()) && writes.contains(&"update_card PYRO-1 assignees=u-me".to_string()) && writes.iter().any(|w| w.starts_with("set_field_value PYRO-1 f-branch")), "{writes:?}");
    assert_eq!(fake.card_now("PYRO-1").branch.as_deref(), started["workspace"]["branch"].as_str());
    // From now on no question; the bus log has the named actions.
    assert!(bus.log(100).iter().any(|e| e.action == "boards.move_card"));

    // A Robodev plan arrives: Waiting for you, approve through the bus.
    perform(&bus, "boards.agent", json!({"card": "PYRO-1", "op": "start"}), Actor::User).unwrap();
    fake.agent_posts_plan("PYRO-1", "Plan: add the toggle component and wire it up");
    cache.refresh();
    let wss = r.manager.list_workspaces(r.project.clone()).unwrap();
    let o = build_overview(&cache.snapshot().unwrap(), &wss, &[], &me);
    let card = o.cards.iter().find(|c| c.key == "PYRO-1").unwrap();
    assert_eq!(card.waiting, vec![WaitingKind::PlanApproval]);
    assert!(card.workspace.is_some() && card.threads.iter().any(|t| t.waiting));
    perform(&bus, "boards.agent", json!({"card": "PYRO-1", "op": "approve_plan"}), Actor::User).unwrap();
    assert!(fake.writes().contains(&"approve_plan PYRO-1 v1".to_string()));
    cache.refresh();
    let o = build_overview(&cache.snapshot().unwrap(), &wss, &[], &me);
    assert!(o.waiting.is_empty(), "{:?}", o.waiting);

    // Share (fake gh) opens the PR; the hook moves the card to In review and links the PR.
    write(&worktree, "src/components/Toggle.tsx", "export const Toggle = () => null;\n");
    git(&worktree, &["add", "-A"]);
    git(&worktree, &["commit", "-q", "-m", "Add the toggle"]);
    let pr = perform(&bus, "share", json!({"project": r.project, "workspace": ws_id}), Actor::User).unwrap();
    assert_eq!(pr["number"], json!(7));
    let shared = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": ws_id, "trigger": "share"}), Actor::User).unwrap();
    assert_eq!(shared["moved"], json!(true), "{shared}");
    assert_eq!(fake.column_of("PYRO-1"), "c-review");
    assert_eq!(fake.card_now("PYRO-1").pr_url.as_deref(), Some("https://github.com/acme/app/pull/7"));
    // Undo puts it back where it was (the link is cleared too).
    let rec = shared["record"].as_u64().unwrap();
    perform(&bus, "boards.undo_move", json!({"record": rec.to_string()}), Actor::User).unwrap();
    assert_eq!(fake.column_of("PYRO-1"), "c-doing");
    assert_eq!(fake.card_now("PYRO-1").pr_url, None);
    // Offline: the move is queued and goes out later.
    fake.set_offline(true);
    let queued = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": ws_id, "trigger": "sign_off"}), Actor::User);
    // Planning itself needs the board, so offline it fails honestly rather than guessing.
    assert!(matches!(queued, Err(ActionError::Failed { ref code, .. }) if code == "Offline"), "{queued:?}");
    fake.set_offline(false);
    // A workspace without a card moves nothing.
    let scratch = r.manager.start_work(r.project.clone(), StartWork { title: "Spike".into(), ..Default::default() }).unwrap();
    let none = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": scratch.id, "trigger": "start_work"}), Actor::User).unwrap();
    assert_eq!(none["skipped"], json!(true));

    // Chat: comments, agent messages and Studio events merge in time order.
    fake.teammate_comments("PYRO-1", "Bob Kranjc", "<p>Looks good</p>");
    record_event(&worktree, "PYRO-1", &StudioEvent { at_ms: u64::MAX / 2, kind: "shared".into(), text: "Shared as #7".into() }).unwrap();
    let d = cache.refresh_card("PYRO-1").unwrap();
    let tl = timeline(&d, cache.snapshot().unwrap().runs.get("PYRO-1"), &[], &pyro_studio::build::chat::read_events(&worktree, "PYRO-1"));
    assert!(tl.len() >= 4 && tl.windows(2).all(|w| w[0].at_ms <= w[1].at_ms));
    assert_eq!(tl.last().unwrap().kind, "shared");
    // Waiting list for the sign-off dry run: the card goes to Done.
    let so = perform(&bus, "boards.move_card", json!({"project": r.project, "workspace": ws_id, "trigger": "sign_off", "dry_run": true}), Actor::User).unwrap();
    assert!(so["would"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("\"Done\"")), "{so}");
    let _ = overview_of(&fake);
}

#[test]
fn queued_moves_go_out_when_boards_is_back() {
    let r = Repo::new(false);
    let fake = Arc::new(FakeBoards::new());
    let hub = BoardsHub::new(fake.clone(), r.manager.clone(), &r.temp.0.join("data"));
    let bus = ActionBus::with_workspaces(r.manager.clone(), None);
    hub.register_actions(&bus);
    hub.link_project(&r.project, &fake.list_boards(None).unwrap().remove(0)).unwrap();
    let ws = r.manager.start_work(r.project.clone(), StartWork { title: "Footer".into(), ticket: Some("PYRO-2".into()), ..Default::default() }).unwrap();
    let mut cfg = hub.move_config("PYRO");
    cfg.consent = true;
    hub.set_move_config("PYRO", cfg);
    // Planned online, the write itself fails offline: queued.
    let (_, plan) = hub.plan_for_workspace(&r.project, &ws.id, Trigger::StartWork, None).unwrap().unwrap();
    fake.fail_next_write(BoardsError::Offline { message: "offline".into() });
    let res = hub.move_for_workspace(&r.project, &ws.id, Trigger::StartWork, None, false, false).unwrap();
    assert_eq!(res["queued"], json!(true), "{res}");
    assert_eq!(hub.pending_moves().len(), 1);
    assert_eq!(fake.column_of("PYRO-2"), "c-todo");
    assert_eq!(hub.flush_pending(), 1);
    assert_eq!(fake.column_of("PYRO-2"), "c-doing");
    assert!(hub.pending_moves().is_empty());
    let _ = plan;
}
