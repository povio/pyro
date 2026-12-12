//! Which adapter writes a change: decided per project from `package.json` and config files, and
//! per change from the file the target's source points at (a project can mix, say, a React
//! island in an HTML page). The detected [`Stack`] is also what the UI shows ("React, Tailwind 4,
//! Vite, prettier") and what the round trip uses to know whether the dev server reloads the page.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::project_files;
use crate::edit::{Change, EditIntent};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Framework {
    React,
    Vue,
    Svelte,
    Astro,
    /// No component framework: HTML and CSS (a static site, or Vite vanilla).
    Html,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevTool {
    Vite,
    Next,
    Webpack,
    Parcel,
    /// No dev tool: the files are served as they are.
    Static,
    Unknown,
}

/// How a page learns that a file changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reload {
    /// Hot module replacement or a stylesheet swap.
    Hmr,
    /// The dev server reloads the whole page.
    FullReload,
    /// Nothing does: Studio reloads the frames after writing.
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stack {
    pub framework: Framework,
    /// Tailwind's major version (3 or 4) when the project uses it.
    pub tailwind: Option<u8>,
    pub css_modules: bool,
    /// Plain `.css` files.
    pub plain_css: bool,
    pub preprocessor: Option<String>,
    pub dev_tool: DevTool,
    /// `prettier`, `biome` or none.
    pub formatter: Option<String>,
    pub reload: Reload,
}

impl Stack {
    /// "React, Tailwind 4, Vite, prettier" for the UI.
    pub fn summary(&self) -> String {
        let mut parts = vec![match self.framework {
            Framework::React => "React".to_string(),
            Framework::Vue => "Vue".into(),
            Framework::Svelte => "Svelte".into(),
            Framework::Astro => "Astro".into(),
            Framework::Html => "HTML and CSS".into(),
        }];
        if let Some(v) = self.tailwind {
            parts.push(format!("Tailwind {v}"));
        } else if self.css_modules {
            parts.push("CSS modules".into());
        } else if self.plain_css && self.framework != Framework::Html {
            parts.push("plain CSS".into());
        }
        parts.push(
            match self.dev_tool {
                DevTool::Vite => "Vite",
                DevTool::Next => "Next.js",
                DevTool::Webpack => "webpack",
                DevTool::Parcel => "Parcel",
                DevTool::Static => "static files",
                DevTool::Unknown => "unknown dev server",
            }
            .into(),
        );
        if let Some(f) = &self.formatter {
            parts.push(f.clone());
        }
        parts.join(", ")
    }
}

/// Who writes a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// `react-structure`, `react-tailwind`, `html-css` or `theme-css`.
    Adapter(&'static str),
    /// No adapter can: why.
    Refuse(String),
}

fn dep(v: &serde_json::Value, name: &str) -> Option<String> {
    ["dependencies", "devDependencies", "peerDependencies"].iter().find_map(|k| v.get(k).and_then(|d| d.get(name)).and_then(|x| x.as_str()).map(str::to_string))
}

fn major(version: &str) -> Option<u8> {
    version.trim_start_matches(['^', '~', '>', '=', 'v', ' ']).split('.').next()?.parse().ok()
}

pub fn detect(root: &Path) -> Stack {
    let pkg: Option<serde_json::Value> = std::fs::read_to_string(root.join("package.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
    let has = |n: &str| root.join(n).exists();
    let d = |n: &str| pkg.as_ref().and_then(|v| dep(v, n));
    let has_config = |stem: &str| ["js", "ts", "mjs", "cjs", "mts"].iter().any(|e| has(&format!("{stem}.config.{e}")));

    let framework = if d("react").is_some() || d("next").is_some() {
        Framework::React
    } else if d("vue").is_some() || d("nuxt").is_some() {
        Framework::Vue
    } else if d("svelte").is_some() || d("@sveltejs/kit").is_some() {
        Framework::Svelte
    } else if d("astro").is_some() {
        Framework::Astro
    } else if !project_files(root, &["tsx", "jsx"]).is_empty() {
        Framework::React
    } else {
        Framework::Html
    };

    let css_files = project_files(root, &["css", "scss", "sass", "less"]);
    let mut tailwind = d("tailwindcss").or_else(|| d("@tailwindcss/vite")).or_else(|| d("@tailwindcss/postcss")).and_then(|v| major(&v)).or_else(|| d("@tailwindcss/vite").map(|_| 4));
    if tailwind.is_none() {
        let imports_tailwind = css_files.iter().take(40).any(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("@import \"tailwindcss\"") || t.contains("@import 'tailwindcss'") || t.contains("@tailwind base")));
        if imports_tailwind {
            tailwind = Some(4);
        } else if has_config("tailwind") {
            tailwind = Some(3);
        }
    }
    let css_modules = css_files.iter().any(|f| f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(".module.")));
    let plain_css = css_files.iter().any(|f| f.extension().is_some_and(|e| e == "css")) || project_files(root, &["html", "htm"]).iter().any(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("<style")));
    let preprocessor = if css_files.iter().any(|f| f.extension().is_some_and(|e| e == "scss" || e == "sass")) {
        Some("sass".to_string())
    } else if css_files.iter().any(|f| f.extension().is_some_and(|e| e == "less")) {
        Some("less".to_string())
    } else {
        None
    };

    let dev_tool = if d("vite").is_some() || has_config("vite") {
        DevTool::Vite
    } else if d("next").is_some() || has_config("next") {
        DevTool::Next
    } else if d("webpack").is_some() || has_config("webpack") {
        DevTool::Webpack
    } else if d("parcel").is_some() {
        DevTool::Parcel
    } else if pkg.as_ref().and_then(|v| v.get("scripts")).and_then(|s| s.get("dev").or_else(|| s.get("start"))).is_some() {
        DevTool::Unknown
    } else {
        DevTool::Static
    };
    let reload = match dev_tool {
        DevTool::Vite | DevTool::Next | DevTool::Webpack | DevTool::Parcel => Reload::Hmr,
        DevTool::Static => Reload::None,
        DevTool::Unknown => Reload::FullReload,
    };
    Stack { framework, tailwind, css_modules, plain_css, preprocessor, dev_tool, formatter: super::detect_formatter(root).map(str::to_string), reload }
}

/// What kind of file a source position is in.
fn family(file: &str) -> Option<&'static str> {
    let ext = file.split(['?', '#']).next().unwrap_or(file).rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => Some("html"),
        "tsx" | "jsx" | "ts" | "js" | "mjs" => Some("react"),
        "vue" | "svelte" | "astro" => Some("unsupported"),
        _ => {
            // A page URL path without an extension (`/about`, `/`) is an HTML page.
            if file.ends_with('/') || !file.rsplit('/').next().unwrap_or("").contains('.') {
                Some("html")
            } else {
                None
            }
        }
    }
}

/// The adapter for one change: tokens go to the theme, structure and element edits by the file the
/// first target's source is in, else by the project's framework.
pub fn route(change: &Change, stack: &Stack) -> Route {
    if matches!(change.intent, EditIntent::SetToken { .. }) {
        return Route::Adapter("theme-css");
    }
    let structural = change.intent.is_structural();
    let fam = change.intent.targets().first().and_then(|t| t.source.as_ref()).and_then(|s| family(&s.file)).or(match stack.framework {
        Framework::Html => Some("html"),
        Framework::React => Some("react"),
        _ => Some("unsupported"),
    });
    match fam {
        Some("html") => Route::Adapter("html-css"),
        Some("react") => {
            if structural {
                Route::Adapter("react-structure")
            } else {
                Route::Adapter("react-tailwind")
            }
        }
        _ => Route::Refuse(match stack.framework {
            Framework::Vue => "This is a Vue single-file component; Studio writes React and plain HTML/CSS projects so far.".into(),
            Framework::Svelte => "This is a Svelte component; Studio writes React and plain HTML/CSS projects so far.".into(),
            Framework::Astro => "This is an Astro page; Studio writes React and plain HTML/CSS projects so far.".into(),
            _ => "Studio does not know which file writes this element.".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-detect-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (f, t) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        d
    }

    #[test]
    fn react_tailwind_vite() {
        let d = dir("rt", &[("package.json", r#"{"dependencies":{"react":"^19"},"devDependencies":{"vite":"^6","tailwindcss":"^4.1.0","prettier":"3"}}"#), ("src/App.tsx", "export default function A(){return <div/>}")]);
        let s = detect(&d);
        assert_eq!((s.framework, s.tailwind, s.dev_tool, s.reload), (Framework::React, Some(4), DevTool::Vite, Reload::Hmr));
        assert_eq!(s.formatter.as_deref(), Some("prettier"));
        assert_eq!(s.summary(), "React, Tailwind 4, Vite, prettier");
    }

    #[test]
    fn plain_static_and_vite_vanilla() {
        let d = dir("st", &[("index.html", "<h1>x</h1>"), ("styles.css", "h1{color:red}")]);
        let s = detect(&d);
        assert_eq!((s.framework, s.tailwind, s.dev_tool, s.reload, s.plain_css), (Framework::Html, None, DevTool::Static, Reload::None, true));
        let d = dir("vv", &[("package.json", r#"{"devDependencies":{"vite":"^6"}}"#), ("index.html", "<h1>x</h1>"), ("style.css", "h1{}")]);
        let s = detect(&d);
        assert_eq!((s.framework, s.dev_tool, s.reload), (Framework::Html, DevTool::Vite, Reload::Hmr));
    }

    #[test]
    fn react_css_modules() {
        let d = dir("rm", &[("package.json", r#"{"dependencies":{"react":"19"}}"#), ("src/A.module.css", ".a{}")]);
        let s = detect(&d);
        assert_eq!((s.framework, s.tailwind, s.css_modules), (Framework::React, None, true));
    }

    #[test]
    fn routes_by_source_file() {
        use crate::edit::Target;
        use crate::inspect::Source;
        let mk = |file: Option<&str>| {
            let t = Target { path: vec![1], tag: "p".into(), id: String::new(), classes: vec![], data_src: None, source: file.map(|f| Source { file: f.into(), line: 1, column: 1, inferred: false }), text: String::new() };
            Change { id: 1, intent: EditIntent::SetText { target: t, text: "x".into() }, old: None, new: "x".into() }
        };
        let mixed = Stack { framework: Framework::React, tailwind: Some(4), css_modules: false, plain_css: true, preprocessor: None, dev_tool: DevTool::Vite, formatter: None, reload: Reload::Hmr };
        assert_eq!(route(&mk(Some("index.html")), &mixed), Route::Adapter("html-css"));
        assert_eq!(route(&mk(Some("/src/App.tsx")), &mixed), Route::Adapter("react-tailwind"));
        assert_eq!(route(&mk(None), &mixed), Route::Adapter("react-tailwind"));
        assert!(matches!(route(&mk(Some("src/A.vue")), &mixed), Route::Refuse(_)));
        let html = Stack { framework: Framework::Html, ..mixed };
        assert_eq!(route(&mk(None), &html), Route::Adapter("html-css"));
    }
}
