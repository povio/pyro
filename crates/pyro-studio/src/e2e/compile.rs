//! Plain-word sentences to Playwright code, deterministically.
//!
//! | Sentence | Code |
//! | --- | --- |
//! | `Start signed in as <profile>` / `Start in <State>` | the plan's `Start:` (or a State set-up call) |
//! | `Go to <route>` (`Open`, `Visit`) | `page.goto` |
//! | `Click <name>` (`Tap`, `Press <name>`) / `Hover <name>` | `locator.click()` / `.hover()` |
//! | `Fill <value> into <field>` / `Type ...` / `Fill <field> with <value>` | `locator.fill()` |
//! | `Choose <option> in <field>` / `Choose <option>` | `selectOption` / a click on the option |
//! | `Check <name>` / `Uncheck <name>` | `check()` / `uncheck()` |
//! | `Press <key>` | `page.keyboard.press` |
//! | `Wait for <text>` | `locator.waitFor()` |
//! | `See <text>` / `Expect <name> is visible|hidden|disabled|enabled|checked|unchecked` / `... has value <v>` / `... has text <v>` | `expect(...)` |
//! | `The URL is <route>` | `expect(pathname)` |
//! | `Take a screenshot` | `page.screenshot` |
//!
//! Names become locators the way the flows recorder picks them: role with accessible name,
//! label, placeholder, text, test id. With a live page ([`PageIo`]) a name must match; the first
//! candidate matching one visible element wins, and the steps are performed on the page so the
//! next sentence sees the next screen. Without one, or when nothing matches, the best guess is
//! marked `unresolved`.

use serde::{Deserialize, Serialize};

use crate::flows::export::{locator, ts_str};
use crate::flows::record::PageIo;
use crate::states::model::{Step, Target};

/// What a sentence means, before names become locators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    StartState(String),
    StartProfile(String),
    Goto(String),
    Click(Named),
    Hover(Named),
    Fill { field: Named, value: String },
    TypeText(String),
    Choose { option: Named, field: Option<Named> },
    Check(Named),
    Uncheck(Named),
    Press(String),
    WaitFor(Named),
    Expect { subject: Named, cond: Cond },
    UrlIs(String),
    Screenshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cond {
    Visible,
    Hidden,
    Disabled,
    Enabled,
    Checked,
    Unchecked,
    HasValue(String),
    HasText(String),
}

/// A name from a sentence, and the role its words suggested (`the Add button`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub name: String,
    pub role: Option<String>,
}

/// How well a sentence compiled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum CompileStatus {
    /// Every name matched one element on the live page.
    Resolved,
    /// Compiled with a guess for at least one name (nothing to check against, or no match).
    Unresolved,
    /// Matched more than one element: `.first()` was added.
    Ambiguous,
    /// Not a sentence the compiler knows: needs AI or a rewrite.
    NeedsAi,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct CompiledStep {
    pub sentence: String,
    /// The test code, one statement per line.
    pub lines: Vec<String>,
    pub status: CompileStatus,
    /// Why it needs AI, or what was guessed.
    pub note: Option<String>,
}

const KEYS: &[&str] = &[
    "enter", "escape", "esc", "tab", "backspace", "delete", "space", "arrowup", "arrowdown", "arrowleft", "arrowright", "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "shift", "control", "alt", "meta", "ctrl", "cmd", "return",
];

fn is_key(s: &str) -> bool {
    let s = s.trim();
    if s.chars().count() == 1 {
        return true;
    }
    if (s.len() == 2 || s.len() == 3) && s.starts_with(['F', 'f']) && s[1..].parse::<u8>().is_ok() {
        return true;
    }
    s.split('+').all(|p| KEYS.contains(&p.trim().to_ascii_lowercase().as_str()) || p.trim().chars().count() == 1) && !s.is_empty() && (s.contains('+') || KEYS.contains(&s.to_ascii_lowercase().as_str()))
}

fn canonical_key(s: &str) -> String {
    s.split('+')
        .map(|p| {
            let p = p.trim();
            match p.to_ascii_lowercase().as_str() {
                "enter" | "return" => "Enter".into(),
                "escape" | "esc" => "Escape".into(),
                "up" | "arrowup" => "ArrowUp".into(),
                "down" | "arrowdown" => "ArrowDown".into(),
                "left" | "arrowleft" => "ArrowLeft".into(),
                "right" | "arrowright" => "ArrowRight".into(),
                "ctrl" | "control" => "Control".into(),
                "cmd" | "meta" => "Meta".into(),
                "tab" | "backspace" | "delete" | "home" | "end" | "shift" | "alt" | "pageup" | "pagedown" | "space" => {
                    let mut c = p.chars();
                    c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_ascii_lowercase()).unwrap_or_default().replace("Pageup", "PageUp").replace("Pagedown", "PageDown").replace("Space", " ")
                }
                _ => p.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    for (a, b) in [('"', '"'), ('\'', '\''), ('\u{201c}', '\u{201d}'), ('`', '`')] {
        if s.len() >= 2 && s.starts_with(a) && s.ends_with(b) {
            return s[a.len_utf8()..s.len() - b.len_utf8()].to_owned();
        }
    }
    s.to_owned()
}

const ROLE_WORDS: &[(&str, &str)] = &[
    ("button", "button"),
    ("link", "link"),
    ("checkbox", "checkbox"),
    ("radio button", "radio"),
    ("radio", "radio"),
    ("tab", "tab"),
    ("menu item", "menuitem"),
    ("switch", "switch"),
    ("toggle", "switch"),
    ("heading", "heading"),
    ("dropdown", "combobox"),
    ("combobox", "combobox"),
    ("select", "combobox"),
    ("text box", "textbox"),
    ("textbox", "textbox"),
    ("field", "textbox"),
    ("input", "textbox"),
    ("dialog", "dialog"),
    ("option", "option"),
];

/// `the Add button` to name `Add`, role `button`; `"Save & close"` to itself.
pub fn named(s: &str) -> Named {
    let raw = s.trim();
    let quoted = unquote(raw) != raw;
    let mut t = unquote(raw);
    if quoted {
        return Named { name: t, role: None };
    }
    for art in ["the ", "a ", "an ", "The ", "A ", "An "] {
        if let Some(r) = t.strip_prefix(art) {
            t = r.to_owned();
            break;
        }
    }
    let low = t.to_ascii_lowercase();
    for (word, role) in ROLE_WORDS {
        if low.len() > word.len() + 1 && low.ends_with(&format!(" {word}")) {
            let name = unquote(t[..t.len() - word.len() - 1].trim());
            return Named { name, role: Some((*role).to_owned()) };
        }
    }
    Named { name: t, role: None }
}

fn strip_verb<'a>(s: &'a str, verbs: &[&str]) -> Option<&'a str> {
    for v in verbs {
        if s.len() > v.len() && s.is_char_boundary(v.len()) && s[..v.len()].eq_ignore_ascii_case(v) && s[v.len()..].starts_with(' ') {
            return Some(s[v.len()..].trim());
        }
    }
    None
}

fn split_ci<'a>(s: &'a str, sep: &str) -> Option<(&'a str, &'a str)> {
    let low = s.to_ascii_lowercase();
    let i = low.find(&sep.to_ascii_lowercase())?;
    Some((s[..i].trim(), s[i + sep.len()..].trim()))
}

/// The meaning of one sentence, or why it is not one the compiler knows.
pub fn parse_sentence(sentence: &str) -> Result<Intent, String> {
    let s = sentence.trim().trim_end_matches(['.', '!']).trim();
    if s.is_empty() {
        return Err("the sentence is empty".into());
    }
    let low = s.to_ascii_lowercase();
    if low.starts_with("take a screenshot") || low == "screenshot" || low.starts_with("take a screen shot") {
        return Ok(Intent::Screenshot);
    }
    if let Some(r) = strip_verb(s, &["start signed in as", "start as"]) {
        return Ok(Intent::StartProfile(unquote(r).trim_start_matches("a ").trim_start_matches("an ").to_owned()));
    }
    if let Some(r) = strip_verb(s, &["start in", "start at", "start from"]) {
        let r = unquote(r);
        return Ok(if r.starts_with('/') { Intent::Goto(r) } else { Intent::StartState(r) });
    }
    if let Some(r) = strip_verb(s, &["go to", "open", "visit", "navigate to"]) {
        let r = unquote(r);
        if r.starts_with('/') || r.starts_with("http") {
            return Ok(Intent::Goto(r));
        }
        return Err(format!("`{r}` is not a route: say `Go to /path`"));
    }
    for pre in ["the url is ", "url is ", "the url should be ", "url should be ", "the page is ", "i am on ", "we are on "] {
        if low.starts_with(pre) {
            return Ok(Intent::UrlIs(unquote(&s[pre.len()..])));
        }
    }
    if let Some(r) = strip_verb(s, &["wait for", "wait until"]) {
        let r = r.trim_end_matches(" appears").trim_end_matches(" is visible").trim_end_matches(" shows");
        return Ok(Intent::WaitFor(named(r)));
    }
    if let Some(r) = strip_verb(s, &["uncheck", "untick"]) {
        return Ok(Intent::Uncheck(named(r)));
    }
    if let Some(r) = strip_verb(s, &["check", "tick"]) {
        return Ok(Intent::Check(named(r)));
    }
    if let Some(r) = strip_verb(s, &["choose", "select", "pick"]) {
        if let Some((o, f)) = split_ci(r, " in ").or_else(|| split_ci(r, " from ")) {
            return Ok(Intent::Choose { option: named(o), field: Some(named(f)) });
        }
        return Ok(Intent::Choose { option: named(r), field: None });
    }
    if let Some(r) = strip_verb(s, &["fill in", "fill", "type", "enter"]) {
        if let Some((v, f)) = split_ci(r, " into ").or_else(|| split_ci(r, " in ")) {
            return Ok(Intent::Fill { field: named(f), value: unquote(v) });
        }
        if let Some((f, v)) = split_ci(r, " with ") {
            return Ok(Intent::Fill { field: named(f), value: unquote(v) });
        }
        if low.starts_with("type ") {
            return Ok(Intent::TypeText(unquote(r)));
        }
        return Err("say what to fill and where: `Fill <value> into <field>`".into());
    }
    if let Some(r) = strip_verb(s, &["press", "hit"]) {
        let k = unquote(r);
        let k = k.strip_suffix(" key").unwrap_or(&k).trim();
        let k = k.strip_prefix("the ").unwrap_or(k).trim().to_owned();
        if is_key(&k) {
            return Ok(Intent::Press(canonical_key(&k)));
        }
        return Ok(Intent::Click(named(r)));
    }
    if let Some(r) = strip_verb(s, &["click on", "click", "tap on", "tap"]) {
        return Ok(Intent::Click(named(r)));
    }
    if let Some(r) = strip_verb(s, &["hover over", "hover"]) {
        return Ok(Intent::Hover(named(r)));
    }
    if let Some(r) = strip_verb(s, &["see", "expect", "verify", "should see", "assert", "check that"]) {
        return parse_expect(r);
    }
    Err("this sentence has no shape the compiler knows (click, fill, choose, check, press, wait for, see ...)".into())
}

/// `<subject> [is visible|...|has value V]`.
pub fn parse_expect(r: &str) -> Result<Intent, String> {
    for (suffix, cond) in [
        (" is not visible", Cond::Hidden),
        (" is hidden", Cond::Hidden),
        (" is gone", Cond::Hidden),
        (" is visible", Cond::Visible),
        (" is disabled", Cond::Disabled),
        (" is enabled", Cond::Enabled),
        (" is not checked", Cond::Unchecked),
        (" is unchecked", Cond::Unchecked),
        (" is checked", Cond::Checked),
    ] {
        if r.len() > suffix.len() && r.to_ascii_lowercase().ends_with(suffix) {
            return Ok(Intent::Expect { subject: named(&r[..r.len() - suffix.len()]), cond });
        }
    }
    if let Some((subj, v)) = split_ci(r, " has value ") {
        return Ok(Intent::Expect { subject: named(subj), cond: Cond::HasValue(unquote(v)) });
    }
    if let Some((subj, v)) = split_ci(r, " has text ").or_else(|| split_ci(r, " contains ")) {
        return Ok(Intent::Expect { subject: named(subj), cond: Cond::HasText(unquote(v)) });
    }
    if r.trim().is_empty() {
        return Err("say what to see".into());
    }
    Ok(Intent::Expect { subject: named(r), cond: Cond::Visible })
}

// ───────────────────────────── names to locators ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Clickable,
    Field,
    Checkable,
    Text,
    Option,
}

struct Found {
    target: Target,
    count: u64,
}

fn count(io: &dyn PageIo, t: &Target) -> u64 {
    crate::flows::record::ask(io, &format!("count({})", crate::flows::script::target_json(t))).as_u64().unwrap_or(0)
}

fn role_target(role: &str, name: &str) -> Target {
    Target { role: Some(role.into()), name: Some(name.into()), ..Target::default() }
}

fn candidates(n: &Named, kind: Kind) -> Vec<Target> {
    let name = n.name.as_str();
    let mut v = Vec::new();
    let roles: &[&str] = match kind {
        Kind::Clickable => &["button", "link", "tab", "menuitem", "checkbox", "radio", "switch", "option"],
        Kind::Field => &["textbox", "combobox", "searchbox", "spinbutton", "checkbox"],
        Kind::Checkable => &["checkbox", "radio", "switch"],
        Kind::Option => &["option", "radio", "menuitem", "tab", "button", "checkbox"],
        Kind::Text => &["heading"],
    };
    if let Some(r) = &n.role {
        v.push(role_target(r, name));
    }
    if kind == Kind::Text {
        if n.role.is_none() {
            v.push(Target { text: Some(name.into()), ..Target::default() });
        }
        v.push(Target { label: Some(name.into()), ..Target::default() });
        return v;
    }
    if matches!(kind, Kind::Field) {
        v.push(Target { label: Some(name.into()), ..Target::default() });
        v.push(Target { css: Some(format!("[placeholder=\"{}\"]", name.replace('\\', "\\\\").replace('"', "\\\""))), ..Target::default() });
    }
    for r in roles {
        if n.role.as_deref() != Some(r) {
            v.push(role_target(r, name));
        }
    }
    if !matches!(kind, Kind::Field) {
        v.push(Target { label: Some(name.into()), ..Target::default() });
    }
    v.push(Target { text: Some(name.into()), ..Target::default() });
    v.push(Target { test_id: Some(name.into()), ..Target::default() });
    v
}

fn guess(n: &Named, kind: Kind) -> Target {
    match kind {
        Kind::Clickable => role_target(n.role.as_deref().unwrap_or("button"), &n.name),
        Kind::Field => match n.role.as_deref() {
            Some(r) if r != "textbox" => role_target(r, &n.name),
            _ => Target { label: Some(n.name.clone()), ..Target::default() },
        },
        Kind::Checkable => role_target(n.role.as_deref().unwrap_or("checkbox"), &n.name),
        Kind::Option => match &n.role {
            Some(r) => role_target(r, &n.name),
            None => Target { text: Some(n.name.clone()), ..Target::default() },
        },
        Kind::Text => match &n.role {
            Some(r) => role_target(r, &n.name),
            None => Target { text: Some(n.name.clone()), ..Target::default() },
        },
    }
}

/// The locator for `n` as code and how sure it is.
fn resolve(io: Option<&dyn PageIo>, n: &Named, kind: Kind) -> (String, CompileStatus, Option<String>) {
    let Some(io) = io else {
        return (locator(&guess(n, kind)), CompileStatus::Unresolved, Some(format!("`{}` was not checked against a page", n.name)));
    };
    let mut first_many: Option<Found> = None;
    for t in candidates(n, kind) {
        let c = count(io, &t);
        if c == 1 {
            return (locator(&t), CompileStatus::Resolved, None);
        }
        if c > 1 && first_many.is_none() {
            first_many = Some(Found { target: t, count: c });
        }
    }
    if let Some(f) = first_many {
        return (format!("{}.first()", locator(&f.target)), CompileStatus::Ambiguous, Some(format!("`{}` matches {} elements; the first is used", n.name, f.count)));
    }
    (locator(&guess(n, kind)), CompileStatus::Unresolved, Some(format!("nothing on the page is called `{}`", n.name)))
}

fn worse(a: CompileStatus, b: CompileStatus) -> CompileStatus {
    use CompileStatus::*;
    let rank = |s| match s {
        Resolved => 0,
        Ambiguous => 1,
        Unresolved => 2,
        NeedsAi => 3,
    };
    if rank(b) > rank(a) { b } else { a }
}

fn cond_code(loc: &str, c: &Cond) -> String {
    match c {
        Cond::Visible => format!("await expect({loc}).toBeVisible();"),
        Cond::Hidden => format!("await expect({loc}).toBeHidden();"),
        Cond::Disabled => format!("await expect({loc}).toBeDisabled();"),
        Cond::Enabled => format!("await expect({loc}).toBeEnabled();"),
        Cond::Checked => format!("await expect({loc}).toBeChecked();"),
        Cond::Unchecked => format!("await expect({loc}).not.toBeChecked();"),
        Cond::HasValue(v) => format!("await expect({loc}).toHaveValue({});", ts_str(v)),
        Cond::HasText(v) => format!("await expect({loc}).toContainText({});", ts_str(v)),
    }
}

/// Compiles an intent. `io`: a live page to check names against (and, with `act`, to advance).
fn code_for(intent: &Intent, io: Option<&dyn PageIo>, step_no: usize, plan_id: &str) -> (Vec<String>, CompileStatus, Vec<String>) {
    let mut status = CompileStatus::Resolved;
    let mut notes = Vec::new();
    let one = |io: Option<&dyn PageIo>, n: &Named, kind: Kind, status: &mut CompileStatus, notes: &mut Vec<String>| -> String {
        let (code, st, note) = resolve(io, n, kind);
        *status = worse(*status, st);
        notes.extend(note);
        code
    };
    let lines = match intent {
        Intent::StartState(id) => vec![format!("await states[{}].setup(page, context);", ts_str(id))],
        Intent::StartProfile(p) => return (vec![format!("throw new Error({});", ts_str(&format!("signing in as {p} mid-test is not supported: put it first (Start: signed in as {p})")))], CompileStatus::NeedsAi, vec!["a profile can only be set when the test starts".into()]),
        Intent::Goto(r) => vec![format!("await page.goto({});", ts_str(r))],
        Intent::Click(n) => vec![format!("await {}.click();", one(io, n, Kind::Clickable, &mut status, &mut notes))],
        Intent::Hover(n) => vec![format!("await {}.hover();", one(io, n, Kind::Clickable, &mut status, &mut notes))],
        Intent::Fill { field, value } => vec![format!("await {}.fill({});", one(io, field, Kind::Field, &mut status, &mut notes), ts_str(value))],
        Intent::TypeText(t) => vec![format!("await page.keyboard.type({});", ts_str(t))],
        Intent::Choose { option, field: Some(f) } => vec![format!("await {}.selectOption({});", one(io, f, Kind::Field, &mut status, &mut notes), ts_str(&option.name))],
        Intent::Choose { option, field: None } => vec![format!("await {}.click();", one(io, option, Kind::Option, &mut status, &mut notes))],
        Intent::Check(n) => vec![format!("await {}.check();", one(io, n, Kind::Checkable, &mut status, &mut notes))],
        Intent::Uncheck(n) => vec![format!("await {}.uncheck();", one(io, n, Kind::Checkable, &mut status, &mut notes))],
        Intent::Press(k) => vec![format!("await page.keyboard.press({});", ts_str(k))],
        Intent::WaitFor(n) => vec![format!("await {}.waitFor();", one(io, n, Kind::Text, &mut status, &mut notes))],
        Intent::Expect { subject, cond } => {
            let kind = match cond {
                Cond::Checked | Cond::Unchecked => Kind::Checkable,
                Cond::HasValue(_) | Cond::Disabled | Cond::Enabled => Kind::Field,
                _ => Kind::Text,
            };
            let loc = one(io, subject, kind, &mut status, &mut notes);
            vec![cond_code(&loc, cond)]
        }
        Intent::UrlIs(r) => {
            let r = r.trim();
            if r.contains('?') {
                vec![format!("expect(new URL(page.url()).pathname + new URL(page.url()).search).toBe({});", ts_str(r))]
            } else if r.starts_with("http") {
                vec![format!("expect(page.url()).toBe({});", ts_str(r))]
            } else {
                vec![format!("expect(new URL(page.url()).pathname).toBe({});", ts_str(r))]
            }
        }
        Intent::Screenshot => vec![format!("await page.screenshot({{ path: {}, fullPage: true }});", ts_str(&format!("test-results/{}-step-{step_no}.png", super::plan::slug(plan_id))))],
    };
    (lines, status, notes)
}

/// Performs the intent on the live page so the next sentence is resolved on the screen it
/// leaves. Errors are not fatal to compiling.
fn perform(intent: &Intent, io: &dyn PageIo, resolved: &dyn Fn(&Named, Kind) -> Option<Target>) -> Result<(), String> {
    use crate::flows::play::{run_step, wait_idle};
    let step = match intent {
        Intent::Click(n) => resolved(n, Kind::Clickable).map(|t| Step::Click { target: t }),
        Intent::Hover(n) => resolved(n, Kind::Clickable).map(|t| Step::Hover { target: t }),
        Intent::Fill { field, value } => resolved(field, Kind::Field).map(|t| Step::Fill { target: t, value: value.clone() }),
        Intent::TypeText(t) => Some(Step::Type { text: t.clone() }),
        Intent::Choose { option, field: None } => resolved(option, Kind::Option).map(|t| Step::Click { target: t }),
        Intent::Check(n) => resolved(n, Kind::Checkable).map(|t| Step::Check { target: t }),
        Intent::Uncheck(n) => resolved(n, Kind::Checkable).map(|t| Step::Uncheck { target: t }),
        Intent::Press(k) => Some(Step::Press { key: k.clone(), target: None }),
        Intent::Goto(r) => Some(Step::Goto { route: r.clone() }),
        Intent::WaitFor(n) => resolved(n, Kind::Text).map(|t| Step::Wait { target: Some(t), ms: None }),
        _ => None,
    };
    if let Some(s) = step {
        run_step(io, &s)?;
        std::thread::sleep(std::time::Duration::from_millis(150));
        wait_idle(io, std::time::Duration::from_secs(3));
    }
    Ok(())
}

/// Compiles one sentence (and its expected results, as more lines of the same step).
pub fn compile_step(sentence: &str, expect: &[String], io: Option<&dyn PageIo>, step_no: usize, plan_id: &str) -> CompiledStep {
    let intent = match parse_sentence(sentence) {
        Ok(i) => i,
        Err(why) => {
            return CompiledStep {
                sentence: sentence.to_owned(),
                lines: vec![format!("throw new Error({});", ts_str(&format!("step {step_no} is not written yet: {why}")))],
                status: CompileStatus::NeedsAi,
                note: Some(why),
            }
        }
    };
    let (mut lines, mut status, mut notes) = code_for(&intent, io, step_no, plan_id);
    if let Some(io) = io {
        if status != CompileStatus::NeedsAi {
            let r = |n: &Named, k: Kind| candidates(n, k).into_iter().find(|t| count(io, t) >= 1);
            if let Err(e) = perform(&intent, io, &r) {
                notes.push(format!("could not do this on the live page: {e}"));
            }
        }
    }
    for e in expect {
        match parse_sentence(&format!("See {}", e.trim().strip_prefix("See ").or_else(|| e.trim().strip_prefix("see ")).unwrap_or(e.trim()))) {
            Ok(i) => {
                let (l, st, n) = code_for(&i, io, step_no, plan_id);
                lines.extend(l);
                status = worse(status, st);
                notes.extend(n);
            }
            Err(why) => {
                lines.push(format!("throw new Error({});", ts_str(&format!("expected result `{e}` is not written yet: {why}"))));
                status = CompileStatus::NeedsAi;
                notes.push(why);
            }
        }
    }
    if status == CompileStatus::Unresolved {
        if let Some(l) = lines.iter_mut().find(|l| l.starts_with("await ")) {
            l.push_str(" // unresolved");
        }
    }
    CompiledStep { sentence: sentence.to_owned(), lines, status, note: if notes.is_empty() { None } else { Some(notes.join("; ")) } }
}

/// The TS-syntax and shape check every line of AI-written step code must pass: parses as
/// TypeScript, and only uses `page`, `context`, `expect` and `states`.
pub fn check_code(lines: &[String]) -> Result<(), String> {
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_span::SourceType;
    let body = lines.join("\n");
    if body.trim().is_empty() {
        return Err("the code is empty".into());
    }
    for bad in ["require(", "import(", "import ", "eval(", "process.", "child_process", "Function(", "fs.", "Bun.", "while (true)", "for (;;)"] {
        if body.contains(bad) {
            return Err(format!("`{bad}` is not allowed in a step"));
        }
    }
    for l in lines {
        let t = l.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('}') || t.starts_with(')') {
            continue;
        }
        if !(t.starts_with("await ") || t.starts_with("expect(") || t.starts_with("const ") || t.starts_with("let ") || t.starts_with("if ") || t.starts_with("for ") || t.starts_with("throw ")) {
            // continuation lines of a multi-line statement are fine
            if !(t.starts_with('.') || t.starts_with('{') || t.starts_with('[') || t.starts_with(['\'', '"', '`']) || t.ends_with([',', ';', '{', '(', ')', '}'])) {
                return Err(format!("`{t}` is not a Playwright statement"));
            }
        }
    }
    let alloc = Allocator::default();
    let src = format!("async function f(page: any, context: any, expect: any, states: any) {{\n{body}\n}}");
    let ret = Parser::new(&alloc, &src, SourceType::ts()).parse();
    if let Some(e) = ret.errors.first() {
        return Err(format!("not valid TypeScript: {e}"));
    }
    if ret.panicked {
        return Err("not valid TypeScript".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(s: &str) -> (Vec<String>, CompileStatus) {
        let c = compile_step(s, &[], None, 1, "p");
        (c.lines, c.status)
    }

    #[test]
    fn the_sentence_table() {
        let table: &[(&str, &str)] = &[
            ("Click Add", "await page.getByRole('button', { name: 'Add' }).click(); // unresolved"),
            ("Click the Pricing link", "await page.getByRole('link', { name: 'Pricing' }).click(); // unresolved"),
            ("Tap on \"Save & close\"", "await page.getByRole('button', { name: 'Save & close' }).click(); // unresolved"),
            ("Press Enter", "await page.keyboard.press('Enter');"),
            ("press the escape key", "await page.keyboard.press('Escape');"),
            ("Press Control+k", "await page.keyboard.press('Control+k');"),
            ("Go to /items", "await page.goto('/items');"),
            ("Fill Bamboo into Name", "await page.getByLabel('Name').fill('Bamboo'); // unresolved"),
            ("Type \"a@b.c\" into the Email field", "await page.getByLabel('Email').fill('a@b.c'); // unresolved"),
            ("Fill the Name field with Panda", "await page.getByLabel('Name').fill('Panda'); // unresolved"),
            ("Choose Pro in Plan", "await page.getByLabel('Plan').selectOption('Pro'); // unresolved"),
            ("Choose the Pro plan", "await page.getByText('Pro plan').click(); // unresolved"),
            ("Check Remember me", "await page.getByRole('checkbox', { name: 'Remember me' }).check(); // unresolved"),
            ("Uncheck the Newsletter checkbox", "await page.getByRole('checkbox', { name: 'Newsletter' }).uncheck(); // unresolved"),
            ("Wait for Saved", "await page.getByText('Saved').waitFor(); // unresolved"),
            ("See Bamboo", "await expect(page.getByText('Bamboo')).toBeVisible(); // unresolved"),
            ("Expect Saved is hidden", "await expect(page.getByText('Saved')).toBeHidden(); // unresolved"),
            ("Expect the Save button is disabled", "await expect(page.getByRole('button', { name: 'Save' })).toBeDisabled(); // unresolved"),
            ("Expect Terms is checked", "await expect(page.getByRole('checkbox', { name: 'Terms' })).toBeChecked(); // unresolved"),
            ("Expect Name has value Bamboo", "await expect(page.getByLabel('Name')).toHaveValue('Bamboo'); // unresolved"),
            ("The URL is /items", "expect(new URL(page.url()).pathname).toBe('/items');"),
            ("Take a screenshot", "await page.screenshot({ path: 'test-results/p-step-1.png', fullPage: true });"),
        ];
        for (s, want) in table {
            let (lines, st) = code(s);
            assert_eq!(lines, vec![(*want).to_owned()], "{s}");
            assert_ne!(st, CompileStatus::NeedsAi, "{s}");
            check_code(&lines).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
    }

    #[test]
    fn refusals_say_why() {
        for s in ["Make it pretty", "Click", "Fill the form", "Open settings", "Start signed in as admin"] {
            let c = compile_step(s, &[], None, 2, "p");
            if s.starts_with("Start") {
                assert_eq!(c.status, CompileStatus::NeedsAi);
                continue;
            }
            assert_eq!(c.status, CompileStatus::NeedsAi, "{s}");
            assert!(c.note.as_deref().is_some_and(|n| !n.is_empty()), "{s}");
            assert!(c.lines[0].starts_with("throw new Error("), "{s}");
        }
        assert!(parse_sentence("Open settings").unwrap_err().contains("Go to /path"));
    }

    #[test]
    fn expected_results_follow_the_action() {
        let c = compile_step("Click Save", &["See Saved".into(), "Saved is hidden".into()], None, 3, "p");
        assert_eq!(c.lines.len(), 3);
        assert!(c.lines[1].contains("toBeVisible") && c.lines[2].contains("toBeHidden"));
    }

    #[test]
    fn the_code_check_refuses_what_a_step_must_not_do() {
        assert!(check_code(&["await page.getByText('x').click();".into()]).is_ok());
        assert!(check_code(&["await page.getByText('x'.click();".into()]).is_err());
        assert!(check_code(&["const fs = require('fs');".into()]).is_err());
        assert!(check_code(&["process.exit(1);".into()]).is_err());
        assert!(check_code(&["rm -rf /".into()]).is_err());
    }
}
