//! AI drafting through the assistant module with a fake `claude` (never the real one): a plan
//! drafted from acceptance criteria, validated by the compiler; a sentence written as code.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use pyro_studio::assistant::thread::ProviderKind;
use pyro_studio::assistant::{AssistantCore, AssistantOptions};
use pyro_studio::e2e::draft::{AssistantDrafter, DraftSource};
use pyro_studio::e2e::plan::Start;
use pyro_studio::e2e::E2eCore;
use pyro_studio::workspace::{Manager, Options};

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git").current_dir(dir).args(["-c", "user.name=T", "-c", "user.email=t@e.x", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

/// A stand-in `claude`: logs the prompt, then answers by a word in it, as the stream-json of the real CLI.
fn fake_claude(dir: &Path) -> PathBuf {
    let p = dir.join("claude");
    let draft = r#"{"title":"Add a panda","description":"From the criteria.","start":{"kind":"state","value":"home","profile":null},"tags":["smoke"],"steps":[{"sentence":"Click Add","expect":[]},{"sentence":"Fill Bamboo into Name","expect":["See Bamboo"]},{"sentence":"Make everything shiny","expect":[]}]}"#;
    let fixed = r#"{"title":"Add a panda","description":"From the criteria.","start":{"kind":"state","value":"home","profile":null},"tags":["smoke"],"steps":[{"sentence":"Click Add","expect":[]},{"sentence":"Fill Bamboo into Name","expect":["See Bamboo"]},{"sentence":"Click Save","expect":[]}]}"#;
    let code = r#"{"lines":["await page.getByRole('button', { name: 'Add' }).dblclick();"],"explanation":"A double click."}"#;
    let esc = |s: &str| serde_json::to_string(s).unwrap();
    let body = format!(
        r#"#!/bin/sh
prompt="$(cat)"
echo "PROMPT: $prompt" >> "{dir}/calls.log"
reply() {{
  printf '%s\n' '{{"type":"system","subtype":"init","session_id":"S1","model":"fake"}}'
  printf '%s\n' "{{\"type\":\"assistant\",\"message\":{{\"id\":\"m1\",\"content\":[{{\"type\":\"text\",\"text\":$1}}]}}}}"
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.001,"usage":{{"input_tokens":1,"output_tokens":1}}}}'
}}
case "$prompt" in
  *"previous answer had problems"*) reply '{fixed_q}' ;;
  *"Sentence: Double-click Add"*) reply '{code_q}' ;;
  *) reply '{draft_q}' ;;
esac
"#,
        dir = dir.display(),
        fixed_q = esc(fixed).replace('\'', "'\\''"),
        code_q = esc(code).replace('\'', "'\\''"),
        draft_q = esc(draft).replace('\'', "'\\''"),
    );
    std::fs::write(&p, body).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn criteria_become_a_validated_plan_and_a_sentence_becomes_code() {
    let root = std::env::temp_dir().join(format!("pyro-e2e-draft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("index.html"), "<h1>Hi</h1>\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "First"]);
    let manager = Arc::new(Manager::new(Options { data_dir: Some(root.join("data")), git: None, gh: Some("gh-is-not-installed-here".into()) }));
    let project = manager.open_project(repo.to_string_lossy().into_owned()).unwrap().id;
    let claude = fake_claude(&root);
    let core = AssistantCore::new(manager, None, AssistantOptions { claude: Some(claude), codex: Some("/nonexistent/codex".into()), mcp_binary: Some(env!("CARGO_BIN_EXE_studio-mcp").into()), socket: Some(format!("/tmp/pe2e-{}.sock", std::process::id()).into()), strict_mcp: true, ..Default::default() });

    let e2e = E2eCore::new(&repo, &root.join("e2e-data"), None);
    e2e.set_drafter(Some(Arc::new(AssistantDrafter { core, project, workspace: "main".into(), provider: ProviderKind::ClaudeCode, model: None, timeout: Duration::from_secs(60) })));

    // The first answer has a sentence the compiler cannot map; one repair ask fixes it.
    let d = e2e.draft(&DraftSource::Criteria { text: "As a user I can add a panda: a dialog opens, I type a name and it is listed.".into() }, "shop").unwrap();
    assert_eq!(d.asks, 2, "{d:?}");
    assert!(d.issues.is_empty(), "{:?}", d.issues);
    assert_eq!(d.plan.id, "shop/add-a-panda");
    assert_eq!(d.plan.start, Start::State { id: "home".into() });
    assert_eq!(d.plan.steps[2].sentence, "Click Save");
    let log = std::fs::read_to_string(root.join("calls.log")).unwrap();
    assert!(log.contains("acceptance") || log.contains("As a user I can add a panda"), "the criteria are in the prompt");
    assert!(log.contains("previous answer had problems") && log.contains("Make everything shiny"));
    // Saving the draft compiles it with the ordinary compiler.
    let saved = e2e.create_plan("shop", &d.plan.title, &d.plan.description, d.plan.start.clone(), d.plan.tags.clone(), d.plan.steps.iter().map(|s| s.sentence.clone()).collect()).unwrap();
    assert!(e2e.steps(&saved.id).unwrap().iter().all(|s| !s.needs_ai));

    // One sentence the compiler does not know, written by the assistant and checked.
    let mut p = e2e.plan(&saved.id).unwrap();
    p.steps[2].sentence = "Double-click Add".into();
    e2e.save_plan(p, None).unwrap();
    assert!(e2e.steps(&saved.id).unwrap()[2].needs_ai);
    let c = e2e.compile_with_ai(&saved.id, 3).unwrap();
    assert_eq!(c.lines, ["await page.getByRole('button', { name: 'Add' }).dblclick();"]);
    let v = e2e.steps(&saved.id).unwrap();
    assert!(!v[2].needs_ai && v[2].code[0].contains("dblclick"));
    assert_eq!(v[2].state, pyro_studio::e2e::spec::SyncState::InSync);
    let _ = std::fs::remove_dir_all(&root);
}
