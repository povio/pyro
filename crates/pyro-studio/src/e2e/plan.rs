//! A plan: a test in plain words, as one readable Markdown file (`<name>.plan.md`).
//!
//! ```text
//! # Add a panda
//!
//! Adds a panda through the dialog and checks it is listed.
//!
//! Start: state home
//! Tags: smoke, items
//!
//! 1. Click Add
//! 2. Fill Bamboo into Name
//!    - Expect: See Bamboo
//! 3. Click Save
//! ```
//!
//! `Start:` is `state <id>`, `route <route>` (optionally `, signed in as <profile>`), or
//! `signed in as <profile>`. `Flaky: <reason> (retries N)` marks a plan flaky. Parsing and
//! printing round-trip.

use serde::{Deserialize, Serialize};

/// Where a plan's test begins.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum Start {
    /// The app's start page.
    #[default]
    None,
    /// A State (its fork profile, or its set-up code).
    State { id: String },
    /// A route, optionally signed in as a profile (a saved identity).
    Route { route: String, profile: Option<String> },
}

/// One numbered sentence and what must be true after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct PlanStep {
    pub sentence: String,
    /// Sentences (`See Saved`) that are checked right after the step.
    pub expect: Vec<String>,
}

/// A plan marked flaky: why, and how many retries the test gets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Flaky {
    pub reason: String,
    pub retries: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Plan {
    /// `<folder>/<name>`: the path under `tests/e2e/` without `.plan.md`.
    pub id: String,
    pub title: String,
    pub description: String,
    pub start: Start,
    pub tags: Vec<String>,
    pub steps: Vec<PlanStep>,
    pub flaky: Option<Flaky>,
}

pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "plan".into() } else { out }
}

fn clean(s: &str) -> String {
    s.trim().trim_matches('`').trim().to_owned()
}

fn lower_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// `Start:` text to a [`Start`] (and a profile on its own).
pub fn parse_start(text: &str) -> Start {
    let t = text.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Start::None;
    }
    if let Some(r) = lower_prefix(t, "state ") {
        return Start::State { id: clean(r) };
    }
    if let Some(r) = lower_prefix(t, "signed in as ") {
        return Start::Route { route: "/".into(), profile: Some(clean(r)) };
    }
    let body = lower_prefix(t, "route ").unwrap_or(t);
    let (route, profile) = match body.split_once(',') {
        Some((r, p)) => (clean(r), lower_prefix(p.trim(), "signed in as ").map(clean)),
        None => (clean(body), None),
    };
    Start::Route { route: if route.is_empty() { "/".into() } else { route }, profile }
}

pub fn print_start(s: &Start) -> Option<String> {
    match s {
        Start::None => None,
        Start::State { id } => Some(format!("state {id}")),
        Start::Route { route, profile: None } => Some(format!("route {route}")),
        Start::Route { route, profile: Some(p) } if route == "/" => Some(format!("signed in as {p}")),
        Start::Route { route, profile: Some(p) } => Some(format!("route {route}, signed in as {p}")),
    }
}

fn numbered(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = &t[digits..];
    let rest = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
    Some(rest.trim())
}

impl Plan {
    pub fn new(id: &str, title: &str) -> Plan {
        Plan { id: id.to_owned(), title: title.to_owned(), ..Plan::default() }
    }

    /// Parses the Markdown. `id` comes from the file's place, not its text.
    pub fn parse(id: &str, text: &str) -> Result<Plan, String> {
        let mut plan = Plan::new(id, "");
        let mut desc: Vec<&str> = Vec::new();
        let mut in_steps = false;
        for raw in text.lines() {
            let line = raw.trim_end();
            let t = line.trim();
            if plan.title.is_empty() {
                if let Some(h) = t.strip_prefix("# ") {
                    plan.title = h.trim().to_owned();
                    continue;
                }
                if t.is_empty() {
                    continue;
                }
                return Err("a plan starts with a `# Title` line".into());
            }
            if let Some(s) = numbered(line).filter(|_| !raw.starts_with(char::is_whitespace) || in_steps) {
                in_steps = true;
                plan.steps.push(PlanStep { sentence: s.to_owned(), expect: Vec::new() });
                continue;
            }
            if in_steps {
                let item = t.trim_start_matches(['-', '*']).trim();
                if let (Some(e), Some(last)) = (lower_prefix(item, "expect:").or_else(|| lower_prefix(item, "expected:")), plan.steps.last_mut()) {
                    if !e.trim().is_empty() {
                        last.expect.push(e.trim().to_owned());
                    }
                }
                continue;
            }
            if let Some(r) = lower_prefix(t, "start:") {
                plan.start = parse_start(r);
            } else if let Some(r) = lower_prefix(t, "tags:") {
                plan.tags = r.split(',').map(|x| x.trim().trim_start_matches('#').to_owned()).filter(|x| !x.is_empty()).collect();
            } else if let Some(r) = lower_prefix(t, "flaky:") {
                let r = r.trim();
                let (reason, retries) = match r.rfind("(retries ") {
                    Some(i) => (r[..i].trim().to_owned(), r[i + 9..].trim_end_matches(')').trim().parse().unwrap_or(2)),
                    None => (r.to_owned(), 2),
                };
                plan.flaky = Some(Flaky { reason, retries });
            } else {
                desc.push(line);
            }
        }
        if plan.title.is_empty() {
            return Err("a plan starts with a `# Title` line".into());
        }
        plan.description = desc.join("\n").trim().to_owned();
        Ok(plan)
    }

    pub fn print(&self) -> String {
        let mut o = format!("# {}\n", self.title);
        if !self.description.is_empty() {
            o.push_str(&format!("\n{}\n", self.description));
        }
        let mut meta = Vec::new();
        if let Some(s) = print_start(&self.start) {
            meta.push(format!("Start: {s}"));
        }
        if !self.tags.is_empty() {
            meta.push(format!("Tags: {}", self.tags.join(", ")));
        }
        if let Some(f) = &self.flaky {
            meta.push(format!("Flaky: {} (retries {})", f.reason, f.retries));
        }
        if !meta.is_empty() {
            o.push_str(&format!("\n{}\n", meta.join("\n")));
        }
        if !self.steps.is_empty() {
            o.push('\n');
        }
        for (i, s) in self.steps.iter().enumerate() {
            o.push_str(&format!("{}. {}\n", i + 1, s.sentence));
            for e in &s.expect {
                o.push_str(&format!("   - Expect: {e}\n"));
            }
        }
        o
    }

    /// The folder part of the id (`""` at the top).
    pub fn folder(&self) -> String {
        self.id.rsplit_once('/').map(|(f, _)| f.to_owned()).unwrap_or_default()
    }

    /// The name part of the id.
    pub fn name(&self) -> String {
        self.id.rsplit('/').next().unwrap_or(&self.id).to_owned()
    }

    /// A first step that only says where to start (`Start signed in as Starter`, `Start in Home`)
    /// becomes the plan's `Start:` when it has none.
    pub fn hoist_start(&mut self) {
        if self.start != Start::None {
            return;
        }
        let Some(first) = self.steps.first() else { return };
        let s = first.sentence.trim().trim_end_matches('.');
        let Some(rest) = lower_prefix(s, "start ") else { return };
        let rest = rest.trim();
        let start = if let Some(p) = lower_prefix(rest, "signed in as ") {
            Start::Route { route: "/".into(), profile: Some(clean(p).trim_start_matches("a ").trim_start_matches("an ").to_owned()) }
        } else if let Some(p) = lower_prefix(rest, "as ") {
            Start::Route { route: "/".into(), profile: Some(clean(p)) }
        } else if let Some(p) = lower_prefix(rest, "in ").or_else(|| lower_prefix(rest, "at ")).or_else(|| lower_prefix(rest, "from ")) {
            let p = clean(p);
            if p.starts_with('/') { Start::Route { route: p, profile: None } } else { Start::State { id: p } }
        } else {
            return;
        };
        self.start = start;
        self.steps.remove(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "# Add a panda\n\nAdds a panda through the dialog\nand checks it is listed.\n\nStart: state home\nTags: smoke, items\nFlaky: the list loads late (retries 3)\n\n1. Click Add\n2. Fill Bamboo into Name\n   - Expect: See Bamboo\n   - Expect: Name has value Bamboo\n3. Click Save\n";

    #[test]
    fn parse_print_round_trip() {
        let p = Plan::parse("shop/add-panda", TEXT).unwrap();
        assert_eq!(p.title, "Add a panda");
        assert_eq!(p.description, "Adds a panda through the dialog\nand checks it is listed.");
        assert_eq!(p.start, Start::State { id: "home".into() });
        assert_eq!(p.tags, ["smoke", "items"]);
        assert_eq!(p.flaky, Some(Flaky { reason: "the list loads late".into(), retries: 3 }));
        assert_eq!(p.steps.len(), 3);
        assert_eq!(p.steps[1], PlanStep { sentence: "Fill Bamboo into Name".into(), expect: vec!["See Bamboo".into(), "Name has value Bamboo".into()] });
        assert_eq!(p.folder(), "shop");
        assert_eq!(p.name(), "add-panda");
        assert_eq!(p.print(), TEXT);
        assert_eq!(Plan::parse("x", &p.print()).unwrap().steps, p.steps);
    }

    #[test]
    fn starts_parse_both_ways() {
        for (text, start) in [
            ("signed in as starter", Start::Route { route: "/".into(), profile: Some("starter".into()) }),
            ("route /items, signed in as admin", Start::Route { route: "/items".into(), profile: Some("admin".into()) }),
            ("/items", Start::Route { route: "/items".into(), profile: None }),
            ("state `add-dialog`", Start::State { id: "add-dialog".into() }),
        ] {
            let s = parse_start(text);
            assert_eq!(s, start, "{text}");
            assert_eq!(parse_start(&print_start(&s).unwrap()), s);
        }
    }

    #[test]
    fn a_leading_start_step_is_hoisted() {
        let mut p = Plan::parse("a", "# T\n\n1. Start signed in as a Starter user\n2. Click Pro\n").unwrap();
        p.hoist_start();
        assert_eq!(p.start, Start::Route { route: "/".into(), profile: Some("Starter user".into()) });
        assert_eq!(p.steps.len(), 1);
        let mut q = Plan::parse("a", "# T\n\n1. Start in Home\n").unwrap();
        q.hoist_start();
        assert_eq!(q.start, Start::State { id: "Home".into() });
    }

    #[test]
    fn a_plan_needs_a_title() {
        assert!(Plan::parse("a", "1. Click Add\n").is_err());
    }
}
