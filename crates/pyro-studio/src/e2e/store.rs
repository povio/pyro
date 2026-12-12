//! The plan library: `tests/e2e/<folder>/<name>.plan.md` and its `<name>.spec.ts`, in the
//! worktree (so they travel with the branch). Folders, search, create, edit, move, delete, rescan.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::compile::{compile_step, CompiledStep};
use super::plan::{slug, Plan, PlanStep, Start};
use super::spec::{self, SyncState};
use crate::flows::record::PageIo;

pub const DIR: &str = "tests/e2e";

/// A plan in the library list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct PlanEntry {
    pub id: String,
    pub title: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub steps: u32,
    pub start: Start,
    /// Some step's code and sentence differ (edited on either side, or no code yet).
    pub drift: bool,
    pub has_spec: bool,
    /// Why the file did not parse (the other fields are then empty).
    pub error: Option<String>,
}

/// A step as the plan view shows it: the sentence next to its code.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct StepView {
    pub n: u32,
    pub sentence: String,
    pub expect: Vec<String>,
    pub code: Vec<String>,
    pub state: SyncState,
    /// A name was guessed (`// unresolved` in the code).
    pub unresolved: bool,
    /// The compiler could not write this step: it throws until someone does.
    pub needs_ai: bool,
}

#[derive(Clone, Debug)]
pub struct Library {
    root: PathBuf,
}

fn valid_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.starts_with('/') || id.split('/').any(|s| s.is_empty() || s == "." || s == ".." || s.starts_with('.')) || id.contains('\\') {
        return Err(format!("`{id}` is not a plan id: use folder/name"));
    }
    Ok(())
}

/// `Checkout / Add a panda` to `checkout/add-a-panda`.
pub fn make_id(folder: &str, name: &str) -> String {
    let f: Vec<String> = folder.split('/').filter(|s| !s.trim().is_empty()).map(slug).collect();
    let n = slug(name);
    if f.is_empty() { n } else { format!("{}/{n}", f.join("/")) }
}

impl Library {
    pub fn new(worktree: &Path) -> Library {
        Library { root: worktree.to_owned() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dir(&self) -> PathBuf {
        self.root.join(DIR)
    }

    pub fn plan_path(&self, id: &str) -> PathBuf {
        self.dir().join(format!("{id}.plan.md"))
    }

    pub fn spec_path(&self, id: &str) -> PathBuf {
        self.dir().join(format!("{id}.spec.ts"))
    }

    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            if p.is_dir() {
                Self::walk(&p, base, out);
            } else if let Some(stem) = name.strip_suffix(".plan.md") {
                let rel = p.parent().and_then(|d| d.strip_prefix(base).ok()).map(|d| d.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                out.push(if rel.is_empty() { stem.to_owned() } else { format!("{rel}/{stem}") });
            }
        }
    }

    /// Every plan id, sorted.
    pub fn ids(&self) -> Vec<String> {
        let mut v = Vec::new();
        Self::walk(&self.dir(), &self.dir(), &mut v);
        v.sort();
        v
    }

    pub fn get(&self, id: &str) -> Result<Plan, String> {
        valid_id(id)?;
        let text = std::fs::read_to_string(self.plan_path(id)).map_err(|e| format!("no plan {id}: {e}"))?;
        Plan::parse(id, &text)
    }

    /// The library, with each plan's drift.
    pub fn scan(&self) -> Vec<PlanEntry> {
        self.ids()
            .into_iter()
            .map(|id| match self.get(&id) {
                Ok(p) => {
                    let spec_text = std::fs::read_to_string(self.spec_path(&id)).ok();
                    let drift = match spec_text.as_deref().and_then(spec::parse) {
                        Some(s) => spec::align(&p, &s).iter().any(|(st, _)| *st != SyncState::InSync) || s.steps.len() != p.steps.len(),
                        None => !p.steps.is_empty(),
                    };
                    PlanEntry { folder: p.folder(), title: p.title.clone(), tags: p.tags.clone(), steps: p.steps.len() as u32, start: p.start.clone(), drift, has_spec: spec_text.is_some(), error: None, id }
                }
                Err(e) => PlanEntry { folder: id.rsplit_once('/').map(|(f, _)| f.to_owned()).unwrap_or_default(), title: id.clone(), tags: vec![], steps: 0, start: Start::None, drift: false, has_spec: false, error: Some(e), id },
            })
            .collect()
    }

    /// Folders that hold plans (and their parents), sorted; `""` is the top.
    pub fn folders(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for id in self.ids() {
            let mut parts: Vec<&str> = id.split('/').collect();
            parts.pop();
            for i in 1..=parts.len() {
                set.insert(parts[..i].join("/"));
            }
        }
        set.into_iter().collect()
    }

    /// Plans matching every word of `query` (in id, title, description, tags, steps) and having
    /// every tag of `tags`, in `folder` (and below) when given.
    pub fn search(&self, query: &str, tags: &[String], folder: Option<&str>) -> Vec<PlanEntry> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.scan()
            .into_iter()
            .filter(|e| folder.is_none_or(|f| f.is_empty() || e.id.starts_with(&format!("{f}/"))))
            .filter(|e| tags.iter().all(|t| e.tags.iter().any(|x| x.eq_ignore_ascii_case(t))))
            .filter(|e| {
                if words.is_empty() {
                    return true;
                }
                let hay = match self.get(&e.id) {
                    Ok(p) => format!("{} {} {} {} {}", p.id, p.title, p.description, p.tags.join(" "), p.steps.iter().map(|s| s.sentence.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase(),
                    Err(_) => e.id.to_lowercase(),
                };
                words.iter().all(|w| hay.contains(w))
            })
            .collect()
    }

    fn write(path: &Path, text: &str) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
        }
        if std::fs::read_to_string(path).ok().as_deref() == Some(text) {
            return Ok(());
        }
        std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Writes the plan, and brings its spec in line: steps whose sentence changed on the plan
    /// side alone are recompiled (against `io`, a live page, when given), hand edits are kept.
    /// The steps' states after.
    pub fn save(&self, mut plan: Plan, io: Option<&dyn PageIo>) -> Result<Vec<SyncState>, String> {
        valid_id(&plan.id)?;
        plan.hoist_start();
        Self::write(&self.plan_path(&plan.id), &plan.print())?;
        let old = std::fs::read_to_string(self.spec_path(&plan.id)).ok();
        let old_spec = old.as_deref().and_then(spec::parse);
        let id = plan.id.clone();
        let (text, states) = spec::resync(&plan, old_spec.as_ref(), &mut |n, s: &PlanStep| compile_step(&s.sentence, &s.expect, io, n, &id));
        Self::write(&self.spec_path(&plan.id), &text)?;
        Ok(states)
    }

    /// Compiles every step again (also the hand-edited ones) and rewrites the spec.
    pub fn regenerate(&self, id: &str, io: Option<&dyn PageIo>) -> Result<Vec<CompiledStep>, String> {
        let plan = self.get(id)?;
        let mut out = Vec::new();
        let mut hashes = std::collections::BTreeMap::new();
        for (i, s) in plan.steps.iter().enumerate() {
            let c = compile_step(&s.sentence, &s.expect, io, i + 1, &plan.id);
            hashes.insert(i + 1, spec::hash(&c.lines));
            out.push(c);
        }
        let text = spec::render(&plan, &out, &hashes, &Default::default());
        Self::write(&self.spec_path(id), &text)?;
        Ok(out)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        valid_id(id)?;
        let _ = std::fs::remove_file(self.spec_path(id));
        std::fs::remove_file(self.plan_path(id)).map_err(|e| format!("cannot delete {id}: {e}"))?;
        // Empty folders go.
        let mut d = self.plan_path(id).parent().map(Path::to_owned);
        while let Some(dir) = d {
            if dir == self.dir() || std::fs::remove_dir(&dir).is_err() {
                break;
            }
            d = dir.parent().map(Path::to_owned);
        }
        Ok(())
    }

    /// Renames or moves a plan (and its spec); the spec's header names the new file.
    pub fn rename(&self, id: &str, new_id: &str) -> Result<Plan, String> {
        valid_id(id)?;
        valid_id(new_id)?;
        if self.plan_path(new_id).exists() {
            return Err(format!("{new_id} exists"));
        }
        let mut plan = self.get(id)?;
        plan.id = new_id.to_owned();
        Self::write(&self.plan_path(new_id), &plan.print())?;
        if let Ok(spec) = std::fs::read_to_string(self.spec_path(id)) {
            // The States import depends on the depth; the header names the file.
            let (old_name, new_name) = (id.rsplit('/').next().unwrap_or(id), new_id.rsplit('/').next().unwrap_or(new_id));
            let text = spec.replace(&format!("from {old_name}.plan.md"), &format!("from {new_name}.plan.md")).replace(&spec::states_import(id), &spec::states_import(new_id));
            Self::write(&self.spec_path(new_id), &text)?;
        }
        self.delete(id)?;
        Ok(plan)
    }

    /// The plan's steps next to their code.
    pub fn steps(&self, id: &str) -> Result<Vec<StepView>, String> {
        let plan = self.get(id)?;
        let spec = std::fs::read_to_string(self.spec_path(id)).ok().and_then(|t| spec::parse(&t));
        let al = spec.as_ref().map(|s| spec::align(&plan, s));
        Ok(plan
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (state, j) = al.as_ref().map(|a| a[i]).unwrap_or((SyncState::NoCode, None));
                let code = match (&spec, j) {
                    (Some(sp), Some(j)) => sp.steps[j].code.clone(),
                    _ => vec![],
                };
                StepView {
                    n: i as u32 + 1,
                    sentence: s.sentence.clone(),
                    expect: s.expect.clone(),
                    state,
                    unresolved: code.iter().any(|l| l.contains("// unresolved")),
                    needs_ai: code.iter().any(|l| l.contains("is not written yet")),
                    code,
                }
            })
            .collect())
    }

    pub fn spec_text(&self, id: &str) -> Option<String> {
        std::fs::read_to_string(self.spec_path(id)).ok()
    }

    /// Accepts the hand edit of step `n`.
    pub fn accept_edit(&self, id: &str, n: usize) -> Result<(), String> {
        let text = self.spec_text(id).ok_or("no spec")?;
        let new = spec::accept(&text, n).ok_or_else(|| format!("no step {n}"))?;
        Self::write(&self.spec_path(id), &new)
    }

    /// Replaces step `n`'s code with `lines` (an AI answer or a fix) and records it as generated.
    pub fn set_step_code(&self, id: &str, n: usize, lines: &[String]) -> Result<(), String> {
        let plan = self.get(id)?;
        let old = self.spec_text(id).and_then(|t| spec::parse(&t));
        let mut custom = Some(lines.to_vec());
        let id2 = id.to_owned();
        let old_spec = old.clone();
        let al = old_spec.as_ref().map(|s| spec::align(&plan, s));
        let target_j = al.and_then(|a| a.get(n - 1).and_then(|x| x.1));
        let mut edited = old.unwrap_or_default();
        if let Some(j) = target_j {
            edited.steps[j].code = custom.take().unwrap_or_default();
            let key = edited.steps[j].n;
            edited.hashes.insert(key, spec::hash(&edited.steps[j].code));
        }
        let (text, _) = spec::resync(&plan, Some(&edited), &mut |k, s| {
            if k == n {
                if let Some(c) = custom.take() {
                    return CompiledStep { sentence: s.sentence.clone(), lines: c, status: super::compile::CompileStatus::Resolved, note: None };
                }
            }
            compile_step(&s.sentence, &s.expect, None, k, &id2)
        });
        Self::write(&self.spec_path(id), &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-e2e-lib-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn crud_search_folders_and_rescan() {
        let d = tmp("crud");
        let lib = Library::new(&d);
        let mut p = Plan::new(&make_id("Shop", "Add a panda"), "Add a panda");
        p.tags = vec!["smoke".into()];
        p.steps = vec![PlanStep { sentence: "Click Add".into(), expect: vec![] }];
        assert_eq!(p.id, "shop/add-a-panda");
        lib.save(p.clone(), None).unwrap();
        let mut q = Plan::new("login", "Log in");
        q.description = "Signs a user in".into();
        q.steps = vec![PlanStep { sentence: "Go to /login".into(), expect: vec![] }, PlanStep { sentence: "Make it so".into(), expect: vec![] }];
        lib.save(q, None).unwrap();
        assert_eq!(lib.ids(), ["login", "shop/add-a-panda"]);
        assert_eq!(lib.folders(), ["shop"]);
        assert_eq!(lib.search("panda", &[], None).len(), 1);
        assert_eq!(lib.search("signs user", &[], None)[0].id, "login");
        assert_eq!(lib.search("", &["smoke".into()], None)[0].id, "shop/add-a-panda");
        assert_eq!(lib.search("", &[], Some("shop")).len(), 1);
        let steps = lib.steps("login").unwrap();
        assert!(steps[1].needs_ai && !steps[0].needs_ai);
        assert!(lib.steps("shop/add-a-panda").unwrap()[0].unresolved);
        assert!(lib.scan().iter().all(|e| !e.drift && e.has_spec));
        // Editing the plan text by hand shows as drift until saved.
        std::fs::write(lib.plan_path("login"), "# Log in\n\n1. Go to /login\n2. Click Sign in\n").unwrap();
        assert!(lib.scan().iter().find(|e| e.id == "login").unwrap().drift);
        let plan = lib.get("login").unwrap();
        let st = lib.save(plan, None).unwrap();
        assert_eq!(st, [SyncState::InSync, SyncState::InSync]);
        assert!(!lib.scan().iter().find(|e| e.id == "login").unwrap().drift);
        lib.rename("login", "auth/login").unwrap();
        assert_eq!(lib.ids(), ["auth/login", "shop/add-a-panda"]);
        assert!(lib.spec_text("auth/login").unwrap().contains("from login.plan.md"));
        lib.delete("auth/login").unwrap();
        assert!(!d.join("tests/e2e/auth").exists());
        assert!(lib.get("../x").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn set_step_code_is_recorded_as_generated() {
        let d = tmp("set");
        let lib = Library::new(&d);
        let mut p = Plan::new("a", "A");
        p.steps = vec![PlanStep { sentence: "Make it so".into(), expect: vec![] }];
        lib.save(p, None).unwrap();
        lib.set_step_code("a", 1, &["await page.locator('#x').click();".into()]).unwrap();
        let v = lib.steps("a").unwrap();
        assert_eq!(v[0].state, SyncState::InSync);
        assert_eq!(v[0].code, ["await page.locator('#x').click();"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
