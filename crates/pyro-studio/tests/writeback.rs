//! Write-back against fixture projects in temp folders: every intent kind, every refusal kind,
//! byte-equality outside the hunks, the theme file, and the formatter hook.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use pyro_studio::edit::{Change, EditIntent, Scope, Target};
use pyro_studio::inspect::Source;
use pyro_studio::writeback::{self, Choice, Options, Place, RefusalKind, WritePlan};

const APP: &str = r#"import { Button } from "./Button";

export default function App(props: { className?: string }) {
  const title = "Hi";
  return (
    <main className="min-h-screen p-4 bg-white">
      <h1 className="text-2xl   font-bold">Welcome</h1>
      <p>{title}</p>
      <ul>
        {items.map((i) => (
          <li key={i} className="px-2">{i}</li>
        ))}
      </ul>
      <Button>One</Button>
      <Button>Two</Button>
      <section className={cn("flex gap-2", props.className)}>x</section>
      <div className={props.className}>y</div>
      <div className={on ? "a" : "b"}>z</div>
      <div {...rest}>w</div>
      <span style={{ padding: 8 }}>s</span>
      <a href="/x" title={t}>link</a>
      <i className={`icon ${size} mr-1`}>i</i>
      <footer>© 2026</footer>
      <em className={cn(on && "x")}>e</em>
    </main>
  );
}
"#;

const BUTTON: &str = r#"export function Button({ children, className }) {
  return <button className={cn("rounded px-3", className)}>{children}</button>;
}
"#;

const SOLO: &str = r#"export function Badge() {
  return <span className="inline-flex px-2">new</span>;
}
"#;

const CSS: &str = r#"@import "tailwindcss";

@theme {
  --color-brand: #336699;
  --color-ink: #16181d;
}

:root {
  --radius: 8px;
}

.dark {
  --color-brand: #99ccff;
}
"#;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("pyro-writeback-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/App.tsx"), APP).unwrap();
        std::fs::write(dir.join("src/Button.tsx"), BUTTON).unwrap();
        std::fs::write(dir.join("src/Badge.tsx"), SOLO).unwrap();
        std::fs::write(dir.join("src/index.css"), CSS).unwrap();
        Fixture { dir: dir.canonicalize().unwrap() }
    }

    /// The target of the element whose opening tag starts at `needle` in `file`.
    fn target(&self, file: &str, needle: &str, tag: &str) -> Target {
        let text = std::fs::read_to_string(self.dir.join(file)).unwrap();
        let at = text.find(needle).unwrap_or_else(|| panic!("{needle} not in {file}"));
        let line = text[..at].matches('\n').count() as u32 + 1;
        let column = (text[..at].rsplit('\n').next().unwrap().chars().count() + 1) as u32;
        Target { path: vec![0], tag: tag.into(), id: String::new(), classes: vec![], data_src: None, source: Some(Source { file: self.dir.join(file).to_string_lossy().into(), line, column, inferred: false }), text: String::new() }
    }

    fn plan(&self, changes: &[Change], opts: &Options) -> WritePlan {
        writeback::plan(changes, &self.dir, opts)
    }

    fn result(&self, plan: &WritePlan, file: &str) -> String {
        plan.edits.iter().find(|e| e.file == self.dir.join(file)).map(|e| e.result()).unwrap_or_else(|| std::fs::read_to_string(self.dir.join(file)).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn ch(id: u64, intent: EditIntent) -> Change {
    Change { id, intent, old: None, new: String::new() }
}
fn style(id: u64, t: &Target, p: &str, v: &str) -> Change {
    ch(id, EditIntent::SetStyle { target: t.clone(), property: p.into(), value: v.into() })
}

/// The edited text differs from the original only inside the hunks.
fn only_hunks_differ(plan: &WritePlan) {
    for e in &plan.edits {
        let new = e.result();
        let mut at = 0;
        let mut out = String::new();
        for h in &e.hunks {
            out += &e.base[at..h.start];
            out += &h.text;
            at = h.end;
        }
        out += &e.base[at..];
        assert_eq!(out, new);
        // Outside the hunks, bytes are the original's.
        let mut pos = 0;
        for h in &e.hunks {
            assert!(h.start >= pos);
            pos = h.end;
        }
    }
}

#[test]
fn style_replaces_the_utility_of_the_same_group_and_keeps_everything_else() {
    let f = Fixture::new("style");
    let main = f.target("src/App.tsx", "<main", "main");
    let plan = f.plan(&[style(1, &main, "padding", "24px"), style(2, &main, "background-color", "rgb(22, 24, 29)")], &Options::default());
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    only_hunks_differ(&plan);
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains(r#"<main className="min-h-screen p-6 bg-ink">"#), "{out}");
    assert_eq!(out.replace("p-6 bg-ink", "p-4 bg-white"), APP);
    assert_eq!(plan.written(), vec![1, 2]);
}

#[test]
fn style_uses_theme_tokens_arbitrary_values_and_shorthand_groups() {
    let f = Fixture::new("groups");
    let main = f.target("src/App.tsx", "<main", "main");
    let plan = f.plan(&[style(1, &main, "background-color", "#16181d"), style(2, &main, "width", "75px"), style(3, &main, "padding-left", "8px")], &Options::default());
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains(r#"className="min-h-screen p-4 bg-ink w-[75px] pl-2""#), "{out}");
    // A shorthand over narrower utilities removes them.
    let li = f.target("src/App.tsx", "<h1", "h1");
    let plan = f.plan(&[style(1, &li, "font-size", "14px"), style(2, &li, "font-weight", "600")], &Options::default());
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains(r#"<h1 className="text-sm   font-semibold">"#), "keeps its odd spacing: {out}");
    // An arbitrary property when no utility says it.
    let plan = f.plan(&[style(1, &li, "box-shadow", "0 1px 2px #000")], &Options::default());
    assert!(f.result(&plan, "src/App.tsx").contains("font-bold [box-shadow:0_1px_2px_#000]"));
}

#[test]
fn set_class_adds_removes_and_deduplicates() {
    let f = Fixture::new("class");
    let h1 = f.target("src/App.tsx", "<h1", "h1");
    let plan = f.plan(&[ch(1, EditIntent::SetClass { target: h1.clone(), add: vec!["underline".into(), "text-2xl".into(), "underline".into()], remove: vec!["font-bold".into()] })], &Options::default());
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains(r#"<h1 className="text-2xl underline">"#), "{out}");
    // An element without a className gets one.
    let p = f.target("src/App.tsx", "<footer", "footer");
    let plan = f.plan(&[style(1, &p, "color", "#fff")], &Options::default());
    assert!(f.result(&plan, "src/App.tsx").contains(r#"<footer className="text-white">"#));
}

#[test]
fn class_inside_cn_and_templates() {
    let f = Fixture::new("cn");
    let s = f.target("src/App.tsx", "<section", "section");
    let plan = f.plan(&[style(1, &s, "gap", "16px"), style(2, &s, "padding", "8px")], &Options::default());
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains(r#"cn("flex gap-4 p-2", props.className)"#), "{out}");
    let i = f.target("src/App.tsx", "<i ", "i");
    let plan = f.plan(&[style(1, &i, "margin-right", "8px")], &Options::default());
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains("className={`icon ${size} mr-2`}"), "{out}");
    // No plain string in the call: a new one goes first.
    let e = f.target("src/App.tsx", "<em", "em");
    let plan = f.plan(&[style(1, &e, "opacity", "0.5")], &Options::default());
    assert!(f.result(&plan, "src/App.tsx").contains(r#"cn("opacity-50", on && "x")"#));
}

#[test]
fn text_and_attributes() {
    let f = Fixture::new("text");
    let h1 = f.target("src/App.tsx", "<h1", "h1");
    let a = f.target("src/App.tsx", "<a ", "a");
    let footer = f.target("src/App.tsx", "<footer", "footer");
    let plan = f.plan(
        &[
            ch(1, EditIntent::SetText { target: h1, text: "Hello & welcome".into() }),
            ch(2, EditIntent::SetAttribute { target: a.clone(), name: "href".into(), value: Some("/docs".into()) }),
            ch(3, EditIntent::SetAttribute { target: a, name: "rel".into(), value: Some("noopener".into()) }),
            ch(4, EditIntent::SetText { target: footer, text: "© 2027".into() }),
        ],
        &Options::default(),
    );
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    only_hunks_differ(&plan);
    let out = f.result(&plan, "src/App.tsx");
    assert!(out.contains(r#"<h1 className="text-2xl   font-bold">{"Hello & welcome"}</h1>"#), "{out}");
    assert!(out.contains(r#"<a rel="noopener" href="/docs" title={t}>"#) || out.contains(r#"<a rel="noopener" href="/docs""#), "{out}");
    assert!(out.contains("<footer>© 2027</footer>"));
}

#[test]
fn refusals_say_why() {
    let f = Fixture::new("refuse");
    let kind = |c: Change| -> (RefusalKind, String) {
        let p = f.plan(&[c], &Options::default());
        assert!(p.edits.is_empty(), "{:?}", p.edits.iter().map(|e| e.result()).collect::<Vec<_>>());
        (p.refusals[0].kind, p.refusals[0].reason.clone())
    };
    let li = f.target("src/App.tsx", "<li ", "li");
    let (k, r) = kind(style(1, &li, "padding", "8px"));
    assert_eq!(k, RefusalKind::Repeated);
    assert!(r.contains("repeated") && r.contains("every item"), "{r}");

    let p = f.target("src/App.tsx", "<p>", "p");
    let (k, r) = kind(ch(1, EditIntent::SetText { target: p, text: "x".into() }));
    assert_eq!(k, RefusalKind::Dynamic);
    assert!(r.contains("`title`"), "{r}");

    let d = f.target("src/App.tsx", "<div className={props", "div");
    let (k, r) = kind(style(1, &d, "padding", "8px"));
    assert_eq!(k, RefusalKind::FromProps);
    assert!(r.contains("props.className"), "{r}");

    let d = f.target("src/App.tsx", "<div className={on", "div");
    let (k, r) = kind(style(1, &d, "padding", "8px"));
    assert_eq!(k, RefusalKind::Conditional);
    assert!(r.contains("condition"), "{r}");

    let d = f.target("src/App.tsx", "<div {...rest}", "div");
    let (k, r) = kind(style(1, &d, "padding", "8px"));
    assert_eq!(k, RefusalKind::Spread);
    assert!(r.contains("spread"), "{r}");

    let a = f.target("src/App.tsx", "<a ", "a");
    let (k, r) = kind(ch(1, EditIntent::SetAttribute { target: a, name: "title".into(), value: Some("x".into()) }));
    assert_eq!(k, RefusalKind::Dynamic);
    assert!(r.contains("computed"), "{r}");

    // The source position is a guess, and the element cannot be told from the others.
    let mut t = f.target("src/App.tsx", "<div className={props", "div");
    t.source.as_mut().unwrap().inferred = true;
    t.classes = vec![];
    let (k, _) = kind(style(1, &t, "padding", "8px"));
    assert_eq!(k, RefusalKind::Inferred);
    let mut t = f.target("src/App.tsx", "<div className={props", "div");
    t.source = None;
    assert_eq!(kind(style(1, &t, "padding", "8px")).0, RefusalKind::Inferred);

    let no = f.target("src/App.tsx", "<main", "table");
    assert_eq!(kind(style(1, &no, "padding", "8px")).0, RefusalKind::NotFound);
}

#[test]
fn an_inferred_source_is_used_when_tag_classes_and_text_identify_one_element() {
    let f = Fixture::new("inferred");
    let mut t = f.target("src/App.tsx", "<h1", "h1");
    t.source.as_mut().unwrap().inferred = true;
    t.classes = vec!["text-2xl".into(), "font-bold".into()];
    t.text = "Welcome".into();
    let plan = f.plan(&[style(1, &t, "color", "#336699")], &Options::default());
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    assert!(f.result(&plan, "src/App.tsx").contains("text-brand"));
}

#[test]
fn loops_can_be_edited_when_the_designer_chose_all_items() {
    let f = Fixture::new("loop");
    let li = f.target("src/App.tsx", "<li ", "li");
    let mut opts = Options::default();
    opts.choices.insert(1, Choice::AllInstances);
    let plan = f.plan(&[style(1, &li, "padding-left", "16px")], &opts);
    assert!(plan.refusals.is_empty());
    assert!(f.result(&plan, "src/App.tsx").contains(r#"className="px-2 pl-4""#));
}

#[test]
fn shared_components_offer_places_and_write_either_scope() {
    let f = Fixture::new("shared");
    let b = f.target("src/Button.tsx", "<button", "button");
    let change = style(1, &b, "background-color", "#16181d");
    let plan = f.plan(&[change.clone()], &Options::default());
    let r = &plan.refusals[0];
    assert_eq!(r.kind, RefusalKind::Shared);
    assert_eq!(r.choices.len(), 2, "{:?}", r.choices);
    assert!(r.reason.contains("<Button>") && r.reason.contains("2 places"), "{}", r.reason);
    // All instances: the component's own className.
    let mut opts = Options::default();
    opts.choices.insert(1, Choice::AllInstances);
    let all = f.plan(&[change.clone()], &opts);
    assert!(f.result(&all, "src/Button.tsx").contains(r#"cn("rounded px-3 bg-ink", className)"#));
    // This instance: the usage passes className.
    opts.choices.insert(1, Choice::Instance(r.choices[1].clone()));
    let one = f.plan(&[change], &opts);
    assert!(one.refusals.is_empty(), "{:?}", one.refusals);
    let out = f.result(&one, "src/App.tsx");
    assert!(out.contains(r#"<Button>One</Button>"#) && out.contains(r#"<Button className="bg-ink">Two</Button>"#), "{out}");
    // A component used once is just an element.
    let badge = f.target("src/Badge.tsx", "<span", "span");
    let plan = f.plan(&[style(1, &badge, "padding", "16px")], &Options::default());
    assert!(plan.refusals.is_empty());
    assert!(f.result(&plan, "src/Badge.tsx").contains(r#"inline-flex p-4"#));
}

#[test]
fn an_existing_style_object_keeps_its_property() {
    let f = Fixture::new("styleobj");
    let s = f.target("src/App.tsx", "<span", "span");
    let plan = f.plan(&[style(1, &s, "padding", "12px")], &Options::default());
    assert!(f.result(&plan, "src/App.tsx").contains("style={{ padding: 12 }}"));
}

#[test]
fn tokens_edit_the_declaration_in_its_scope_or_add_it() {
    let f = Fixture::new("tokens");
    let tok = |id, name: &str, v: &str, scope| ch(id, EditIntent::SetToken { name: name.into(), value: v.into(), scope });
    let plan = f.plan(&[tok(1, "--color-brand", "rgb(17, 34, 51)", Scope::Light)], &Options::default());
    let out = f.result(&plan, "src/index.css");
    assert_eq!(out, CSS.replace("--color-brand: #336699;", "--color-brand: #112233;"));
    only_hunks_differ(&plan);
    // Dark has its own declaration.
    let plan = f.plan(&[tok(1, "--color-brand", "#aabbcc", Scope::Dark)], &Options::default());
    assert_eq!(f.result(&plan, "src/index.css"), CSS.replace("--color-brand: #99ccff;", "--color-brand: #aabbcc;"));
    // Dark has none: added to the .dark block, in its indentation.
    let plan = f.plan(&[tok(1, "--color-ink", "#000000", Scope::Dark)], &Options::default());
    assert_eq!(f.result(&plan, "src/index.css"), CSS.replace("  --color-brand: #99ccff;\n}", "  --color-brand: #99ccff;\n  --color-ink: #000000;\n}"));
    // Both: every scope that declares it.
    let plan = f.plan(&[tok(1, "--color-brand", "#abcdef", Scope::Both)], &Options::default());
    let out = f.result(&plan, "src/index.css");
    assert!(out.contains("--color-brand: #abcdef;") && !out.contains("#99ccff") && !out.contains("#336699"), "{out}");
    // Unknown token.
    let plan = f.plan(&[tok(1, "--nope", "1", Scope::Both)], &Options::default());
    assert_eq!(plan.refusals[0].kind, RefusalKind::NoTheme);
    // Both with no dark declaration changes the light one only.
    std::fs::write(f.dir.join("src/index.css"), "@theme {\n  --color-a: #111;\n}\n").unwrap();
    let plan = f.plan(&[tok(1, "--color-a", "#333", Scope::Both)], &Options::default());
    assert_eq!(f.result(&plan, "src/index.css"), "@theme {\n  --color-a: #333333;\n}\n");
    // A new .dark block when the file has none.
    std::fs::write(f.dir.join("src/index.css"), "@theme {\n  --color-a: #111;\n}\n").unwrap();
    let plan = f.plan(&[tok(1, "--color-a", "#222", Scope::Dark)], &Options::default());
    assert_eq!(f.result(&plan, "src/index.css"), "@theme {\n  --color-a: #111;\n}\n\n.dark {\n  --color-a: #222;\n}\n");
}

#[test]
fn apply_writes_files_and_preview_is_a_unified_diff() {
    let f = Fixture::new("apply");
    let main = f.target("src/App.tsx", "<main", "main");
    let plan = f.plan(&[style(1, &main, "padding", "24px")], &Options::default());
    let diffs = plan.preview();
    assert_eq!(diffs.len(), 1);
    assert!(diffs[0].diff.contains("-    <main className=\"min-h-screen p-4 bg-white\">\n+    <main className=\"min-h-screen p-6 bg-white\">"), "{}", diffs[0].diff);
    let written = plan.apply().unwrap();
    assert_eq!(written.len(), 1);
    assert!(std::fs::read_to_string(f.dir.join("src/App.tsx")).unwrap().contains("p-6"));
    // The file changed under the plan: refuse.
    assert!(plan.apply().is_err());
    // No formatter in this project.
    assert_eq!(writeback::detect_formatter(&f.dir), None);
    assert!(writeback::format_files(&f.dir, &written).tool.is_none());
    std::fs::write(f.dir.join("package.json"), r#"{"devDependencies":{"prettier":"3"}}"#).unwrap();
    assert_eq!(writeback::detect_formatter(&f.dir), Some("prettier"));
    let _ = (HashMap::<u8, u8>::new(), Place { file: String::new(), line: 0, column: 0 }, Path::new(""));
}
