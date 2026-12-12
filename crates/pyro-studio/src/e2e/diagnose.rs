//! Why a step failed, in plain words, from the evidence a run recorded, and three ways to fix it
//! as data the UI offers: *Update test* (a concrete patch), *Fix the app instead* (an assistant
//! ask to run as a variant), *Mark flaky* (a tag in the plan and a retry policy in the spec).
//!
//! The evidence: the failing step's error and locator, the page's interactive elements at the
//! moment of failure (`step-N.a11y.json`), the step's network and console timeline, and the
//! repository's history. A locator that matches nothing is compared with the page: the same role
//! with a similar name, the same text under another role, the same test id on another element.
//! The commit that changed the old name is found with `git log -S` on the working tree and
//! history; when it cannot be tied to the new name it is said to be a guess.

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::plan::Plan;
use super::recording::{NetEvent, RecordedRun, StepRecord, StepStatus, Timeline};
use crate::flows::export::ts_str;

/// One interactive element or heading of the page at the moment of the step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Element {
    pub tag: String,
    pub role: Option<String>,
    pub name: String,
    pub text: String,
    pub testid: Option<String>,
    pub placeholder: Option<String>,
    pub label: Option<String>,
    pub visible: bool,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum CauseKind {
    /// The element is there under another name.
    Renamed,
    /// The element is there as another kind of element.
    RoleChanged,
    /// The element is on the page but not visible or not enabled.
    NotInteractable,
    /// Nothing like it is on the page.
    Missing,
    /// More than one element matches.
    Ambiguous,
    /// A check saw another value than expected.
    AssertionMismatch,
    /// Waited for a network call that did not come back.
    Timeout,
    /// The app logged an error at that step.
    ConsoleError,
    Navigation,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Candidate {
    pub role: Option<String>,
    pub name: String,
    pub text: String,
    pub testid: Option<String>,
    pub similarity: f64,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct CommitGuess {
    pub sha: Option<String>,
    pub subject: Option<String>,
    /// True when the commit's change contains both the old and the new name.
    pub certain: bool,
    pub note: String,
}

/// A concrete patch to the plan sentence and the step's code.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct UpdateTest {
    pub plan: String,
    pub step: u32,
    pub old_sentence: String,
    pub new_sentence: String,
    pub old_code: Vec<String>,
    pub new_code: Vec<String>,
    pub description: String,
}

/// An assistant ask to run as a variant (`Assistant.ask_as_variant`), evidence included.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct AppFixAsk {
    pub title: String,
    pub text: String,
    /// For `AskContext.note`: the evidence.
    pub note: String,
    pub route: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct MarkFlaky {
    pub plan: String,
    pub reason: String,
    pub retries: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Diagnosis {
    pub plan: String,
    pub run: String,
    pub size: String,
    pub step: u32,
    pub sentence: String,
    pub kind: CauseKind,
    /// The cause, in a sentence or two.
    pub summary: String,
    /// What it was built from, one fact per line.
    pub evidence: Vec<String>,
    pub candidate: Option<Candidate>,
    pub commit: Option<CommitGuess>,
    pub update_test: Option<UpdateTest>,
    pub fix_app: Option<AppFixAsk>,
    pub mark_flaky: Option<MarkFlaky>,
}

// ───────────────────────────── locators ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loc {
    Role { role: String, name: Option<String> },
    Label(String),
    Text(String),
    Placeholder(String),
    TestId(String),
    Css(String),
}

fn lit(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let q = s.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let mut out = String::new();
    let mut it = s[1..].char_indices();
    while let Some((i, c)) = it.next() {
        if c == '\\' {
            if let Some((_, n)) = it.next() {
                out.push(match n {
                    'n' => '\n',
                    o => o,
                });
            }
        } else if c == q {
            return Some((out, &s[1 + i + 1..]));
        } else {
            out.push(c);
        }
    }
    None
}

/// The locator in `code` (`page.getByRole('button', { name: 'Add' }).click()`, or a message's `getByText('x')`).
pub fn parse_locator(code: &str) -> Option<Loc> {
    let find = |m: &str| code.find(m).map(|i| &code[i + m.len()..]);
    if let Some(r) = find("getByRole(") {
        let (role, rest) = lit(r)?;
        let name = rest.find("name:").and_then(|i| lit(&rest[i + 5..])).map(|x| x.0);
        return Some(Loc::Role { role, name });
    }
    if let Some(r) = find("getByLabel(") {
        return lit(r).map(|x| Loc::Label(x.0));
    }
    if let Some(r) = find("getByPlaceholder(") {
        return lit(r).map(|x| Loc::Placeholder(x.0));
    }
    if let Some(r) = find("getByTestId(") {
        return lit(r).map(|x| Loc::TestId(x.0));
    }
    if let Some(r) = find("getByText(") {
        return lit(r).map(|x| Loc::Text(x.0));
    }
    find("locator(").and_then(lit).map(|x| Loc::Css(x.0))
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// 0..1: how alike two names are (edit distance, and shared or contained words).
pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let (x, y): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=y.len()).collect();
    for i in 1..=x.len() {
        let mut cur = vec![i];
        for j in 1..=y.len() {
            cur.push((prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + usize::from(x[i - 1] != y[j - 1])));
        }
        prev = cur;
    }
    let lev = 1.0 - prev[y.len()] as f64 / x.len().max(y.len()) as f64;
    let contained = if a.contains(&b) || b.contains(&a) { 0.7 } else { 0.0 };
    let wa: Vec<&str> = a.split(' ').collect();
    let wb: Vec<&str> = b.split(' ').collect();
    let shared = wa.iter().filter(|w| wb.contains(w)).count() as f64 / wa.len().max(wb.len()) as f64;
    lev.max(contained).max(shared * 0.9)
}

// ───────────────────────────── git ─────────────────────────────

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git").current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The change that renamed `old` to `new`: uncommitted first, then history (`git log -S`).
pub fn find_commit(repo: &Path, old: &str, new: &str) -> Option<CommitGuess> {
    const EXCLUDE: [&str; 3] = [":(exclude)tests/e2e", ":(exclude).pyro-studio", ":(exclude)*.plan.md"];
    let pattern: String = old.chars().flat_map(|c| if "\\.^$*+?()[]{}|".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    let mut args = vec!["diff", "HEAD", "-G", pattern.as_str(), "--"];
    args.push(".");
    args.extend(EXCLUDE);
    if let Some(d) = git(repo, &args) {
        if d.contains(old) && d.contains(new) {
            return Some(CommitGuess { sha: None, subject: None, certain: true, note: "an uncommitted change in the working tree".into() });
        }
    }
    let mut args = vec!["log", "-G", pattern.as_str(), "--format=%H%x1f%s", "-n", "30", "--", "."];
    args.extend(EXCLUDE);
    let log = git(repo, &args)?;
    let commits: Vec<(String, String)> = log.lines().filter_map(|l| l.split_once('\u{1f}')).map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
    for (sha, subject) in &commits {
        let mut a = vec!["show", "--format=", sha.as_str(), "--", "."];
        a.extend(EXCLUDE);
        if git(repo, &a).is_some_and(|d| d.contains(new)) {
            return Some(CommitGuess { sha: Some(sha.clone()), subject: Some(subject.clone()), certain: true, note: format!("it removed \"{old}\" and added \"{new}\"") });
        }
    }
    commits.into_iter().next().map(|(sha, subject)| CommitGuess { sha: Some(sha), subject: Some(subject), certain: false, note: format!("a guess: the latest change that touched \"{old}\"; it does not contain \"{new}\"") })
}

// ───────────────────────────── the diagnosis ─────────────────────────────

pub struct Input<'a> {
    pub plan: &'a Plan,
    pub run_id: &'a str,
    pub recorded: &'a RecordedRun,
    pub step: &'a StepRecord,
    /// The failing step's code in the spec.
    pub code: &'a [String],
    pub elements: &'a [Element],
    /// The page at the same step in the last run of this plan that passed, when there is one.
    pub baseline: Option<&'a [Element]>,
    pub timeline: &'a Timeline,
    /// The workspace's repository, for the commit lookup.
    pub repo: Option<&'a Path>,
    /// How many of the last runs of this plan failed, out of how many (for the flaky fix).
    pub failures: (u32, u32),
}

fn after<'a>(s: &'a str, label: &str) -> Option<&'a str> {
    s.lines().find_map(|l| l.trim().strip_prefix(label)).map(str::trim)
}

fn replace_ci(hay: &str, from: &str, to: &str) -> Option<String> {
    let i = hay.to_lowercase().find(&from.to_lowercase())?;
    if !hay.is_char_boundary(i) || !hay.is_char_boundary(i + from.len()) {
        return None;
    }
    Some(format!("{}{}{}", &hay[..i], to, &hay[i + from.len()..]))
}

fn nearest(loc: &Loc, els: &[Element], baseline: Option<&[Element]>) -> Option<Candidate> {
    let mut best: Option<Candidate> = None;
    // What the last passing run had that this page does not, and the other way round.
    if let (Loc::Role { role, name: Some(name) }, Some(base)) = (loc, baseline) {
        let had = base.iter().any(|b| b.role.as_deref() == Some(role) && norm(&b.name).contains(&norm(name)));
        if had {
            let new: Vec<&Element> = els.iter().filter(|e| e.role.as_deref() == Some(role) && e.visible && !base.iter().any(|b| b.role == e.role && norm(&b.name) == norm(&e.name))).collect();
            if let Some(e) = new.iter().max_by(|a, b| similarity(name, &a.name).total_cmp(&similarity(name, &b.name))) {
                best = Some(Candidate { role: e.role.clone(), name: e.name.clone(), text: e.text.clone(), testid: e.testid.clone(), similarity: 0.85, why: format!("it appeared where the last passing run had \"{name}\" (the same kind of element, new name)") });
            }
        }
    }
    if best.is_some() {
        return best;
    }
    let mut offer = |e: &Element, sim: f64, why: String| {
        if best.as_ref().is_none_or(|b| sim > b.similarity) {
            best = Some(Candidate { role: e.role.clone(), name: e.name.clone(), text: e.text.clone(), testid: e.testid.clone(), similarity: sim, why });
        }
    };
    match loc {
        Loc::Role { role, name } => {
            let name = name.clone().unwrap_or_default();
            for e in els {
                if e.role.as_deref() == Some(role) && !name.is_empty() {
                    let s = similarity(&name, &e.name);
                    if s >= 0.34 && norm(&e.name) != norm(&name) {
                        offer(e, s, format!("the same kind of element ({role}) with a similar name"));
                    }
                }
                if e.role.as_deref() != Some(role) && !name.is_empty() && (norm(&e.name).contains(&norm(&name)) || norm(&e.text) == norm(&name)) {
                    offer(e, 0.9, format!("the same name, but as a {} instead of a {role}", e.role.as_deref().unwrap_or(&e.tag)));
                }
            }
        }
        Loc::Label(t) | Loc::Placeholder(t) | Loc::Text(t) => {
            for e in els {
                for cand in [&e.name, &e.text, &e.label.clone().unwrap_or_default(), &e.placeholder.clone().unwrap_or_default()] {
                    let s = similarity(t, cand);
                    if s >= 0.4 && norm(cand) != norm(t) {
                        offer(e, s, "an element with similar text".into());
                    }
                }
            }
        }
        Loc::TestId(id) => {
            for e in els {
                if e.testid.as_deref() == Some(id) {
                    offer(e, 1.0, format!("the test id \"{id}\" is now on another element"));
                }
            }
        }
        Loc::Css(_) => {}
    }
    best
}

/// Does `loc` still match something, and is it usable? `Some(element)` when it does.
fn exact<'a>(loc: &Loc, els: &'a [Element]) -> Vec<&'a Element> {
    els.iter()
        .filter(|e| match loc {
            Loc::Role { role, name } => e.role.as_deref() == Some(role) && name.as_ref().is_none_or(|n| norm(&e.name).contains(&norm(n))),
            Loc::Label(t) => e.label.as_deref().is_some_and(|l| norm(l).contains(&norm(t))),
            Loc::Placeholder(t) => e.placeholder.as_deref() == Some(t),
            Loc::Text(t) => norm(&e.text).contains(&norm(t)) || norm(&e.name).contains(&norm(t)),
            Loc::TestId(t) => e.testid.as_deref() == Some(t),
            Loc::Css(_) => false,
        })
        .collect()
}

fn old_value(loc: &Loc) -> Option<&str> {
    match loc {
        Loc::Role { name, .. } => name.as_deref(),
        Loc::Label(t) | Loc::Text(t) | Loc::Placeholder(t) | Loc::TestId(t) => Some(t),
        Loc::Css(_) => None,
    }
}

fn pending(tl: &Timeline, step: u32) -> Option<&NetEvent> {
    tl.network.iter().filter(|e| e.step == step).find(|e| e.status.is_none() && e.failed.is_none() || e.failed.is_some() || e.status.is_some_and(|s| s >= 400)).filter(|e| e.resource_type != "image" || e.failed.is_some())
}

pub fn diagnose(i: &Input) -> Diagnosis {
    let s = i.step;
    let err = s.error.clone().unwrap_or_default();
    let mut evidence = Vec::new();
    evidence.push(format!("Step {} \"{}\" failed on {} at {}.", s.n, s.sentence, i.recorded.size, s.url.clone().unwrap_or_default()));
    if let Some(first) = err.lines().find(|l| !l.trim().is_empty()) {
        evidence.push(format!("Error: {}", first.trim()));
    }
    let loc = i.code.iter().find_map(|l| super::run::locator_of(l)).and_then(|l| parse_locator(&l)).or_else(|| s.locator.as_deref().and_then(parse_locator)).or_else(|| s.failure.as_ref().and_then(|f| f.locator.as_deref()).and_then(parse_locator));
    let mut d = Diagnosis {
        plan: i.plan.id.clone(),
        run: i.run_id.to_owned(),
        size: i.recorded.size.clone(),
        step: s.n,
        sentence: s.sentence.clone(),
        kind: CauseKind::Unknown,
        summary: String::new(),
        evidence: vec![],
        candidate: None,
        commit: None,
        update_test: None,
        fix_app: None,
        mark_flaky: Some(MarkFlaky { plan: i.plan.id.clone(), reason: format!("failed {} of its last {} runs", i.failures.0.max(1), i.failures.1.max(1)), retries: 2 }),
    };
    let console: Vec<_> = i.timeline.console.iter().filter(|c| c.step == s.n && (c.level == "error" || c.level == "pageerror")).collect();
    for c in &console {
        evidence.push(format!("Console {}: {}", c.level, c.text));
    }
    let timed_out = err.contains("Timeout") || err.contains("waiting for") || err.contains("did not show up");
    let expected = after(&err, "Expected:").map(str::to_owned);
    let received = after(&err, "Received:").map(str::to_owned);
    let strict = err.contains("strict mode violation");

    if strict {
        d.kind = CauseKind::Ambiguous;
        let n = loc.as_ref().map_or(0, |l| exact(l, i.elements).len());
        d.summary = format!("\"{}\" matches more than one element on the page{}. Name it more precisely.", loc.as_ref().and_then(old_value).unwrap_or(&s.sentence), if n > 1 { format!(" ({n} here)") } else { String::new() });
    } else if let (Some(e), Some(r), true) = (&expected, &received, loc.as_ref().is_none_or(|l| !exact(l, i.elements).is_empty()) && !matches!(received.as_deref(), Some("hidden") | Some("\"hidden\""))) {
        d.kind = CauseKind::AssertionMismatch;
        d.summary = format!("The page showed {r} where the test expected {e}.");
        evidence.push(format!("Expected: {e}"));
        evidence.push(format!("Received: {r}"));
    } else if let Some(l) = loc.as_ref().filter(|_| timed_out || err.contains("not found") || err.contains("no element") || err.contains("Locator:") || expected.is_some()) {
        let hits = exact(l, i.elements);
        let hidden = hits.iter().all(|e| !e.visible || e.disabled) && !hits.is_empty();
        if !hits.is_empty() && matches!(expected.as_deref(), Some(e) if e.contains("visible") || e.contains("hidden") || e.contains("enabled")) || hidden {
            let e = hits[0];
            d.kind = CauseKind::NotInteractable;
            d.summary = format!("The element is on the page but is {}.", if !e.visible { "not visible" } else if e.disabled { "disabled" } else { "not in the state the step expects" });
            evidence.push(format!("Found {} \"{}\": visible {}, disabled {}.", e.role.as_deref().unwrap_or(&e.tag), e.name, e.visible, e.disabled));
        } else if hits.is_empty() {
            let old = old_value(l).map(str::to_owned);
            match nearest(l, i.elements, i.baseline) {
                Some(c) => {
                    let (old_s, new_s) = (old.clone().unwrap_or_default(), c.name.clone());
                    d.kind = if c.why.contains("instead of a") { CauseKind::RoleChanged } else { CauseKind::Renamed };
                    let what = match l {
                        Loc::Role { role, .. } => role.clone(),
                        Loc::Label(_) => "field".into(),
                        Loc::Placeholder(_) => "field".into(),
                        Loc::TestId(_) => "element".into(),
                        _ => "text".into(),
                    };
                    d.summary = match (&d.kind, l) {
                        (CauseKind::RoleChanged, Loc::Role { role, .. }) => format!("\"{old_s}\" is now a {} instead of a {role}.", c.role.clone().unwrap_or_else(|| "different element".into())),
                        (_, Loc::TestId(id)) => format!("The test id \"{id}\" moved to another element: {} \"{}\".", c.role.clone().unwrap_or_default(), c.name),
                        _ => if c.why.contains("last passing run") { format!("The {what} \"{old_s}\" is now called \"{new_s}\".") } else { format!("The {what} \"{old_s}\" is now called \"{new_s}\" ({}% alike).", (c.similarity * 100.0).round() as u32) },
                    };
                    evidence.push(format!("No element matches {}.", old.as_deref().map(|o| format!("\"{o}\"")).unwrap_or_default()));
                    evidence.push(format!("Nearest on the page: {} \"{}\": {}.", c.role.clone().unwrap_or_else(|| "element".into()), c.name, c.why));
                    if let (Some(repo), Some(o)) = (i.repo, old.as_deref()) {
                        let key = if matches!(l, Loc::TestId(_)) { c.testid.clone().unwrap_or(new_s.clone()) } else { new_s.clone() };
                        d.commit = find_commit(repo, o, &key);
                        match &d.commit {
                            Some(cg) => {
                                evidence.push(format!("Source change: {}{}.", cg.sha.as_ref().map(|s| format!("{} {} - ", &s[..s.len().min(9)], cg.subject.clone().unwrap_or_default())).unwrap_or_default(), cg.note));
                                d.summary.push_str(&match (&cg.sha, cg.certain) {
                                    (Some(sha), true) => format!(" It changed in the save {}{}.", &sha[..sha.len().min(9)], cg.subject.as_deref().filter(|t| !t.is_empty()).map(|t| format!(" \u{2014} {t}")).unwrap_or_default()),
                                    (Some(sha), false) => format!(" Likely the save {}{} (a guess).", &sha[..sha.len().min(9)], cg.subject.as_deref().filter(|t| !t.is_empty()).map(|t| format!(" \u{2014} {t}")).unwrap_or_default()),
                                    (None, _) => " It changed in your unsaved work.".into(),
                                });
                            }
                            None => d.summary.push_str(" The change could not be tied to a save."),
                        }
                    }
                    // Update test: the sentence and the code.
                    if let Some(o) = old.as_deref().filter(|_| d.kind == CauseKind::Renamed || matches!(l, Loc::Role { .. })) {
                        let new_name = if d.kind == CauseKind::Renamed { c.name.clone() } else { o.to_owned() };
                        let new_sentence = replace_ci(&s.sentence, o, &new_name).unwrap_or_else(|| s.sentence.clone());
                        let swap = |line: &str| -> String {
                            let mut t = line.replace(&ts_str(o), &ts_str(&new_name));
                            if d.kind == CauseKind::RoleChanged {
                                if let (Loc::Role { role, .. }, Some(nr)) = (l, &c.role) {
                                    t = t.replace(&format!("getByRole({}", ts_str(role)), &format!("getByRole({}", ts_str(nr)));
                                }
                            }
                            t
                        };
                        let new_code: Vec<String> = i.code.iter().map(|x| swap(x)).collect();
                        if d.kind == CauseKind::RoleChanged || new_code != i.code {
                            d.update_test = Some(UpdateTest {
                                plan: i.plan.id.clone(),
                                step: s.n,
                                old_sentence: s.sentence.clone(),
                                new_sentence: if d.kind == CauseKind::RoleChanged { s.sentence.clone() } else { new_sentence.clone() },
                                old_code: i.code.to_vec(),
                                new_code,
                                description: if d.kind == CauseKind::Renamed { format!("Rename \"{o}\" to \"{new_name}\" in step {}.", s.n) } else { format!("Use the {} \"{o}\" in step {}.", c.role.clone().unwrap_or_default(), s.n) },
                            });
                        }
                    }
                    d.candidate = Some(c);
                }
                None => {
                    d.kind = CauseKind::Missing;
                    d.summary = format!("Nothing on the page looks like {}: the element was removed, or the page did not get that far.", old.as_deref().map(|o| format!("\"{o}\"")).unwrap_or_else(|| "it".into()));
                    evidence.push(format!("{} elements were on the page; none close to the locator.", i.elements.len()));
                    if let Some(n) = pending(i.timeline, s.n) {
                        evidence.push(format!("A call was still open: {} {}.", n.method, n.url));
                    }
                }
            }
        } else {
            d.kind = CauseKind::Unknown;
            d.summary = "The locator matches, but the step still failed.".into();
        }
    } else if let (Some(e), Some(r)) = (&expected, &received) {
        d.kind = CauseKind::AssertionMismatch;
        d.summary = format!("The page showed {r} where the test expected {e}.");
        evidence.push(format!("Expected: {e}"));
        evidence.push(format!("Received: {r}"));
    } else if timed_out {
        d.kind = CauseKind::Timeout;
        match pending(i.timeline, s.n) {
            Some(n) => {
                d.summary = match (&n.failed, n.status) {
                    (Some(f), _) => format!("The step timed out; {} {} failed ({f}).", n.method, n.url),
                    (None, Some(st)) => format!("The step timed out; {} {} answered {st}.", n.method, n.url),
                    _ => format!("The step timed out waiting for {} {}, which never answered.", n.method, n.url),
                };
                evidence.push(format!("Network: {} {} status {:?}.", n.method, n.url, n.status));
            }
            None => d.summary = "The step timed out and no network call explains it.".into(),
        }
    } else if err.contains("navigation") || err.contains("goto") {
        d.kind = CauseKind::Navigation;
        d.summary = "The page did not load.".into();
    } else if let Some(c) = console.first() {
        d.kind = CauseKind::ConsoleError;
        d.summary = format!("The app logged an error: {}", c.text);
    } else {
        d.summary = "The step failed; the recording has no more specific cause.".into();
    }
    if d.kind != CauseKind::ConsoleError && !console.is_empty() {
        d.summary.push_str(&format!(" The app also logged an error: {}", console[0].text));
        d.kind = if d.kind == CauseKind::Unknown { CauseKind::ConsoleError } else { d.kind };
    }
    d.evidence = evidence;
    d.fix_app = Some(AppFixAsk {
        title: format!("Fix for {}", i.plan.title),
        text: format!(
            "The end-to-end test \"{}\" fails at step {} (\"{}\"): {}\n\nMake the app behave as the test expects, without changing the test. If the test is what is wrong, say so instead of changing the app.",
            i.plan.title, s.n, s.sentence, d.summary
        ),
        note: d.evidence.join("\n"),
        route: s.url.as_ref().map(|u| u.split_once("://").and_then(|(_, r)| r.find('/').map(|k| r[k..].to_owned())).unwrap_or_else(|| "/".into())),
    });
    d
}

/// Reads the elements the harness wrote for a step.
pub fn read_elements(path: &Path) -> Vec<Element> {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// The first failed step of a recording.
pub fn failed_step(run: &RecordedRun) -> Option<&StepRecord> {
    run.steps.iter().find(|s| s.status == StepStatus::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e2e::plan::PlanStep;
    use crate::e2e::recording::ConsoleEvent;

    fn el(role: &str, name: &str) -> Element {
        Element { tag: "button".into(), role: Some(role.into()), name: name.into(), text: name.into(), visible: true, ..Element::default() }
    }

    fn step(n: u32, sentence: &str, error: &str) -> StepRecord {
        StepRecord { n, sentence: sentence.into(), status: StepStatus::Failed, started_ms: 0, duration_ms: 1, url: Some("http://127.0.0.1:1/items".into()), bbox: None, locator: None, error: Some(error.into()), failure: None, capture: None, snapshot: None, a11y: None, network_calls: 0, console_errors: 0 }
    }

    fn plan() -> Plan {
        let mut p = Plan::new("shop/add", "Add a panda");
        p.steps = vec![PlanStep { sentence: "Click Add".into(), expect: vec![] }];
        p
    }

    fn run(step: &StepRecord) -> RecordedRun {
        RecordedRun { plan: "shop/add".into(), size: "480x360".into(), passed: false, error: None, duration_ms: 1, steps: vec![step.clone()] }
    }

    #[test]
    fn a_renamed_button_is_named_with_an_update_patch() {
        let s = step(1, "Click Add panda", "page.click: Timeout 3000ms exceeded.\nCall log:\n  - waiting for getByRole('button', { name: 'Add panda' })");
        let code = vec!["await page.getByRole('button', { name: 'Add panda' }).click();".to_owned()];
        let els = vec![el("button", "Create panda"), el("link", "About"), el("heading", "Pandas")];
        let p = plan();
        let d = diagnose(&Input { plan: &p, run_id: "r1", recorded: &run(&s), step: &s, code: &code, elements: &els, baseline: None, timeline: &Timeline::default(), repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::Renamed);
        assert!(d.summary.contains("\"Add panda\" is now called \"Create panda\""), "{}", d.summary);
        let u = d.update_test.unwrap();
        assert_eq!(u.new_sentence, "Click Create panda");
        assert_eq!(u.new_code, ["await page.getByRole('button', { name: 'Create panda' }).click();"]);
        assert!(d.fix_app.unwrap().text.contains("step 1"));
        assert_eq!(d.mark_flaky.unwrap().retries, 2);
    }

    #[test]
    fn the_last_passing_run_finds_a_rename_with_nothing_alike() {
        let s = step(1, "Click Add", "Timeout 3000ms exceeded. waiting for getByRole('button', { name: 'Add' })");
        let code = vec!["await page.getByRole('button', { name: 'Add' }).click();".to_owned()];
        let now = vec![el("button", "Create"), el("link", "About")];
        let before = vec![el("button", "Add"), el("link", "About")];
        let p = plan();
        let mk = |baseline: Option<&[Element]>| diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &code, elements: &now, baseline, timeline: &Timeline::default(), repo: None, failures: (1, 2) });
        assert_eq!(mk(None).kind, CauseKind::Missing);
        let d = mk(Some(&before));
        assert_eq!(d.kind, CauseKind::Renamed);
        assert!(d.summary.contains("\"Add\" is now called \"Create\""), "{}", d.summary);
        assert_eq!(d.update_test.unwrap().new_sentence, "Click Create");
    }

    #[test]
    fn role_changes_missing_elements_and_hidden_ones() {
        let p = plan();
        let s = step(1, "Click Add", "Timeout 3000ms exceeded. waiting for getByRole('button', { name: 'Add' })");
        let code = vec!["await page.getByRole('button', { name: 'Add' }).click();".to_owned()];
        let d = diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &code, elements: &[el("link", "Add")], baseline: None, timeline: &Timeline::default(), repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::RoleChanged);
        assert!(d.update_test.unwrap().new_code[0].contains("getByRole('link'"));
        let d = diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &code, elements: &[el("heading", "Zebra")], baseline: None, timeline: &Timeline::default(), repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::Missing);
        let mut hidden = el("button", "Add");
        hidden.visible = false;
        let d = diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &code, elements: &[hidden], baseline: None, timeline: &Timeline::default(), repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::NotInteractable);
    }

    #[test]
    fn assertions_timeouts_and_console_errors() {
        let p = plan();
        let s = step(1, "See 3 pandas", "expect(locator).toHaveText(expected) failed\n\nLocator: getByRole('list')\nExpected: \"3 pandas\"\nReceived: \"2 pandas\"");
        let code = vec!["await expect(page.getByRole('list')).toHaveText('3 pandas');".to_owned()];
        let els = vec![Element { tag: "ul".into(), role: Some("list".into()), name: "".into(), text: "2 pandas".into(), visible: true, ..Element::default() }];
        let d = diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &code, elements: &els, baseline: None, timeline: &Timeline::default(), repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::AssertionMismatch);
        assert!(d.summary.contains("2 pandas") && d.summary.contains("3 pandas"), "{}", d.summary);
        // A timeout with a call that never answered.
        let s = step(1, "Wait for Saved", "waitFor: Timeout 3000ms exceeded.");
        let tl = Timeline { network: vec![NetEvent { t_ms: 5, step: 1, method: "POST".into(), url: "http://x/api/items".into(), status: None, duration_ms: None, failed: None, resource_type: "fetch".into() }], console: vec![] };
        let d = diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &["await page.waitFor();".into()], elements: &[], baseline: None, timeline: &tl, repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::Timeout);
        assert!(d.summary.contains("POST http://x/api/items"), "{}", d.summary);
        // A console error is reported next to the cause.
        let tl = Timeline { network: vec![], console: vec![ConsoleEvent { t_ms: 1, step: 1, level: "pageerror".into(), text: "TypeError: x is undefined".into() }] };
        let s = step(1, "Click Save", "something odd");
        let d = diagnose(&Input { plan: &p, run_id: "r", recorded: &run(&s), step: &s, code: &[], elements: &[], baseline: None, timeline: &tl, repo: None, failures: (1, 1) });
        assert_eq!(d.kind, CauseKind::ConsoleError);
        assert!(d.summary.contains("TypeError"));
    }

    #[test]
    fn locators_parse_and_names_compare() {
        assert_eq!(parse_locator("page.getByRole('button', { name: 'Add \\'it\\'' }).click()"), Some(Loc::Role { role: "button".into(), name: Some("Add 'it'".into()) }));
        assert_eq!(parse_locator("Locator: getByLabel('Name')"), Some(Loc::Label("Name".into())));
        assert_eq!(parse_locator("page.locator('#a > b')"), Some(Loc::Css("#a > b".into())));
        assert!(similarity("Add", "Add panda") > 0.6);
        assert!(similarity("Add", "Zebra") < 0.34);
        assert_eq!(similarity("Save", "save "), 1.0);
    }

    #[test]
    fn the_commit_that_renamed_it_is_found() {
        let d = std::env::temp_dir().join(format!("pyro-e2e-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let run = |args: &[&str]| {
            let o = Command::new("git").current_dir(&d).args(["-c", "user.name=T", "-c", "user.email=t@e.x", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
            assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(d.join("app.html"), "<button>Add</button>\n").unwrap();
        run(&["add", "app.html"]);
        run(&["commit", "-q", "-m", "First"]);
        std::fs::write(d.join("app.html"), "<button>Add panda</button>\n").unwrap();
        run(&["commit", "-q", "-am", "Say what the button adds"]);
        let g = find_commit(&d, "Add", "Add panda").unwrap();
        assert!(g.certain && g.sha.is_some() && g.subject.as_deref() == Some("Say what the button adds"), "{g:?}");
        // Not in any commit with the new name: a guess.
        let g = find_commit(&d, "Add", "Zebra").unwrap();
        assert!(!g.certain && g.note.contains("guess"));
        // An uncommitted change.
        std::fs::write(d.join("app.html"), "<button>Add panda!</button>\n").unwrap();
        let g = find_commit(&d, "Add panda", "Add panda!").unwrap();
        assert!(g.certain && g.sha.is_none() && g.note.contains("uncommitted"), "{g:?}");
        // The sentence the person reads names the save, not the commit.
        let s = step(1, "Click Add", "Timeout 3000ms exceeded. waiting for getByRole('button', { name: 'Add' })");
        let code = vec!["await page.getByRole('button', { name: 'Add' }).click();".to_owned()];
        let p = Plan { steps: vec![PlanStep { sentence: "Click Add".into(), expect: vec![] }], ..Plan::new("shop/add", "Add a panda") };
        let rr = RecordedRun { plan: "shop/add".into(), size: "480x360".into(), passed: false, error: None, duration_ms: 1, steps: vec![s.clone()] };
        std::fs::write(d.join("app.html"), "<button>Insert</button>\n").unwrap();
        run(&["commit", "-q", "-am", "Say Insert instead"]);
        let mk = |n: &str| Element { tag: "button".into(), role: Some("button".into()), name: n.into(), visible: true, ..Element::default() };
        let (els, before) = (vec![mk("Insert")], vec![mk("Add")]);
        let d1 = diagnose(&Input { plan: &p, run_id: "r", recorded: &rr, step: &s, code: &code, elements: &els, baseline: Some(&before), timeline: &Timeline::default(), repo: Some(&d), failures: (1, 1) });
        assert!(d1.summary.contains("It changed in the save ") && d1.summary.contains("\u{2014} Say Insert instead."), "{}", d1.summary);
        assert!(!d1.summary.contains("commit"), "{}", d1.summary);
        let _ = std::fs::remove_dir_all(&d);
    }
}
