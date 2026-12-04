//! CSS Layout API (`display: layout(<ident>)`) host bridge between `pyro-webapi` and `pyro-layout`.

use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug)]
pub enum CustomLayoutPropValue {
    Standard(String),
    Custom(String),
    Registered(Vec<(String, String)>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CustomLayoutConstraintsInput {
    pub available_inline_size: Option<f32>,
    pub available_block_size: Option<f32>,
    pub fixed_inline_size: Option<f32>,
    pub fixed_block_size: Option<f32>,
    pub percentage_inline_size: Option<f32>,
    pub percentage_block_size: Option<f32>,
    pub data_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CustomLayoutEdges {
    pub inline_start: f32,
    pub inline_end: f32,
    pub block_start: f32,
    pub block_end: f32,
}

#[derive(Clone, Debug)]
pub struct CustomLayoutNodeInfo {
    pub edges: CustomLayoutEdges,
    pub constraints: CustomLayoutConstraintsInput,
    pub properties: Vec<(String, CustomLayoutPropValue)>,
}

#[derive(Clone, Debug)]
pub struct CustomLayoutChildInfo {
    pub properties: Vec<(String, CustomLayoutPropValue)>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CustomChildFragmentResult {
    pub inline_size: f32,
    pub block_size: f32,
    pub baseline: Option<f32>,
    pub data_id: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct CustomChildFragmentPlacement {
    pub child_index: usize,
    pub inline_offset: f32,
    pub block_offset: f32,
    pub constraints: CustomLayoutConstraintsInput,
}

#[derive(Clone, Debug, Default)]
pub struct CustomLayoutOutput {
    pub auto_block_size: Option<f32>,
    pub baseline: Option<f32>,
    pub data_id: Option<u64>,
    pub child_fragments: Vec<CustomChildFragmentPlacement>,
}

pub trait CustomLayoutHost {
    fn is_registered(&self, name: &str) -> bool;
    fn input_properties(&self, name: &str) -> Vec<String>;
    fn child_input_properties(&self, name: &str) -> Vec<String>;
    fn layout_options(&self, name: &str) -> (bool, bool);
    fn run_intrinsic_sizes(
        &self,
        name: &str,
        container: &CustomLayoutNodeInfo,
        children: &[CustomLayoutChildInfo],
        compute_child_intrinsic: &mut dyn FnMut(usize) -> (f32, f32),
    ) -> Option<(f32, f32)>;
    fn run_layout(
        &self,
        name: &str,
        container: &CustomLayoutNodeInfo,
        children: &[CustomLayoutChildInfo],
        layout_child: &mut dyn FnMut(usize, CustomLayoutConstraintsInput) -> CustomChildFragmentResult,
    ) -> Option<CustomLayoutOutput>;
}

thread_local! {
    static ACTIVE_HOST: RefCell<Option<Rc<dyn CustomLayoutHost>>> = const { RefCell::new(None) };
}

pub fn set_custom_layout_host(host: Option<Rc<dyn CustomLayoutHost>>) {
    ACTIVE_HOST.with(|cell| {
        *cell.borrow_mut() = host;
    });
}

pub fn has_custom_layout_host() -> bool {
    ACTIVE_HOST.with(|cell| cell.borrow().is_some())
}

pub fn with_custom_layout_host<R>(f: impl FnOnce(&dyn CustomLayoutHost) -> R) -> Option<R> {
    let host = ACTIVE_HOST.with(|cell| cell.borrow().clone())?;
    Some(f(&*host))
}
