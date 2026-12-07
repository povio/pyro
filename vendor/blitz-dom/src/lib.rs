//! The core DOM abstraction in Blitz
//!
//! This crate implements a flexible headless DOM ([`BaseDocument`]), which is designed to emebedded in and "driven" by external code. Most users will want
//! to use a wrapper:
//!
//!  - [`HtmlDocument`](https://docs.rs/blitz-html/latest/blitz_html/struct.HtmlDocument.html) from the [blitz-html](https://docs.rs/blitz-html) crate.
//!    Allows you to parse HTML (or XHTML) into a Blitz [`BaseDocument`], and can be combined with a markdown-to-html converter like [comrak](https://docs.rs/comrak)
//!    or [pulldown-cmark](https://docs.rs/pulldown-cmark) to render/process markdown.
//!  - [`DioxusDocument`](https://docs.rs/dioxus-native/latest/dioxus_native/struct.DioxusDocument.html) from the [dioxus-native](https://docs.rs/dioxus-native) crate.
//!    Combines a [`BaseDocument`] with a Dioxus `VirtualDom` to enable dynamic rendering and event handling.
//!
//! It includes: A DOM tree respresentation, CSS parsing and resolution, layout and event handling. Additional functionality is available in
//! separate crates, including html parsing ([blitz-html](https://docs.rs/blitz-html)), networking ([blitz-net](https://docs.rs/blitz-html)),
//! rendering ([blitz-paint](https://docs.rs/blitz-paint)) and windowing ([blitz-shell](https://docs.rs/blitz-shell)).
//!
//! Most of the functionality in this crates is provided through the  struct.
//!
//! `blitz-dom` has a native Rust API that is designed for higher-level abstractions to be built on top (although it can also be used directly).
//!
//! The goal behind this crate is that any implementor can interact with the DOM and render it out using any renderer
//! they want.
//!

#![allow(clippy::collapsible_if)]

// TODO: Document features
// ## Feature flags
//  - `default`: Enables the features listed below.
//  - `tracing`: Enables tracing support.

pub const DEFAULT_CSS: &str = include_str!("../assets/default.css");
pub const BULLET_FONT: &[u8] = include_bytes!("../assets/moz-bullet-font.otf");

/// The DOM implementation.
///
/// This is the primary entry point for this crate.
mod document;
/// pyro: animated values the embedder samples into the cascade.
pub mod animation;
pub mod view_transition;

/// The nodes themsleves, and their data.
pub mod node;

mod config;
/// CSSOM stylesheet access (`document.styleSheets`, `CSSStyleSheet`, `CSSRule`)
mod cssom;
mod debug;
mod events;
mod font_metrics;
mod mathml_attrs;
mod mathml_operator;
pub use font_metrics::font_metrics_provider;
mod form;
mod has_invalidation;
pub use has_invalidation::PYRO_STATE_NS;
mod html;
/// Loading of `<iframe>` elements into sub-documents.
mod iframe;
/// Integration of taffy and the DOM.
mod layout;
pub use layout::custom_layout;
pub use layout::construct::{is_open_base_select, select_is_listbox};
pub use layout::square_font_shapings;
pub use layout::table::{CollapsedEdge, CollapsedEdges, TableCell, TableContext};
pub use layout::multicol::{ColumnFragment, ColumnFragments};
pub use layout::inline::span_edge_margins;
pub use layout::inline::effect_entry as inline_effect_entry;
#[cfg(feature = "svg")]
pub use layout::shape_outside::{SvgRasterizer, set_svg_rasterizer};
mod mutator;
/// pyro: the size of an `<mspace>`, as presentational hints.
mod mathml_space;
mod query_selector;
mod resolve;
pub use resolve::phase_profile;
pub use resolve::scrolls_leftward;
/// Computation of resolved CSS property values (`getComputedStyle()`)
mod resolved_style;
pub mod projection;
pub mod shape_path;
/// pyro: shaped corners (`corner-shape`) as contours, shared with blitz-paint.
pub mod contour;
/// Scrolling of nodes and the viewport, and scroll animations.
mod scrolling;
mod selection;
/// pyro: the embedder's document selection, painted as highlighted text.
mod dom_selection;
pub use dom_selection::{CaretPosition, DomSelection, HighlightName};
/// pyro: the language of an element, for `:lang()`.
mod lang;
/// pyro: the directionality of an element, for `:dir()`.
mod direction;
mod shadow;
pub use shadow::{ASSIGNED_SLOT_ATTR, SHADOW_HOST_ATTR};
/// pyro: SVG reference cycles usvg does not break.
/// pyro: scroll-driven animations (`animation-timeline`).
pub mod scroll_timeline;
#[cfg(feature = "svg")]
mod svg_refs;
/// Implementations that interact with servo's style engine
mod stylo;
pub use stylo::UndisplayedCaches;
mod stylo_device;
mod stylo_to_cursor_icon;
mod stylo_to_kurbo;
mod stylo_to_parley;
pub mod traversal;
/// Versioned storage for the nodes of the DOM tree.
mod tree;

mod url;

pub use cssom::{CssRuleInfo, CssomError};
pub use resolved_style::{
    css_property_is_supported, parse_transform_matrix, resolved_style_property_names,
};
pub use stylo_taffy::CopyStyleGetters;
pub use stylo_to_kurbo::{resolve_2d_transform, resolve_2d_transform_for_size};

pub mod net;
pub mod util;

#[cfg(feature = "accessibility")]
mod accessibility;

pub use crate::layout::paint_tree::{HoistedPaintChild, StackingContext, hoisted_child_position, hoisted_child_strip_position};
pub use crate::layout::replaced::IntrinsicSizes;
pub use crate::layout::text_transform::{full_size_kana, full_width};
#[cfg(feature = "custom-widget")]
pub use crate::node::Widget;

pub use blitz_traits::node_id::NodeId;
// Re-export taffy: it is part of blitz-dom's public API (e.g. `Node::style`,
// `Node::final_layout`)
pub use document::SHEET_ATTRIBUTE;
pub use config::{
    DocumentConfig, REJECT_ALL_NONCE, FRAME_ATTRIBUTE, FrameContent, FrameTable, FrameTableData, StyleThreading, ENGINE_FIELDS, engine_field, engine_marked, engine_state,
    same_secret, MediaEnvironment,
};
pub use document::{SvgImageDocument, 
    AnchorEval, StyleChange, ANCHOR_USED_SLOTS,
    BaseDocument, BoundingRect, DocGuard, DocGuardMut, Document, PlainDocument, UserAgentStylesheet,
    ViewportScrollbars,
};
/// pyro: the process's scrollbar mode (overlay or classic scrollbars).
pub use stylo_taffy::scrollbars::{self as scrollbar_mode, ScrollbarMode, scrollbar_mode as current_scrollbar_mode, set_scrollbar_mode};
pub use markup5ever::{
    LocalName, Namespace, NamespaceStaticSet, Prefix, PrefixStaticSet, QualName, local_name,
    namespace_prefix, namespace_url, ns,
};
pub use mutator::DocumentMutator;
pub use node::{Attribute, DocumentData, ElementData, Node, NodeData, TextNodeData};
pub use parley::FontContext;
pub use scrolling::{ScrollBehavior, ScrollLogicalPosition};
pub use tree::NodeTree;

static PARALLEL_LAYOUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Enables or disables parallel Stylo traversal and Rayon inline construction
/// across the process (`false` in `serve --fork` templates so worker thread
/// pools are never spawned before `fork()`).
pub fn set_parallel_layout(enabled: bool) {
    PARALLEL_LAYOUT.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn parallel_layout_enabled() -> bool {
    PARALLEL_LAYOUT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Convert a Blitz [`NodeId`] into a [`taffy::NodeId`] (which wraps a `u64`).
#[inline]
pub fn taffy_node_id(id: NodeId) -> taffy::NodeId {
    taffy::NodeId::from(id.as_u64())
}

/// Convert a [`taffy::NodeId`] produced by [`taffy_node_id`] back into a Blitz [`NodeId`].
#[inline]
pub fn dom_node_id(id: taffy::NodeId) -> NodeId {
    NodeId::from_u64(u64::from(id))
}
pub use style::Atom;
pub use style::invalidation::element::restyle_hints::RestyleHint;
pub use style::media_queries::MediaType;
pub use style::stylist::RegisterCustomPropertyResult;
pub type SelectorList = selectors::SelectorList<style::selector_parser::SelectorImpl>;
pub use document::PaintWorkletSlot;
pub use events::{EventDriver, EventHandler, NoopEventHandler};
pub use html::{DummyHtmlParserProvider, HtmlParserProvider};
pub use util::{Point, decode_font_bytes};

/// Convenience builder for the one-font case: produces a [`FontContext`] with
/// system-font discovery disabled and the supplied font registered as the
/// fallback for every generic family. The standard setup for WASM, where
/// browsers don't expose system fonts. WOFF/WOFF2 inputs are decoded
/// automatically.
pub fn build_single_font_ctx(font_data: &[u8]) -> FontContext {
    use parley::fontique::{Blob, Collection, CollectionOptions, GenericFamily, SourceCache};
    use std::sync::Arc;

    let mut ctx = FontContext {
        source_cache: SourceCache::new_shared(),
        collection: Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        }),
    };
    let decoded = decode_font_bytes(font_data).into_owned();
    let registered = ctx
        .collection
        .register_fonts(Blob::new(Arc::new(decoded) as _), None);
    let family_ids: Vec<_> = registered.iter().map(|(id, _)| *id).collect();
    for generic in [
        GenericFamily::SansSerif,
        GenericFamily::Serif,
        GenericFamily::Monospace,
        GenericFamily::SystemUi,
    ] {
        ctx.collection
            .append_generic_families(generic, family_ids.iter().copied());
    }
    ctx
}
