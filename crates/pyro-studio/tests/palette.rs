//! The component palette: a fixture project, the cache (files re-read only when changed), and a
//! read-only scan of `apps/studio/src`.

use std::path::PathBuf;
use std::time::Duration;

use pyro_studio::edit::NodeSpec;
use pyro_studio::palette::PaletteCache;

fn fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pyro-palette-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/components/ui")).unwrap();
    std::fs::write(
        dir.join("src/components/ui/Button.tsx"),
        r#"import type { ReactNode } from "react";

interface ButtonProps {
  label: string;
  size?: "sm" | "md";
  count: number;
  onPress: () => void;
  children?: ReactNode;
}

export function Button({ label, size = "md", count, onPress, children }: ButtonProps) {
  return <button onClick={onPress}>{label}{children}</button>;
}
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("src/components/Card.tsx"),
        r#"type Props = { title: string; tone: "warm" | "cool"; items: string[]; wide: boolean } & { extra?: string };
const Card = ({ title, tone, items, wide, extra }: Props) => <div className={tone}>{title}</div>;
export default Card;
function helper() { return 1; }
export const notAComponent = 3;
"#,
    )
    .unwrap();
    std::fs::write(dir.join("src/components/Plain.jsx"), "export function Plain({ a, b = 2 }) { return <i>{a}{b}</i>; }\n").unwrap();
    std::fs::write(dir.join("src/components/Wrapper.tsx"), "export function Wrapper({ children }: React.PropsWithChildren<{ tight?: boolean }>) { return <div>{children}</div>; }\n").unwrap();
    dir.canonicalize().unwrap()
}

#[test]
fn reads_components_props_children_and_groups() {
    let root = fixture("scan");
    let mut cache = PaletteCache::new();
    let p = cache.scan(&root);
    let names: Vec<&str> = p.components.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Card", "Plain", "Wrapper", "Button"], "sorted by folder then name; no helper, no constants: {names:?}");
    let button = p.components.iter().find(|c| c.name == "Button").unwrap();
    assert_eq!((button.file.as_str(), button.group.as_str(), button.default_export, button.children), ("src/components/ui/Button.tsx", "src/components/ui", false, true));
    let prop = |n: &str| button.props.iter().find(|p| p.name == n).unwrap_or_else(|| panic!("no prop {n}: {:?}", button.props));
    assert!(prop("label").required && prop("label").ty == "string");
    assert!(!prop("size").required && prop("size").default.as_deref() == Some("\"md\""));
    assert!(prop("onPress").required && prop("onPress").ty == "() => void");
    // Required props are filled with placeholders of the right type; defaults and children are left out.
    let NodeSpec::Component { props, .. } = button.spec() else { panic!() };
    let got: Vec<(String, String, bool)> = props.iter().map(|p| (p.name.clone(), p.value.clone(), p.expr)).collect();
    assert_eq!(got, [("label".into(), "label".into(), false), ("count".into(), "0".into(), true), ("onPress".into(), "() => {}".into(), true)]);

    let card = p.components.iter().find(|c| c.name == "Card").unwrap();
    assert!(card.default_export && !card.children);
    let NodeSpec::Component { props, .. } = card.spec() else { panic!() };
    let got: Vec<(String, String, bool)> = props.iter().map(|p| (p.name.clone(), p.value.clone(), p.expr)).collect();
    assert_eq!(got, [("title".into(), "title".into(), false), ("tone".into(), "warm".into(), false), ("items".into(), "[]".into(), true), ("wide".into(), "false".into(), true)], "intersection types and unions");

    let plain = p.components.iter().find(|c| c.name == "Plain").unwrap();
    assert_eq!(plain.props.iter().map(|p| (p.name.as_str(), p.default.as_deref())).collect::<Vec<_>>(), [("a", None), ("b", Some("2"))]);
    let wrapper = p.components.iter().find(|c| c.name == "Wrapper").unwrap();
    assert!(wrapper.children && wrapper.props.iter().any(|p| p.name == "tight"));

    let groups = p.groups();
    assert_eq!(groups.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(), ["src/components", "src/components/ui"]);
    assert_eq!(p.primitives.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["div", "section", "button", "input", "img", "heading", "text", "link", "list"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rescans_only_changed_files() {
    let root = fixture("cache");
    let mut cache = PaletteCache::new();
    let t0 = std::time::Instant::now();
    cache.scan(&root);
    let first = t0.elapsed();
    assert_eq!(cache.parsed_last, 4);
    let t1 = std::time::Instant::now();
    cache.scan(&root);
    println!("palette scan: first {first:?}, cached {:?}", t1.elapsed());
    assert_eq!(cache.parsed_last, 0, "nothing changed: nothing parsed");
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(root.join("src/components/Plain.jsx"), "export function Plain({ a }) { return <i>{a}</i>; }\nexport function Other() { return <b/>; }\n").unwrap();
    let p = cache.scan(&root);
    assert_eq!(cache.parsed_last, 1);
    assert!(p.components.iter().any(|c| c.name == "Other"));
    assert_eq!(p.components.iter().find(|c| c.name == "Plain").unwrap().props.len(), 1);
    std::fs::remove_file(root.join("src/components/Card.tsx")).unwrap();
    assert!(!cache.scan(&root).components.iter().any(|c| c.name == "Card"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn scans_the_studio_app_read_only() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/studio/src");
    if !root.exists() {
        eprintln!("skipped: apps/studio/src is not in this checkout");
        return;
    }
    let before = std::fs::metadata(&root).unwrap().modified().unwrap();
    let mut cache = PaletteCache::new();
    let t = std::time::Instant::now();
    let p = cache.scan(&root);
    println!("apps/studio/src: {} components in {} groups, scanned in {:?}", p.components.len(), p.groups().len(), t.elapsed());
    for (g, list) in p.groups().iter().take(6) {
        println!("  {g}: {}", list.iter().map(|c| format!("{}({})", c.name, c.props.len())).collect::<Vec<_>>().join(", "));
    }
    assert!(!p.components.is_empty(), "the studio app has exported components");
    assert_eq!(std::fs::metadata(&root).unwrap().modified().unwrap(), before, "read-only");
}
