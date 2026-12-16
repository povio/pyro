//! The app's pages for the Design page's "Pages" list, read from the project's source without
//! running it. Supported, because it is cheap and exact enough:
//!
//! * React Router: `<Route path="...">` in JSX, and `path: "..."` in files that build a router
//!   from objects (`createBrowserRouter`, `createHashRouter`, `createMemoryRouter`, `useRoutes`).
//!   Nested relative paths are listed as written, joined to nothing (their parent is not resolved).
//! * TanStack Router: `createFileRoute("/path")` (file routes write their path into the file).
//! * Next.js: `app/**/page.(tsx|jsx|ts|js)` (route groups `(x)` dropped, `@slot` folders skipped)
//!   and `pages/**/*.(tsx|jsx|ts|js)` (no `_app`, `_document`, `_error`, `api/`).
//!
//! Not supported: routes built at run time (computed paths, `lazy` route modules that are not
//! in the files read), Remix/React Router framework `routes.ts` configs, Vue/Svelte routers.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const MAX_FILES: usize = 4000;
const MAX_BYTES: u64 = 512 * 1024;
const SKIP_DIRS: &[&str] = &["node_modules", ".git", "dist", "build", ".next", ".turbo", "coverage", ".pyro-studio", "target", "out"];

/// `http://h:5173/pricing?x#y` -> `/pricing`; a bare path is returned without query and hash.
pub fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r.find('/').map_or("/", |i| &r[i..]));
    let p = rest.split(['?', '#']).next().unwrap_or("/");
    if p.is_empty() { "/".into() } else { p.into() }
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                    stack.push(p);
                }
            } else if ft.is_file() && matches!(p.extension().and_then(|x| x.to_str()), Some("tsx" | "jsx" | "ts" | "js" | "mjs")) {
                if e.metadata().map(|m| m.len() <= MAX_BYTES).unwrap_or(false) {
                    out.push(p);
                }
                if out.len() >= MAX_FILES {
                    return out;
                }
            }
        }
    }
    out.sort();
    out
}

/// The string literal at the start of `s` (`"x"`, `'x'` or `` `x` `` without `${`).
fn literal(s: &str) -> Option<&str> {
    let q = s.chars().next()?;
    if !matches!(q, '"' | '\'' | '`') {
        return None;
    }
    let end = s[1..].find(q)?;
    let v = &s[1..1 + end];
    (!v.contains("${")).then_some(v)
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].bytes().filter(|b| *b == b'\n').count() + 1
}

/// Every `key` followed by optional spaces, an `=`/`:`/`(` and a literal, with its byte offset.
fn after<'a>(text: &'a str, key: &str, sep: char) -> Vec<(usize, &'a str)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find(key) {
        let at = from + i;
        from = at + key.len();
        let rest = text[from..].trim_start();
        let Some(rest) = rest.strip_prefix(sep) else { continue };
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('{').map_or(rest, str::trim_start);
        if let Some(v) = literal(rest) {
            out.push((at, v));
        }
    }
    out
}

fn next_path(rel: &Path, app: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let comps: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let (dirs, file) = comps.split_at(comps.len().checked_sub(1)?);
    let stem = Path::new(&file[0]).file_stem()?.to_string_lossy().into_owned();
    for d in dirs {
        if d.starts_with('(') && d.ends_with(')') {
            continue;
        }
        if d.starts_with('@') || d.starts_with('_') {
            return None;
        }
        parts.push(d.clone());
    }
    if app {
        if stem != "page" {
            return None;
        }
    } else {
        if stem.starts_with('_') || parts.first().is_some_and(|p| p == "api") {
            return None;
        }
        if stem != "index" {
            parts.push(stem);
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// The routes found (`[{path, file, line, router}]`, sorted by path, `/` first) and the routers seen.
pub fn routes(root: &Path) -> (Vec<Value>, Vec<&'static str>) {
    let mut found: Vec<(String, String, usize, &'static str)> = Vec::new();
    let mut routers: Vec<&'static str> = Vec::new();
    let mut seen = |r: &'static str, routers: &mut Vec<&'static str>| {
        if !routers.contains(&r) {
            routers.push(r);
        }
    };
    for f in files(root) {
        let rel = f.strip_prefix(root).unwrap_or(&f).to_path_buf();
        let rel_s = rel.to_string_lossy().replace('\\', "/");
        // Next.js file routes.
        for (base, app) in [("app/", true), ("src/app/", true), ("pages/", false), ("src/pages/", false)] {
            if let Some(inner) = rel_s.strip_prefix(base) {
                if let Some(p) = next_path(Path::new(inner), app) {
                    seen("next", &mut routers);
                    found.push((p, rel_s.clone(), 1, "next"));
                }
            }
        }
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        if text.contains("createFileRoute") {
            for (at, p) in after(&text, "createFileRoute", '(') {
                seen("tanstack", &mut routers);
                found.push((p.trim_end_matches('/').to_string().replace("//", "/"), rel_s.clone(), line_of(&text, at), "tanstack"));
            }
        }
        if text.contains("<Route") {
            let mut from = 0;
            while let Some(i) = text[from..].find("<Route") {
                let at = from + i;
                from = at + 6;
                // The attributes of this element only.
                let end = text[from..].find('>').map_or(text.len(), |e| from + e);
                for (_, p) in after(&text[from..end], "path", '=') {
                    seen("react-router", &mut routers);
                    found.push((p.to_string(), rel_s.clone(), line_of(&text, at), "react-router"));
                }
            }
        }
        if ["createBrowserRouter", "createHashRouter", "createMemoryRouter", "useRoutes"].iter().any(|k| text.contains(k)) {
            for (at, p) in after(&text, "path", ':') {
                seen("react-router", &mut routers);
                found.push((p.to_string(), rel_s.clone(), line_of(&text, at), "react-router"));
            }
        }
    }
    found.retain(|(p, ..)| !p.is_empty() && p != "*");
    for (p, ..) in &mut found {
        if p.is_empty() {
            *p = "/".into();
        }
        if p.len() > 1 && p.ends_with('/') {
            p.pop();
        }
    }
    found.sort_by(|a, b| (a.0 != "/", &a.0).cmp(&(b.0 != "/", &b.0)));
    found.dedup_by(|a, b| a.0 == b.0);
    (found.into_iter().map(|(path, file, line, router)| json!({"path": path, "file": file, "line": line, "router": router})).collect(), routers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_from_the_three_routers() {
        let dir = std::env::temp_dir().join(format!("pyro-pages-{}", std::process::id()));
        let w = |rel: &str, text: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        w("src/App.tsx", "<Routes>\n<Route path=\"/\" element={<Home/>} />\n<Route\n  path=\"/pricing\" element={<P/>} />\n</Routes>");
        w("src/router.ts", "createBrowserRouter([{ path: '/upgrade', element: x }, { path: \"*\" }])");
        w("src/routes/settings.tsx", "export const Route = createFileRoute('/settings')({})");
        w("app/(marketing)/about/page.tsx", "export default function A() {}");
        w("pages/blog/[slug].tsx", "x");
        w("pages/_app.tsx", "x");
        w("node_modules/x/index.js", "<Route path=\"/nope\" />");
        let (pages, routers) = routes(&dir);
        let paths: Vec<&str> = pages.iter().map(|p| p["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["/", "/about", "/blog/[slug]", "/pricing", "/settings", "/upgrade"]);
        assert_eq!(pages[3]["line"], 3);
        assert!(routers.contains(&"react-router") && routers.contains(&"tanstack") && routers.contains(&"next"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_of_urls() {
        assert_eq!(path_of("http://h:1/a/b?x=1#y"), "/a/b");
        assert_eq!(path_of("http://h:1"), "/");
        assert_eq!(path_of("/p?q"), "/p");
    }
}
