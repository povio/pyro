//! The demo library on disk: one file per Demo at `<worktree>/.pyro-studio/demos/<folder>/<id>.json`
//! (folders nest; ids are unique across them), written atomically in the stable layout of `model`,
//! rescanned cheaply (size and modification time) so demos that git or an agent changed show up.
//! On top of the files: folders, search, per-demo status and estimated length.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::model::{slug, to_file_text, Demo, DemoStatus, LengthEstimate, Rendered, DEFAULT_WPM, FORMAT_VERSION};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DemoError(pub String);

impl std::fmt::Display for DemoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DemoError {}

pub(crate) fn err<T>(m: impl Into<String>) -> Result<T, DemoError> {
    Err(DemoError(m.into()))
}

type Signature = (u64, Option<SystemTime>);

/// A demo and where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct DemoEntry {
    pub demo: Demo,
    /// The folder under `.pyro-studio/demos`, `/`-separated; empty for the root.
    pub folder: String,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, DemoEntry>,
    broken: BTreeMap<String, String>,
    /// Path (relative to the demos dir) to its signature.
    signatures: BTreeMap<PathBuf, Signature>,
    runtime: HashMap<String, Runtime>,
    deep: HashMap<String, Vec<String>>,
}

/// What an in-flight or failed job says about a demo, until the next one.
#[derive(Clone, Debug, PartialEq)]
pub enum Runtime {
    Rendering,
    Failed(String),
}

/// What the library needs to know about the build to say whether a demo is current.
#[derive(Clone, Debug, Default)]
pub struct StatusContext {
    /// The workspace's `HEAD`, short.
    pub head: Option<String>,
    /// State id to its current content hash (only States that are ready).
    pub state_hashes: BTreeMap<String, String>,
    /// All State ids that exist now; empty set means unknown (nothing is flagged missing).
    pub states: BTreeSet<String>,
}

/// A row of the library.
#[derive(Clone, Debug, PartialEq)]
pub struct LibraryItem {
    pub id: String,
    pub folder: String,
    pub title: String,
    pub description: String,
    pub languages: Vec<String>,
    pub steps: u32,
    pub length: Vec<LengthEstimate>,
    pub status: DemoStatus,
}

pub struct DemoStore {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

fn clean_folder(folder: &str) -> Result<String, DemoError> {
    let mut parts = Vec::new();
    for p in folder.split('/').map(str::trim).filter(|p| !p.is_empty()) {
        if p == "." || p == ".." || p.starts_with('.') || p.contains(['\\', ':']) {
            return err(format!("{folder:?} is not a folder name"));
        }
        parts.push(p.to_owned());
    }
    Ok(parts.join("/"))
}

impl DemoStore {
    pub fn open(worktree: &Path) -> DemoStore {
        let s = DemoStore { dir: worktree.join(".pyro-studio").join("demos"), inner: Mutex::default() };
        s.rescan();
        s
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, folder: &str, id: &str) -> PathBuf {
        let mut p = self.dir.clone();
        for part in folder.split('/').filter(|p| !p.is_empty()) {
            p.push(part);
        }
        p.join(format!("{id}.json"))
    }

    fn walk(&self, dir: &Path, rel: &Path, depth: u32, out: &mut BTreeMap<PathBuf, Signature>, folders: &mut BTreeSet<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                if depth < 4 {
                    let r = rel.join(&name);
                    folders.insert(r.to_string_lossy().replace('\\', "/"));
                    self.walk(&p, &r, depth + 1, out, folders);
                }
            } else if p.extension().and_then(|x| x.to_str()) == Some("json") {
                out.insert(rel.join(&name), (m.len(), m.modified().ok()));
            }
        }
    }

    fn scan(&self) -> (BTreeMap<PathBuf, Signature>, BTreeSet<String>) {
        let mut files = BTreeMap::new();
        let mut folders = BTreeSet::new();
        self.walk(&self.dir, Path::new(""), 0, &mut files, &mut folders);
        (files, folders)
    }

    /// Reads the files that changed since the last scan; the ids added, changed or removed.
    pub fn rescan(&self) -> Vec<String> {
        let (now, _) = self.scan();
        let mut inner = self.inner.lock().unwrap();
        let mut changed = Vec::new();
        let id_of = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let folder_of = |p: &Path| p.parent().map(|f| f.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        for (rel, sig) in &now {
            if inner.signatures.get(rel) == Some(sig) {
                continue;
            }
            let id = id_of(rel);
            changed.push(id.clone());
            let text = std::fs::read_to_string(self.dir.join(rel)).map_err(|e| e.to_string());
            match text.and_then(|t| serde_json::from_str::<Demo>(&t).map_err(|e| e.to_string())) {
                Ok(d) if d.version > FORMAT_VERSION => {
                    inner.entries.remove(&id);
                    inner.broken.insert(id, format!("made by a newer Studio (format {})", d.version));
                }
                Ok(mut d) => {
                    d.id = id.clone();
                    inner.broken.remove(&id);
                    inner.entries.insert(id, DemoEntry { demo: d, folder: folder_of(rel) });
                }
                Err(e) => {
                    inner.entries.remove(&id);
                    inner.broken.insert(id, e);
                }
            }
        }
        let gone: Vec<PathBuf> = inner.signatures.keys().filter(|k| !now.contains_key(*k)).cloned().collect();
        for g in gone {
            let id = id_of(&g);
            // Another file of the same id may remain (moved folder): keep it.
            if !now.keys().any(|k| id_of(k) == id) {
                inner.entries.remove(&id);
                inner.broken.remove(&id);
            }
            changed.push(id);
        }
        inner.signatures = now;
        changed.sort();
        changed.dedup();
        changed
    }

    pub fn broken(&self) -> BTreeMap<String, String> {
        self.inner.lock().unwrap().broken.clone()
    }

    /// Folders under the demos dir (empty ones too), sorted.
    pub fn folders(&self) -> Vec<String> {
        let (_, mut f) = self.scan();
        let inner = self.inner.lock().unwrap();
        for e in inner.entries.values() {
            if !e.folder.is_empty() {
                f.insert(e.folder.clone());
            }
        }
        f.into_iter().collect()
    }

    /// Every demo, by folder, then title, then id.
    pub fn list(&self) -> Vec<DemoEntry> {
        let mut v: Vec<DemoEntry> = self.inner.lock().unwrap().entries.values().cloned().collect();
        v.sort_by(|a, b| a.folder.to_lowercase().cmp(&b.folder.to_lowercase()).then(a.demo.display_title().to_lowercase().cmp(&b.demo.display_title().to_lowercase())).then(a.demo.id.cmp(&b.demo.id)));
        v
    }

    pub fn get(&self, id: &str) -> Option<DemoEntry> {
        self.inner.lock().unwrap().entries.get(id).cloned()
    }

    pub fn demo(&self, id: &str) -> Result<Demo, DemoError> {
        self.get(id).map(|e| e.demo).ok_or_else(|| DemoError(format!("no demo {id:?}")))
    }

    fn put(&self, folder: &str, demo: Demo) -> Result<DemoEntry, DemoError> {
        let path = self.file(folder, &demo.id);
        let parent = path.parent().unwrap_or(&self.dir).to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|e| DemoError(format!("cannot create {}: {e}", parent.display())))?;
        let tmp = parent.join(format!(".{}.tmp", demo.id));
        std::fs::write(&tmp, to_file_text(&demo)).map_err(|e| DemoError(format!("cannot write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path).map_err(|e| DemoError(format!("cannot write {}: {e}", path.display())))?;
        let entry = DemoEntry { demo, folder: folder.to_owned() };
        {
            let mut inner = self.inner.lock().unwrap();
            inner.entries.insert(entry.demo.id.clone(), entry.clone());
            inner.broken.remove(&entry.demo.id);
        }
        let (sigs, _) = self.scan();
        self.inner.lock().unwrap().signatures = sigs;
        Ok(entry)
    }

    fn unique_id(&self, title: &str) -> String {
        let inner = self.inner.lock().unwrap();
        let base = slug(title);
        let mut id = base.clone();
        let mut n = 2;
        while inner.entries.contains_key(&id) || inner.broken.contains_key(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }

    /// A new, empty demo (English, 1440 x 900) in `folder`; its id is the title's slug.
    pub fn create(&self, title: &str, folder: &str) -> Result<DemoEntry, DemoError> {
        let folder = clean_folder(folder)?;
        let id = self.unique_id(title);
        self.put(&folder, Demo::new(&id, title))
    }

    /// Replaces the demo with `demo.id` (it must exist), keeping its folder.
    pub fn update(&self, demo: Demo) -> Result<DemoEntry, DemoError> {
        let Some(e) = self.get(&demo.id) else { return err(format!("no demo {:?}", demo.id)) };
        self.put(&e.folder, Demo { version: FORMAT_VERSION, ..demo })
    }

    pub fn duplicate(&self, id: &str, title: &str) -> Result<DemoEntry, DemoError> {
        let e = self.get(id).ok_or_else(|| DemoError(format!("no demo {id:?}")))?;
        let mut d = e.demo;
        d.id = self.unique_id(title);
        d.title = d.title.keys().map(|k| (k.clone(), title.to_owned())).collect();
        if d.title.is_empty() {
            d.title.insert("en".into(), title.to_owned());
        }
        // A copy has not been rendered.
        d.rendered = None;
        self.put(&e.folder, d)
    }

    pub fn delete(&self, id: &str) -> Result<(), DemoError> {
        let e = self.get(id).ok_or_else(|| DemoError(format!("no demo {id:?}")))?;
        let p = self.file(&e.folder, id);
        std::fs::remove_file(&p).map_err(|e| DemoError(format!("cannot delete {}: {e}", p.display())))?;
        let (sigs, _) = self.scan();
        let mut inner = self.inner.lock().unwrap();
        inner.entries.remove(id);
        inner.runtime.remove(id);
        inner.deep.remove(id);
        inner.signatures = sigs;
        Ok(())
    }

    pub fn move_to(&self, id: &str, folder: &str) -> Result<DemoEntry, DemoError> {
        let folder = clean_folder(folder)?;
        let e = self.get(id).ok_or_else(|| DemoError(format!("no demo {id:?}")))?;
        if e.folder == folder {
            return Ok(e);
        }
        let entry = self.put(&folder, e.demo)?;
        let _ = std::fs::remove_file(self.file(&e.folder, id));
        let (sigs, _) = self.scan();
        self.inner.lock().unwrap().signatures = sigs;
        Ok(entry)
    }

    pub fn create_folder(&self, folder: &str) -> Result<String, DemoError> {
        let folder = clean_folder(folder)?;
        if folder.is_empty() {
            return err("a folder needs a name");
        }
        std::fs::create_dir_all(self.file(&folder, "x").parent().unwrap()).map_err(|e| DemoError(e.to_string()))?;
        Ok(folder)
    }

    pub fn rename_folder(&self, from: &str, to: &str) -> Result<(), DemoError> {
        let (from, to) = (clean_folder(from)?, clean_folder(to)?);
        if from.is_empty() || to.is_empty() {
            return err("a folder needs a name");
        }
        let (a, b) = (self.file(&from, "x").parent().unwrap().to_path_buf(), self.file(&to, "x").parent().unwrap().to_path_buf());
        if b.exists() {
            return err(format!("{to:?} exists already"));
        }
        if let Some(p) = b.parent() {
            std::fs::create_dir_all(p).map_err(|e| DemoError(e.to_string()))?;
        }
        std::fs::rename(&a, &b).map_err(|e| DemoError(format!("cannot rename {from:?}: {e}")))?;
        self.rescan();
        Ok(())
    }

    /// Removes an empty folder.
    pub fn delete_folder(&self, folder: &str) -> Result<(), DemoError> {
        let folder = clean_folder(folder)?;
        let p = self.file(&folder, "x").parent().unwrap().to_path_buf();
        std::fs::remove_dir(&p).map_err(|e| DemoError(format!("cannot remove {folder:?} (is it empty?): {e}")))
    }

    /// The ids of demos matching every word of `query` in their title, description, folder, id,
    /// step labels or narration (case-insensitive), in list order. An empty query matches all.
    pub fn search(&self, query: &str) -> Vec<String> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.list()
            .into_iter()
            .filter(|e| {
                let d = &e.demo;
                let mut hay = format!("{} {} {} {}", d.id, e.folder, d.description, d.title.values().cloned().collect::<Vec<_>>().join(" "));
                for s in &d.steps {
                    hay.push(' ');
                    hay.push_str(&s.label);
                    for t in s.narration.values() {
                        hay.push(' ');
                        hay.push_str(t);
                    }
                }
                let hay = hay.to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .map(|e| e.demo.id)
            .collect()
    }

    /// Stores what a render produced; the demo is then up to date until something changes.
    pub fn mark_rendered(&self, id: &str, rendered: Rendered) -> Result<DemoEntry, DemoError> {
        let mut d = self.demo(id)?;
        d.rendered = Some(rendered);
        let e = self.update(d)?;
        self.inner.lock().unwrap().deep.remove(id);
        Ok(e)
    }

    pub fn set_runtime(&self, id: &str, r: Option<Runtime>) {
        let mut inner = self.inner.lock().unwrap();
        match r {
            Some(r) => inner.runtime.insert(id.to_owned(), r),
            None => inner.runtime.remove(id),
        };
    }

    /// Remembers why a deep `check` found a demo stale (empty: it is current).
    pub fn set_check_result(&self, id: &str, reasons: Vec<String>) {
        self.inner.lock().unwrap().deep.insert(id.to_owned(), reasons);
    }

    /// Up to date, stale since a commit, rendering or failed. Cheap: it compares the demo with
    /// its render record and the States' current hashes; `check` (frames) adds what only pixels show.
    pub fn status(&self, id: &str, ctx: &StatusContext) -> Option<DemoStatus> {
        let e = self.get(id)?;
        let inner = self.inner.lock().unwrap();
        match inner.runtime.get(id) {
            Some(Runtime::Rendering) => return Some(DemoStatus::Rendering),
            Some(Runtime::Failed(m)) => return Some(DemoStatus::Failed(m.clone())),
            None => {}
        }
        let deep = inner.deep.get(id).cloned().unwrap_or_default();
        Some(status_of(&e.demo, ctx, &deep))
    }

    /// The library: a row per demo, optionally only those matching `query`.
    pub fn library(&self, query: &str, ctx: &StatusContext, wpm: f64) -> Vec<LibraryItem> {
        let wanted: Option<BTreeSet<String>> = (!query.trim().is_empty()).then(|| self.search(query).into_iter().collect());
        self.list()
            .into_iter()
            .filter(|e| wanted.as_ref().is_none_or(|w| w.contains(&e.demo.id)))
            .map(|e| {
                let status = self.status(&e.demo.id, ctx).unwrap_or(DemoStatus::UpToDate);
                LibraryItem {
                    id: e.demo.id.clone(),
                    title: e.demo.display_title(),
                    description: e.demo.description.clone(),
                    languages: e.demo.languages.iter().map(|l| l.code.clone()).collect(),
                    steps: e.demo.steps.len() as u32,
                    length: e.demo.estimate(if wpm > 0.0 { wpm } else { DEFAULT_WPM }),
                    folder: e.folder,
                    status,
                }
            })
            .collect()
    }

    /// The ids whose status is stale (for "re-render stale").
    pub fn stale(&self, ctx: &StatusContext) -> Vec<String> {
        self.list().into_iter().filter(|e| matches!(self.status(&e.demo.id, ctx), Some(DemoStatus::Stale { .. }))).map(|e| e.demo.id).collect()
    }
}

/// The status of `demo` from its render record, the build and the reasons a deep check found.
pub fn status_of(demo: &Demo, ctx: &StatusContext, deep: &[String]) -> DemoStatus {
    let Some(r) = &demo.rendered else {
        return DemoStatus::Stale { since: String::new(), reasons: vec!["never rendered".into()] };
    };
    let mut reasons = Vec::new();
    if r.demo_hash != demo.content_hash() {
        reasons.push("the demo was edited since the render".to_owned());
    }
    for (i, s) in demo.steps.iter().enumerate() {
        if !ctx.states.is_empty() && !ctx.states.contains(&s.state) {
            reasons.push(format!("step {}: State {:?} is gone", i + 1, s.state));
            continue;
        }
        let was = r.steps.iter().find(|f| f.step == s.id);
        match (was, ctx.state_hashes.get(&s.state)) {
            (Some(f), Some(now)) if !f.state_hash.is_empty() && &f.state_hash != now => reasons.push(format!("step {}: State {:?} changed", i + 1, s.state)),
            (None, _) => reasons.push(format!("step {} was not in the render", i + 1)),
            _ => {}
        }
    }
    reasons.extend(deep.iter().cloned());
    if reasons.is_empty() { DemoStatus::UpToDate } else { DemoStatus::Stale { since: r.commit.clone(), reasons } }
}

/// The workspace's `HEAD` as a short commit id (`None` outside a git repository).
pub fn head_commit(worktree: &Path) -> Option<String> {
    let out = std::process::Command::new("git").env("GIT_OPTIONAL_LOCKS", "0").arg("-C").arg(worktree).args(["rev-parse", "--short=9", "HEAD"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demos::model::{StepFingerprint, tests::sample};

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-demos-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn crud_folders_search_and_rescan() {
        let w = tmp("crud");
        let s = DemoStore::open(&w);
        let a = s.create("Add a panda", "Onboarding").unwrap();
        assert_eq!(a.demo.id, "add-a-panda");
        assert!(w.join(".pyro-studio/demos/Onboarding/add-a-panda.json").is_file());
        let b = s.create("Add a panda", "").unwrap();
        assert_eq!(b.demo.id, "add-a-panda-2", "ids are unique across folders");
        let mut d = sample();
        d.id = "add-a-panda".into();
        s.update(d.clone()).unwrap();
        assert_eq!(s.get("add-a-panda").unwrap().folder, "Onboarding");
        assert_eq!(s.search("dialog shortcut"), Vec::<String>::new(), "notes are not searched");
        assert_eq!(s.search("press add"), vec!["add-a-panda".to_owned()]);
        assert_eq!(s.search("onboarding").len(), 1);
        assert_eq!(s.search("").len(), 2);

        let dup = s.duplicate("add-a-panda", "Add a panda (Sales)").unwrap();
        assert_eq!(dup.folder, "Onboarding");
        assert!(dup.demo.rendered.is_none());
        s.move_to(&dup.demo.id, "Sales demos").unwrap();
        assert!(s.folders().contains(&"Sales demos".to_owned()));
        assert!(!w.join(".pyro-studio/demos/Onboarding/add-a-panda-sales.json").exists());
        s.create_folder("Release notes").unwrap();
        s.rename_folder("Release notes", "Releases").unwrap();
        assert!(s.folders().contains(&"Releases".to_owned()));
        s.delete_folder("Releases").unwrap();
        assert!(s.create_folder("../x").is_err());

        // A file an agent wrote shows up on rescan; a broken one is reported.
        std::fs::write(w.join(".pyro-studio/demos/Onboarding/other.json"), to_file_text(&Demo::new("other", "Other"))).unwrap();
        std::fs::write(w.join(".pyro-studio/demos/bad.json"), "{").unwrap();
        let changed = s.rescan();
        assert!(changed.contains(&"other".to_owned()) && changed.contains(&"bad".to_owned()), "{changed:?}");
        assert!(s.get("other").is_some());
        assert!(s.broken().contains_key("bad"));
        s.delete("other").unwrap();
        assert!(s.get("other").is_none());
        // A second store reads the same files.
        let again = DemoStore::open(&w);
        assert_eq!(again.list().len(), s.list().len());
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn status_is_up_to_date_stale_rendering_or_failed() {
        let w = tmp("status");
        let s = DemoStore::open(&w);
        let mut d = s.create("T", "").unwrap().demo;
        d.steps = sample().steps;
        let s_id = d.steps[0].id.clone();
        s.update(d.clone()).unwrap();
        let ctx = StatusContext { head: Some("abc".into()), state_hashes: BTreeMap::from([("home".to_owned(), "h1".to_owned())]), states: ["home".to_owned()].into() };
        match s.status("t", &ctx).unwrap() {
            DemoStatus::Stale { since, reasons } => assert!(since.is_empty() && reasons[0] == "never rendered"),
            x => panic!("{x:?}"),
        }
        let rec = Rendered { commit: "abc1234".into(), demo_hash: d.content_hash(), scale: 2.0, steps: vec![StepFingerprint { step: s_id, state_hash: "h1".into(), ..StepFingerprint::default() }] };
        s.mark_rendered("t", rec).unwrap();
        assert_eq!(s.status("t", &ctx), Some(DemoStatus::UpToDate));
        // The State changed.
        let ctx2 = StatusContext { state_hashes: BTreeMap::from([("home".to_owned(), "h2".to_owned())]), ..ctx.clone() };
        match s.status("t", &ctx2).unwrap() {
            DemoStatus::Stale { since, reasons } => assert!(since == "abc1234" && reasons[0].contains("changed"), "{reasons:?}"),
            x => panic!("{x:?}"),
        }
        // The demo was edited.
        let mut e = s.demo("t").unwrap();
        e.steps[0].narration.insert("en".into(), "New words.".into());
        s.update(e).unwrap();
        assert!(matches!(s.status("t", &ctx).unwrap(), DemoStatus::Stale { reasons, .. } if reasons[0].contains("edited")));
        assert_eq!(s.stale(&ctx), vec!["t".to_owned()]);
        s.set_runtime("t", Some(Runtime::Rendering));
        assert_eq!(s.status("t", &ctx), Some(DemoStatus::Rendering));
        s.set_runtime("t", Some(Runtime::Failed("no ffmpeg".into())));
        assert_eq!(s.status("t", &ctx), Some(DemoStatus::Failed("no ffmpeg".into())));
        let lib = s.library("", &ctx, 150.0);
        assert_eq!(lib.len(), 1);
        assert_eq!(lib[0].languages, vec!["en".to_owned()]);
        assert_eq!(lib[0].length.len(), 1);
        let _ = std::fs::remove_dir_all(&w);
    }
}
