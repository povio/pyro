//! What the Swift shell sees of structure editing (UniFFI). Engine-free on purpose: the shell
//! already has `Studio.eval` (to run the geometry script), `Studio.edit_json` (to apply intents)
//! and the pending list; this file adds what is new: the palette, drag-and-drop targets,
//! write-back planning previews. For turning a gesture into intents with locators and sources, see
//! `structure::intent_from_op` (and the `edit_structure` method proposed in the hand-off).
//!
//! Drag flow: `drag_geometry_script()` -> `Studio.eval(frame, script)` -> `StructureEditor.drag_begin(json, dragged)`
//! once at drag start; then `drag_target(x, y)` on every pointer move (pure Rust, no layout).

use std::path::PathBuf;
use std::sync::Mutex;

use crate::edit::{Change, EditIntent};
use crate::palette::PaletteCache;
use crate::structure::{DragSession, GEOMETRY_JS};
use crate::writeback::{self, structure::DropChecker, Options};

#[derive(uniffi::Record, Clone, Debug)]
pub struct PaletteProp {
    pub name: String,
    pub ty: String,
    pub required: bool,
    pub default_value: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PaletteItem {
    /// `component` or `primitive`.
    pub kind: String,
    pub id: String,
    pub label: String,
    /// The folder for components; `HTML` for primitives.
    pub group: String,
    pub file: Option<String>,
    pub props: Vec<PaletteProp>,
    pub accepts_children: bool,
    /// The `NodeSpec` to insert, as JSON.
    pub spec_json: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct DropInfo {
    pub parent: Vec<u32>,
    pub index: u32,
    pub before: Option<Vec<u32>>,
    /// `line` or `highlight`.
    pub indicator_kind: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub layout: String,
    /// Set when write-back would refuse this place: the drop still previews.
    pub preview_only: Option<String>,
}

/// Where the inspector found the element `path` written.
#[derive(uniffi::Record, Clone, Debug)]
pub struct KnownSource {
    pub path: Vec<u32>,
    pub file: String,
    pub line: u32,
    pub column: u32,
    /// Guessed (the first `<tag>` of the component), not read from a stack.
    pub inferred: bool,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PlanFile {
    pub file: String,
    pub diff: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PlanRefusal {
    pub change: u64,
    pub kind: String,
    pub reason: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PlanPreview {
    pub files: Vec<PlanFile>,
    pub refusals: Vec<PlanRefusal>,
    pub notes: Vec<String>,
}

#[derive(uniffi::Object)]
pub struct StructureEditor {
    palette: Mutex<PaletteCache>,
    drag: Mutex<Option<DragState>>,
}

struct DragState {
    session: DragSession,
    checker: Option<DropChecker>,
}

/// The check could not tell where the container is written (no source known, no unique tag, classes
/// and text): that says nothing about the place, so the drag shows no verdict. A drop there is
/// planned with the source the inspector knows by then, and Save explains if it still cannot.
fn place_unknown(reason: &str) -> bool {
    reason.starts_with("The inspector did not find where this element is written") || reason.starts_with("The source position is only a guess")
}

#[uniffi::export]
impl StructureEditor {
    #[uniffi::constructor]
    pub fn new() -> std::sync::Arc<StructureEditor> {
        std::sync::Arc::new(StructureEditor { palette: Mutex::new(PaletteCache::new()), drag: Mutex::new(None) })
    }

    /// Everything insertable in the project at `root`: components by folder, then HTML primitives.
    /// Re-parses only files whose modification time changed: cheap to call on a file change.
    pub fn palette(&self, root: String) -> Vec<PaletteItem> {
        let p = self.palette.lock().unwrap_or_else(|e| e.into_inner()).scan(&PathBuf::from(root));
        let mut out: Vec<PaletteItem> = p
            .components
            .iter()
            .map(|c| PaletteItem {
                kind: "component".into(),
                id: format!("{}#{}", c.file, c.name),
                label: c.name.clone(),
                group: c.group.clone(),
                file: Some(c.file.clone()),
                props: c.props.iter().map(|p| PaletteProp { name: p.name.clone(), ty: p.ty.clone(), required: p.required, default_value: p.default.clone() }).collect(),
                accepts_children: c.children,
                spec_json: serde_json::to_string(&c.spec()).unwrap_or_default(),
            })
            .collect();
        out.extend(p.primitives.iter().map(|p| PaletteItem { kind: "primitive".into(), id: p.id.clone(), label: p.label.clone(), group: "HTML".into(), file: None, props: vec![], accepts_children: true, spec_json: serde_json::to_string(&p.spec).unwrap_or_default() }));
        out
    }

    /// The script to run in the frame (`Studio.eval`) at drag start.
    pub fn drag_geometry_script(&self) -> String {
        GEOMETRY_JS.to_string()
    }

    /// Starts a drag from the geometry the script answered. `dragged`: the path of the element
    /// being moved (empty: a new node from the palette). `project_root`: when given, containers
    /// write-back would refuse are marked `preview_only`.
    pub fn drag_begin(&self, geometry_json: String, dragged: Vec<u32>, project_root: Option<String>) -> Result<u32, crate::ffi_error::StructureError> {
        let session = DragSession::from_json(&geometry_json, (!dragged.is_empty()).then_some(dragged)).map_err(crate::ffi_error::StructureError::Failed)?;
        let n = session.containers() as u32;
        *self.drag.lock().unwrap_or_else(|e| e.into_inner()) = Some(DragState { session, checker: project_root.map(|r| DropChecker::new(&PathBuf::from(r))) });
        Ok(n)
    }

    /// The drop target under the pointer (page coordinates); pure Rust on the snapshot.
    pub fn drag_target(&self, x: f64, y: f64) -> Option<DropInfo> {
        let mut g = self.drag.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.as_mut()?;
        let DragState { session, checker } = st;
        // The adapter's cheap check, once per container for the whole drag (the session keeps the
        // verdicts); a container's locator comes from the geometry snapshot.
        let t = session.at_target(x, y, &mut |container| checker.as_ref().and_then(|c| c.refusal(container)).filter(|r| !place_unknown(r)))?;
        Some(DropInfo {
            parent: t.parent,
            index: t.index,
            before: t.before,
            indicator_kind: match t.indicator.kind {
                crate::structure::IndicatorKind::Line => "line".into(),
                crate::structure::IndicatorKind::Highlight => "highlight".into(),
            },
            x: t.indicator.x,
            y: t.indicator.y,
            width: t.indicator.w,
            height: t.indicator.h,
            layout: t.layout,
            preview_only: t.preview_only,
        })
    }

    /// Where the inspector found elements written (`Studio.known_sources`): the drop check finds a
    /// container by its source when the page carries no `data-pyro-src`. Call once after `drag_begin`.
    pub fn drag_set_sources(&self, sources: Vec<KnownSource>) {
        let mut g = self.drag.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = g.as_mut() {
            st.session.set_sources(sources.into_iter().map(|s| (s.path, crate::inspect::Source { file: s.file, line: s.line, column: s.column, inferred: s.inferred })).collect());
        }
    }

    pub fn drag_end(&self) {
        *self.drag.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// What Save would write for structure intents (a JSON array of intents, as
    /// `Studio.edit_pending_json` gives): diffs, refusals in plain words, notes. Writes nothing.
    pub fn plan_preview(&self, root: String, intents_json: String) -> Result<PlanPreview, crate::ffi_error::StructureError> {
        let intents: Vec<EditIntent> = serde_json::from_str(&intents_json).map_err(|e| crate::ffi_error::StructureError::Failed(e.to_string()))?;
        let changes: Vec<Change> = intents.into_iter().enumerate().map(|(i, intent)| Change { id: i as u64 + 1, intent, old: None, new: String::new() }).collect();
        let plan = writeback::plan(&changes, &PathBuf::from(root), &Options::default());
        Ok(PlanPreview {
            files: plan.preview().into_iter().map(|d| PlanFile { file: d.file.to_string_lossy().into_owned(), diff: d.diff }).collect(),
            refusals: plan.refusals.iter().map(|r| PlanRefusal { change: r.change, kind: format!("{:?}", r.kind).to_lowercase(), reason: r.reason.clone() }).collect(),
            notes: plan.notes.iter().map(|n| n.text.clone()).collect(),
        })
    }
}
