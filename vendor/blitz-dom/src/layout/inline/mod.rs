pub(crate) mod build;
mod layout;
pub(crate) mod relative;

pub(crate) use build::{build_inline_layout_into, span_edge_widths, span_edge_widths_in};
pub use build::span_edge_margins;
pub(crate) use layout::{prebreak_unwrapped_inline_layout, split_inline_holding_in};
pub(crate) use relative::inline_span_flow_offset;
pub use relative::effect_entry;
