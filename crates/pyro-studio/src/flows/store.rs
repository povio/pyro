//! Flows on disk: one file per Flow at `<worktree>/.pyro-studio/flows/<id>.json`, written
//! atomically with a fixed layout (see `model`), and rescanned cheaply (size and modification
//! time) so flows that git or an agent changed show up.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::model::{slug, to_file_text, Flow, Issue, Link, FORMAT_VERSION};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowError(pub String);

impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for FlowError {}

type Signature = (u64, Option<SystemTime>);

#[derive(Default)]
struct Inner {
    flows: HashMap<String, Flow>,
    broken: BTreeMap<String, String>,
    signatures: BTreeMap<String, Signature>,
}

pub struct FlowStore {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

impl FlowStore {
    pub fn open(worktree: &Path) -> FlowStore {
        let s = FlowStore { dir: worktree.join(".pyro-studio").join("flows"), inner: Mutex::default() };
        s.rescan();
        s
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
                if stem.starts_with('.') {
                    continue;
                }
                if let Ok(m) = e.metadata() {
                    out.insert(stem.to_owned(), (m.len(), m.modified().ok()));
                }
            }
        }
        out
    }

    /// Reads the files that changed since the last scan; the ids added, changed or removed.
    pub fn rescan(&self) -> Vec<String> {
        let now = self.signatures();
        let mut inner = self.inner.lock().unwrap();
        let mut changed = Vec::new();
        for (stem, sig) in &now {
            if inner.signatures.get(stem) == Some(sig) {
                continue;
            }
            changed.push(stem.clone());
            match std::fs::read_to_string(self.path(stem)).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Flow>(&t).map_err(|e| e.to_string())) {
                Ok(mut f) if f.version > FORMAT_VERSION => {
                    inner.flows.remove(stem);
                    inner.broken.insert(stem.clone(), format!("made by a newer Studio (format {})", f.version));
                    f.id.clear();
                }
                Ok(mut f) => {
                    f.id = stem.clone();
                    inner.broken.remove(stem);
                    inner.flows.insert(stem.clone(), f);
                }
                Err(e) => {
                    inner.flows.remove(stem);
                    inner.broken.insert(stem.clone(), e);
                }
            }
        }
        let gone: Vec<String> = inner.signatures.keys().filter(|k| !now.contains_key(*k)).cloned().collect();
        for g in gone {
            inner.flows.remove(&g);
            inner.broken.remove(&g);
            changed.push(g);
        }
        inner.signatures = now;
        changed
    }

    pub fn broken(&self) -> BTreeMap<String, String> {
        self.inner.lock().unwrap().broken.clone()
    }

    /// Every Flow, by name then id.
    pub fn list(&self) -> Vec<Flow> {
        let mut v: Vec<Flow> = self.inner.lock().unwrap().flows.values().cloned().collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        v
    }

    pub fn get(&self, id: &str) -> Option<Flow> {
        self.inner.lock().unwrap().flows.get(id).cloned()
    }

    fn put(&self, flow: Flow) -> Result<Flow, FlowError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| FlowError(format!("cannot create {}: {e}", self.dir.display())))?;
        let tmp = self.dir.join(format!(".{}.tmp", flow.id));
        let path = self.path(&flow.id);
        std::fs::write(&tmp, to_file_text(&flow)).map_err(|e| FlowError(format!("cannot write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path).map_err(|e| FlowError(format!("cannot write {}: {e}", path.display())))?;
        let mut inner = self.inner.lock().unwrap();
        inner.flows.insert(flow.id.clone(), flow.clone());
        inner.broken.remove(&flow.id);
        drop(inner);
        let sigs = self.signatures();
        self.inner.lock().unwrap().signatures = sigs;
        Ok(flow)
    }

    fn unique_id(&self, name: &str) -> String {
        let inner = self.inner.lock().unwrap();
        let base = slug(name);
        let mut id = base.clone();
        let mut n = 2;
        while inner.flows.contains_key(&id) || inner.broken.contains_key(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }

    /// A new, empty flow; its id is the name's slug.
    pub fn create(&self, name: &str) -> Result<Flow, FlowError> {
        let id = self.unique_id(name);
        self.put(Flow::new(&id, name))
    }

    /// Replaces the flow with `flow.id` (it must exist).
    pub fn update(&self, flow: Flow) -> Result<Flow, FlowError> {
        if self.get(&flow.id).is_none() {
            return Err(FlowError(format!("no flow {:?}", flow.id)));
        }
        self.put(Flow { version: FORMAT_VERSION, ..flow })
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<Flow, FlowError> {
        let mut f = self.get(id).ok_or_else(|| FlowError(format!("no flow {id:?}")))?;
        f.name = name.to_owned();
        self.put(f)
    }

    pub fn duplicate(&self, id: &str, name: &str) -> Result<Flow, FlowError> {
        let mut f = self.get(id).ok_or_else(|| FlowError(format!("no flow {id:?}")))?;
        f.id = self.unique_id(name);
        f.name = name.to_owned();
        self.put(f)
    }

    pub fn delete(&self, id: &str) -> Result<(), FlowError> {
        if self.get(id).is_none() {
            return Err(FlowError(format!("no flow {id:?}")));
        }
        std::fs::remove_file(self.path(id)).map_err(|e| FlowError(format!("cannot delete {id}: {e}")))?;
        let mut inner = self.inner.lock().unwrap();
        inner.flows.remove(id);
        inner.signatures = self.signatures();
        Ok(())
    }

    /// Adds a link to flow `id`; the link's id.
    pub fn add_link(&self, id: &str, link: Link) -> Result<String, FlowError> {
        let mut f = self.get(id).ok_or_else(|| FlowError(format!("no flow {id:?}")))?;
        let lid = f.add_link(link);
        self.put(f)?;
        Ok(lid)
    }

    /// The problems of flow `id` against the States that exist now.
    pub fn validate(&self, id: &str, states: &BTreeSet<String>) -> Result<Vec<Issue>, FlowError> {
        Ok(self.get(id).ok_or_else(|| FlowError(format!("no flow {id:?}")))?.validate(states))
    }

    /// The flows that mention State `state` (so a State's delete can warn).
    pub fn using(&self, state: &str) -> Vec<String> {
        let mut v: Vec<String> = self.inner.lock().unwrap().flows.values().filter(|f| f.has_node(state)).map(|f| f.id.clone()).collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flows::model::Action;
    use crate::states::model::Target;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro-flows-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn link(from: &str, to: &str) -> Link {
        Link { from: from.into(), to: to.into(), element: Target { text: Some("Go".into()), ..Target::default() }, action: Action::Click, ..Link::default() }
    }

    #[test]
    fn crud_round_trip_and_stable_bytes() {
        let d = dir("crud");
        let store = FlowStore::open(&d);
        let f = store.create("Add an item").unwrap();
        assert_eq!(f.id, "add-an-item");
        store.add_link("add-an-item", link("home", "dialog")).unwrap();
        let file = d.join(".pyro-studio/flows/add-an-item.json");
        let first = std::fs::read_to_string(&file).unwrap();
        store.update(store.get("add-an-item").unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
        assert_eq!(FlowStore::open(&d).get("add-an-item").unwrap(), store.get("add-an-item").unwrap());
        assert_eq!(store.create("Add an item").unwrap().id, "add-an-item-2");
        let dup = store.duplicate("add-an-item", "Copy").unwrap();
        assert_eq!(dup.links.len(), 1);
        assert_eq!(store.using("home"), vec!["add-an-item", "copy"]);
        store.rename("copy", "Other").unwrap();
        store.delete("copy").unwrap();
        assert!(store.get("copy").is_none());
        assert!(store.delete("copy").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rescan_sees_outside_edits() {
        let d = dir("scan");
        let store = FlowStore::open(&d);
        store.create("A").unwrap();
        assert!(store.rescan().is_empty(), "own writes are not changes");
        std::fs::write(d.join(".pyro-studio/flows/b.json"), "{\"id\":\"b\",\"name\":\"B\"}").unwrap();
        std::fs::write(d.join(".pyro-studio/flows/bad.json"), "{nope").unwrap();
        let mut changed = store.rescan();
        changed.sort();
        assert_eq!(changed, vec!["b", "bad"]);
        assert!(store.get("b").is_some() && store.broken().contains_key("bad"));
        std::fs::remove_file(d.join(".pyro-studio/flows/a.json")).unwrap();
        assert_eq!(store.rescan(), vec!["a"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn validation_against_states() {
        let d = dir("val");
        let store = FlowStore::open(&d);
        store.create("F").unwrap();
        store.add_link("f", link("home", "gone")).unwrap();
        let states: BTreeSet<String> = ["home".to_string()].into();
        let issues = store.validate("f", &states).unwrap();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].message.contains("gone"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
