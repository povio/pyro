//! Micro-benchmarks for Wave 1 DOM indexing & Lightpanda-parity hot paths.
//! Run with: `cargo bench -p pyro-dom --bench dom_index_bench`

use std::cell::RefCell;
use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::select::parse_selectors;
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
        } else {
            String::new()
        };
        html.push_str(&format!(
            "<tr class='row'><td class='cell item'>R{i}</td><td class='cell'><span>Val {i}</span></td><td class='cell'>{extra}</td></tr>"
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

    // 2. dom.querySelectorAll.2k (FastList specialized paths)
    let (dom_ref, d) = build_2k_doc();
    let sel_class = parse_selectors(".item").unwrap();
    let sel_tag_class = parse_selectors("td.item").unwrap();
    let sel_tag = parse_selectors("tr").unwrap();
    let sel_testid = parse_selectors("[data-testid]").unwrap();
    {
        let dom = dom_ref.borrow();
        bench("dom.qsa.2k (`.item` ClassOnly)", 500, || {
            let res = dom.query_selector_all(d, &sel_class).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`td.item` TagAndClass)", 500, || {
            let res = dom.query_selector_all(d, &sel_tag_class).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`tr` TagOnly)", 500, || {
            let res = dom.query_selector_all(d, &sel_tag).unwrap();
            black_box(res.len());
        });
        bench("dom.qsa.2k (`[data-testid]` cold Walk)", 500, || {
            let res = dom.query_selector_all(d, &sel_testid).unwrap();
            black_box(res.len());
        });
        // Warm EulerWalk once, then re-run `[data-testid]` with O(1) subtree skipping!
        let _ = dom.euler_walk(d).unwrap();
        bench("dom.qsa.2k (`[data-testid]` warm EulerWalk)", 500, || {
            let res = dom.query_selector_all(d, &sel_testid).unwrap();
            black_box(res.len());
        });
    }

    // 3. SemanticIndex O(1) vs full-DOM walk on 2k-node table
    {
        let dom = dom_ref.borrow();
        let sel_btn = parse_selectors("button").unwrap();
        bench("full-walk `querySelectorAll(button)` (2k DOM)", 500, || {
            let res = dom.query_selector_all(d, &sel_btn).unwrap();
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
