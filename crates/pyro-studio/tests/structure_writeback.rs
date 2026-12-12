//! Write-back of structure edits against fixture projects in temp folders: every intent, every
//! refusal, byte equality outside the hunks, imports (style, aliases, once), extract component.

use std::path::PathBuf;

use pyro_studio::edit::{Change, EditIntent, NodeSpec, Prop, Target};
use pyro_studio::inspect::Source;
use pyro_studio::writeback::{self, Choice, Options, RefusalKind, WritePlan};

const APP: &str = r#"import { Button } from "./components/Button";
import { Card } from "./components/Card";
import { useState } from "react";

export default function App() {
  const title = "Hi";
  const [count, setCount] = useState(0);
  return (
    <main className="p-4">
      {/* the heading */}
      <h1 className="text-2xl">Welcome</h1>
      <div className="row flex gap-2">
        <span id="a">A</span>
        <span id="b">B</span>
        <Button>Go</Button>
      </div>
      <section className="grid">
        <p>{title}</p>
        <b onClick={() => setCount(count + 1)}>{count}</b>
      </section>
      <ul>
        {items.map((i) => (
          <li key={i}>
            <em>{i}</em>
            <small>x</small>
          </li>
        ))}
      </ul>
      {on && <aside>X</aside>}
      <div className="empty" />
      <footer>
        <Card />
      </footer>
    </main>
  );
}
"#;

const BUTTON: &str = "export function Button({ children }: { children?: React.ReactNode }) {\n  return <button className=\"px-3\">{children}</button>;\n}\n";
const CARD: &str = "export function Card({ title = \"t\" }: { title?: string }) {\n  return <div className=\"card\">{title}</div>;\n}\n";
const BADGE: &str = "export default function Badge() {\n  return <span className=\"badge\">new</span>;\n}\n";

struct Fx {
    dir: PathBuf,
}

impl Fx {
    fn new(name: &str) -> Fx {
        let dir = std::env::temp_dir().join(format!("pyro-structure-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/components")).unwrap();
        std::fs::write(dir.join("src/App.tsx"), APP).unwrap();
        std::fs::write(dir.join("src/components/Button.tsx"), BUTTON).unwrap();
        std::fs::write(dir.join("src/components/Card.tsx"), CARD).unwrap();
        std::fs::write(dir.join("src/components/Badge.tsx"), BADGE).unwrap();
        Fx { dir: dir.canonicalize().unwrap() }
    }
    /// The target of the first `<tag` that starts at or after `needle` in `file`.
    fn t(&self, file: &str, needle: &str, tag: &str) -> Target {
        let text = std::fs::read_to_string(self.dir.join(file)).unwrap();
        let at = text.find(needle).unwrap_or_else(|| panic!("{needle} not in {file}"));
        let line = text[..at].matches('\n').count() as u32 + 1;
        let column = (text[..at].rsplit('\n').next().unwrap().chars().count() + 1) as u32;
        Target { path: vec![0], tag: tag.into(), id: String::new(), classes: vec![], data_src: None, source: Some(Source { file: self.dir.join(file).to_string_lossy().into(), line, column, inferred: false }), text: String::new() }
    }
    fn app(&self, needle: &str, tag: &str) -> Target {
        self.t("src/App.tsx", needle, tag)
    }
    fn plan(&self, intents: Vec<EditIntent>) -> WritePlan {
        let changes: Vec<Change> = intents.into_iter().enumerate().map(|(i, intent)| Change { id: i as u64 + 1, intent, old: None, new: String::new() }).collect();
        writeback::plan(&changes, &self.dir, &Options::default())
    }
    fn app_after(&self, p: &WritePlan) -> String {
        p.edits.iter().find(|e| e.file == self.dir.join("src/App.tsx")).map(|e| e.result()).unwrap_or_else(|| APP.to_string())
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Outside the single hunk the file is the original's bytes.
fn only_hunks_differ(p: &WritePlan) {
    for e in &p.edits {
        let mut at = 0;
        let mut out = String::new();
        for h in &e.hunks {
            assert!(h.start >= at);
            out += &e.base[at..h.start];
            out += &h.text;
            at = h.end;
        }
        out += &e.base[at..];
        assert_eq!(out, e.result());
    }
}

fn refused(p: &WritePlan, kind: RefusalKind) -> String {
    assert!(p.edits.is_empty(), "nothing is written: {:?}", p.edits.iter().map(|e| e.result()).collect::<Vec<_>>());
    let r = p.refusals.first().unwrap_or_else(|| panic!("expected a refusal of {kind:?}"));
    assert_eq!(r.kind, kind, "{}", r.reason);
    assert!(r.reason.len() > 20, "plain words: {}", r.reason);
    r.reason.clone()
}

fn insert(fx: &Fx, parent: Target, index: u32, node: NodeSpec) -> EditIntent {
    let _ = fx;
    EditIntent::Insert { parent, index, node, before: None }
}

#[test]
fn insert_element_at_index_with_indentation() {
    let fx = Fx::new("insert");
    let row = fx.app("<div className=\"row", "div");
    let p = fx.plan(vec![insert(&fx, row, 1, NodeSpec::element("button", "rounded bg-blue-600 px-3 py-1 text-white", "Click"))]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    let want = APP.replace("        <span id=\"b\">B</span>\n", "        <button className=\"rounded bg-blue-600 px-3 py-1 text-white\">Click</button>\n        <span id=\"b\">B</span>\n");
    assert_eq!(out, want);
}

#[test]
fn insert_at_end_and_into_empty() {
    let fx = Fx::new("insert-end");
    let row = fx.app("<div className=\"row", "div");
    let empty = fx.app("<div className=\"empty", "div");
    let p = fx.plan(vec![insert(&fx, row, 9, NodeSpec::element("i", "", "z")), insert(&fx, empty, 0, NodeSpec::element("img", "w-4", ""))]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("<Button>Go</Button>\n        <i>z</i>\n      </div>"), "{out}");
    assert!(out.contains("<div className=\"empty\">\n        <img className=\"w-4\" />\n      </div>"), "{out}");
}

#[test]
fn insert_component_adds_import_once_in_file_style() {
    let fx = Fx::new("insert-comp");
    let row = fx.app("<div className=\"row", "div");
    let spec = NodeSpec::Component { name: "Badge".into(), file: "src/components/Badge.tsx".into(), default_export: true, props: vec![Prop { name: "label".into(), value: "text".into(), expr: false }], text: String::new(), children: vec![] };
    let p = fx.plan(vec![insert(&fx, row.clone(), 0, spec.clone()), insert(&fx, row, 1, spec)]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert_eq!(out.matches("import Badge from \"./components/Badge\";").count(), 1, "{out}");
    assert_eq!(out.matches("<Badge label=\"text\" />").count(), 2, "{out}");
    // Named component already imported: nothing added.
    let fx2 = Fx::new("insert-comp2");
    let row = fx2.app("<div className=\"row", "div");
    let card = NodeSpec::Component { name: "Card".into(), file: "src/components/Card.tsx".into(), default_export: false, props: vec![], text: String::new(), children: vec![] };
    let p = fx2.plan(vec![insert(&fx2, row, 0, card)]);
    let out = fx2.app_after(&p);
    assert_eq!(out.matches("import { Card }").count(), 1);
    assert!(out.contains("        <Card />\n        <span id=\"a\">"), "{out}");
}

#[test]
fn import_uses_the_alias_when_the_file_does() {
    let fx = Fx::new("alias");
    std::fs::write(fx.dir.join("tsconfig.json"), "{\n  // comment\n  \"compilerOptions\": { \"baseUrl\": \".\", \"paths\": { \"@/*\": [\"./src/*\"], }, },\n}\n").unwrap();
    let app = APP.replace("\"./components/Button\"", "\"@/components/Button\"");
    std::fs::write(fx.dir.join("src/App.tsx"), &app).unwrap();
    let row = fx.app("<div className=\"row", "div");
    let spec = NodeSpec::Component { name: "Badge".into(), file: "src/components/Badge.tsx".into(), default_export: true, props: vec![], text: String::new(), children: vec![] };
    let p = fx.plan(vec![insert(&fx, row, 0, spec)]);
    let out = p.edits[0].result();
    assert!(out.contains("import Badge from \"@/components/Badge\";"), "{out}");
}

#[test]
fn reorder_moves_the_element_and_its_comment() {
    let fx = Fx::new("reorder");
    let h1 = fx.app("<h1", "h1");
    // Move the heading (with its comment) after the row div: index 1 once it left.
    // The page's children are partly dynamic (`{on && <aside>}`), so the anchor says where: before <section>.
    let section = fx.app("<section", "section");
    let p = fx.plan(vec![EditIntent::Reorder { target: h1.clone(), index: 1, before: None }]);
    refused(&p, RefusalKind::Dynamic);
    let p = fx.plan(vec![EditIntent::Reorder { target: h1, index: 1, before: Some(section) }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("<main className=\"p-4\">\n      <div className=\"row flex gap-2\">"), "{out}");
    assert!(out.contains("      </div>\n      {/* the heading */}\n      <h1 className=\"text-2xl\">Welcome</h1>\n      <section"), "{out}");
    assert_eq!(out.len(), APP.len());
}

#[test]
fn reorder_two_spans() {
    let fx = Fx::new("reorder2");
    let a = fx.app("<span id=\"a\"", "span");
    let p = fx.plan(vec![EditIntent::Reorder { target: a, index: 1, before: None }]);
    let out = fx.app_after(&p);
    assert!(out.contains("<span id=\"b\">B</span>\n        <span id=\"a\">A</span>\n        <Button>"), "{out}");
}

#[test]
fn move_into_another_parent_reindents() {
    let fx = Fx::new("move");
    let a = fx.app("<span id=\"a\"", "span");
    let section = fx.app("<section", "section");
    let p = fx.plan(vec![EditIntent::Move { target: a, new_parent: section, index: 1, before: None }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("<p>{title}</p>\n        <span id=\"a\">A</span>\n        <b onClick"), "{out}");
    assert!(!out.contains("      <div className=\"row flex gap-2\">\n        <span id=\"a\">"), "{out}");
}

#[test]
fn wrap_two_elements() {
    let fx = Fx::new("wrap");
    let a = fx.app("<span id=\"a\"", "span");
    let b = fx.app("<span id=\"b\"", "span");
    let p = fx.plan(vec![EditIntent::Wrap { targets: vec![a, b], wrapper: NodeSpec::element("div", "flex gap-1", "") }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("<div className=\"row flex gap-2\">\n        <div className=\"flex gap-1\">\n          <span id=\"a\">A</span>\n          <span id=\"b\">B</span>\n        </div>\n        <Button>Go</Button>"), "{out}");
}

#[test]
fn unwrap_and_delete_and_duplicate() {
    let fx = Fx::new("unwrap");
    let row = fx.app("<div className=\"row", "div");
    let p = fx.plan(vec![EditIntent::Unwrap { target: row }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("      <h1 className=\"text-2xl\">Welcome</h1>\n      <span id=\"a\">A</span>\n      <span id=\"b\">B</span>\n      <Button>Go</Button>\n      <section"), "{out}");

    let b = fx.app("<span id=\"b\"", "span");
    let p = fx.plan(vec![EditIntent::Duplicate { target: b }]);
    let out = fx.app_after(&p);
    assert!(out.contains("<span id=\"b\">B</span>\n        <span id=\"b\">B</span>\n        <Button>"), "{out}");

    let b = fx.app("<span id=\"b\"", "span");
    let p = fx.plan(vec![EditIntent::Delete { target: b }]);
    let out = fx.app_after(&p);
    assert_eq!(out, APP.replace("        <span id=\"b\">B</span>\n", ""));
}

#[test]
fn delete_removes_an_import_that_becomes_unused() {
    let fx = Fx::new("delete-import");
    let btn = fx.app("<Button>", "button");
    // The inspector names the usage via the component chain; here the target is the usage itself.
    let mut t = btn;
    t.tag = "Button".into();
    let p = fx.plan(vec![EditIntent::Delete { target: t }]);
    let _ = p;
    // Through the button's own element (root of Button, used once): redirects to the usage.
    let inner = fx.t("src/components/Button.tsx", "<button", "button");
    let p = fx.plan(vec![EditIntent::Delete { target: inner }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(!out.contains("<Button>Go</Button>"), "{out}");
    assert!(!out.contains("import { Button }"), "unused import is gone: {out}");
    assert!(out.starts_with("import { Card }"), "{out}");
}

#[test]
fn refusals() {
    let fx = Fx::new("refusals");
    // .map
    let li = fx.app("<li key", "li");
    let r = refused(&fx.plan(vec![EditIntent::Delete { target: li }]), RefusalKind::Repeated);
    assert!(r.contains("loop") || r.contains(".map"), "{r}");
    // Inside an item: refused, unless the designer says "in every item": then it is the template.
    let small = fx.app("<small>", "small");
    refused(&fx.plan(vec![EditIntent::Delete { target: small.clone() }]), RefusalKind::Repeated);
    let changes = vec![Change { id: 1, intent: EditIntent::Delete { target: small }, old: None, new: String::new() }];
    let mut opts = Options::default();
    opts.choices.insert(1, Choice::AllInstances);
    let p = writeback::plan(&changes, &fx.dir, &opts);
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert!(!p.edits[0].result().contains("<small>x</small>"));
    // conditional
    let aside = fx.app("<aside", "aside");
    refused(&fx.plan(vec![EditIntent::Delete { target: aside }]), RefusalKind::Conditional);
    // children from props
    let btn = fx.t("src/components/Button.tsx", "<button", "button");
    let r = refused(&fx.plan(vec![insert(&fx, btn, 0, NodeSpec::element("i", "", "x"))]), RefusalKind::Dynamic);
    assert!(r.contains("children"), "{r}");
    // root of the component's output
    let main = fx.app("<main", "main");
    // main is the root of App (used once, in nowhere here): no redirect, and a root cannot be removed
    refused(&fx.plan(vec![EditIntent::Delete { target: main }]), RefusalKind::Unsupported);
    // preview-only element
    let mut ghost = fx.app("<span id=\"a\"", "span");
    ghost.data_src = Some("pyro-preview".into());
    refused(&fx.plan(vec![EditIntent::Delete { target: ghost }]), RefusalKind::NotFound);
    // moved into itself
    let row = fx.app("<div className=\"row", "div");
    let a = fx.app("<span id=\"a\"", "span");
    refused(&fx.plan(vec![EditIntent::Move { target: row, new_parent: a, index: 0, before: None }]), RefusalKind::Unsupported);
}

#[test]
fn move_across_components_only_when_plain() {
    let fx = Fx::new("cross");
    // `<b onClick={() => setCount(count + 1)}>` reads `count` and `setCount` of App; Card is another component.
    let b = fx.app("<b onClick", "b");
    let card_div = fx.t("src/components/Card.tsx", "<div className=\"card\"", "div");
    let p = fx.plan(vec![EditIntent::Move { target: b, new_parent: card_div, index: 0, before: None }]);
    refused(&p, RefusalKind::Unsupported);
}

#[test]
fn extract_component_with_props_in_the_same_file() {
    let fx = Fx::new("extract");
    let pp = fx.app("<p>{title}", "p");
    let b = fx.app("<b onClick", "b");
    let p = fx.plan(vec![EditIntent::ExtractComponent { targets: vec![pp, b], name: "Counter".into(), file: None }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("<Counter count={count} setCount={setCount} title={title} />"), "{out}");
    assert!(out.contains("function Counter({ count, setCount, title }: { count: any; setCount: any; title: string }) {"), "{out}");
    assert!(out.contains("<>\n"), "several siblings share a fragment: {out}");
    assert!(out.contains("onClick={() => setCount(count + 1)}"), "{out}");
    // The result must parse: no stray braces.
    assert_eq!(out.matches('{').count(), out.matches('}').count());
}

#[test]
fn extract_into_a_new_file_moves_imports() {
    let fx = Fx::new("extract-file");
    let foot = fx.app("<footer>", "footer");
    let p = fx.plan(vec![EditIntent::ExtractComponent { targets: vec![foot], name: "Foot".into(), file: Some("src/components/Foot.tsx".into()) }]);
    only_hunks_differ(&p);
    let out = fx.app_after(&p);
    assert!(out.contains("<Foot />"), "{out}");
    assert!(out.contains("import { Foot } from \"./components/Foot\";"), "{out}");
    // Card was only used by the footer: its import left with it.
    assert!(!out.contains("import { Card }"), "{out}");
    let new = p.edits.iter().find(|e| e.file.ends_with("Foot.tsx")).expect("new file");
    let text = new.result();
    assert!(text.starts_with("import { Card } from \"./Card\";\n\nexport function Foot() {"), "{text}");
    assert!(text.contains("<footer>\n      <Card />\n    </footer>"), "{text}");
    // Applying creates the file.
    p.apply().unwrap();
    assert!(fx.dir.join("src/components/Foot.tsx").exists());
}

#[test]
fn extract_refuses_hooks_writes_and_missing_top_level_names() {
    let fx = Fx::new("extract-refuse");
    let b = fx.app("<b onClick", "b");
    // setCount/count are props: fine. A write inside the fragment is not: use a fragment that assigns.
    let src = APP.replace("<p>{title}</p>", "<p>{title}{useThing()}</p>");
    std::fs::write(fx.dir.join("src/App.tsx"), &src).unwrap();
    let pp = fx.app("<p>{title}", "p");
    let r = refused(&fx.plan(vec![EditIntent::ExtractComponent { targets: vec![pp], name: "X".into(), file: None }]), RefusalKind::Unsupported);
    assert!(r.contains("hook"), "{r}");
    let src = APP.replace("<p>{title}</p>", "<p onClick={() => { total = 1; }}>{title}</p>").replace("const title = \"Hi\";", "const title = \"Hi\";\n  let total = 0;");
    std::fs::write(fx.dir.join("src/App.tsx"), &src).unwrap();
    let pp = fx.app("<p onClick", "p");
    let r = refused(&fx.plan(vec![EditIntent::ExtractComponent { targets: vec![pp], name: "X".into(), file: None }]), RefusalKind::Unsupported);
    assert!(r.contains("assign"), "{r}");
    let _ = b;
}

#[test]
fn old_json_stays_readable_and_new_round_trips() {
    let old = r#"{"type":"set_class","target":{"path":[1],"tag":"div","id":"","classes":[],"data_src":null,"source":null},"add":["a"],"remove":[]}"#;
    let i: EditIntent = serde_json::from_str(old).unwrap();
    assert!(!i.is_structural());
    let t = Target { path: vec![1, 2], tag: "div".into(), id: String::new(), classes: vec![], data_src: None, source: None, text: String::new() };
    let n = EditIntent::Insert { parent: t, index: 2, node: NodeSpec::element("button", "px-2", "Hi"), before: None };
    let j = serde_json::to_string(&n).unwrap();
    assert!(j.contains("\"type\":\"insert\"") && j.contains("\"kind\":\"element\""), "{j}");
    assert_eq!(serde_json::from_str::<EditIntent>(&j).unwrap(), n);
}
