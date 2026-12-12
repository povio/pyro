//! AI drafting: a plan from a description, a ticket's acceptance criteria, a flow or a demo; and
//! one sentence the compiler cannot map, written as code. Both go through the assistant as a
//! read-only thread with a strict prompt and a JSON answer, and both are validated with the
//! same compiler and TypeScript check as hand-written sentences before anything is saved.
//! A flow can also be drafted without AI ([`plan_from_flow`]).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::compile::{check_code, parse_sentence, CompileStatus, CompiledStep};
use super::plan::{Plan, PlanStep, Start};
use crate::assistant::thread::{AskContext, MessageRole, PermissionMode, ProviderKind, ThreadStatus};
use crate::assistant::AssistantCore;
use crate::flows::model::{Action, Flow};
use crate::states::model::Target;

/// Asks an assistant one question and returns its answer text.
pub trait Drafter: Send + Sync {
    fn complete(&self, prompt: &str) -> Result<String, String>;
}

/// The assistant module as a drafter: a read-only thread in a workspace; the answer is the
/// thread's assistant text of that turn.
pub struct AssistantDrafter {
    pub core: Arc<AssistantCore>,
    pub project: String,
    pub workspace: String,
    pub provider: ProviderKind,
    pub model: Option<String>,
    pub timeout: Duration,
}

impl Drafter for AssistantDrafter {
    fn complete(&self, prompt: &str) -> Result<String, String> {
        let t = self.core.create_thread(&self.project, &self.workspace, self.provider, Some("E2E draft".into()), PermissionMode::ReadOnly, self.model.clone()).map_err(|e| e.to_string())?;
        self.core.ask(&t.id, prompt, AskContext { note: Some("Answer with the JSON object only.".into()), ..Default::default() }).map_err(|e| e.to_string())?;
        let end = Instant::now() + self.timeout;
        loop {
            std::thread::sleep(Duration::from_millis(30));
            let info = self.core.thread(&t.id).map_err(|e| e.to_string())?;
            if !self.core.is_running(&t.id) && info.status != ThreadStatus::Running {
                if info.status == ThreadStatus::Failed {
                    return Err(info.error.unwrap_or_else(|| "the assistant failed".into()));
                }
                let last_user = info.messages.iter().rposition(|m| m.role == MessageRole::User).unwrap_or(0);
                let text: String = info.messages[last_user..].iter().filter(|m| m.role == MessageRole::Assistant).map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n");
                return if text.trim().is_empty() { Err(info.error.unwrap_or_else(|| "the assistant answered nothing".into())) } else { Ok(text) };
            }
            if Instant::now() > end {
                self.core.stop(&t.id);
                return Err("the assistant took too long".into());
            }
        }
    }
}

/// What to draft from.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum DraftSource {
    /// A few words about what to test.
    Description { text: String },
    /// A ticket's acceptance criteria.
    Criteria { text: String },
    Flow { id: String },
    Demo { id: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct DraftIssue {
    pub step: u32,
    pub sentence: String,
    pub reason: String,
}

/// A drafted plan (not saved) and what is still wrong with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Draft {
    pub plan: Plan,
    /// Sentences the compiler cannot map, after the assistant was asked once to fix them.
    pub issues: Vec<DraftIssue>,
    /// Asks made (1, or 2 after a repair).
    pub asks: u32,
}

pub const SHAPES: &str = r#"Every step is ONE sentence of exactly one of these shapes (names are what a user sees on screen):
- Go to /route
- Click <name>   (also: Click the <name> button, Hover <name>)
- Fill <value> into <field>
- Choose <option> in <field>   |   Choose <option>
- Check <name>   |   Uncheck <name>
- Press <key>   (Enter, Escape, Tab, ArrowDown, Control+k ...)
- Wait for <text>
- See <text>   |   Expect <name> is visible|hidden|disabled|enabled|checked|unchecked   |   Expect <field> has value <v>   |   Expect <name> has text <v>
- The URL is /route
- Take a screenshot
Put what must be true after a step in its "expect" list, using the See / Expect shapes."#;

const SCHEMA: &str = r#"{"title": string, "description": string, "start": {"kind": "state"|"route"|"none", "value": string, "profile": string|null}, "tags": [string], "steps": [{"sentence": string, "expect": [string]}]}"#;

fn context_of(worktree: &Path, source: &DraftSource) -> Result<(String, String), String> {
    let states = crate::states::Store::open(worktree).list().iter().map(|s| format!("{} ({})", s.id, s.name)).collect::<Vec<_>>().join(", ");
    let (kind, body) = match source {
        DraftSource::Description { text } => ("Describe a test for", text.clone()),
        DraftSource::Criteria { text } => ("Write the test that proves these acceptance criteria", text.clone()),
        DraftSource::Flow { id } => {
            let f = crate::flows::FlowStore::open(worktree).get(id).ok_or_else(|| format!("no flow {id}"))?;
            ("Turn this recorded flow into a test", serde_json::to_string_pretty(&f).unwrap_or_default())
        }
        DraftSource::Demo { id } => {
            let p = worktree.join(".pyro-studio/demos").join(format!("{id}.ts"));
            ("Turn this demo into a test", std::fs::read_to_string(&p).map_err(|e| format!("no demo {id}: {e}"))?)
        }
    };
    Ok((format!("{kind}:\n\n{body}"), states))
}

pub fn draft_prompt(worktree: &Path, source: &DraftSource) -> Result<String, String> {
    let (ask, states) = context_of(worktree, source)?;
    Ok(format!(
        "You write end-to-end test plans for a web app, in plain words. Do not edit files and do not run anything.\n\n{ask}\n\nStates the test may start from: {}\n\n{SHAPES}\n\nAnswer with ONE JSON object and nothing else, exactly this shape:\n{SCHEMA}\n\"start.kind\" is \"state\" (value: one of the State ids above), \"route\" (value: a route like /items; \"profile\": a saved sign-in such as \"starter\" or null) or \"none\". Keep the steps few and concrete.",
        if states.is_empty() { "(none yet)" } else { &states }
    ))
}

#[derive(Deserialize)]
struct DraftJson {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    start: Option<StartJson>,
    #[serde(default)]
    tags: Vec<String>,
    steps: Vec<StepJson>,
}

#[derive(Deserialize)]
struct StartJson {
    kind: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    profile: Option<String>,
}

#[derive(Deserialize)]
struct StepJson {
    sentence: String,
    #[serde(default)]
    expect: Vec<String>,
}

/// The JSON object in an answer (fenced or bare).
pub fn extract_json(text: &str) -> Option<&str> {
    let a = text.find('{')?;
    let b = text.rfind('}')?;
    (b > a).then(|| &text[a..=b])
}

fn parse_draft(id: &str, answer: &str) -> Result<Plan, String> {
    let j = extract_json(answer).ok_or("the answer has no JSON object")?;
    let d: DraftJson = serde_json::from_str(j).map_err(|e| format!("the answer does not match the schema: {e}"))?;
    if d.title.trim().is_empty() {
        return Err("the plan has no title".into());
    }
    if d.steps.is_empty() || d.steps.len() > 60 {
        return Err("the plan needs between 1 and 60 steps".into());
    }
    let mut p = Plan::new(id, d.title.trim());
    p.description = d.description.trim().to_owned();
    p.tags = d.tags.into_iter().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
    p.start = match d.start {
        Some(StartJson { kind, value, profile }) => match kind.as_str() {
            "state" if !value.trim().is_empty() => Start::State { id: value.trim().to_owned() },
            "route" => Start::Route { route: if value.trim().is_empty() { "/".into() } else { value.trim().to_owned() }, profile: profile.filter(|x| !x.trim().is_empty()) },
            _ => Start::None,
        },
        None => Start::None,
    };
    p.steps = d.steps.into_iter().map(|s| PlanStep { sentence: s.sentence.trim().to_owned(), expect: s.expect.into_iter().map(|e| e.trim().to_owned()).filter(|e| !e.is_empty()).collect() }).collect();
    if p.steps.iter().any(|s| s.sentence.is_empty()) {
        return Err("a step has no sentence".into());
    }
    Ok(p)
}

fn issues_of(p: &Plan) -> Vec<DraftIssue> {
    let mut v = Vec::new();
    for (i, s) in p.steps.iter().enumerate() {
        if let Err(reason) = parse_sentence(&s.sentence) {
            v.push(DraftIssue { step: i as u32 + 1, sentence: s.sentence.clone(), reason });
        }
        for e in &s.expect {
            if let Err(reason) = parse_sentence(&format!("See {}", e.trim_start_matches("See ").trim_start_matches("see "))) {
                v.push(DraftIssue { step: i as u32 + 1, sentence: e.clone(), reason });
            }
        }
    }
    v
}

/// Drafts a plan with `id`. One repair ask is made when the answer is unusable or has
/// sentences the compiler refuses.
pub fn draft(drafter: &dyn Drafter, worktree: &Path, source: &DraftSource, id: &str) -> Result<Draft, String> {
    let prompt = draft_prompt(worktree, source)?;
    let mut asks = 1;
    let first = drafter.complete(&prompt)?;
    let mut parsed = parse_draft(id, &first);
    let problems = match &parsed {
        Ok(p) => issues_of(p).iter().map(|i| format!("step {} \"{}\": {}", i.step, i.sentence, i.reason)).collect::<Vec<_>>(),
        Err(e) => vec![e.clone()],
    };
    if !problems.is_empty() {
        asks = 2;
        let repair = format!("{prompt}\n\nYour previous answer had problems:\n- {}\n\nAnswer again with the corrected JSON object only.", problems.join("\n- "));
        if let Ok(second) = drafter.complete(&repair) {
            if let Ok(p) = parse_draft(id, &second) {
                if parsed.is_err() || issues_of(&p).len() <= issues_of(parsed.as_ref().unwrap()).len() {
                    parsed = Ok(p);
                }
            }
        }
    }
    let mut plan = parsed?;
    plan.hoist_start();
    let issues = issues_of(&plan);
    Ok(Draft { plan, issues, asks })
}

/// One sentence to code through the assistant, checked like any step code.
pub fn compile_with_ai(drafter: &dyn Drafter, sentence: &str, page_note: &str) -> Result<CompiledStep, String> {
    let prompt = format!(
        "You write one step of a Playwright test (TypeScript; `page`, `context` and `expect` exist). Do not edit files and do not run anything.\n\nSentence: {sentence}\n{page_note}\n\nRules: only statements that start with `await page.`, `await expect(` or `expect(`; prefer getByRole with a name, then getByLabel, getByPlaceholder, getByText, getByTestId; no imports, no require, no process, no loops that never end.\n\nAnswer with ONE JSON object and nothing else: {{\"lines\": [string], \"explanation\": string}}"
    );
    let mut last_err = String::new();
    for attempt in 0..2 {
        let p = if attempt == 0 { prompt.clone() } else { format!("{prompt}\n\nYour previous answer was refused: {last_err}\nAnswer again.") };
        let answer = drafter.complete(&p)?;
        #[derive(Deserialize)]
        struct R {
            lines: Vec<String>,
            #[serde(default)]
            explanation: String,
        }
        let r: Result<R, String> = extract_json(&answer).ok_or_else(|| "no JSON object".to_owned()).and_then(|j| serde_json::from_str(j).map_err(|e| e.to_string()));
        match r {
            Ok(r) => match check_code(&r.lines) {
                Ok(()) => return Ok(CompiledStep { sentence: sentence.to_owned(), lines: r.lines.into_iter().map(|l| l.trim().to_owned()).collect(), status: CompileStatus::Unresolved, note: Some(format!("written by the assistant: {}", r.explanation)) }),
                Err(e) => last_err = e,
            },
            Err(e) => last_err = e,
        }
    }
    Err(format!("the assistant's code was refused: {last_err}"))
}

fn name_of(t: &Target) -> String {
    match (&t.role, &t.name) {
        (Some(r), Some(n)) if matches!(r.as_str(), "button" | "link" | "checkbox" | "radio" | "tab") => format!("the {n} {r}"),
        (_, Some(n)) => format!("\"{n}\""),
        _ => t.label.clone().or_else(|| t.text.clone()).or_else(|| t.css.as_ref().and_then(|c| c.strip_prefix("[placeholder=\"").and_then(|r| r.strip_suffix("\"]")).map(str::to_owned))).or_else(|| t.test_id.clone()).map(|n| format!("\"{n}\"")).unwrap_or_else(|| "the element".into()),
    }
}

/// A plan from a recorded flow, without AI: its start State, then one sentence per link.
pub fn plan_from_flow(flow: &Flow, id: &str) -> Plan {
    let mut p = Plan::new(id, &flow.name);
    p.description = if flow.notes.is_empty() { format!("From the flow \"{}\".", flow.name) } else { flow.notes.clone() };
    if !flow.start.is_empty() {
        p.start = Start::State { id: flow.start.clone() };
    }
    for l in &flow.links {
        let n = name_of(&l.element);
        let s = match l.action {
            Action::Click => format!("Click {n}"),
            Action::Hover => format!("Hover {n}"),
            Action::Fill => format!("Fill \"{}\" into {n}", l.value.clone().unwrap_or_default()),
            Action::Check => format!("Check {n}"),
            Action::Uncheck => format!("Uncheck {n}"),
            Action::Press => format!("Press {}", l.value.clone().unwrap_or_else(|| "Enter".into())),
            Action::Submit => "Press Enter".into(),
        };
        p.steps.push(PlanStep { sentence: s, expect: vec![] });
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake(Mutex<Vec<String>>, Mutex<Vec<String>>);

    impl Drafter for Fake {
        fn complete(&self, prompt: &str) -> Result<String, String> {
            self.1.lock().unwrap().push(prompt.to_owned());
            let mut q = self.0.lock().unwrap();
            if q.is_empty() { Err("no more answers".into()) } else { Ok(q.remove(0)) }
        }
    }

    fn fake(answers: &[&str]) -> Fake {
        Fake(Mutex::new(answers.iter().map(|s| (*s).to_owned()).collect()), Mutex::new(vec![]))
    }

    const GOOD: &str = "Here you go:\n```json\n{\"title\":\"Add a panda\",\"description\":\"d\",\"start\":{\"kind\":\"state\",\"value\":\"home\",\"profile\":null},\"tags\":[\"smoke\"],\"steps\":[{\"sentence\":\"Click Add\",\"expect\":[]},{\"sentence\":\"Fill Bamboo into Name\",\"expect\":[\"See Bamboo\"]}]}\n```";
    const BAD: &str = "{\"title\":\"T\",\"steps\":[{\"sentence\":\"Make it so\",\"expect\":[]}]}";

    #[test]
    fn a_good_answer_becomes_a_plan() {
        let f = fake(&[GOOD]);
        let d = draft(&f, Path::new("/nonexistent"), &DraftSource::Description { text: "add a panda".into() }, "shop/add").unwrap();
        assert_eq!(d.asks, 1);
        assert!(d.issues.is_empty());
        assert_eq!(d.plan.start, Start::State { id: "home".into() });
        assert_eq!(d.plan.steps[1].expect, ["See Bamboo"]);
        let p = f.1.lock().unwrap()[0].clone();
        assert!(p.contains("add a panda") && p.contains("Fill <value> into <field>") && p.contains("\"start\""), "{p}");
    }

    #[test]
    fn an_answer_with_unmappable_sentences_is_asked_again_once() {
        let f = fake(&[BAD, GOOD]);
        let d = draft(&f, Path::new("/nonexistent"), &DraftSource::Criteria { text: "x".into() }, "a").unwrap();
        assert_eq!(d.asks, 2);
        assert!(d.issues.is_empty());
        assert!(f.1.lock().unwrap()[1].contains("Make it so"));
        // Still wrong after the repair: reported, not hidden.
        let f = fake(&[BAD, BAD]);
        let d = draft(&f, Path::new("/nonexistent"), &DraftSource::Criteria { text: "x".into() }, "a").unwrap();
        assert_eq!(d.issues.len(), 1);
        assert_eq!(d.issues[0].step, 1);
        // Not JSON at all: an error.
        assert!(draft(&fake(&["sorry", "no"]), Path::new("/nonexistent"), &DraftSource::Criteria { text: "x".into() }, "a").is_err());
    }

    #[test]
    fn ai_code_is_checked_like_any_step() {
        let ok = fake(&["{\"lines\":[\"await page.getByRole('button', { name: 'Add' }).dblclick();\"],\"explanation\":\"double click\"}"]);
        let c = compile_with_ai(&ok, "Double-click Add", "").unwrap();
        assert_eq!(c.lines.len(), 1);
        let evil = fake(&["{\"lines\":[\"process.exit(1);\"],\"explanation\":\"x\"}", "{\"lines\":[\"await page.getByText('x'.click();\"],\"explanation\":\"x\"}"]);
        let e = compile_with_ai(&evil, "x", "").unwrap_err();
        assert!(e.contains("refused"), "{e}");
        assert!(evil.1.lock().unwrap()[1].contains("previous answer was refused"));
    }

    #[test]
    fn a_flow_becomes_a_plan_without_ai() {
        use crate::flows::model::Link;
        let mut flow = Flow::new("add-item", "Add an item");
        flow.start = "home".into();
        flow.add_link(Link { from: "home".into(), to: "done".into(), element: Target { role: Some("button".into()), name: Some("Add".into()), ..Target::default() }, ..Link::default() });
        let p = plan_from_flow(&flow, "flows/add-item");
        assert_eq!(p.start, Start::State { id: "home".into() });
        assert_eq!(p.steps[0].sentence, "Click the Add button");
        assert!(parse_sentence(&p.steps[0].sentence).is_ok());
    }
}
