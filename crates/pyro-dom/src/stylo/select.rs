//! The DOM's selector APIs (`querySelector[All]`, `matches`, `closest`)
//! through Stylo's `dom_apis`: the selector engine the cascade matches with,
//! over the same element handles.

use std::sync::LazyLock;

use selectors::SelectorList;
use style::dom::{TElement, TNode};
use style::dom_apis::{self};
use style::selector_parser::{SelectorImpl, SelectorParser};
use style::shared_lock::SharedRwLock;

use super::node::{Cx, SNode, Store};
use crate::dom::Dom;
use crate::node::{NodeKind, QuirksMode, NIL};

/// A selector list parsed by Stylo.
pub type List = SelectorList<SelectorImpl>;

/// Parses `text` as Stylo does for `querySelector` (author origin, no
/// namespace prefixes); `None` when it is not a valid selector list.
pub fn parse(text: &str) -> Option<List> {
    SelectorParser::parse_author_origin_no_namespace(text, &super::url_data()).ok()
}

/// Matching outside a styling pass (handles carry the context): no style
/// data, no open popovers.
fn with_cx<R>(dom: &Dom, idx: u32, f: impl FnOnce(&Cx) -> R) -> R {
    static LOCK: LazyLock<SharedRwLock> = LazyLock::new(SharedRwLock::new);
    thread_local! {
        static STORE: Store = Store::default();
        static POPOVERS: rustc_hash::FxHashSet<u32> = Default::default();
    }
    let quirks = match &dom.n(dom.n(idx).owner_doc).kind {
        NodeKind::Document(d) => match d.quirks {
            QuirksMode::Quirks => style::context::QuirksMode::Quirks,
            QuirksMode::LimitedQuirks => style::context::QuirksMode::LimitedQuirks,
            QuirksMode::NoQuirks => style::context::QuirksMode::NoQuirks,
        },
        _ => style::context::QuirksMode::NoQuirks,
    };
    STORE.with(|store| {
        POPOVERS.with(|popovers| {
            let cx = Cx::new(dom, store, &LOCK, quirks, popovers);
            f(&cx)
        })
    })
}

/// The elements under `root` (a document, fragment or element; descendants
/// only) matching `list`, in tree order; at most `limit` when `Some`.
/// Uses `FallbackFilter` to pre-filter on the dense 16-byte `Walk` slice
/// (and warm `EulerWalk` if available) before invoking Stylo's matcher.
pub(crate) fn query_filtered(
    dom: &Dom,
    root: u32,
    list: &List,
    filter: Option<&crate::select_query::FallbackFilter>,
    limit: Option<usize>,
    out: &mut Vec<u32>,
) {
    if limit == Some(0) {
        return;
    }
    with_cx(dom, root, |cx| {
        use selectors::matching::{
            matches_selector_list, MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
            SelectorCaches,
        };
        let mut caches = SelectorCaches::default();
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            cx.quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        let root_node = SNode::with_cx(cx, root);
        let root_element = root_node.as_element();
        ctx.scope_element = root_element.map(|e| selectors::Element::opaque(&e));
        ctx.current_host = match root_element {
            Some(el) => selectors::Element::containing_shadow_host(&el).map(|h| selectors::Element::opaque(&h)),
            None => root_node
                .as_shadow_root()
                .map(|sr| selectors::Element::opaque(&style::dom::TShadowRoot::host(&sr))),
        };

        let quirks = cx.quirks == style::context::QuirksMode::Quirks;
        let sum_name = filter.map_or(0, |f| f.sum_name);
        let sum_bits = (if quirks { 0 } else { filter.map_or(0, |f| f.sum_classes) })
            | filter.map_or(0, |f| f.sum_attrs);
        let (sum_mask, sum_exp) = crate::select_query::sum_mask_expected(sum_name, sum_bits);
        let req_all = filter.map_or(0, |f| f.required_all);
        let req_any = filter.map_or(0, |f| f.required_any);

        if (req_all | req_any) != 0 {
            let tv = dom.topology_version();
            let euler_guard = dom.euler_cache.borrow();
            if let Some(euler) = euler_guard.as_ref().filter(|w| w.root == root && w.topology_version == tv) {
                let pre = euler.pre_order_slots();
                let len = pre.len();
                if len <= 1
                    || crate::select_query::subtree_pruned(euler.subtree_mask(dom.id_of(pre[0])), req_all, req_any)
                {
                    return;
                }
                let walk = dom.walk_slice();
                let mut pos = 1usize;
                while pos < len {
                    let cur = pre[pos];
                    let Some(entry) = euler.entry_by_idx(cur) else {
                        pos += 1;
                        continue;
                    };
                    if crate::select_query::subtree_pruned(entry.subtree_mask, req_all, req_any) {
                        pos = entry.exit as usize;
                        continue;
                    }
                    let w = walk[cur as usize];
                    if (w.sum & sum_mask) == sum_exp {
                        if matches_selector_list(list, SNode::with_cx(cx, cur), &mut ctx) {
                            out.push(cur);
                            if limit.is_some_and(|lim| out.len() >= lim) {
                                return;
                            }
                        }
                    }
                    pos += 1;
                }
                return;
            }
        }

        let walk = dom.walk_slice();
        let mut cur = walk[root as usize].first_child;
        while cur != NIL {
            let w = walk[cur as usize];
            if (w.sum & sum_mask) == sum_exp {
                if matches_selector_list(list, SNode::with_cx(cx, cur), &mut ctx) {
                    out.push(cur);
                    if limit.is_some_and(|lim| out.len() >= lim) {
                        return;
                    }
                }
            }
            cur = crate::select_query::next_in_walk(walk, cur, w, root);
        }
    });
}

/// The elements under `root` (a document, fragment or element; descendants
/// only) matching `list`, in tree order; at most one when `first`.
#[allow(dead_code)]
pub(crate) fn query(dom: &Dom, root: u32, list: &List, first: bool) -> Vec<u32> {
    let filter = crate::select_query::fallback_filter(list);
    let mut out = Vec::new();
    query_filtered(dom, root, list, filter.as_ref(), first.then_some(1), &mut out);
    out
}

/// Visits elements under `root` in tree order that satisfy `extra(idx)` or match at least one
/// `(list, filter)` pair, in a single `walk_slice` pass with one `Cx` and `SelectorCaches`.
#[allow(dead_code)]
pub(crate) fn query_any_filtered(
    dom: &Dom,
    root: u32,
    rules: &[(&List, Option<crate::select_query::FallbackFilter>)],
    mut extra: impl FnMut(u32) -> bool,
    out: &mut Vec<u32>,
) {
    with_cx(dom, root, |cx| {
        use selectors::matching::{
            matches_selector_list, MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
            SelectorCaches,
        };
        let mut caches = SelectorCaches::default();
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            cx.quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        let root_node = SNode::with_cx(cx, root);
        let root_element = root_node.as_element();
        ctx.scope_element = root_element.map(|e| selectors::Element::opaque(&e));
        ctx.current_host = match root_element {
            Some(el) => selectors::Element::containing_shadow_host(&el).map(|h| selectors::Element::opaque(&h)),
            None => root_node
                .as_shadow_root()
                .map(|sr| selectors::Element::opaque(&style::dom::TShadowRoot::host(&sr))),
        };

        let quirks = cx.quirks == style::context::QuirksMode::Quirks;
        let compiled: Vec<(&List, u32, u32)> = rules
            .iter()
            .map(|(list, filter)| {
                let sum_name = filter.as_ref().map_or(0, |f| f.sum_name);
                let sum_bits = (if quirks { 0 } else { filter.as_ref().map_or(0, |f| f.sum_classes) })
                    | filter.as_ref().map_or(0, |f| f.sum_attrs);
                let (sum_mask, sum_exp) = crate::select_query::sum_mask_expected(sum_name, sum_bits);
                (*list, sum_mask, sum_exp)
            })
            .collect();

        let walk = dom.walk_slice();
        let mut cur = walk[root as usize].first_child;
        while cur != NIL {
            let w = walk[cur as usize];
            if extra(cur) {
                out.push(cur);
            } else if !compiled.is_empty() && w.sum != 0 {
                let node = SNode::with_cx(cx, cur);
                for &(list, sum_mask, sum_exp) in &compiled {
                    if (w.sum & sum_mask) == sum_exp && matches_selector_list(list, node, &mut ctx) {
                        out.push(cur);
                        break;
                    }
                }
            }
            cur = crate::select_query::next_in_walk(walk, cur, w, root);
        }
    });
}

/// `Element.matches`.
pub(crate) fn matches(dom: &Dom, el: u32, list: &List) -> bool {
    with_cx(dom, el, |cx| dom_apis::element_matches(&SNode::with_cx(cx, el), list, cx.quirks))
}

/// Runs `f` with a single shared `Cx`, `SelectorCaches`, and `MatchingContext` configured for
/// matching selectors against element `el` (equivalent to `matches`, without per-selector setup).
pub(crate) fn with_element_matcher<R>(
    dom: &Dom,
    el: u32,
    f: impl FnOnce(
        &mut dyn FnMut(&selectors::parser::Selector<SelectorImpl>) -> bool,
    ) -> R,
) -> R {
    use selectors::matching::{
        MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
    };
    with_cx(dom, el, |cx| {
        let node = SNode::with_cx(cx, el);
        let mut caches = SelectorCaches::default();
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            cx.quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        ctx.scope_element = Some(selectors::Element::opaque(&node));
        ctx.current_host =
            selectors::Element::containing_shadow_host(&node).map(|h| selectors::Element::opaque(&h));
        let mut test = |sel: &selectors::parser::Selector<SelectorImpl>| -> bool {
            selectors::matching::matches_selector(sel, 0, None, node, &mut ctx)
        };
        f(&mut test)
    })
}

/// Runs `f` with a single shared `Cx`, `SelectorCaches`, and `MatchingContext` configured for
/// matching selectors against elements in the tree rooted at `root`.
pub(crate) fn with_tree_matcher<R>(
    dom: &Dom,
    root: u32,
    f: impl FnOnce(
        &mut dyn FnMut(u32, &selectors::parser::Selector<SelectorImpl>) -> bool,
    ) -> R,
) -> R {
    use selectors::matching::{
        MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
    };
    with_cx(dom, root, |cx| {
        let mut caches = SelectorCaches::default();
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            cx.quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        let root_node = SNode::with_cx(cx, root);
        let root_element = root_node.as_element();
        ctx.scope_element = root_element.map(|e| selectors::Element::opaque(&e));
        ctx.current_host = match root_element {
            Some(el) => selectors::Element::containing_shadow_host(&el).map(|h| selectors::Element::opaque(&h)),
            None => root_node
                .as_shadow_root()
                .map(|sr| selectors::Element::opaque(&style::dom::TShadowRoot::host(&sr))),
        };
        let mut test = |cur: u32, sel: &selectors::parser::Selector<SelectorImpl>| -> bool {
            selectors::matching::matches_selector(sel, 0, None, SNode::with_cx(cx, cur), &mut ctx)
        };
        f(&mut test)
    })
}

/// Matches a single selector in `list` against `el` as a rule of the shadow tree whose host is
/// `host`, returning the highest specificity of any matching selector without cloning selectors.
pub(crate) fn max_matching_specificity_in_host(dom: &Dom, el: u32, list: &List, host: u32) -> Option<u32> {
    use selectors::matching::{
        self, MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
    };
    with_cx(dom, el, |cx| {
        let node = SNode::with_cx(cx, el);
        let mut caches = SelectorCaches::default();
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            cx.quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        context.scope_element = Some(selectors::Element::opaque(&node));
        context.current_host = Some(selectors::Element::opaque(&SNode::with_cx(cx, host)));
        context.featureless = el == host;
        list.slice()
            .iter()
            .filter(|s| matching::matches_selector(s, 0, None, node, &mut context))
            .map(|s| s.specificity())
            .max()
    })
}

/// Returns the highest specificity of any selector in `list` that matches `el`, without cloning.
pub(crate) fn max_matching_specificity(dom: &Dom, el: u32, list: &List) -> Option<u32> {
    with_element_matcher(dom, el, |matches_sel| {
        list.slice()
            .iter()
            .filter(|s| matches_sel(s))
            .map(|s| s.specificity())
            .max()
    })
}

/// Whether `el` matches `list` as a rule of the shadow tree whose host is `host` does: `:host`
/// and `:host-context()` match `host` (CSS Scoping § 3.1; `matches` sets the host only for the
/// elements inside a shadow tree, which `:host` never matches).
pub(crate) fn matches_in_host(dom: &Dom, el: u32, list: &List, host: u32) -> bool {
    use selectors::matching::{
        self, MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
    };
    with_cx(dom, el, |cx| {
        let node = SNode::with_cx(cx, el);
        let mut caches = SelectorCaches::default();
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            cx.quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        context.scope_element = Some(selectors::Element::opaque(&node));
        context.current_host = Some(selectors::Element::opaque(&SNode::with_cx(cx, host)));
        // The host seen from its shadow tree's rules is featureless: only `:host…` matches it.
        context.featureless = el == host;
        matching::matches_selector_list(list, node, &mut context)
    })
}

/// `Element.closest`.
pub(crate) fn closest(dom: &Dom, el: u32, list: &List) -> Option<u32> {
    with_cx(dom, el, |cx| {
        dom_apis::element_closest(SNode::with_cx(cx, el), list, cx.quirks).map(|e| e.as_node().opaque().0 as u32)
    })
    .filter(|&i| i != NIL)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use style_dom::ElementState;

    use super::*;
    use crate::parse::{parse_document, DomRef};

    #[test]
    fn element_state_carries_every_state_the_matcher_answers() {
        // Stylo's style sharing and state invalidation compare only
        // `TElement::state()` for state pseudo-classes, so the bits must
        // follow what `:in-range`/`:out-of-range` match.
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(
            &dom_ref,
            "http://test/",
            "<!doctype html><input id=a type=number min=0 max=10 value=5><input id=b type=number min=0 max=10 value=50>",
        );
        let dom = dom_ref.borrow();
        let state = |id: &str| {
            let el = dom.get_element_by_id(doc, id).unwrap().unwrap();
            let i = dom.check(el).unwrap();
            with_cx(&dom, i, |cx| SNode::with_cx(cx, i).state())
        };
        let (a, b) = (state("a"), state("b"));
        assert!(a.contains(ElementState::INRANGE) && !a.contains(ElementState::OUTOFRANGE), "{a:?}");
        assert!(b.contains(ElementState::OUTOFRANGE) && !b.contains(ElementState::INRANGE), "{b:?}");
    }

    #[test]
    fn shadow_root_query_matches_host() {
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://test/", "<!doctype html><div id='h'></div>");
        let mut dom = dom_ref.borrow_mut();
        let host = dom.get_element_by_id(doc, "h").unwrap().unwrap();
        let sr = dom.attach_shadow(host, crate::node::ShadowRootMode::Open).unwrap();
        let span = dom.create_element(doc, "span").unwrap();
        dom.append_child(sr, span).unwrap();

        let q_host = crate::select::parse_query(":host").unwrap();
        let q_desc = crate::select::parse_query(":host span").unwrap();
        assert_eq!(dom.query_first(sr, &q_host).unwrap(), None);
        assert_eq!(dom.query_first(sr, &q_desc).unwrap(), Some(span));
    }
}
