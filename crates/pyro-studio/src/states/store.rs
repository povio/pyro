//! States on disk: one file per State at `<worktree>/.pyro-studio/states/<id>.json`, written
//! pretty-printed with a fixed key order so a change is a reviewable diff, and read back with
//! a cheap rescan (a signature of each file's size and modification time), so States that
//! git operations or agents changed show up.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::model::{self, from_clip_json, paste, resolve, slug, to_clip_json, to_file_text, Part, ResolveError, State, FORMAT_VERSION};

/// A state's problem, readable as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StoreError {}

impl From<ResolveError> for StoreError {
    fn from(e: ResolveError) -> Self {
        StoreError(e.to_string())
    }
}

type Signature = (u64, Option<SystemTime>);

#[derive(Default)]
struct Inner {
    states: HashMap<String, State>,
    /// Files that did not parse: file stem to the reason.
    broken: BTreeMap<String, String>,
    signatures: BTreeMap<String, Signature>,
}

/// The States of one worktree.
pub struct Store {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

impl Store {
    /// The store of `worktree`; reads what is there.
    pub fn open(worktree: &Path) -> Store {
        let store = Store { dir: worktree.join(".pyro-studio").join("states"), inner: Mutex::default() };
        store.rescan();
        store
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn signatures(&self) -> BTreeMap<String, Signature> {
        let mut out = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
                if let Ok(m) = e.metadata() {
                    out.insert(stem.to_owned(), (m.len(), m.modified().ok()));
                }
            }
        }
        out
    }

    /// Reads the files that changed since the last scan. Returns the ids that were added,
    /// changed or removed (a file that does not parse counts as changed; see [`Store::broken`]).
    pub fn rescan(&self) -> Vec<String> {
        let now = self.signatures();
        let mut inner = self.inner.lock().unwrap();
        let mut changed = Vec::new();
        for (stem, sig) in &now {
            if inner.signatures.get(stem) == Some(sig) {
                continue;
            }
            changed.push(stem.clone());
            match std::fs::read_to_string(self.path(stem)).map_err(|e| e.to_string()).and_then(|t| {
                serde_json::from_str::<State>(&t).map_err(|e| e.to_string())
            }) {
                Ok(mut s) => {
                    if s.version > FORMAT_VERSION {
                        inner.states.remove(stem);
                        inner.broken.insert(stem.clone(), format!("made by a newer Studio (format {})", s.version));
                    } else {
                        // The file name is the id.
                        s.id = stem.clone();
                        inner.broken.remove(stem);
                        inner.states.insert(stem.clone(), s);
                    }
                }
                Err(e) => {
                    inner.states.remove(stem);
                    inner.broken.insert(stem.clone(), e);
                }
            }
        }
        let gone: Vec<String> = inner.signatures.keys().filter(|k| !now.contains_key(*k)).cloned().collect();
        for g in gone {
            inner.states.remove(&g);
            inner.broken.remove(&g);
            changed.push(g);
        }
        inner.signatures = now;
        changed
    }

    /// Files that could not be read, with why.
    pub fn broken(&self) -> BTreeMap<String, String> {
        self.inner.lock().unwrap().broken.clone()
    }

    /// Every State, ordered by name then id.
    pub fn list(&self) -> Vec<State> {
        let inner = self.inner.lock().unwrap();
        let mut v: Vec<State> = inner.states.values().cloned().collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        v
    }

    pub fn all(&self) -> HashMap<String, State> {
        self.inner.lock().unwrap().states.clone()
    }

    pub fn get(&self, id: &str) -> Option<State> {
        self.inner.lock().unwrap().states.get(id).cloned()
    }

    /// The effective State: base chain folded.
    pub fn resolve(&self, id: &str) -> Result<State, StoreError> {
        Ok(resolve(&self.inner.lock().unwrap().states, id)?)
    }

    /// The States derived from `id`, directly or not.
    pub fn descendants(&self, id: &str) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut out: Vec<String> = inner
            .states
            .keys()
            .filter(|k| k.as_str() != id && model::chain(&inner.states, k).is_ok_and(|c| c.iter().any(|x| x == id)))
            .cloned()
            .collect();
        out.sort();
        out
    }

    fn write(&self, state: &State) -> Result<(), StoreError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| StoreError(format!("cannot create {}: {e}", self.dir.display())))?;
        let path = self.path(&state.id);
        let tmp = self.dir.join(format!(".{}.tmp", state.id));
        std::fs::write(&tmp, to_file_text(state)).map_err(|e| StoreError(format!("cannot write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path).map_err(|e| StoreError(format!("cannot write {}: {e}", path.display())))?;
        Ok(())
    }

    fn put(&self, state: State) -> Result<State, StoreError> {
        self.write(&state)?;
        let mut inner = self.inner.lock().unwrap();
        inner.states.insert(state.id.clone(), state.clone());
        inner.broken.remove(&state.id);
        drop(inner);
        // Our own write is not a change to report on the next scan.
        let sigs = self.signatures();
        self.inner.lock().unwrap().signatures = sigs;
        Ok(state)
    }

    fn unique_id(&self, name: &str) -> String {
        let inner = self.inner.lock().unwrap();
        let base = slug(name);
        let mut id = base.clone();
        let mut n = 2;
        while inner.states.contains_key(&id) || inner.broken.contains_key(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }

    /// A new State named `name`, derived from `base` when given. Its id is the name's slug.
    pub fn create(&self, name: &str, base: Option<&str>) -> Result<State, StoreError> {
        if let Some(b) = base {
            if self.get(b).is_none() {
                return Err(StoreError(format!("no State {b:?} to derive from")));
            }
        }
        let id = self.unique_id(name);
        self.put(State { version: FORMAT_VERSION, id, name: name.to_owned(), base: base.map(str::to_owned), ..State::default() })
    }

    /// Replaces the State with `state.id` (it must exist). Refuses a base that would make a circle.
    pub fn update(&self, state: State) -> Result<State, StoreError> {
        let mut all = self.all();
        if !all.contains_key(&state.id) {
            return Err(StoreError(format!("no State {:?}", state.id)));
        }
        all.insert(state.id.clone(), state.clone());
        model::chain(&all, &state.id)?;
        self.put(State { version: FORMAT_VERSION, ..state })
    }

    /// Changes the name only; the id (and so the file, and the derived States' `base`) stays.
    pub fn rename(&self, id: &str, name: &str) -> Result<State, StoreError> {
        let mut s = self.get(id).ok_or_else(|| StoreError(format!("no State {id:?}")))?;
        s.name = name.to_owned();
        self.put(s)
    }

    /// A copy named `name` with the same base and differences.
    pub fn duplicate(&self, id: &str, name: &str) -> Result<State, StoreError> {
        let mut s = self.get(id).ok_or_else(|| StoreError(format!("no State {id:?}")))?;
        s.id = self.unique_id(name);
        s.name = name.to_owned();
        self.put(s)
    }

    /// Deletes a State. States derived from it are kept and re-based on its base (they get its
    /// differences folded in, so they stay what they were).
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let s = self.get(id).ok_or_else(|| StoreError(format!("no State {id:?}")))?;
        let all = self.all();
        for child in all.values().filter(|c| c.base.as_deref() == Some(id)) {
            let mut merged = model::overlay(&s, child);
            merged.id = child.id.clone();
            merged.name = child.name.clone();
            merged.base = s.base.clone();
            self.put(merged)?;
        }
        std::fs::remove_file(self.path(id)).map_err(|e| StoreError(format!("cannot delete {id}: {e}")))?;
        let mut inner = self.inner.lock().unwrap();
        inner.states.remove(id);
        inner.signatures = self.signatures();
        Ok(())
    }

    /// The clipboard text of a State: all of it, or only `parts`. `resolved`: the effective
    /// State (base folded in, no `base`) instead of the stored differences.
    pub fn export(&self, id: &str, parts: Option<&[Part]>, resolved: bool) -> Result<String, StoreError> {
        let s = if resolved { self.resolve(id)? } else { self.get(id).ok_or_else(|| StoreError(format!("no State {id:?}")))? };
        Ok(to_clip_json(&s, parts))
    }

    /// Pastes clipboard text: onto State `onto` (its parts merge in by the merge rules), or as
    /// a new State (a whole clip keeps its name; a partial one is named `name`).
    pub fn import(&self, text: &str, onto: Option<&str>, name: Option<&str>) -> Result<State, StoreError> {
        let clip = from_clip_json(text).map_err(StoreError)?;
        match onto {
            Some(id) => {
                let target = self.get(id).ok_or_else(|| StoreError(format!("no State {id:?}")))?;
                self.update(paste(&target, &clip))
            }
            None => {
                let mut s = clip.state.clone();
                if clip.parts.is_some() {
                    s = model::extract(&clip.state, clip.parts.as_deref());
                }
                if let Some(n) = name {
                    s.name = n.to_owned();
                }
                if s.name.is_empty() {
                    s.name = "Pasted State".into();
                }
                s.id = self.unique_id(&s.name);
                s.version = FORMAT_VERSION;
                if let Some(b) = &s.base {
                    if self.get(b).is_none() {
                        s.base = None;
                    }
                }
                self.put(s)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::states::model::{Mock, MockMatch, Respond};

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-states-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn mock(url: &str, status: u16) -> Mock {
        Mock { matcher: MockMatch { method: None, url: url.into(), regex: false }, respond: Some(Respond { status: Some(status), ..Respond::default() }), ..Mock::default() }
    }

    #[test]
    fn round_trip_and_stable_output() {
        let d = dir("rt");
        let store = Store::open(&d);
        let home = store.create("Home", None).unwrap();
        let mut empty = store.create("Home, empty", Some(&home.id)).unwrap();
        empty.network = vec![mock("/api/items", 200)];
        store.update(empty.clone()).unwrap();
        let file = d.join(".pyro-studio/states/home-empty.json");
        let first = std::fs::read_to_string(&file).unwrap();
        // Written again, the same bytes.
        store.update(empty.clone()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
        assert!(first.ends_with("}\n"));
        let again = Store::open(&d);
        assert_eq!(again.get("home-empty").unwrap(), empty);
        assert_eq!(again.list().len(), 2);
        assert_eq!(again.descendants("home"), vec!["home-empty".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rescan_sees_outside_edits_and_deletes() {
        let d = dir("scan");
        let store = Store::open(&d);
        store.create("A", None).unwrap();
        assert!(store.rescan().is_empty(), "our own writes are not changes");
        let p = d.join(".pyro-studio/states/a.json");
        let mut text = std::fs::read_to_string(&p).unwrap();
        text = text.replace("\"name\": \"A\"", "\"name\": \"A renamed by git\"");
        std::fs::write(&p, text).unwrap();
        std::fs::write(d.join(".pyro-studio/states/b.json"), "{\"id\":\"b\",\"name\":\"B\"}").unwrap();
        std::fs::write(d.join(".pyro-studio/states/bad.json"), "{nope").unwrap();
        let mut changed = store.rescan();
        changed.sort();
        assert_eq!(changed, vec!["a", "b", "bad"]);
        assert_eq!(store.get("a").unwrap().name, "A renamed by git");
        assert!(store.get("b").is_some() && store.broken().contains_key("bad"));
        std::fs::remove_file(&p).unwrap();
        assert_eq!(store.rescan(), vec!["a"]);
        assert!(store.get("a").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_duplicate_delete_keep_children() {
        let d = dir("ops");
        let store = Store::open(&d);
        let mut base = store.create("Base", None).unwrap();
        base.route = Some("/r".into());
        store.update(base).unwrap();
        let mut mid = store.create("Mid", Some("base")).unwrap();
        mid.network = vec![mock("/m", 200)];
        store.update(mid).unwrap();
        store.create("Leaf", Some("mid")).unwrap();
        assert_eq!(store.rename("mid", "Middle").unwrap().id, "mid");
        let dup = store.duplicate("mid", "Middle copy").unwrap();
        assert_eq!((dup.id.as_str(), dup.base.as_deref()), ("middle-copy", Some("base")));
        store.delete("mid").unwrap();
        let leaf = store.get("leaf").unwrap();
        assert_eq!(leaf.base.as_deref(), Some("base"));
        assert_eq!(store.resolve("leaf").unwrap().network.len(), 1, "what it inherited from the deleted State stays");
        assert_eq!(store.resolve("leaf").unwrap().route.as_deref(), Some("/r"));
        // A circle is refused.
        let mut b = store.get("base").unwrap();
        b.base = Some("leaf".into());
        assert!(store.update(b).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn export_import_parts() {
        let d = dir("clip");
        let store = Store::open(&d);
        let mut a = store.create("Errors", None).unwrap();
        a.network = vec![mock("/api/items", 500)];
        a.route = Some("/x".into());
        store.update(a).unwrap();
        let text = store.export("errors", Some(&[Part::Network]), false).unwrap();
        let target = store.create("Target", None).unwrap();
        let pasted = store.import(&text, Some(&target.id), None).unwrap();
        assert_eq!(pasted.network.len(), 1);
        assert_eq!(pasted.route, None);
        let fresh = store.import(&text, None, Some("Only mocks")).unwrap();
        assert_eq!((fresh.id.as_str(), fresh.network.len()), ("only-mocks", 1));
        let whole = store.export("errors", None, false).unwrap();
        let copy = store.import(&whole, None, None).unwrap();
        assert_eq!(copy.id, "errors-2");
        assert_eq!(copy.route.as_deref(), Some("/x"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
