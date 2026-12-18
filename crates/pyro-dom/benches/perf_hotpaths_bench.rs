//! Focused micro-benchmarks for Phase 2 pyro-dom hot-path optimizations.
//! Run with: `cargo bench -p pyro-dom --bench perf_hotpaths_bench`

use std::cell::RefCell;
use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::geometry::{ExternalBox, ExternalGeometry, GeometrySource};
use pyro_dom::layout::Layout;
use pyro_dom::parse::{parse_document, DomRef};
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
    println!("{name:<56} {per_iter_us:>9.2} us/iter  ({iters} iters)");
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

fn build_styled_values_with_size() -> StyloArc<StyloComputedValues> {
    StyloComputedValues::initial_values_with_font_override(StyloFont::initial_values())
}

fn main() {
    println!("=== Pyro-DOM Phase 2 Hot-Path Benchmarks ===\n");

    // 1. has_display_none / computed_display with pending resource events + DOM mutations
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
        let body = dom.query_first(doc, &pyro_dom::select::parse_query("body").unwrap()).unwrap().unwrap();
        dom.append_child(body, link).unwrap();
        let style = StyleEngine::new(doc);
        let target = dom.query_first(doc, &pyro_dom::select::parse_query("span.n1500").unwrap()).unwrap().unwrap();
        let mut toggle = false;
        bench("1. has_display_none (2k DOM, resource events, mutate)", 200, || {
            toggle = !toggle;
            dom.set_attribute(target, "data-t", if toggle { "1" } else { "0" }).unwrap();
            black_box(style.has_display_none(&dom, target));
        });
    }

    // 2. derive_computed / StyleEngine::computed
    {
        let mut html = String::from("<!doctype html><html><body><div>");
        for i in 0..200 {
            html.push_str(&format!("<div id='d{i}'>x</div>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let divs = dom.query_all(doc, &pyro_dom::select::parse_query("div[id]").unwrap()).unwrap();
        let cv = build_styled_values_with_size();
        let mock = Rc::new(MockGeometry {
            boxes: FxHashMap::default(),
            order: Vec::new(),
            style: cv,
        });
        let mut style = StyleEngine::new(doc);
        style.set_style_engine(Some(mock));
        bench("2. StyleEngine::computed (200 un-memoized elements)", 200, || {
            style.invalidate();
            for &el in &divs {
                black_box(style.computed(&dom, el));
            }
        });
    }

    // 3. build_hit_index + element_from_point on 1000 boxes
    {
        let mut html = String::from("<!doctype html><html><body><div id='root'>");
        for i in 0..1000 {
            html.push_str(&format!("<div class='box' id='b{i}'>B{i}</div>"));
        }
        html.push_str("</div></body></html>");
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://bench/", &html);
        let dom = dom_ref.borrow();
        let divs = dom.query_all(doc, &pyro_dom::select::parse_query("div").unwrap()).unwrap();
        let mut boxes = FxHashMap::default();
        let mut order = Vec::with_capacity(divs.len());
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
        let cv = build_styled_values_with_size();
        let mock: Rc<dyn GeometrySource> = Rc::new(MockGeometry { boxes, order, style: cv });
        let mut layout = Layout::new(doc);
        layout.set_geometry_source(Some(mock));
        bench("3a. element_from_point_indexed (1k boxes, cold+hit)", 50, || {
            layout.invalidate_external_sync();
            black_box(layout.element_from_point_indexed(&dom, 205.0, 205.0));
        });
        let _ = layout.element_from_point_indexed(&dom, 205.0, 205.0);
        bench("3b. element_from_point_scan (1k boxes)", 50, || {
            black_box(layout.element_from_point_scan(&dom, 205.0, 205.0));
        });
    }

    // 4. Shadow DOM: in_flat_tree + render_tree with 50 slots & 200 light children
    {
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
        bench("4a. in_flat_tree (200 slotted children, 50 slots)", 200, || {
            for &el in &slotted_els {
                black_box(dom.in_flat_tree(el));
            }
        });
        bench("4b. render_tree (50 slots x 200 light children)", 200, || {
            black_box(dom.render_tree(doc, &opts).unwrap());
        });
    }

    // 5. TimingRules incremental sheet update
    {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "http://bench/");
        let head = dom.create_element(doc, "head").unwrap();
        dom.append_child(doc, head).unwrap();
        let mut style = StyleEngine::new(doc);
        for s in 0..5 {
            let el = dom.create_element(doc, "style").unwrap();
            let mut css = String::new();
            for r in 0..100 {
                css.push_str(&format!(".c{s}_{r} {{ transition: opacity 0.2s ease; animation: fade{r} 1s linear; }}\n@keyframes fade{r} {{ from {{ opacity: 0; }} to {{ opacity: 1; }} }}\n"));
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

        let mut toggle = false;
        bench("5. timing_rules (5x100 rules + 1 mutated sheet)", 50, || {
            toggle = !toggle;
            dom.set_text_content(extra, if toggle { ".dyn { transition: transform 0.3s; }" } else { ".dyn { transition: transform 0.4s; }" }).unwrap();
            black_box(style.timing_rules(&dom));
        });
    }
}
