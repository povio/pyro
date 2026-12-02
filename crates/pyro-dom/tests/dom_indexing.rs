//! Tests for Wave 1 DOM indexing:
//! 1. Euler-tour `(enter, exit)` intervals, 64-bit `subtree_mask`, and O(1) `skip_subtree`.
//! 2. Lazy, mutation-maintained `SemanticIndex` (`RoleId`, `by_role`, `by_testid`, `explicit_roles`).
//! 3. Lazy change/render journal (`JournalMode::Lazy` / `Active` / `Disabled`).

use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::select::parse_selectors;
use pyro_dom::snapshot::RenderHtml;
use pyro_dom::*;

fn doc(html: &str) -> (DomRef, NodeId) {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let d = parse_document(&dom, "http://test/", html);
    (dom, d)
}

fn q(dom: &Dom, root: NodeId, css: &str) -> NodeId {
    dom.query_selector(root, &parse_selectors(css).unwrap()).unwrap().unwrap()
}

// ============================================================================
// 1. Euler-tour intervals, subtree_mask, and O(1) skip_subtree
// ============================================================================

#[test]
fn euler_intervals_ancestry_and_document_order() {
    let (dom_ref, d) = doc(
        "<body>
            <section id=s1>
                <div id=a><span id=a1>hello</span><button id=a2>go</button></div>
                <div id=b><p id=b1>world</p></div>
            </section>
            <section id=s2>
                <a id=c1 href='/x'>link</a>
            </section>
        </body>",
    );
    let dom = dom_ref.borrow();
    let s1 = q(&dom, d, "#s1");
    let a = q(&dom, d, "#a");
    let a1 = q(&dom, d, "#a1");
    let a2 = q(&dom, d, "#a2");
    let b = q(&dom, d, "#b");
    let b1 = q(&dom, d, "#b1");
    let s2 = q(&dom, d, "#s2");
    let c1 = q(&dom, d, "#c1");

    // Strict & inclusive ancestry
    assert!(dom.is_ancestor_in_walk(d, s1, a).unwrap());
    assert!(dom.is_ancestor_in_walk(d, s1, a2).unwrap());
    assert!(dom.is_ancestor_in_walk(d, a, a1).unwrap());
    assert!(!dom.is_ancestor_in_walk(d, a, a).unwrap());
    assert!(dom.is_inclusive_ancestor_in_walk(d, a, a).unwrap());
    assert!(!dom.is_ancestor_in_walk(d, a, b1).unwrap());
    assert!(!dom.is_ancestor_in_walk(d, s1, c1).unwrap());
    assert!(!dom.is_ancestor_in_walk(d, a1, a).unwrap());

    // Document-order ranks strictly increase in pre-order DFS
    let expected = vec![s1, a, a1, a2, b, b1, s2, c1];
    let orders: Vec<u32> = expected.iter().map(|&n| dom.walk_order(d, n).unwrap().unwrap()).collect();
    for pair in orders.windows(2) {
        assert!(pair[0] < pair[1], "expected strictly increasing enter ranks: {orders:?}");
    }

    // sort_in_walk_order restores document order from reversed/shuffled input
    let mut shuffled = vec![c1, b1, a2, s1, a, b, s2, a1];
    dom.sort_in_walk_order(d, &mut shuffled).unwrap();
    assert_eq!(shuffled, expected);
}

#[test]
fn euler_subtree_mask_and_skip_subtree_pruning() {
    let (dom_ref, d) = doc(
        "<body>
            <div id=plain><p><span>just text</span></p></div>
            <div id=aria_branch>
                <div id=hidden_branch aria-hidden='true'><button id=hb>hidden btn</button></div>
                <div id=interactive_branch>
                    <button id=btn data-testid='submit-btn' role='switch'>Toggle</button>
                </div>
            </div>
        </body>",
    );
    let dom = dom_ref.borrow();
    let plain = q(&dom, d, "#plain");
    let aria_branch = q(&dom, d, "#aria_branch");
    let hidden_branch = q(&dom, d, "#hidden_branch");
    let btn = q(&dom, d, "#btn");

    // Plain branch has text + elements, but NO interactive, NO role, NO testid, NO aria-hidden.
    let plain_mask = dom.subtree_mask(d, plain).unwrap();
    assert_ne!(plain_mask & subtree_bits::HAS_TEXT, 0);
    assert_eq!(plain_mask & subtree_bits::HAS_INTERACTIVE, 0);
    assert_eq!(plain_mask & subtree_bits::HAS_ROLE_ATTR, 0);
    assert_eq!(plain_mask & subtree_bits::HAS_TESTID, 0);
    assert_eq!(plain_mask & subtree_bits::HAS_ARIA_HIDDEN, 0);

    // aria_branch aggregates bits from both children bottom-up.
    let ab_mask = dom.subtree_mask(d, aria_branch).unwrap();
    assert_ne!(ab_mask & subtree_bits::HAS_ARIA_HIDDEN, 0);
    assert_ne!(ab_mask & subtree_bits::HAS_INTERACTIVE, 0);
    assert_ne!(ab_mask & subtree_bits::HAS_ROLE_ATTR, 0);
    assert_ne!(ab_mask & subtree_bits::HAS_TESTID, 0);

    // walk_filtered with HAS_TESTID skips `#plain` and `#hidden_branch` completely!
    let mut visited = Vec::new();
    dom.walk_filtered(d, subtree_bits::HAS_TESTID, |node, _| {
        visited.push(node);
        WalkControl::Continue
    })
    .unwrap();
    assert!(!visited.contains(&plain), "plain subtree must be skipped");
    assert!(!visited.contains(&hidden_branch), "hidden_branch subtree must be skipped");
    assert!(visited.contains(&btn));

    // Manual SkipSubtree skips `#hidden_branch`'s child `#hb`.
    let hb = q(&dom, d, "#hb");
    let mut visited_visible = Vec::new();
    dom.walk_filtered(d, subtree_bits::HAS_INTERACTIVE, |node, _| {
        if node == hidden_branch {
            return WalkControl::SkipSubtree;
        }
        visited_visible.push(node);
        WalkControl::Continue
    })
    .unwrap();
    assert!(!visited_visible.contains(&hb), "child of skipped subtree must not be visited");
    assert!(visited_visible.contains(&btn));
}

#[test]
fn euler_cache_invalidates_on_mutations_and_handles_deep_trees() {
    let mut dom = Dom::new();
    let d = dom.create_document(DocumentKind::Html, "http://test/");
    let root = dom.create_element(d, "div").unwrap();
    dom.append_child(d, root).unwrap();

    // Build a 1,500-deep chain (verifies iterative DFS never overflows the stack).
    let mut parent = root;
    let mut leaf = root;
    for _ in 0..1500 {
        let child = dom.create_element(d, "div").unwrap();
        dom.append_child(parent, child).unwrap();
        parent = child;
        leaf = child;
    }
    assert!(dom.is_ancestor_in_walk(d, root, leaf).unwrap());
    assert_eq!(dom.subtree_mask(d, root).unwrap() & subtree_bits::HAS_TESTID, 0);

    // Mutate leaf: add data-testid -> EulerWalk must rebuild and propagate HAS_TESTID to root!
    dom.set_attribute(leaf, "data-testid", "deep-leaf").unwrap();
    assert_ne!(dom.subtree_mask(d, root).unwrap() & subtree_bits::HAS_TESTID, 0);

    // Detach leaf: ancestry must now be false.
    let leaf_parent = dom.parent(leaf).unwrap().unwrap();
    dom.remove_child(leaf_parent, leaf).unwrap();
    assert!(!dom.is_ancestor_in_walk(d, root, leaf).unwrap());
    assert_eq!(dom.subtree_mask(d, root).unwrap() & subtree_bits::HAS_TESTID, 0);
}

#[test]
fn warm_euler_walk_agrees_with_cold_fast_select() {
    let (dom_ref, d) = doc(
        "<body>
            <div class=empty><p><span>no matches here</span></p></div>
            <div class=box><button data-testid='ok'>OK</button><a href='/a'>A</a></div>
            <div class=other><h2>Title</h2><span role='alert'>Warn</span></div>
        </body>",
    );
    let dom = dom_ref.borrow();
    for css in ["[data-testid]", "[role]", "button", "h2", "a[href]", "[role='alert']"] {
        let sel = parse_selectors(css).unwrap();
        let cold = dom.query_selector_all(d, &sel).unwrap();
        // Warm the EulerWalk cache for `d`.
        let _ = dom.euler_walk(d).unwrap();
        let warm = dom.query_selector_all(d, &sel).unwrap();
        assert_eq!(cold, warm, "warm EulerWalk query differed from cold for `{css}`");
    }
}

// ============================================================================
// 2. Lazy, mutation-maintained SemanticIndex (RoleId, by_role, by_testid)
// ============================================================================

#[test]
fn semantic_index_is_lazy_until_first_query() {
    let (dom_ref, d) = doc("<body><button id=b>Click</button><div data-testid='card'>Hi</div></body>");
    {
        let mut dom = dom_ref.borrow_mut();
        assert!(!dom.has_semantic_index(d), "SemanticIndex must NOT be built during parse");
        // Mutations before any semantic query must keep it unbuilt (zero cost for dom.mutate.1k).
        let extra = dom.create_element(d, "button").unwrap();
        let body = dom.body(d).unwrap().unwrap();
        dom.append_child(body, extra).unwrap();
        dom.set_attribute(extra, "data-testid", "extra").unwrap();
        assert!(!dom.has_semantic_index(d), "SemanticIndex must stay lazy across mutations");
    }
    let dom = dom_ref.borrow();
    let buttons = dom.nodes_with_role(d, RoleId::Button).unwrap();
    assert_eq!(buttons.len(), 2);
    assert!(dom.has_semantic_index(d), "SemanticIndex must be active after first semantic query");
}

#[test]
fn semantic_index_tracks_implicit_explicit_roles_and_mutations() {
    let (dom_ref, d) = doc(
        "<body>
            <a id=a_nohref>No href</a>
            <a id=a_href href='/home'>Home</a>
            <button id=btn>Save</button>
            <input id=inp type='text'>
            <select id=sel><option>1</option></select>
            <div id=box data-testid='box-1'>Box</div>
            <table id=tbl><tr><td id=cell>Cell</td><th id=hdr>Hdr</th></tr></table>
        </body>",
    );
    let mut dom = dom_ref.borrow_mut();
    let a_nohref = q(&dom, d, "#a_nohref");
    let a_href = q(&dom, d, "#a_href");
    let btn = q(&dom, d, "#btn");
    let inp = q(&dom, d, "#inp");
    let sel = q(&dom, d, "#sel");
    let box_el = q(&dom, d, "#box");
    let tbl = q(&dom, d, "#tbl");
    let cell = q(&dom, d, "#cell");
    let hdr = q(&dom, d, "#hdr");

    // Initial implicit roles (triggers lazy build)
    assert_eq!(dom.nodes_with_role(d, RoleId::Link).unwrap(), vec![a_href]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Textbox).unwrap(), vec![inp]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Combobox).unwrap(), vec![sel]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Columnheader).unwrap(), vec![hdr]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Cell).unwrap(), vec![cell]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Gridcell).unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_testid(d, "box-1").unwrap(), vec![box_el]);

    // Add `href` to `a_nohref` -> becomes a Link in document order before `a_href`!
    dom.set_attribute(a_nohref, "href", "/added").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Link).unwrap(), vec![a_nohref, a_href]);

    // Change `<input type="text">` -> `type="checkbox"` -> leaves Textbox, joins Checkbox!
    dom.set_attribute(inp, "type", "checkbox").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Textbox).unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_role(d, RoleId::Checkbox).unwrap(), vec![inp]);

    // Change `<select>` to `multiple` -> leaves Combobox, joins Listbox!
    dom.set_attribute(sel, "multiple", "").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Combobox).unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_role(d, RoleId::Listbox).unwrap(), vec![sel]);

    // Change `<th>` scope="row" -> leaves Columnheader, joins Rowheader!
    dom.set_attribute(hdr, "scope", "row").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Columnheader).unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_role(d, RoleId::Rowheader).unwrap(), vec![hdr]);

    // Explicit `role="grid"` on `<table>` dynamically makes `<td>` a Gridcell candidate!
    dom.set_attribute(tbl, "role", "grid").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Grid).unwrap(), vec![tbl]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Gridcell).unwrap(), vec![cell]);
    assert_eq!(dom.explicit_role_nodes(d).unwrap(), vec![tbl]);

    // Explicit `role="button"` on `box_el` (multi-token fallback `bogus button`)
    dom.set_attribute(box_el, "role", "bogus button").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn, box_el]);

    // Remove explicit `role` -> reverts to no role
    dom.remove_attribute(box_el, "role").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn]);

    // `role="presentation"` on `<button>` keeps Button as candidate for conflict resolution
    dom.set_attribute(btn, "role", "presentation").unwrap();
    assert_eq!(dom.nodes_with_role(d, RoleId::Presentation).unwrap(), vec![btn]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn]);

    // Change & remove `data-testid`
    dom.set_attribute(box_el, "data-testid", "box-2").unwrap();
    assert_eq!(dom.nodes_with_testid(d, "box-1").unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_testid(d, "box-2").unwrap(), vec![box_el]);
    dom.remove_attribute(box_el, "data-testid").unwrap();
    assert_eq!(dom.nodes_with_testid(d, "box-2").unwrap(), Vec::<NodeId>::new());

    // Remove and re-insert a subtree with button + testid
    let body = dom.body(d).unwrap().unwrap();
    let wrap = dom.create_element(d, "div").unwrap();
    let b2 = dom.create_element(d, "button").unwrap();
    dom.set_attribute(b2, "data-testid", "dyn-btn").unwrap();
    dom.append_child(wrap, b2).unwrap();
    // Still detached: not in doc's index
    assert_eq!(dom.nodes_with_testid(d, "dyn-btn").unwrap(), Vec::<NodeId>::new());
    dom.append_child(body, wrap).unwrap();
    assert_eq!(dom.nodes_with_testid(d, "dyn-btn").unwrap(), vec![b2]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn, b2]);

    // Remove `wrap` -> `b2` leaves index
    dom.remove_child(body, wrap).unwrap();
    assert_eq!(dom.nodes_with_testid(d, "dyn-btn").unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn]);
    // Re-insert `wrap` -> `b2` re-enters index
    dom.append_child(body, wrap).unwrap();
    assert_eq!(dom.nodes_with_testid(d, "dyn-btn").unwrap(), vec![b2]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![btn, b2]);
}

#[test]
fn semantic_index_shadow_roots_custom_testid_and_scoped_queries() {
    let (dom_ref, d) = doc(
        "<body>
            <div id=panel1><button id=b1 data-cy='one'>1</button></div>
            <div id=panel2><button id=b2 data-cy='two'>2</button></div>
            <div id=host></div>
        </body>",
    );
    let mut dom = dom_ref.borrow_mut();
    let panel1 = q(&dom, d, "#panel1");
    let b1 = q(&dom, d, "#b1");
    let b2 = q(&dom, d, "#b2");
    let host = q(&dom, d, "#host");

    // Scoped query under `panel1` returns only `b1`, not `b2`.
    assert_eq!(dom.nodes_with_role(panel1, RoleId::Button).unwrap(), vec![b1]);
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![b1, b2]);

    // Custom test-id attribute `data-cy`
    assert_eq!(dom.nodes_with_testid_attr(d, "data-cy", "one").unwrap(), vec![b1]);
    assert_eq!(dom.all_testid_nodes(d, "data-cy").unwrap(), vec![b1, b2]);

    // Shadow root has its own isolated SemanticIndex
    let sr = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let sb = dom.create_element(d, "button").unwrap();
    dom.set_attribute(sb, "data-testid", "shadow-btn").unwrap();
    dom.append_child(sr, sb).unwrap();

    // Document index does NOT include shadow-tree elements; shadow root index DOES.
    assert_eq!(dom.nodes_with_role(d, RoleId::Button).unwrap(), vec![b1, b2]);
    assert_eq!(dom.nodes_with_role(sr, RoleId::Button).unwrap(), vec![sb]);
    assert_eq!(dom.nodes_with_testid(sr, "shadow-btn").unwrap(), vec![sb]);

    // Dynamic mutation inside shadow root updates shadow root's index
    dom.remove_child(sr, sb).unwrap();
    assert_eq!(dom.nodes_with_role(sr, RoleId::Button).unwrap(), Vec::<NodeId>::new());
    assert_eq!(dom.nodes_with_testid(sr, "shadow-btn").unwrap(), Vec::<NodeId>::new());
}

// ============================================================================
// 3. Lazy change / render journal
// ============================================================================

#[test]
fn lazy_journal_skips_parsing_and_activates_on_version_or_toggle() {
    let mut html = String::from("<body>");
    for i in 0..200 {
        html.push_str(&format!("<div class='r'>item {i}</div>"));
    }
    html.push_str("</body>");

    let (dom_ref, d) = doc(&html);
    {
        let dom = dom_ref.borrow();
        // Before any `version()` call, journal is lazy and has buffered ZERO entries!
        assert!(!dom.journal_enabled(), "journal should start lazy during parse");
        assert_eq!(dom.journal_len(), 0, "parse_document must not push journal entries");
    }

    // Calling `version()` transitions Lazy -> Active.
    let since = dom_ref.borrow().version();
    assert!(dom_ref.borrow().journal_enabled());
    let first = q(&dom_ref.borrow(), d, ".r");
    dom_ref.borrow_mut().set_attribute(first, "class", "r active").unwrap();
    assert!(dom_ref.borrow().journal_len() > 0);
    let opts = RenderHtml { style_text: &|_| None, stylesheet_href: &|_| None, mark: None, adopted: None };
    let delta = dom_ref.borrow().render_delta(d, since, &opts);
    assert!(delta.is_some(), "render_delta must succeed after version() activated journal");

    // Explicitly disabling the journal stops all recording and clears buffer.
    dom_ref.borrow_mut().set_journal_enabled(false);
    assert!(!dom_ref.borrow().journal_enabled());
    assert_eq!(dom_ref.borrow().journal_len(), 0);
    let v_disabled = dom_ref.borrow().version();
    assert!(!dom_ref.borrow().journal_enabled(), "Disabled stays disabled across version()");
    dom_ref.borrow_mut().set_attribute(first, "data-x", "1").unwrap();
    assert_eq!(dom_ref.borrow().journal_len(), 0);
    assert!(dom_ref.borrow().changes_since(v_disabled).is_none());

    // Re-enabling resumes recording cleanly from current version.
    dom_ref.borrow_mut().set_journal_enabled(true);
    let v_resumed = dom_ref.borrow().version();
    dom_ref.borrow_mut().set_attribute(first, "data-x", "2").unwrap();
    assert!(dom_ref.borrow().changes_since(v_resumed).is_some());
}
