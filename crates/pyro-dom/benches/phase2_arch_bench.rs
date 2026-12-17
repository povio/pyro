//! Phase 2 architectural benchmarks for crates/pyro-dom (#2-#7).
//! Run with: `CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo bench -p pyro-dom --bench phase2_arch_bench`

use std::cell::RefCell;
use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::events::{AddOptions, ListenerHandle, TargetKey};
use pyro_dom::geometry::{ExternalBox, ExternalGeometry, GeometrySource};
use pyro_dom::layout::Layout;
use pyro_dom::parse::{parse_document, set_inner_html, DomRef};
use pyro_dom::select::parse_query;
use pyro_dom::snapshot::{render_key, RenderHtml};
use pyro_dom::style::{SheetSource, StyleEngine};
use pyro_dom::timing::TimingRules;
use pyro_dom::xpath::{XPathExpression, XPathNode};
use pyro_dom::*;
use rustc_hash::FxHashMap;
use ::style::properties::style_structs::Font as StyloFont;
use ::style::properties::ComputedValues as StyloComputedValues;
use ::style::servo_arc::Arc as StyloArc;

fn bench(name: &str, iters: u32, mut f: impl FnMut()) {
    for _ in 0..3 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let total = start.elapsed();
    let per_iter_us = total.as_secs_f64() * 1_000_000.0 / (iters as f64);
    println!("{name:<62} {per_iter_us:>10.2} us/iter  ({iters} iters)");
}

struct MockGeometry {
    boxes: FxHashMap<u64, ExternalBox>,
    order: Vec<(u64, ExternalBox)>,
    style: StyloArc<StyloComputedValues>,
}

impl GeometrySource for MockGeometry {
    fn sync(&self, _dom: &Dom, _layout: &Layout) {}
    fn element_box(&self, key: u64) -> Option<ExternalBox> {
        self.boxes.get(&key).copied()
    }
    fn geometry(&self) -> Option<ExternalGeometry> {
        Some(ExternalGeometry {
            boxes: self.order.clone(),
            document_width: 1000.0,
            document_height: 4000.0,
            ..Default::default()
        })
    }
    fn document_size(&self) -> Option<(f64, f64)> {
        Some((1000.0, 4000.0))
    }
    fn has_sticky(&self) -> bool {
        false
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn element_style(&self, _key: u64) -> Option<StyloArc<StyloComputedValues>> {
        Some(self.style.clone())
    }
}

fn build_2k_table_doc() -> (DomRef, NodeId) {
    let mut html = String::from("<!doctype html><html><body><div id='app'><table><tbody>");
    for i in 0..400 {
        let extra = if i % 80 == 0 {
            format!("<button class='rare' data-testid='pay-{i}'>Pay</button>")
        } else {
            String::new()
        };
        html.push_str(&format!(
            "<tr class='row'><td class='cell item' data-k='{}'>R{i}</td><td class='cell'><span>Val {i}</span><a href='#r{i}'>Link</a></td><td class='cell'>{extra}</td></tr>",
            i % 7
        ));
    }
    html.push_str("</tbody></table></div></body></html>");
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let d = parse_document(&dom, "http://bench/", &html);
    (dom, d)
}

fn main() {
    println!("=== Pyro-DOM Phase 2 Architectural Benchmarks ===\n");

    // ------------------------------------------------------------------
    // #2. TimingRules: lists, animation_candidates, incremental sheet merge
    // ------------------------------------------------------------------
    {
        let mut html = String::from("<!doctype html><html><head></head><body><div id='wrap'>");
        for i in 0..1000 {
            html.push_str(&format!(
                "<div class='item c{}_{}' data-idx='{}'><span>x</span></div>",
                i % 5,
                i % 100,
                i
            ));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let mut dom = dom_ref.borrow_mut();
        let head = dom.query_first(doc, &parse_query("head").unwrap()).unwrap().unwrap();
        let mut style = StyleEngine::new(doc);
        for s in 0..5 {
            let el = dom.create_element(doc, "style").unwrap();
            let mut css = String::new();
            for r in 0..100 {
                css.push_str(&format!(
                    ".c{s}_{r} {{ transition: opacity 0.2s ease; animation: fade{r} 1s linear; }}\n@keyframes fade{r} {{ from {{ opacity: 0; }} to {{ opacity: 1; }} }}\n"
                ));
            }
            let txt = dom.create_text(doc, &css).unwrap();
            dom.append_child(el, txt).unwrap();
            dom.append_child(head, el).unwrap();
            style.add_sheet(el, SheetSource::StyleElement);
        }
        let extra = dom.create_element(doc, "style").unwrap();
        let extra_txt = dom.create_text(doc, ".dyn { transition: transform 0.3s; }").unwrap();
        dom.append_child(extra, extra_txt).unwrap();
        dom.append_child(head, extra).unwrap();
        style.add_sheet(extra, SheetSource::StyleElement);

        let items = dom.query_all(doc, &parse_query(".item").unwrap()).unwrap();
        let sample_200 = &items[..200];
        let rules = style.timing_rules(&dom);

        bench("2a. TimingRules::element (200 els x 500 rules)", 20, || {
            let mut count = 0usize;
            for &el in sample_200 {
                let timing = rules.element(&dom, el, &|_| None);
                count += timing.animations.len();
            }
            black_box(count);
        });

        let probe = items[0];
        let mut toggle = false;
        bench("2b. TimingRules::animation_candidates (2k DOM x 500 rules)", 10, || {
            toggle = !toggle;
            // Bump DOM version with a class change so candidate cache misses
            dom.set_attribute(probe, "data-bump", if toggle { "1" } else { "0" }).unwrap();
            let cands = rules.animation_candidates(&dom, doc);
            black_box(cands.len());
        });

        bench("2c. StyleEngine::timing_rules (5x100 + 1 mutated sheet)", 50, || {
            toggle = !toggle;
            dom.set_text_content(
                extra,
                if toggle {
                    ".dyn { transition: transform 0.3s; }"
                } else {
                    ".dyn { transition: transform 0.4s; }"
                },
            )
            .unwrap();
            black_box(style.timing_rules(&dom));
        });
    }

    // ------------------------------------------------------------------
    // #3. Shadow DOM Slot Assignment Index
    // ------------------------------------------------------------------
    {
        bench("3a. shadow host build (50 slots x 200 append_child)", 10, || {
            let mut dom = Dom::new();
            let doc = dom.create_document(DocumentKind::Html, "http://bench/");
            let host = dom.create_element(doc, "div").unwrap();
            dom.append_child(doc, host).unwrap();
            let sr = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
            for i in 0..50 {
                let slot = dom.create_element(doc, "slot").unwrap();
                dom.set_attribute(slot, "name", &format!("s{i}")).unwrap();
                dom.append_child(sr, slot).unwrap();
            }
            for i in 0..200 {
                let child = dom.create_element(doc, "span").unwrap();
                dom.set_attribute(child, "slot", &format!("s{}", i % 50)).unwrap();
                dom.append_child(host, child).unwrap();
            }
            black_box(dom.live_nodes());
        });

        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let host = dom.create_element(doc, "div").unwrap();
        dom.append_child(doc, host).unwrap();
        let sr = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
        for i in 0..50 {
            let slot = dom.create_element(doc, "slot").unwrap();
            dom.set_attribute(slot, "name", &format!("s{i}")).unwrap();
            dom.append_child(sr, slot).unwrap();
        }
        let mut slotted_els = Vec::new();
        for i in 0..200 {
            let child = dom.create_element(doc, "span").unwrap();
            dom.set_attribute(child, "slot", &format!("s{}", i % 50)).unwrap();
            dom.append_child(host, child).unwrap();
            slotted_els.push(child);
        }
        let opts = RenderHtml {
            style_text: &|_| None,
            stylesheet_href: &|_| None,
            mark: None,
            adopted: None,
        };
        bench("3b. in_flat_tree (200 slotted children, 50 slots)", 200, || {
            for &el in &slotted_els {
                black_box(dom.in_flat_tree(el));
            }
        });
        bench("3c. render_tree (50 slots x 200 light children)", 200, || {
            black_box(dom.render_tree(doc, &opts).unwrap());
        });
    }

    // ------------------------------------------------------------------
    // #4. Snapshot visit_render_tree & render_delta
    // ------------------------------------------------------------------
    {
        let (dom_ref, doc) = build_2k_table_doc();
        let mut dom = dom_ref.borrow_mut();
        dom.set_journal_enabled(true);
        let opts = RenderHtml {
            style_text: &|_| None,
            stylesheet_href: &|_| None,
            mark: None,
            adopted: None,
        };
        bench("4a. visit_render_tree (2k DOM)", 200, || {
            let mut count = 0usize;
            dom.visit_render_tree(doc, &opts, &mut |_| {
                count += 1;
            })
            .unwrap();
            black_box(count);
        });

        let tds = dom.query_all(doc, &parse_query("td.item").unwrap()).unwrap();
        let sample_100 = &tds[..100];
        let mut tick = 0u32;
        bench("4b. render_delta (100 attr mutations on 2k DOM)", 200, || {
            let since = dom.version();
            tick = tick.wrapping_add(1);
            let val = if tick & 1 == 0 { "a" } else { "b" };
            for &td in sample_100 {
                dom.set_attribute(td, "data-tick", val).unwrap();
            }
            let delta = dom.render_delta(doc, since, &opts).unwrap();
            black_box(delta.ops.len());
        });

        let tbody = dom.query_first(doc, &parse_query("tbody").unwrap()).unwrap().unwrap();
        bench("4c. render_delta (50 plain element inserts+removes)", 100, || {
            let since = dom.version();
            let mut added = Vec::with_capacity(50);
            for _ in 0..50 {
                let tr = dom.create_element(doc, "tr").unwrap();
                dom.set_attribute(tr, "class", "row").unwrap();
                dom.append_child(tbody, tr).unwrap();
                added.push(tr);
            }
            let delta = dom.render_delta(doc, since, &opts).unwrap();
            black_box(delta.ops.len());
            for tr in added {
                dom.remove_child(tbody, tr).unwrap();
            }
        });
    }

    // ------------------------------------------------------------------
    // #5. Selectors (ScopeIndex class/tag, :nth-* cursors, XPath)
    // ------------------------------------------------------------------
    {
        let (dom_ref, doc) = build_2k_table_doc();
        let dom = dom_ref.borrow();
        let q_rare = parse_query(".rare").unwrap();
        let q_btn = parse_query("button").unwrap();
        let q_nth_last = parse_query("tr:nth-last-child(2n)").unwrap();
        let q_nth_type = parse_query("tr:nth-of-type(2n)").unwrap();
        let q_nth_last_type = parse_query("tr:nth-last-of-type(2n)").unwrap();
        let xp_btn = XPathExpression::parse("//button").unwrap();

        bench("5a. query_all selective class (.rare, 5 hits / 2k DOM)", 500, || {
            black_box(dom.query_all(doc, &q_rare).unwrap().len());
        });
        bench("5b. query_all selective tag (button, 5 hits / 2k DOM)", 500, || {
            black_box(dom.query_all(doc, &q_btn).unwrap().len());
        });
        bench("5c. query_all tr:nth-last-child(2n) (400 rows)", 100, || {
            black_box(dom.query_all(doc, &q_nth_last).unwrap().len());
        });
        bench("5d. query_all tr:nth-of-type(2n) (400 rows)", 100, || {
            black_box(dom.query_all(doc, &q_nth_type).unwrap().len());
        });
        bench("5e. query_all tr:nth-last-of-type(2n) (400 rows)", 100, || {
            black_box(dom.query_all(doc, &q_nth_last_type).unwrap().len());
        });
        bench("5f. xpath pre-parsed (//button on 2k DOM)", 200, || {
            black_box(xp_btn.evaluate(&dom, XPathNode::Node(doc)).unwrap());
        });
    }

    // ------------------------------------------------------------------
    // #6. LayoutResult + Document-Space HitIndex
    // ------------------------------------------------------------------
    {
        let mut html = String::from("<!doctype html><html><body><div id='root'>");
        for i in 0..1000 {
            html.push_str(&format!("<div class='box' id='b{i}'>B{i}</div>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let html_el = dom.query_first(doc, &parse_query("html").unwrap()).unwrap().unwrap();
        let body_el = dom.query_first(doc, &parse_query("body").unwrap()).unwrap().unwrap();
        let divs = dom.query_all(doc, &parse_query("div").unwrap()).unwrap();
        let mut boxes = FxHashMap::default();
        let mut order = Vec::with_capacity(divs.len() + 2);
        // Include viewport-spanning html/body boxes (realistic layout)
        for &root_el in &[html_el, body_el] {
            let b = ExternalBox {
                x: 0.0,
                y: 0.0,
                width: 1000.0,
                height: 4000.0,
                ..Default::default()
            };
            let k = render_key(root_el);
            boxes.insert(k, b);
            order.push((k, b));
        }
        for (i, &el) in divs.iter().enumerate() {
            let b = ExternalBox {
                x: (i % 20) as f64 * 40.0,
                y: (i / 20) as f64 * 20.0,
                width: 38.0,
                height: 18.0,
                ..Default::default()
            };
            let k = render_key(el);
            boxes.insert(k, b);
            order.push((k, b));
        }
        let cv = StyloComputedValues::initial_values_with_font_override(StyloFont::initial_values());
        let mock: Rc<dyn GeometrySource> = Rc::new(MockGeometry { boxes, order, style: cv });
        let mut layout = Layout::new(doc);
        layout.set_geometry_source(Some(mock));

        bench("6a. element_from_point_indexed (1k boxes + html/body, cold)", 50, || {
            layout.invalidate_external_sync();
            black_box(layout.element_from_point_indexed(&dom, 205.0, 205.0));
        });

        // Warm once, then scroll + hit-test 100 frames
        let _ = layout.element_from_point_indexed(&dom, 205.0, 205.0);
        bench("6b. scroll + element_from_point_indexed (100 frames)", 20, || {
            for f in 0..100i32 {
                layout.set_scroll_position(&dom, None, (0, f * 10));
                black_box(layout.element_from_point_indexed(&dom, 205.0, 205.0));
            }
        });
    }

    // ------------------------------------------------------------------
    // #7. DOM Attribute & Append Mutation Fast Paths
    // ------------------------------------------------------------------
    {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let root = dom.create_element(doc, "div").unwrap();
        dom.append_child(doc, root).unwrap();
        let mut els = Vec::with_capacity(1000);
        for _ in 0..1000 {
            let el = dom.create_element(doc, "div").unwrap();
            dom.set_attribute(el, "data-v", "0").unwrap();
            dom.append_child(root, el).unwrap();
            els.push(el);
        }
        let mut tick = 0u32;
        bench("7a. set_attribute value update (1k non-class updates)", 200, || {
            tick = tick.wrapping_add(1);
            let v = if tick & 1 == 0 { "1" } else { "2" };
            for &el in &els {
                dom.set_attribute(el, "data-v", v).unwrap();
            }
            black_box(dom.version());
        });

        bench("7b. dom.mutate.1k with document click listener attached", 100, || {
            let mut dom = Dom::new();
            let d = dom.create_document(DocumentKind::Html, "http://bench/");
            dom.add_listener(
                TargetKey::Node(d.index()),
                "click",
                ListenerHandle(1),
                AddOptions { capture: false, once: false, passive: None },
            );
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
    }

    // ------------------------------------------------------------------
    // #8. Parse (Document / Fragment) & TimingRules Multi-Property Queries
    // ------------------------------------------------------------------
    {
        let mut html_2k = String::from("<!doctype html><html><body><div id='app'><table><tbody>");
        for i in 0..400 {
            html_2k.push_str(&format!(
                "<tr class='row'><td class='cell item' data-k='{}'>R{i}</td><td class='cell'><span>Val {i}</span><a href='#r{i}'>Link</a></td><td class='cell'></td></tr>",
                i % 7
            ));
        }
        html_2k.push_str("</tbody></table></div></body></html>");

        bench("8a. parse_document (2k-node table HTML)", 50, || {
            let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
            let d = parse_document(&dom_ref, "http://bench/", &html_2k);
            black_box(d);
        });

        let mut frag_html = String::from("<ul>");
        for i in 0..250 {
            frag_html.push_str(&format!("<li class='i{}' data-x='{i}'><span>item {i}</span></li>", i % 5));
        }
        frag_html.push_str("</ul>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", "<!doctype html><html><body><div id='host'></div></body></html>");
        let mut dom = dom_ref.borrow_mut();
        let host = dom.query_first(doc, &parse_query("#host").unwrap()).unwrap().unwrap();
        bench("8b. set_inner_html (1k-node fragment)", 50, || {
            set_inner_html(&mut dom, host, &frag_html).unwrap();
            black_box(dom.version());
        });
    }

    {
        let mut sheets = Vec::with_capacity(5);
        for s in 0..5 {
            let mut css = String::new();
            for r in 0..100 {
                css.push_str(&format!(
                    ".c{s}_{r} {{ transition: opacity 0.2s ease, transform 0.3s linear; animation: fade{r} 1s ease-in; }}\n"
                ));
            }
            sheets.push(css);
        }
        let vp = pyro_dom::media::Viewport::new(1280, 720);
        bench("8c. TimingRules::parse (5x100 rules)", 20, || {
            let rules = TimingRules::parse(sheets.iter().map(String::as_str), &vp);
            black_box(rules.animates());
        });

        let mut html = String::from("<!doctype html><html><head></head><body><div id='wrap'>");
        for i in 0..200 {
            html.push_str(&format!("<div class='item c{}_{}'>x</div>", i % 5, i % 100));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let items = dom.query_all(doc, &parse_query(".item").unwrap()).unwrap();
        let rules = TimingRules::parse(sheets.iter().map(String::as_str), &vp);
        let props = [
            "transition-property",
            "transition-duration",
            "transition-timing-function",
            "transition-delay",
            "animation-name",
            "animation-duration",
            "animation-timing-function",
            "animation-delay",
        ];
        bench("8d. TimingRules::computed_value (200 els x 8 props)", 20, || {
            let mut hits = 0usize;
            for &el in &items {
                for prop in props {
                    if rules.computed_value(&dom, el, prop, &|_| None).is_some() {
                        hits += 1;
                    }
                }
            }
            black_box(hits);
        });
    }
}
