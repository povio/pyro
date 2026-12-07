//! Micro-benchmarks for Wave 1 DOM indexing & Lightpanda-parity hot paths.
//! Run with: `cargo bench -p pyro-dom --bench dom_index_bench`

use std::cell::RefCell;
use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::select::{parse_query, SelectorCache};
use pyro_dom::xpath::{evaluate as xpath_evaluate, XPathExpression, XPathNode};
use pyro_dom::*;

fn bench(name: &str, iters: u32, mut f: impl FnMut()) {
    // Warmup
    for _ in 0..3 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let total = start.elapsed();
    let per_iter_us = total.as_secs_f64() * 1_000_000.0 / (iters as f64);
    println!("{name:<48} {per_iter_us:>9.2} us/iter  ({iters} iters)");
}

fn build_2k_doc() -> (DomRef, NodeId) {
    let mut html = String::from("<!doctype html><html><body><div id='app'><table><tbody>");
    for i in 0..400 {
        let extra = if i % 80 == 0 {
            format!("<button data-testid='pay-{i}'>Pay</button>")
        } else if i % 50 == 0 {
            format!("<button disabled>Disabled {i}</button>")
        } else {
            String::new()
        };
        let input = if i % 20 == 0 {
            format!(
                "<input type='checkbox' {}><input type='text' placeholder='Search {i}' {}>",
                if i % 40 == 0 { "checked" } else { "" },
                if i % 60 == 0 { "disabled" } else { "" }
            )
        } else {
            String::new()
        };
        html.push_str(&format!(
            "<tr class='row'><td class='cell item' data-k='{}'>R{i}</td><td class='cell'><span>Val {i}</span><a href='#r{i}'>Link</a></td><td class='cell empty-cell'></td><td class='cell'>{extra}{input}</td></tr>",
            i % 7
        ));
    }
    html.push_str("</tbody></table></div></body></html>");
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let d = parse_document(&dom, "http://bench/", &html);
    (dom, d)
}

fn main() {
    println!("=== Pyro Wave 1 DOM Indexing & Mutation Micro-Benchmarks ===\n");

    // 1. dom.mutate.1k (lazy/disabled journal vs active journal)
    bench("dom.mutate.1k (lazy journal, no observer)", 100, || {
        let mut dom = Dom::new();
        let d = dom.create_document(DocumentKind::Html, "http://bench/");
        let root = dom.create_element(d, "div").unwrap();
        dom.append_child(d, root).unwrap();
        for i in 0..1000u32 {
            let el = dom.create_element(d, "div").unwrap();
            dom.set_attribute(el, "class", "item").unwrap();
            dom.set_attribute(el, "data-i", if i & 1 == 0 { "even" } else { "odd" }).unwrap();
            dom.append_child(root, el).unwrap();
        }
        black_box(dom.live_nodes());
    });

    bench("dom.mutate.1k (active journal)", 100, || {
        let mut dom = Dom::new();
        dom.set_journal_enabled(true);
        let d = dom.create_document(DocumentKind::Html, "http://bench/");
        let root = dom.create_element(d, "div").unwrap();
        dom.append_child(d, root).unwrap();
        for i in 0..1000u32 {
            let el = dom.create_element(d, "div").unwrap();
            dom.set_attribute(el, "class", "item").unwrap();
            dom.set_attribute(el, "data-i", if i & 1 == 0 { "even" } else { "odd" }).unwrap();
            dom.append_child(root, el).unwrap();
        }
        black_box(dom.live_nodes());
    });

    // 2. dom.query_all / query_first (FastList specialized paths)
    let (dom_ref, d) = build_2k_doc();
    let q_class = parse_query(".item").unwrap();
    let q_tag_class = parse_query("td.item").unwrap();
    let q_tag = parse_query("tr").unwrap();
    let q_child = parse_query("tr > td").unwrap();
    let q_testid = parse_query("[data-testid]").unwrap();
    let q_attr_eq = parse_query("td[data-k=\"3\"]").unwrap();
    let q_attr_prefix = parse_query("[data-testid^=\"pay-\"]").unwrap();
    let q_list = parse_query("button, a[href], [role=\"button\"]").unwrap();

    // Stylo-fallback CSS selectors
    let q_nth = parse_query("tr:nth-child(2n) td").unwrap();
    let q_first_child = parse_query("tr:first-child").unwrap();
    let q_last_child = parse_query("tr:last-child").unwrap();
    let q_empty = parse_query("td:empty").unwrap();
    let q_not_disabled = parse_query("input:not([disabled])").unwrap();
    let q_checked = parse_query("input:checked").unwrap();
    let q_disabled = parse_query("button:disabled").unwrap();
    let q_is = parse_query(":is(button, a)").unwrap();
    let q_adj = parse_query("tr + tr").unwrap();
    let q_sib = parse_query("tr ~ tr").unwrap();
    let q_has = parse_query("tr:has(button)").unwrap();
    let q_closest = parse_query("table").unwrap();
    let q_matches = parse_query("tr.row > td.cell").unwrap();

    {
        let dom = dom_ref.borrow();
        bench("dom.qsa.2k (`.item` FastList ClassOnly)", 500, || {
            let res = dom.query_all(d, &q_class).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`td.item` FastList TagAndClass)", 500, || {
            let res = dom.query_all(d, &q_tag_class).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`tr` FastList TagOnly)", 500, || {
            let res = dom.query_all(d, &q_tag).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`tr > td` FastList Child)", 500, || {
            let res = dom.query_all(d, &q_child).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`td[data-k=\"3\"]` FastList)", 500, || {
            let res = dom.query_all(d, &q_attr_eq).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`[data-testid^=\"pay-\"]` FastList)", 500, || {
            let res = dom.query_all(d, &q_attr_prefix).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`button, a[href], [role=...]` List)", 500, || {
            let res = dom.query_all(d, &q_list).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`[data-testid]` cold Walk)", 500, || {
            let res = dom.query_all(d, &q_testid).unwrap();
            black_box(res.len());
        });

        bench("dom.query_first.2k (`.item`)", 2000, || {
            let res = dom.query_first(d, &q_class).unwrap();
            black_box(res);
        });
        bench("dom.query_first.2k (`tr > td`)", 2000, || {
            let res = dom.query_first(d, &q_child).unwrap();
            black_box(res);
        });

        let deep_span = dom.query_first(d, &parse_query("tr.row > td.cell > span").unwrap()).unwrap().unwrap();
        let td_cell = dom.query_first(d, &parse_query("tr.row > td.cell").unwrap()).unwrap().unwrap();
        bench("dom.element_matches (`tr.row > td.cell`)", 5000, || {
            black_box(dom.element_matches(td_cell, &q_matches).unwrap());
        });
        bench("dom.element_closest (`table` from span)", 5000, || {
            black_box(dom.element_closest(deep_span, &q_closest).unwrap());
        });

        // Warm EulerWalk once, then re-run `[data-testid]` with O(1) subtree skipping!
        let _ = dom.euler_walk(d).unwrap();
        bench("dom.qsa.2k (`[data-testid]` warm EulerWalk)", 500, || {
            let res = dom.query_all(d, &q_testid).unwrap();
            black_box(res.len());
        });

        // Stylo-fallback CSS selectors
        bench("css.fallback (`tr:nth-child(2n) td`)", 200, || {
            let res = dom.query_all(d, &q_nth).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`tr:first-child`)", 200, || {
            let res = dom.query_all(d, &q_first_child).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`tr:last-child`)", 200, || {
            let res = dom.query_all(d, &q_last_child).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`td:empty`)", 200, || {
            let res = dom.query_all(d, &q_empty).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`input:not([disabled])`)", 200, || {
            let res = dom.query_all(d, &q_not_disabled).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`input:checked`)", 200, || {
            let res = dom.query_all(d, &q_checked).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`button:disabled`)", 200, || {
            let res = dom.query_all(d, &q_disabled).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`:is(button, a)`)", 200, || {
            let res = dom.query_all(d, &q_is).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`tr + tr`)", 200, || {
            let res = dom.query_all(d, &q_adj).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`tr ~ tr`)", 200, || {
            let res = dom.query_all(d, &q_sib).unwrap();
            black_box(res.len());
        });
        bench("css.fallback (`tr:has(button)`)", 200, || {
            let res = dom.query_all(d, &q_has).unwrap();
            black_box(res.len());
        });
    }

    // SelectorCache hit vs >512 eviction churn
    {
        let mut cache = SelectorCache::default();
        let _ = cache.get("tr.row > td.cell").unwrap();
        bench("SelectorCache hit (`tr.row > td.cell`)", 5000, || {
            let q = cache.get("tr.row > td.cell").unwrap();
            black_box(q.is_compiled());
        });

        let keys: Vec<String> = (0..520).map(|i| format!(".c{i}")).collect();
        bench("SelectorCache churn (520 distinct selectors)", 20, || {
            for k in &keys {
                let q = cache.get(k).unwrap();
                black_box(q.is_compiled());
            }
        });
    }

    // XPath uncached vs pre-parsed
    {
        let dom = dom_ref.borrow();
        let xp_btn = XPathExpression::parse("//button").unwrap();
        let xp_tid = XPathExpression::parse("//*[@data-testid='pay-160']").unwrap();
        let xp_pred = XPathExpression::parse("//tr[td='R200']").unwrap();

        bench("xpath uncached (`//button`)", 200, || {
            let res = xpath_evaluate(&dom, "//button", XPathNode::Node(d)).unwrap();
            black_box(res);
        });
        bench("xpath pre-parsed (`//button`)", 200, || {
            let res = xp_btn.evaluate(&dom, XPathNode::Node(d)).unwrap();
            black_box(res);
        });
        bench("xpath uncached (`//*[@data-testid='pay-160']`)", 200, || {
            let res = xpath_evaluate(&dom, "//*[@data-testid='pay-160']", XPathNode::Node(d)).unwrap();
            black_box(res);
        });
        bench("xpath pre-parsed (`//*[@data-testid='pay-160']`)", 200, || {
            let res = xp_tid.evaluate(&dom, XPathNode::Node(d)).unwrap();
            black_box(res);
        });
        bench("xpath pre-parsed (`//tr[td='R200']`)", 200, || {
            let res = xp_pred.evaluate(&dom, XPathNode::Node(d)).unwrap();
            black_box(res);
        });
    }

    // 3. SemanticIndex O(1) vs full-DOM walk on 2k-node table
    {
        let dom = dom_ref.borrow();
        let q_btn = parse_query("button").unwrap();
        bench("full-walk `query_all(button)` (2k DOM)", 500, || {
            let res = dom.query_all(d, &q_btn).unwrap();
            black_box(res.len());
        });
        // Warm SemanticIndex
        let _ = dom.nodes_with_role(d, RoleId::Button).unwrap();
        bench("SemanticIndex `nodes_with_role(Button)` (O(1))", 5000, || {
            let res = dom.nodes_with_role(d, RoleId::Button).unwrap();
            black_box(res.len());
        });
        bench("SemanticIndex `nodes_with_testid` (O(1))", 5000, || {
            let res = dom.nodes_with_testid(d, "pay-160").unwrap();
            black_box(res.len());
        });

        // 4. Euler-tour O(1) ancestry & walk_order
        let app = dom.get_element_by_id(d, "app").unwrap().unwrap();
        let target = dom.nodes_with_testid(d, "pay-320").unwrap()[0];
        let walk = dom.euler_walk(d).unwrap();
        bench("EulerWalk `is_ancestor` (O(1))", 50000, || {
            black_box(walk.is_ancestor(app, target));
        });
    }
}
