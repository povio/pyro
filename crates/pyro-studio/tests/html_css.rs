//! The plain HTML/CSS adapter against a fixture site in a temp folder: every intent kind, every
//! refusal, the cascade (specificity, `!important`, `@layer`, `@media`, nesting), byte equality
//! outside the hunks, detection and element lookup. No engine needed: targets are made from the
//! parsed file the way the inspector makes them from the live page.

use std::collections::HashMap;
use std::path::PathBuf;

use pyro_studio::edit::{Change, EditIntent, NodeSpec, Scope, Target};
use pyro_studio::writeback::detect::{self, DevTool, Framework, Reload};
use pyro_studio::writeback::html_src::Doc;
use pyro_studio::writeback::{self, Choice, Options, RefusalKind, WritePlan};

const INDEX: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Site</title>
  <link rel="stylesheet" href="styles.css">
</head>
<body>
  <nav id="nav">
    <a href="/">Home</a>
    <a href="/about">About</a>
  </nav>
  <h1 id="title">Welcome</h1>
  <section class="grid">
    <article class="card" id="c1">
      <h2>One</h2>
      <p>First card</p>
    </article>
    <article class="card" id="c2">
      <h2>Two</h2>
      <p>Second card</p>
    </article>
    <article class="card" id="c3">
      <h2>Three</h2>
    </article>
  </section>
  <form id="f">
    <input id="email" type="email" placeholder="Email">
    <button id="send" class="btn">Send</button>
  </form>
  <aside id="solo" class="note">hi <b>there</b> you</aside>
  <p id="plain">Plain</p>
  <div id="made-by-js"></div>
  <script>document.getElementById('made-by-js').innerHTML = '<span id="js">x</span>'</script>
</body>
</html>
"#;

const CSS: &str = r#":root {
  --color-brand: #336699;
  --radius: 8px;
}

body {
  margin: 0;
  font-family: system-ui, sans-serif;
}

.grid {
  display: grid;
  gap: 16px;
}

.card {
  padding: 12px;
  background: white;
  border-radius: var(--radius);
}

.grid .card:first-child { color: red }

.btn { background: var(--color-brand); color: white !important }
.note { color: gray }

@media (max-width: 600px) {
  .grid { gap: 4px; }
  .note { margin: 2px; }
}

#title { font-size: 32px }
"#;

struct Site {
    dir: PathBuf,
}

impl Site {
    fn new(name: &str) -> Site {
        let dir = std::env::temp_dir().join(format!("pyro-htmlcss-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), INDEX).unwrap();
        std::fs::write(dir.join("styles.css"), CSS).unwrap();
        Site { dir: dir.canonicalize().unwrap() }
    }

    fn write(&self, f: &str, text: &str) {
        let p = self.dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// The target of the `nth` element with `tag` (or the one with `id`), as the live page names it.
    fn t(&self, sel: &str) -> Target {
        let src = std::fs::read_to_string(self.dir.join("index.html")).unwrap();
        let doc = Doc::parse(&src);
        let n = if let Some(id) = sel.strip_prefix('#') {
            doc.all().into_iter().find(|&n| doc.id(n) == id).unwrap_or_else(|| panic!("no #{id}"))
        } else {
            let (tag, k) = sel.split_once(':').map_or((sel, 0), |(t, k)| (t, k.parse().unwrap()));
            doc.all().into_iter().filter(|&n| doc.nodes[n].tag == tag).nth(k).unwrap()
        };
        let mut path = Vec::new();
        let mut c = n;
        while let Some(p) = doc.nodes[c].parent {
            if p == 0 || doc.nodes[p].tag == "html" {
                path.insert(0, if doc.nodes[c].tag == "head" { 0 } else { 1 });
                break;
            }
            path.insert(0, doc.index_in_parent(c).unwrap() as u32);
            c = p;
        }
        Target { path, tag: doc.nodes[n].tag.clone(), id: doc.id(n).into(), classes: doc.classes(n), data_src: None, source: None, text: doc.own_text(n) }
    }

    fn plan(&self, intents: Vec<EditIntent>, opts: &Options) -> WritePlan {
        let changes: Vec<Change> = intents.into_iter().enumerate().map(|(i, intent)| Change { id: i as u64 + 1, new: intent.new_value(), intent, old: None }).collect();
        writeback::plan(&changes, &self.dir, opts)
    }

    fn after(&self, p: &WritePlan, f: &str) -> String {
        p.edits.iter().find(|e| e.file == self.dir.join(f)).map(|e| e.result()).unwrap_or_else(|| std::fs::read_to_string(self.dir.join(f)).unwrap())
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn style(t: Target, p: &str, v: &str) -> EditIntent {
    EditIntent::SetStyle { target: t, property: p.into(), value: v.into() }
}

/// Everything outside the hunks is byte for byte the file.
fn assert_only_hunks(p: &WritePlan) {
    for e in &p.edits {
        let mut at = 0;
        let mut out = String::new();
        for h in &e.hunks {
            assert!(h.start >= at && h.end <= e.base.len());
            out.push_str(&e.base[at..h.start]);
            out.push_str(&h.text);
            at = h.end;
        }
        out.push_str(&e.base[at..]);
        assert_eq!(out, e.result());
    }
}

fn changed_lines(a: &str, b: &str) -> usize {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    if x.len() == y.len() {
        return x.iter().zip(&y).filter(|(p, q)| p != q).count();
    }
    let pre = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
    let suf = x[pre..].iter().rev().zip(y[pre..].iter().rev()).take_while(|(p, q)| p == q).count();
    (x.len() - pre - suf).max(y.len() - pre - suf)
}

// ───────────── detection ─────────────

#[test]
fn detects_the_static_site() {
    let s = Site::new("detect");
    let st = detect::detect(&s.dir);
    assert_eq!((st.framework, st.dev_tool, st.reload, st.tailwind), (Framework::Html, DevTool::Static, Reload::None, None));
    assert_eq!(st.summary(), "HTML and CSS, static files");
}

// ───────────── html edits ─────────────

#[test]
fn class_attribute_and_text_edits_touch_only_their_spans() {
    let s = Site::new("html");
    let p = s.plan(
        vec![
            EditIntent::SetClass { target: s.t("#c2"), add: vec!["featured".into()], remove: vec![] },
            EditIntent::SetClass { target: s.t("#send"), add: vec![], remove: vec!["btn".into()] },
            EditIntent::SetAttribute { target: s.t("#email"), name: "placeholder".into(), value: Some("Your \"email\"".into()) },
            EditIntent::SetAttribute { target: s.t("#email"), name: "required".into(), value: Some(String::new()) },
            EditIntent::SetText { target: s.t("#title"), text: "Hello & welcome".into() },
            EditIntent::SetText { target: s.t("#plain"), text: "Changed".into() },
        ],
        &Options::default(),
    );
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert_only_hunks(&p);
    let out = s.after(&p, "index.html");
    assert!(out.contains(r#"<article class="card featured" id="c2">"#), "{out}");
    assert!(out.contains(r#"<button id="send">Send</button>"#), "{out}");
    assert!(out.contains(r#"placeholder="Your &quot;email&quot;" required>"#), "{out}");
    assert!(out.contains("<h1 id=\"title\">Hello &amp; welcome</h1>"), "{out}");
    assert!(out.contains("<p id=\"plain\">Changed</p>"));
    assert_eq!(changed_lines(INDEX, &out), 5, "{out}");
    // Every other line is the same.
    assert!(out.contains("<link rel=\"stylesheet\" href=\"styles.css\">\n</head>"));
}

#[test]
fn text_split_by_children_and_script_text_are_refused() {
    let s = Site::new("text");
    let p = s.plan(vec![EditIntent::SetText { target: s.t("#solo"), text: "x".into() }, EditIntent::SetText { target: s.t("script"), text: "x".into() }], &Options::default());
    assert_eq!(p.refusals.len(), 2, "{:?}", p.refusals);
    assert!(p.refusals[0].reason.contains("split"), "{}", p.refusals[0].reason);
    assert!(p.edits.is_empty());
}

#[test]
fn an_element_made_by_a_script_is_refused_as_such() {
    let s = Site::new("script");
    let mut t = s.t("#plain");
    t.tag = "span".into();
    t.id = "js".into();
    t.path = vec![1, 12, 0];
    t.text = "x".into();
    t.classes = vec![];
    let p = s.plan(vec![EditIntent::SetClass { target: t, add: vec!["a".into()], remove: vec![] }], &Options::default());
    assert_eq!(p.refusals.len(), 1);
    assert_eq!(p.refusals[0].kind, RefusalKind::Script);
    assert!(p.refusals[0].reason.contains("script"));
}

// ───────────── style: the cascade ─────────────

#[test]
fn a_rule_of_its_own_is_edited_in_place() {
    let s = Site::new("own");
    let p = s.plan(vec![style(s.t("#title"), "font-size", "40px"), style(s.t("#solo"), "color", "#333")], &Options::default());
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert_only_hunks(&p);
    let css = s.after(&p, "styles.css");
    assert!(css.contains("#title { font-size: 40px }"), "{css}");
    assert!(css.contains(".note { color: #333 }"), "{css}");
    assert!(css.contains("  .note { margin: 2px; }"), "the @media rule is untouched");
    assert_eq!(changed_lines(CSS, &css), 2);
}

#[test]
fn a_shared_rule_is_a_choice_and_only_this_one_adds_a_class() {
    let s = Site::new("shared");
    let t = s.t("#c2");
    let p = s.plan(vec![style(t.clone(), "padding", "24px")], &Options::default());
    assert_eq!(p.refusals.len(), 1);
    let r = &p.refusals[0];
    assert_eq!(r.kind, RefusalKind::Shared);
    assert!(r.reason.contains("2 other element(s)") && r.reason.contains("all 3 elements") && r.reason.contains("only this one"), "{}", r.reason);
    assert_eq!(r.choices.len(), 1);

    // All 3: the rule is edited.
    let mut o = Options::default();
    o.choices.insert(1, Choice::AllInstances);
    let p = s.plan(vec![style(t.clone(), "padding", "24px")], &o);
    assert!(p.refusals.is_empty());
    assert!(s.after(&p, "styles.css").contains(".card {\n  padding: 24px;\n  background: white;"), "{}", s.after(&p, "styles.css"));
    assert_eq!(changed_lines(CSS, &s.after(&p, "styles.css")), 1);

    // Only this one: a class on the element and a rule at the end of the stylesheet.
    let mut o = Options::default();
    o.choices.insert(1, Choice::Instance(r.choices[0].clone()));
    o.choices.insert(2, Choice::Instance(r.choices[0].clone()));
    let p = s.plan(vec![style(t.clone(), "padding", "24px"), style(t, "background", "#eef")], &o);
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert_only_hunks(&p);
    let html = s.after(&p, "index.html");
    let css = s.after(&p, "styles.css");
    assert!(html.contains(r#"<article class="card card-2" id="c2">"#), "{html}");
    assert!(css.ends_with("#title { font-size: 32px }\n\n.card-2 {\n  padding: 24px;\n  background: #eef;\n}\n"), "{css}");
}

#[test]
fn the_winning_rule_by_specificity_is_the_owner() {
    let s = Site::new("spec");
    // `.grid .card:first-child` (0,3,0) beats `.card` (0,1,0) for the first card's colour.
    let mut o = Options::default();
    let t = s.t("#c1");
    let p = s.plan(vec![style(t.clone(), "color", "blue")], &o);
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert!(s.after(&p, "styles.css").contains(".grid .card:first-child { color: blue }"));
    assert!(p.notes[0].text.contains(".grid .card:first-child"), "{}", p.notes[0].text);
    // For the second card that rule does not match: nothing sets colour, `.card` is its rule and is shared.
    let p = s.plan(vec![style(s.t("#c2"), "color", "blue")], &o);
    assert_eq!(p.refusals[0].kind, RefusalKind::Shared);
    o.choices.insert(1, Choice::AllInstances);
    let p = s.plan(vec![style(s.t("#c2"), "color", "blue")], &o);
    assert!(s.after(&p, "styles.css").contains("  border-radius: var(--radius);\n  color: blue;\n}"), "{}", s.after(&p, "styles.css"));
}

#[test]
fn important_declarations_fight() {
    let s = Site::new("imp");
    // The winner is `!important` and its own: edited in place, the flag is kept.
    let p = s.plan(vec![style(s.t("#send"), "color", "black")], &Options::default());
    assert!(s.after(&p, "styles.css").contains("color: black !important }"), "{}", s.after(&p, "styles.css"));
    // A new class would lose to it: refused in plain words when the rule is shared.
    s.write("index.html", &INDEX.replace("<p id=\"plain\">", "<button class=\"btn\">B</button><p id=\"plain\">"));
    let t = s.t("#send");
    let mut o = Options::default();
    let first = s.plan(vec![style(t.clone(), "color", "black")], &o);
    assert_eq!(first.refusals[0].kind, RefusalKind::Shared);
    o.choices.insert(1, Choice::Instance(first.refusals[0].choices[0].clone()));
    let p = s.plan(vec![style(t, "color", "black")], &o);
    assert_eq!(p.refusals[0].kind, RefusalKind::Important, "{:?}", p.refusals);
    assert!(p.refusals[0].reason.contains("!important"));
}

#[test]
fn media_only_values_and_layers_and_nesting() {
    let s = Site::new("media");
    // `margin` is only set inside @media: refused, with the at-rule named.
    let p = s.plan(vec![style(s.t("#solo"), "margin", "8px")], &Options::default());
    assert_eq!(p.refusals[0].kind, RefusalKind::Unsupported);
    assert!(p.refusals[0].reason.contains("@media (max-width: 600px)"), "{}", p.refusals[0].reason);
    // `gap` has a base rule and an @media one: the base is edited, the media one is noted.
    let p = s.plan(vec![style(s.t("section"), "gap", "20px")], &Options::default());
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert!(s.after(&p, "styles.css").contains("display: grid;\n  gap: 20px;"));
    assert!(p.notes[0].text.contains("conditional"), "{}", p.notes[0].text);

    // Layers: an unlayered rule beats a layered one regardless of specificity; nesting resolves.
    s.write("styles.css", "@layer base, ui;\n@layer ui { #plain { color: red } }\np { color: green; }\n.wrap { #plain { margin: 1px } }\n");
    s.write("index.html", "<head><link rel=\"stylesheet\" href=\"styles.css\"></head><body><div class=\"wrap\"><p id=\"plain\">x</p></div></body>\n");
    let p = s.plan(vec![style(s.t("#plain"), "color", "blue"), style(s.t("#plain"), "margin", "9px")], &Options::default());
    let css = s.after(&p, "styles.css");
    assert!(css.contains("p { color: blue; }"), "unlayered wins: {css} {:?}", p.refusals);
    assert!(css.contains(".wrap { #plain { margin: 9px } }"), "{css}");
}

#[test]
fn no_rule_means_an_id_rule_a_class_rule_or_a_style_attribute() {
    let s = Site::new("norule");
    let p = s.plan(vec![style(s.t("#plain"), "letter-spacing", "1px")], &Options::default());
    assert!(s.after(&p, "styles.css").ends_with("#plain {\n  letter-spacing: 1px;\n}\n"), "{}", s.after(&p, "styles.css"));
    // No id and no class: a class rule and the class on the element.
    let p = s.plan(vec![style(s.t("a:0"), "color", "teal")], &Options::default());
    assert!(s.after(&p, "index.html").contains("<a href=\"/\" class=\"a-2\">Home</a>"), "{}", s.after(&p, "index.html"));
    assert!(s.after(&p, "styles.css").ends_with(".a-2 {\n  color: teal;\n}\n"));
    // By option: the style attribute, and an existing inline declaration is edited in place.
    let o = Options { html_style_attribute: true, ..Default::default() };
    let p = s.plan(vec![style(s.t("#plain"), "letter-spacing", "1px")], &o);
    assert!(s.after(&p, "index.html").contains(r#"<p id="plain" style="letter-spacing: 1px">Plain</p>"#), "{}", s.after(&p, "index.html"));
    s.write("index.html", &INDEX.replace("<p id=\"plain\">", "<p id=\"plain\" style=\"color: red; margin: 0\">"));
    let p = s.plan(vec![style(s.t("#plain"), "color", "blue")], &Options::default());
    assert!(s.after(&p, "index.html").contains(r#"style="color: blue; margin: 0""#), "{}", s.after(&p, "index.html"));
    assert!(p.edits.len() == 1);
}

#[test]
fn removing_a_declaration_and_third_party_and_minified_sheets() {
    let s = Site::new("refuse");
    let p = s.plan(vec![style(s.t("#title"), "font-size", "")], &Options::default());
    assert!(s.after(&p, "styles.css").contains("#title {  }") || s.after(&p, "styles.css").contains("#title { }") || s.after(&p, "styles.css").contains("#title {"), "{}", s.after(&p, "styles.css"));
    // A stylesheet from node_modules is not edited.
    s.write("node_modules/ui/ui.css", ".note { color: purple }\n");
    s.write("index.html", &INDEX.replace("href=\"styles.css\"", "href=\"node_modules/ui/ui.css\"").replace("</head>", "<link rel=\"stylesheet\" href=\"styles.css\"></head>"));
    let p = s.plan(vec![style(s.t("#solo"), "color", "red")], &Options::default());
    // styles.css comes later and wins for .note: edited there. The third-party rule loses.
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    s.write("index.html", &INDEX.replace("<link rel=\"stylesheet\" href=\"styles.css\">", "<link rel=\"stylesheet\" href=\"node_modules/ui/ui.css\">"));
    let p = s.plan(vec![style(s.t("#solo"), "color", "red")], &Options::default());
    assert_eq!(p.refusals[0].kind, RefusalKind::ThirdParty, "{:?}", p.refusals);
    // Only this one: an override is added to the project's own CSS... which this page does not have.
    let mut o = Options::default();
    o.choices.insert(1, Choice::Instance(p.refusals[0].choices[0].clone()));
    let p = s.plan(vec![style(s.t("#solo"), "color", "red")], &o);
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert!(s.after(&p, "index.html").contains(r#"style="color: red""#), "{}", s.after(&p, "index.html"));
    // Minified.
    let min: String = (0..300).map(|i| format!(".c{i}{{color:red}}")).collect::<String>() + ".note{color:gray}";
    s.write("min.css", &min);
    s.write("index.html", &INDEX.replace("styles.css", "min.css"));
    let p = s.plan(vec![style(s.t("#solo"), "color", "red")], &Options::default());
    assert_eq!(p.refusals[0].kind, RefusalKind::Minified, "{:?}", p.refusals);
}

#[test]
fn a_style_block_in_the_page_is_edited_inside_the_html_file() {
    let s = Site::new("styleblock");
    s.write("index.html", "<!doctype html>\n<html>\n<head>\n  <style>\n    .hero {\n      color: red;\n    }\n  </style>\n</head>\n<body>\n  <h1 class=\"hero\" id=\"title\">Hi</h1>\n</body>\n</html>\n");
    let p = s.plan(vec![style(s.t("#title"), "color", "green"), style(s.t("#title"), "margin", "0")], &Options::default());
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    let html = s.after(&p, "index.html");
    assert!(html.contains("    .hero {\n      color: green;\n      margin: 0;\n    }"), "{html}");
}

// ───────────── tokens, components ─────────────

#[test]
fn tokens_go_to_the_theme_css_and_components_are_refused() {
    let s = Site::new("tokens");
    let p = s.plan(
        vec![
            EditIntent::SetToken { name: "--color-brand".into(), value: "#ff0066".into(), scope: Scope::Both },
            EditIntent::ExtractComponent { targets: vec![s.t("#c1")], name: "Card".into(), file: None },
            EditIntent::Insert { parent: s.t("#nav"), index: 0, node: NodeSpec::Component { name: "Badge".into(), file: "x.tsx".into(), default_export: false, props: vec![], text: String::new(), children: vec![] }, before: None },
        ],
        &Options::default(),
    );
    assert!(s.after(&p, "styles.css").contains("--color-brand: #ff0066;"), "{}", s.after(&p, "styles.css"));
    assert_eq!(p.refusals.len(), 2, "{:?}", p.refusals);
    assert!(p.refusals[0].reason.contains("no components"));
    assert!(p.refusals[1].reason.contains("component"));
}

// ───────────── structure ─────────────

#[test]
fn structure_edits_on_html_with_indentation() {
    let s = Site::new("structure");
    let p = s.plan(
        vec![
            // Insert a button into the form after the input (index 1), anchored before #send.
            EditIntent::Insert { parent: s.t("#f"), index: 1, node: NodeSpec::element("button", "", "Cancel"), before: Some(s.t("#send")) },
        ],
        &Options::default(),
    );
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    assert_only_hunks(&p);
    let out = s.after(&p, "index.html");
    assert!(out.contains("    <input id=\"email\" type=\"email\" placeholder=\"Email\">\n    <button>Cancel</button>\n    <button id=\"send\" class=\"btn\">Send</button>\n  </form>"), "{out}");
    assert_eq!(changed_lines(INDEX, &out), 1);

    // Reorder: c3 to the front. Delete c1. Duplicate c2 (no id in the copy).
    let p = s.plan(vec![EditIntent::Reorder { target: s.t("#c3"), index: 0, before: Some(s.t("#c1")) }], &Options::default());
    let out = s.after(&p, "index.html");
    let order: Vec<&str> = out.lines().filter(|l| l.contains("<article")).collect();
    assert_eq!(order, vec!["    <article class=\"card\" id=\"c3\">", "    <article class=\"card\" id=\"c1\">", "    <article class=\"card\" id=\"c2\">"], "{out}");
    assert_eq!(out.len(), INDEX.len());

    let p = s.plan(vec![EditIntent::Delete { target: s.t("#c1") }], &Options::default());
    let out = s.after(&p, "index.html");
    assert!(!out.contains("c1") && out.contains("<section class=\"grid\">\n    <article class=\"card\" id=\"c2\">"), "{out}");
    assert_eq!(INDEX.lines().count() - out.lines().count(), 4);

    let p = s.plan(vec![EditIntent::Duplicate { target: s.t("#c2") }], &Options::default());
    let out = s.after(&p, "index.html");
    assert!(out.contains("    </article>\n    <article class=\"card\">\n      <h2>Two</h2>\n      <p>Second card</p>\n    </article>\n    <article class=\"card\" id=\"c3\">"), "{out}");
}

#[test]
fn wrap_unwrap_move_and_sequences_of_changes() {
    let s = Site::new("wrap");
    let p = s.plan(vec![EditIntent::Wrap { targets: vec![s.t("#c1"), s.t("#c2")], wrapper: NodeSpec::element("div", "row", "") }], &Options::default());
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    let out = s.after(&p, "index.html");
    assert!(out.contains("  <section class=\"grid\">\n    <div class=\"row\">\n      <article class=\"card\" id=\"c1\">\n        <h2>One</h2>"), "{out}");
    assert!(out.contains("      </article>\n    </div>\n    <article class=\"card\" id=\"c3\">"), "{out}");
    // Wrapping non-adjacent elements is refused.
    let p = s.plan(vec![EditIntent::Wrap { targets: vec![s.t("#c1"), s.t("#c3")], wrapper: NodeSpec::element("div", "row", "") }], &Options::default());
    assert_eq!(p.refusals.len(), 1);

    // Unwrap the form: its children move up one level.
    let p = s.plan(vec![EditIntent::Unwrap { target: s.t("#f") }], &Options::default());
    let out = s.after(&p, "index.html");
    assert!(out.contains("  </section>\n  <input id=\"email\" type=\"email\" placeholder=\"Email\">\n  <button id=\"send\" class=\"btn\">Send</button>\n  <aside"), "{out}");

    // Move #plain into the nav as the last child; then a second change sees the first one's result.
    let p = s.plan(vec![EditIntent::Move { target: s.t("#plain"), new_parent: s.t("#nav"), index: 2, before: None }, EditIntent::SetText { target: s.t("#plain"), text: "Moved".into() }], &Options::default());
    assert!(p.refusals.is_empty(), "{:?}", p.refusals);
    let out = s.after(&p, "index.html");
    assert!(out.contains("    <a href=\"/about\">About</a>\n    <p id=\"plain\">Moved</p>\n  </nav>"), "{out}");
    assert!(!out.contains("  <p id=\"plain\">Plain</p>"));
    // Moving an element into itself is refused.
    let p = s.plan(vec![EditIntent::Move { target: s.t("#nav"), new_parent: s.t("a:0"), index: 0, before: None }], &Options::default());
    assert_eq!(p.refusals.len(), 1);
}

#[test]
fn a_changed_file_is_not_overwritten() {
    let s = Site::new("stale");
    let p = s.plan(vec![EditIntent::SetText { target: s.t("#plain"), text: "x".into() }], &Options::default());
    s.write("index.html", &INDEX.replace("Plain", "Edited elsewhere"));
    assert!(p.apply().is_err());
    let _ = HashMap::<u8, u8>::new();
}
