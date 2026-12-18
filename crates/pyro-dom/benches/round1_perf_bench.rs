//! Comprehensive Round 1 micro-benchmarks for pyro-dom hot paths.
//! Run with: `PYRO_JSC=system cargo bench -p pyro-dom --bench round1_perf_bench`

use std::cell::RefCell;
use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::events::{dispatch, AddOptions, EventState, ListenerHandle, ListenerInvoker, TargetKey};
use pyro_dom::geometry::{ExternalBox, ExternalGeometry, GeometrySource};
use pyro_dom::layout::Layout;
use pyro_dom::mutation::ObserveInit;
use pyro_dom::parse::{parse_document, parse_fragment, DomRef};
use pyro_dom::select::parse_query;
use pyro_dom::snapshot::{render_key, RenderHtml};
use pyro_dom::style::{SheetSource, StyleEngine};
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
    println!("{name:<60} {per_iter_us:>9.2} us/iter  ({iters} iters)");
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
            document_height: 2000.0,
            ..Default::default()
        })
    }
    fn document_size(&self) -> Option<(f64, f64)> {
        Some((1000.0, 2000.0))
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

struct NoopInvoker {
    calls: u32,
}

impl ListenerInvoker for NoopInvoker {
    fn invoke(&mut self, _callback: ListenerHandle, _current_target: TargetKey, _target: TargetKey) {
        self.calls = self.calls.wrapping_add(1);
    }
}

fn main() {
    println!("=== Pyro-DOM Round 1 Benchmarks ===\n");

    // 1. TimingRules: lists_for (200 elements x 500 rules) & incremental sheet update
    {
        let mut html = String::from("<!doctype html><html><head>");
        for s in 0..5 {
            html.push_str("<style>");
            for r in 0..100 {
                html.push_str(&format!(
                    ".c{s}_{r} {{ transition: opacity 0.2s ease; animation: fade{r} 1s linear; }}\n@keyframes fade{r} {{ from {{ opacity: 0; }} to {{ opacity: 1; }} }}\n"
                ));
            }
            html.push_str("</style>");
        }
        html.push_str("</head><body>");
        for i in 0..200 {
            html.push_str(&format!("<div class='item c0_{}'>x</div>", i % 50));
        }
        html.push_str("</body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let mut dom = dom_ref.borrow_mut();
        let mut style = StyleEngine::new(doc);
        let style_els = dom.query_all(doc, &parse_query("style").unwrap()).unwrap();
        for el in style_els {
            style.add_sheet(el, SheetSource::StyleElement);
        }
        let divs = dom.query_all(doc, &parse_query("div.item").unwrap()).unwrap();
        let rules = style.timing_rules(&dom);
        bench("1a. TimingRules::lists_for (200 els x 500 rules)", 20, || {
            for &el in &divs {
                black_box(rules.lists_for(&dom, el, None, &|_| None));
            }
        });
        let head = dom.query_first(doc, &parse_query("head").unwrap()).unwrap().unwrap();
        let extra = dom.create_element(doc, "style").unwrap();
        let extra_txt = dom.create_text(doc, ".dyn { transition: transform 0.3s; }").unwrap();
        dom.append_child(extra, extra_txt).unwrap();
        dom.append_child(head, extra).unwrap();
        style.add_sheet(extra, SheetSource::StyleElement);
        let mut toggle = false;
        bench("1b. TimingRules incremental (5x100 + 1 mutated)", 50, || {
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

    // 2. Shadow DOM slot resolution: in_flat_tree + render_tree
    {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let host = dom.create_element(doc, "div").unwrap();
        dom.append_child(doc, host).unwrap();
        let sr = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
        let mut slots = Vec::new();
        for i in 0..50 {
            let slot = dom.create_element(doc, "slot").unwrap();
            dom.set_attribute(slot, "name", &format!("s{i}")).unwrap();
            dom.append_child(sr, slot).unwrap();
            slots.push(slot);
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
        bench("2a. Shadow in_flat_tree (200 children x 50 slots)", 200, || {
            for &el in &slotted_els {
                black_box(dom.in_flat_tree(el));
            }
        });
        bench("2b. Shadow render_tree (50 slots x 200 children)", 200, || {
            black_box(dom.render_tree(doc, &opts).unwrap());
        });
    }

    // 3. Snapshots & deltas: visit_render_tree (2k DOM), render_html (500-control form), render_delta_light (50 mutated)
    {
        let mut html = String::from("<!doctype html><html><body><div id='root'>");
        for i in 0..2000 {
            html.push_str(&format!("<div class='row r{i}' data-idx='{i}'><span>item {i}</span></div>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let mut dom = dom_ref.borrow_mut();
        let opts = RenderHtml {
            style_text: &|_| None,
            stylesheet_href: &|_| None,
            mark: None,
            adopted: None,
        };
        bench("3a. visit_render_tree (4k elements)", 50, || {
            let mut count = 0usize;
            dom.visit_render_tree(doc, &opts, &mut |_| {
                count += 1;
            })
            .unwrap();
            black_box(count);
        });

        let rows = dom.query_all(doc, &parse_query("div.row").unwrap()).unwrap();
        let sample: Vec<NodeId> = rows.iter().step_by(40).copied().collect();
        let mut toggle = false;
        bench("3b. render_delta_light (50 mutated in 4k DOM)", 50, || {
            let v = dom.version();
            toggle = !toggle;
            let val = if toggle { "a" } else { "b" };
            for &el in &sample {
                dom.set_attribute(el, "data-t", val).unwrap();
            }
            black_box(dom.render_delta_light(doc, v, &opts));
        });

        let mut form_html = String::from("<!doctype html><html><body><form>");
        for i in 0..400 {
            form_html.push_str(&format!("<input name='f{i}' value='v{i}' required>"));
        }
        form_html.push_str("</form></body></html>");
        let fdom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let fdoc = parse_document(&fdom_ref, "http://bench/", &form_html);
        let fdom = fdom_ref.borrow();
        bench("3c. render_html (form with 400 inputs)", 50, || {
            black_box(fdom.render_html(fdoc, &opts).unwrap());
        });

        let mut btn_html = String::from("<!doctype html><html><body><form>");
        for i in 0..200 {
            btn_html.push_str(&format!("<button type='submit' name='b{i}'>Submit {i}</button>"));
        }
        btn_html.push_str("</form></body></html>");
        let bdom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let bdoc = parse_document(&bdom_ref, "http://bench/", &btn_html);
        let bdom = bdom_ref.borrow();
        bench("3d. render_html (form with 200 submit buttons)", 50, || {
            black_box(bdom.render_html(bdoc, &opts).unwrap());
        });
    }

    // 4. Full-DOM scans: has_display_none, page_color_scheme, declares_web_fonts
    {
        let mut html = String::from("<!doctype html><html><body><img src='http://bench/a.png'><div>");
        for i in 0..2000 {
            html.push_str(&format!("<span class='n{i}'>item</span>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let mut dom = dom_ref.borrow_mut();
        dom.set_document_active(doc, true).unwrap();
        let link = dom.create_element(doc, "link").unwrap();
        dom.set_attribute(link, "rel", "stylesheet").unwrap();
        dom.set_attribute(link, "href", "http://bench/a.css").unwrap();
        let body = dom.query_first(doc, &parse_query("body").unwrap()).unwrap().unwrap();
        dom.append_child(body, link).unwrap();
        let style = StyleEngine::new(doc);
        let layout = Layout::new(doc);
        let target = dom.query_first(doc, &parse_query("span.n1500").unwrap()).unwrap().unwrap();
        let mut toggle = false;
        bench("4a. has_display_none (2k DOM, res events, mutate)", 200, || {
            toggle = !toggle;
            dom.set_attribute(target, "data-t", if toggle { "1" } else { "0" }).unwrap();
            black_box(style.has_display_none(&dom, target));
        });
        bench("4b. page_color_scheme (2k DOM, no meta)", 200, || {
            black_box(dom.page_color_scheme(doc));
        });
        bench("4c. declares_web_fonts (2k DOM, no style)", 200, || {
            black_box(layout.declares_web_fonts(&dom));
        });
    }

    // 5. Selectors: :nth-last-child, :nth-of-type, ~, :has(), cold :last-child
    {
        let mut html = String::from("<!doctype html><html><body><table><tbody>");
        for i in 0..400 {
            html.push_str(&format!(
                "<tr class='r{}'><td><span>row {i}</span></td><td>{}</td></tr>",
                i % 5,
                if i % 10 == 0 { "<button class='hit'>ok</button>" } else { "text" }
            ));
        }
        html.push_str("</tbody></table></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let q_nth_last = parse_query("tr:nth-last-child(2n)").unwrap();
        let q_nth_type = parse_query("tr:nth-of-type(3n+1)").unwrap();
        let q_later_miss = parse_query("tr.nope ~ tr").unwrap();
        let q_has = parse_query("tr:has(button.hit)").unwrap();
        let q_last = parse_query("td:last-child").unwrap();
        bench("5a. query_all tr:nth-last-child(2n) (400 rows)", 100, || {
            black_box(dom.query_all(doc, &q_nth_last).unwrap());
        });
        bench("5b. query_all tr:nth-of-type(3n+1) (400 rows)", 100, || {
            black_box(dom.query_all(doc, &q_nth_type).unwrap());
        });
        bench("5c. query_all tr.nope ~ tr (400 rows miss)", 100, || {
            black_box(dom.query_all(doc, &q_later_miss).unwrap());
        });
        bench("5d. query_all tr:has(button.hit) (400 rows)", 100, || {
            black_box(dom.query_all(doc, &q_has).unwrap());
        });
        bench("5e. query_all td:last-child (cold walk)", 100, || {
            black_box(dom.query_all(doc, &q_last).unwrap());
        });
    }

    // 6. HTML parsing: parse_document + parse_fragment
    {
        let mut html = String::from("<!doctype html><html><body><ul id='list'>");
        let mut frag = String::new();
        for i in 0..500 {
            let item = format!(
                "<li id='i{i}' class='item row' data-id='{i}' data-kind='a'><a href='/x/{i}' title='t{i}'>Link {i}</a></li>"
            );
            html.push_str(&item);
            frag.push_str(&item);
        }
        html.push_str("</ul></body></html>");
        bench("6a. parse_document (1k elements w/ attrs)", 30, || {
            let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
            black_box(parse_document(&dom_ref, "http://bench/", &html));
        });
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", "<!doctype html><html><body><ul id='u'></ul></body></html>");
        let mut dom = dom_ref.borrow_mut();
        let ul = dom.query_first(doc, &parse_query("#u").unwrap()).unwrap().unwrap();
        bench("6b. parse_fragment (1k elements w/ attrs)", 30, || {
            let f = parse_fragment(&mut dom, ul, &frag).unwrap();
            black_box(f);
        });
    }

    // 7. Hot DOM mutations: append+remove with doc listener, set_attribute, replace_data
    {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let root = dom.create_element(doc, "div").unwrap();
        dom.append_child(doc, root).unwrap();
        // Simulate real page with root event delegation listener!
        dom.add_listener(TargetKey::Node(doc.index()), "click", ListenerHandle(1), AddOptions { capture: false, once: false, passive: None });
        let mut pool = Vec::new();
        for _ in 0..200 {
            pool.push(dom.create_element(doc, "span").unwrap());
        }
        bench("7a. append_child + remove (200 els, doc listener)", 200, || {
            for &el in &pool {
                dom.append_child(root, el).unwrap();
            }
            for &el in &pool {
                dom.remove_child(root, el).unwrap();
            }
        });
        let attr_el = dom.create_element(doc, "div").unwrap();
        dom.set_attribute(attr_el, "class", "a b c d e f g h").unwrap();
        dom.set_attribute(attr_el, "data-a", "1").unwrap();
        dom.set_attribute(attr_el, "data-b", "2").unwrap();
        dom.set_attribute(attr_el, "data-c", "3").unwrap();
        dom.append_child(root, attr_el).unwrap();
        bench("7b. set_attribute (500 non-class updates)", 200, || {
            for i in 0..500u32 {
                dom.set_attribute(attr_el, "data-a", if i & 1 == 0 { "x" } else { "y" }).unwrap();
            }
        });
        let big_text = "a".repeat(4096);
        let txt = dom.create_text(doc, &big_text).unwrap();
        dom.append_child(root, txt).unwrap();
        bench("7c. replace_data (4KB text, 500 edits, no obs)", 200, || {
            for i in 0..500u32 {
                dom.replace_data(txt, 0, 1, if i & 1 == 0 { "b" } else { "a" }).unwrap();
            }
        });
    }

    // 8. Computed style: StyleEngine::computed + Layout::computed_style_value_cow
    {
        let mut html = String::from("<!doctype html><html><body><div>");
        for i in 0..200 {
            html.push_str(&format!("<div id='d{i}'>x</div>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let divs = dom.query_all(doc, &parse_query("div[id]").unwrap()).unwrap();
        let cv = StyloComputedValues::initial_values_with_font_override(StyloFont::initial_values());
        let mut boxes = FxHashMap::default();
        for &el in &divs {
            boxes.insert(
                render_key(el),
                ExternalBox { width: 100.0, height: 20.0, ..Default::default() },
            );
        }
        let mock = Rc::new(MockGeometry { boxes, order: Vec::new(), style: cv });
        let mut style = StyleEngine::new(doc);
        style.set_style_engine(Some(mock.clone()));
        bench("8a. StyleEngine::computed (200 un-memoized els)", 200, || {
            style.invalidate();
            for &el in &divs {
                black_box(style.computed(&dom, el));
            }
        });
        let mut layout = Layout::new(doc);
        layout.set_geometry_source(Some(mock));
        bench("8b. Layout::computed_style_value_cow width (200)", 100, || {
            for &el in &divs {
                black_box(layout.computed_style_value_cow(&dom, el, "width"));
            }
        });
    }

    // 9. MutationObserver overhead on unrelated mutations
    {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let mut cur = dom.create_element(doc, "div").unwrap();
        dom.append_child(doc, cur).unwrap();
        let other = dom.create_element(doc, "div").unwrap();
        dom.append_child(cur, other).unwrap();
        for _ in 0..25 {
            let next = dom.create_element(doc, "div").unwrap();
            dom.append_child(cur, next).unwrap();
            cur = next;
        }
        let obs = dom.create_observer();
        dom.observe(
            obs,
            other,
            ObserveInit {
                child_list: true,
                ..Default::default()
            },
        )
        .unwrap();
        let leaf = dom.create_element(doc, "span").unwrap();
        bench("9. Unrelated attr+remove (depth 25, 1 childList obs)", 200, || {
            for i in 0..100u32 {
                dom.append_child(cur, leaf).unwrap();
                dom.set_attribute(leaf, "data-k", if i & 1 == 0 { "1" } else { "2" }).unwrap();
                dom.remove_child(cur, leaf).unwrap();
            }
        });
    }

    // 10. Event dispatch in deep tree (depth 30, no shadow roots)
    {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let mut cur = dom.create_element(doc, "div").unwrap();
        dom.append_child(doc, cur).unwrap();
        for _ in 0..30 {
            let next = dom.create_element(doc, "div").unwrap();
            dom.append_child(cur, next).unwrap();
            cur = next;
        }
        dom.add_listener(TargetKey::Node(doc.index()), "click", ListenerHandle(1), AddOptions { capture: false, once: false, passive: None });
        let dom_cell = RefCell::new(dom);
        let mut invoker = NoopInvoker { calls: 0 };
        bench("10. Event dispatch (depth 30, no shadow roots)", 500, || {
            let ev = RefCell::new(EventState::new("click", true, true, true));
            black_box(dispatch(&dom_cell, TargetKey::Node(cur.index()), &ev, &mut invoker));
        });
    }

    // 11. HTML/XML serialization
    {
        let mut html = String::from("<!doctype html><html><body><div id='wrap'>");
        for i in 0..500 {
            html.push_str(&format!(
                "<div class='card' data-id='{i}'><span title='hello &amp; world'>Item {i} with text &lt;escaped&gt;</span></div>"
            ));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let wrap = dom.query_first(doc, &parse_query("#wrap").unwrap()).unwrap().unwrap();
        bench("11a. inner_html (1k elements)", 100, || {
            black_box(dom.inner_html(wrap).unwrap());
        });
        bench("11b. xml_serialize (1k elements)", 100, || {
            black_box(dom.xml_serialize(wrap).unwrap());
        });
    }

    // 12. inner_text on 1k elements with StyleEngine
    {
        let mut html = String::from("<!doctype html><html><body><div id='wrap'>");
        for i in 0..500 {
            html.push_str(&format!("<div class='row'><span>Item {i}</span> <b>value {i}</b></div>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let wrap = dom.query_first(doc, &parse_query("#wrap").unwrap()).unwrap().unwrap();
        let cv = StyloComputedValues::initial_values_with_font_override(StyloFont::initial_values());
        let mock = Rc::new(MockGeometry {
            boxes: FxHashMap::default(),
            order: Vec::new(),
            style: cv,
        });
        let mut style = StyleEngine::new(doc);
        style.set_style_engine(Some(mock));
        bench("12. inner_text (1.5k elements w/ StyleEngine)", 50, || {
            style.invalidate();
            black_box(dom.inner_text(&style, wrap).unwrap());
        });
    }
}
