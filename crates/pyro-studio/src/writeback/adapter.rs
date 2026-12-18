//! The framework-agnostic contract of write-back.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Place, WritePlan};
use crate::edit::Change;

/// What the designer chose for an edit that reaches more than the one element they selected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// Every instance: edit where the element is written (the loop body, the component).
    AllInstances,
    /// Only the instance at this usage of the component (edits the usage's `className`).
    Instance(Place),
}

/// How a plan is made.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Per change id.
    pub choices: HashMap<u64, Choice>,
    /// Token name to the CSS file (relative to the project) it was read from, when known.
    pub token_files: HashMap<String, String>,
    /// Plain HTML/CSS: an element with no rule of its own gets a `style` attribute instead of a
    /// class rule in the stylesheet.
    pub html_style_attribute: bool,
}

/// Turns changes into edits of one kind of project. [`super::html_css::HtmlCss`] is the second.
pub trait Adapter {
    fn name(&self) -> &'static str;
    /// Whether this adapter writes this kind of change.
    fn handles(&self, change: &Change) -> bool;
    /// Plans `changes` (all of them `handles`) against the project folder `root`. Pure: reads
    /// files, writes none. Use [`WritePlan::preview`] to see it and [`WritePlan::apply`] to write.
    fn plan(&self, changes: &[Change], root: &Path, opts: &Options) -> WritePlan;
}
