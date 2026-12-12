//! The app map: the routes of the project (from the file-system router or the router
//! configuration where that can be read, else from States and flows), and which work items touch
//! which screen. A graph the UI draws.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::plan::{ChangeKind, ChangePlan};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub path: String,
    /// Relative to the project.
    pub file: String,
    /// `next-app`, `next-pages`, `sveltekit`, `router-config`, `state`.
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapNode {
    pub id: String,
    pub label: String,
    /// `route` or `state`.
    pub kind: String,
    pub file: Option<String>,
    /// Work items (card keys) that touch it.
    pub work_items: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapEdge {
    pub from: String,
    pub to: String,
    /// `link` (a screen links to another), `state` (a State shows this route).
    pub kind: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMap {
    /// `file-system`, `router-config`, `states` or `none`.
    pub detected_by: String,
    pub nodes: Vec<MapNode>,
    pub edges: Vec<MapEdge>,
}

const SKIP: [&str; 6] = ["node_modules", ".git", "dist", "build", ".next", "target"];

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        let p = e.path();
        if p.is_dir() {
            if !SKIP.contains(&name.as_str()) && !name.starts_with('.') {
                walk(&p, out, depth + 1);
            }
        } else {
            out.push(p);
        }
    }
}

fn segment(seg: &str) -> Option<String> {
    if seg.starts_with('(') && seg.ends_with(')') || seg.starts_with('@') {
        return None;
    }
    if let Some(inner) = seg.strip_prefix("[[...").and_then(|s| s.strip_suffix("]]")).or_else(|| seg.strip_prefix("[...").and_then(|s| s.strip_suffix(']'))) {
        return Some(format!(":{inner}*"));
    }
    if let Some(inner) = seg.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return Some(format!(":{inner}"));
    }
    Some(seg.to_string())
}

fn route_path(segments: &[&str]) -> String {
    let parts: Vec<String> = segments.iter().filter_map(|s| segment(s)).collect();
    format!("/{}", parts.join("/"))
}

fn is_code(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()), Some("tsx" | "jsx" | "ts" | "js" | "svelte" | "vue"))
}

fn file_system_routes(root: &Path) -> Vec<Route> {
    let mut files = vec![];
    walk(root, &mut files, 0);
    let mut routes = vec![];
    for f in files {
        let Ok(rel) = f.strip_prefix(root) else { continue };
        let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
        let file = parts.join("/");
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let dirs: Vec<&str> = parts[..parts.len() - 1].iter().map(String::as_str).collect();
        let name = parts.last().map(String::as_str).unwrap_or("");
        if !is_code(&f) {
            continue;
        }
        // Next app router: app/**/page.tsx (also under src/).
        if let Some(i) = dirs.iter().position(|d| *d == "app") {
            if stem == "page" && (i == 0 || (i == 1 && dirs[0] == "src")) {
                routes.push(Route { path: route_path(&dirs[i + 1..]), file, source: "next-app".into() });
                continue;
            }
        }
        // Next pages router.
        if let Some(i) = dirs.iter().position(|d| *d == "pages") {
            if (i == 0 || (i == 1 && dirs[0] == "src")) && !stem.starts_with('_') && dirs.get(i + 1) != Some(&"api") {
                let mut segs: Vec<&str> = dirs[i + 1..].to_vec();
                if stem != "index" {
                    segs.push(stem);
                }
                routes.push(Route { path: route_path(&segs), file, source: "next-pages".into() });
                continue;
            }
        }
        // SvelteKit.
        if name == "+page.svelte" {
            if let Some(i) = dirs.iter().position(|d| *d == "routes") {
                routes.push(Route { path: route_path(&dirs[i + 1..]), file, source: "sveltekit".into() });
            }
        }
    }
    routes
}

/// `path: "/x"` and `<Route path="/x"` in source files (React Router, Vue Router, TanStack).
fn config_routes(root: &Path) -> Vec<Route> {
    let mut files = vec![];
    walk(root, &mut files, 0);
    let mut routes: Vec<Route> = vec![];
    for f in files.iter().filter(|f| is_code(f)) {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        if !(text.contains("path:") || text.contains("path=")) || !(text.contains("Route") || text.contains("createBrowserRouter") || text.contains("createRouter") || text.contains("routes")) {
            continue;
        }
        let rel = f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/");
        for marker in ["path:", "path="] {
            let mut rest = text.as_str();
            while let Some(i) = rest.find(marker) {
                rest = &rest[i + marker.len()..];
                let t = rest.trim_start().trim_start_matches('{');
                let quote = t.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'));
                if let Some(qc) = quote {
                    if let Some(end) = t[1..].find(qc) {
                        let path = &t[1..1 + end];
                        if path.starts_with('/') && !path.contains(' ') && !routes.iter().any(|r| r.path == path) {
                            routes.push(Route { path: path.to_string(), file: rel.clone(), source: "router-config".into() });
                        }
                    }
                }
            }
        }
    }
    routes
}

/// The routes of the project at `root`: file-system routes first, then router configuration.
pub fn detect_routes(root: &Path) -> Vec<Route> {
    let mut routes = file_system_routes(root);
    if routes.is_empty() {
        routes = config_routes(root);
    }
    routes.sort_by(|a, b| a.path.cmp(&b.path));
    routes
}

fn ids_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let p = e.path();
        (p.extension().and_then(|x| x.to_str()) == Some("json")).then(|| p.file_stem().map(|s| s.to_string_lossy().to_string())).flatten()
    }).collect();
    v.sort();
    v
}

/// The map of `root`. `work` is every work item's plan and the files it changed (card key,
/// plan, changed files), used to say which item touches which screen.
pub fn build_map(root: &Path, work: &[(String, Option<ChangePlan>, Vec<String>)]) -> AppMap {
    let routes = detect_routes(root);
    let mut map = AppMap { detected_by: String::new(), nodes: vec![], edges: vec![] };
    if !routes.is_empty() {
        map.detected_by = if routes[0].source == "router-config" { "router-config" } else { "file-system" }.into();
        for r in &routes {
            map.nodes.push(MapNode { id: r.path.clone(), label: r.path.clone(), kind: "route".into(), file: Some(r.file.clone()), work_items: vec![] });
        }
    }
    let states = ids_in(&root.join(".pyro-studio").join("states"));
    for s in &states {
        map.nodes.push(MapNode { id: format!("state:{s}"), label: s.clone(), kind: "state".into(), file: Some(format!(".pyro-studio/states/{s}.json")), work_items: vec![] });
        if let Some(text) = std::fs::read_to_string(root.join(".pyro-studio/states").join(format!("{s}.json"))).ok() {
            if let Some(r) = routes.iter().filter(|r| text.contains(&format!("\"{}\"", r.path))).max_by_key(|r| r.path.len()) {
                map.edges.push(MapEdge { from: format!("state:{s}"), to: r.path.clone(), kind: "state".into() });
            }
        }
    }
    if routes.is_empty() {
        map.detected_by = if states.is_empty() { "none" } else { "states" }.into();
    }
    // Links between screens: a route file that mentions another route's path.
    for a in &routes {
        let Ok(text) = std::fs::read_to_string(root.join(&a.file)) else { continue };
        for b in routes.iter().filter(|b| b.path != a.path && b.path != "/") {
            if text.contains(&format!("\"{}\"", b.path)) || text.contains(&format!("'{}'", b.path)) {
                map.edges.push(MapEdge { from: a.path.clone(), to: b.path.clone(), kind: "link".into() });
            }
        }
    }
    // Which work items touch which node.
    for (key, plan, files) in work {
        let mut touch = |id: &str| {
            if let Some(n) = map.nodes.iter_mut().find(|n| n.id == id) {
                if !n.work_items.contains(key) {
                    n.work_items.push(key.clone());
                }
            }
        };
        if let Some(p) = plan {
            for c in &p.changes {
                match c.kind {
                    ChangeKind::Screen | ChangeKind::Copy | ChangeKind::Component => {
                        touch(&c.target);
                        touch(&format!("state:{}", c.target.trim_start_matches("state:")));
                    }
                    _ => {}
                }
            }
            for s in &p.screens {
                touch(&s.route);
            }
        }
        for r in &routes {
            if files.iter().any(|f| *f == r.file) {
                touch(&r.path);
            }
        }
        for s in &states {
            if files.iter().any(|f| f.ends_with(&format!("states/{s}.json"))) {
                touch(&format!("state:{s}"));
            }
        }
    }
    // Planned screens that do not exist yet show up too.
    for (key, plan, _) in work {
        for s in plan.iter().flat_map(|p| &p.screens) {
            if !map.nodes.iter().any(|n| n.id == s.route) {
                map.nodes.push(MapNode { id: s.route.clone(), label: format!("{} (planned)", s.route), kind: "route".into(), file: None, work_items: vec![key.clone()] });
            }
        }
    }
    map
}
