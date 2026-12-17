//! Phase 2 Before/After architectural benchmark harness for `pyro-render`.
//! Covers all 6 proposed architectural improvements cleanly and deterministically.
//!
//! Run:
//!   CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-render --example arch_bench

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::select::parse_selectors;
use pyro_dom::snapshot::{render_key, FastDomChange, RenderHtml, RenderNodeKind, RenderTree};
use pyro_dom::{Dom, NodeId};
use pyro_render::*;
use pyro_render::worker::ImageFormat;

struct NoFetch;
impl Fetcher for NoFetch {
    fn fetch(&self, _url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err("offline".into()));
    }
}

fn fetcher() -> Arc<dyn Fetcher> {
    Arc::new(NoFetch)
}

fn convert_tree(t: RenderTree) -> Tree {
    Tree {
        nodes: t
            .nodes
            .into_iter()
            .map(|n| TreeNode {
                key: n.key,
                parent: n.parent,
                kind: match n.kind {
                    RenderNodeKind::Element { name, attrs } => TreeKind::Element { name, attrs },
                    RenderNodeKind::Text(t) => TreeKind::Text(t),
                },
            })
            .collect(),
    }
}

fn median_ms(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    samples[samples.len() / 2]
}

fn build_dashboard_html(rows: usize) -> String {
    let mut s = String::from(
        r#"<!doctype html><html><head><style>
        * { box-sizing: border-box; }
        body { margin: 0; font-family: sans-serif; background: #f4f6f9; color: #1e293b; }
        .hdr { background: linear-gradient(90deg, #1d4ed8, #2563eb); color: #fff; padding: 14px 20px; display: flex; justify-content: space-between; }
        .grid { display: grid; grid-template-columns: repeat(4, 1fr); gap: 12px; padding: 14px 20px; }
        .card { background: #fff; border: 1px solid #cbd5e1; border-radius: 8px; padding: 12px; }
        .card h3 { margin: 0 0 6px 0; font-size: 13px; color: #475569; }
        .card .val { font-size: 22px; font-weight: 700; color: #0f172a; }
        table { width: calc(100% - 40px); margin: 0 20px 20px 20px; border-collapse: collapse; background: #fff; }
        th, td { border-bottom: 1px solid #e2e8f0; padding: 7px 10px; font-size: 13px; text-align: left; }
        th { background: #f8fafc; font-weight: 600; }
        tr.alt { background: #f8fafc; }
        .badge { display: inline-block; padding: 2px 8px; border-radius: 999px; font-size: 11px; background: #dcfce7; color: #166534; }
        </style></head><body>
        <div class="hdr"><div>Pyro Analytics Dashboard</div><div>Status: Healthy</div></div>
        <div class="grid">
            <div class="card"><h3>Active Users</h3><div class="val" id="kpi0">14,280</div></div>
            <div class="card"><h3>Requests/sec</h3><div class="val" id="kpi1">9,842</div></div>
            <div class="card"><h3>Latency p99</h3><div class="val" id="kpi2">18.4 ms</div></div>
            <div class="card"><h3>Error Rate</h3><div class="val" id="kpi3">0.02%</div></div>
        </div>
        <table><thead><tr><th>ID</th><th>Service</th><th>Region</th><th>Status</th><th>Throughput</th></tr></thead><tbody>"#,
    );
    for i in 0..rows {
        let cls = if i % 2 == 1 { " class=\"alt\"" } else { "" };
        s.push_str(&format!(
            "<tr id=\"r{i}\"{cls}><td id=\"c{i}\">row-{i}</td><td>worker-node-{i}</td><td>us-east-{}</td><td><span class=\"badge\">OK</span></td><td>{} req/s</td></tr>",
            i % 4,
            1000 + i * 7
        ));
    }
    s.push_str("</tbody></table></body></html>");
    s
}

fn build_pdf_html(sections: usize) -> String {
    let mut s = String::from(
        r#"<!doctype html><html><head><style>
        body { font-family: sans-serif; margin: 0; padding: 16px; color: #111827; }
        .toc { margin-bottom: 18px; padding: 12px; border: 1px solid #d1d5db; }
        .toc a { display: inline-block; margin: 2px 8px 2px 0; color: #1d4ed8; font-size: 12px; }
        .card {
            margin: 10px 0; padding: 12px 16px; background: #ffffff;
            border: 1px solid #e5e7eb; border-radius: 8px;
            box-shadow: 0 4px 12px rgba(0, 0, 0, 0.18);
        }
        .card h2 { margin: 0 0 6px 0; font-size: 15px; }
        .card p { margin: 4px 0; font-size: 12px; line-height: 1.4; }
        </style></head><body><div class="toc"><h1>Report Contents</h1>"#,
    );
    for i in 0..sections {
        s.push_str(&format!("<a href=\"#sec-{i}\">Section {i}</a>"));
    }
    s.push_str("</div>");
    for i in 0..sections {
        s.push_str(&format!(
            "<div class=\"card\" id=\"sec-{i}\"><h2>Section {i}: Performance Audit</h2>\
             <p>Detailed telemetry summary for partition {i} covering throughput, latency, memory footprint, and cache hit rate.</p>\
             <p>Cross-reference: <a href=\"#sec-{}\">Next section</a> | <a href=\"#sec-0\">Top</a></p>\
             <div><span>Metric A: {}</span> <span>Metric B: {}</span> <span>Metric C: {}</span></div></div>",
            (i + 1) % sections,
            i * 13 + 7,
            i * 29 + 3,
            i * 41 + 11,
        ));
    }
    s.push_str("</body></html>");
    s
}

fn make_snapshot(dom: &Dom, doc: NodeId, page: u64, w: u32, h: u32, dpr: f64) -> Snapshot {
    let opts = RenderHtml { style_text: &|_| None, stylesheet_href: &|_| None, mark: None, adopted: None };
    let tree = Arc::new(convert_tree(dom.render_tree(doc, &opts).unwrap()));
    Snapshot {
        base_url: "http://test/".into(),
        width: w,
        height: h,
        device_scale_factor: dpr,
        resource_scope: "bench".into(),
        live: Some(Live { page, tree, clip: None, interaction: None }),
        frames: Arc::new(FrameTableData { nonce: dom.frame_table(doc).nonce, entries: Default::default() }),
        ..Default::default()
    }
}

fn live_opts(w: u32, h: u32, dpr: f64, scroll_y: f64) -> LivePaintOptions {
    LivePaintOptions {
        width: w,
        height: h,
        dpr,
        scroll_x: 0.0,
        scroll_y,
        background: Some([255, 255, 255, 255]),
        clip: None,
        image_time_ms: 0.0,
    }
}

fn main() {
    let f = fetcher();
    let html_dash = build_dashboard_html(300);

    // =========================================================================
    // BENCH 1: Incremental Dirty-Tile PNG & JPEG Encode (1280x720 & 2560x1440)
    // =========================================================================
    for &(label, w, h, dpr) in &[("720p", 1280u32, 720u32, 1.0f64), ("1440p_dpr2", 1280, 720, 2.0)] {
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html_dash);
        let kpi = dom.borrow().query_selector(doc, &parse_selectors("#kpi0").unwrap()).unwrap().unwrap();
        let text_id = dom.borrow().first_child(kpi).unwrap().unwrap();
        let text_key = render_key(text_id);

        let mut r_live = Renderer::new();
        let mut r_worker = Renderer::new();
        let snap = make_snapshot(&dom.borrow(), doc, 1, w, h, dpr);
        r_live.sync_layout(&snap, &f).unwrap();
        let opts = live_opts(w, h, dpr, 0.0);

        let painted = r_live.paint_live_page(1, Area::Viewport, &opts).unwrap();
        r_live.record_live_fb_meta(1, &opts, 1, 1, &painted);
        let _ = worker::raster_capture(&mut r_worker, painted, Some(1), ImageFormat::Png, Backend::Cpu, None).unwrap();

        let mut dom_ver = 1u64;
        // PNG dirty tile
        let mut png_enc = Vec::new();
        let mut png_tot = Vec::new();
        for i in 0..35u32 {
            dom_ver += 1;
            let s = format!("{}", 14280 + i);
            let changes = [FastDomChange::Text { key: text_key, text: &s }];
            let t0 = Instant::now();
            let res = r_live
                .try_paint_live_viewport_dirty(1, &opts, dom_ver, 1, Some(&changes), false)
                .expect("dirty path must hit")
                .unwrap();
            let cap = match res {
                LiveCapturePaint::Tile(tile) => {
                    worker::raster_dirty_tile(&mut r_worker, tile, ImageFormat::Png, None).unwrap()
                }
                LiveCapturePaint::Full { painted, .. } => {
                    worker::raster_capture(&mut r_worker, painted, Some(1), ImageFormat::Png, Backend::Cpu, None)
                        .unwrap()
                }
            };
            let tot = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 5 {
                png_enc.push(cap.timings.encode.as_secs_f64() * 1000.0);
                png_tot.push(tot);
            }
        }

        // JPEG dirty tile (warm JPEG first)
        let painted = r_live.paint_live_page(1, Area::Viewport, &opts).unwrap();
        r_live.record_live_fb_meta(1, &opts, dom_ver, 1, &painted);
        let _ =
            worker::raster_capture(&mut r_worker, painted, Some(1), ImageFormat::Jpeg(85), Backend::Cpu, None).unwrap();

        let mut jpg_enc = Vec::new();
        let mut jpg_tot = Vec::new();
        for i in 0..35u32 {
            dom_ver += 1;
            let s = format!("{}", 24280 + i);
            let changes = [FastDomChange::Text { key: text_key, text: &s }];
            let t0 = Instant::now();
            let res = r_live
                .try_paint_live_viewport_dirty(1, &opts, dom_ver, 1, Some(&changes), false)
                .expect("dirty path must hit")
                .unwrap();
            let cap = match res {
                LiveCapturePaint::Tile(tile) => {
                    worker::raster_dirty_tile(&mut r_worker, tile, ImageFormat::Jpeg(85), None).unwrap()
                }
                LiveCapturePaint::Full { painted, .. } => {
                    worker::raster_capture(&mut r_worker, painted, Some(1), ImageFormat::Jpeg(85), Backend::Cpu, None)
                        .unwrap()
                }
            };
            let tot = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 5 {
                jpg_enc.push(cap.timings.encode.as_secs_f64() * 1000.0);
                jpg_tot.push(tot);
            }
        }
        println!(
            "BENCH1 dirty_tile_{label}: png_encode={:.3}ms png_total={:.3}ms | jpg_encode={:.3}ms jpg_total={:.3}ms",
            median_ms(png_enc),
            median_ms(png_tot),
            median_ms(jpg_enc),
            median_ms(jpg_tot),
        );
    }

    // =========================================================================
    // BENCH 2: Cold Full-Frame Raster + Encode (720p & 1080p)
    // =========================================================================
    for &(label, w, h) in &[("720p", 1280u32, 720u32), ("1080p", 1920, 1080)] {
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html_dash);
        let mut r_live = Renderer::new();
        let mut r_worker = Renderer::new();
        let snap = make_snapshot(&dom.borrow(), doc, 2, w, h, 1.0);
        r_live.sync_layout(&snap, &f).unwrap();
        let opts = live_opts(w, h, 1.0, 0.0);

        let mut png_tot = Vec::new();
        let mut png_ras = Vec::new();
        let mut png_enc = Vec::new();
        for i in 0..23u32 {
            let painted = r_live.paint_live_page(2, Area::Viewport, &opts).unwrap();
            let t0 = Instant::now();
            let cap =
                worker::raster_capture(&mut r_worker, painted, None, ImageFormat::Png, Backend::Cpu, None).unwrap();
            let tot = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 3 {
                png_ras.push(cap.timings.raster.as_secs_f64() * 1000.0);
                png_enc.push(cap.timings.encode.as_secs_f64() * 1000.0);
                png_tot.push(tot);
            }
        }

        let mut jpg_tot = Vec::new();
        for i in 0..23u32 {
            let painted = r_live.paint_live_page(2, Area::Viewport, &opts).unwrap();
            let t0 = Instant::now();
            let _cap = worker::raster_capture(&mut r_worker, painted, None, ImageFormat::Jpeg(85), Backend::Cpu, None)
                .unwrap();
            let tot = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 3 {
                jpg_tot.push(tot);
            }
        }
        println!(
            "BENCH2 full_frame_{label}: png_raster={:.3}ms png_encode={:.3}ms png_raster+encode={:.3}ms | jpg_raster+encode={:.3}ms",
            median_ms(png_ras),
            median_ms(png_enc),
            median_ms(png_tot),
            median_ms(jpg_tot),
        );
    }

    // =========================================================================
    // BENCH 3: Scroll-and-Capture (120px steps) + Area::Clip Transform Paint
    // =========================================================================
    {
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html_dash);
        let mut r_live = Renderer::new();
        let mut r_worker = Renderer::new();
        let snap = make_snapshot(&dom.borrow(), doc, 3, 1280, 720, 1.0);
        r_live.sync_layout(&snap, &f).unwrap();

        let opts0 = live_opts(1280, 720, 1.0, 0.0);
        let painted0 = r_live.paint_live_page(3, Area::Viewport, &opts0).unwrap();
        r_live.record_live_fb_meta(3, &opts0, 1, 1, &painted0);
        let _ =
            worker::raster_capture(&mut r_worker, painted0, Some(3), ImageFormat::Png, Backend::Cpu, None).unwrap();

        let mut scroll_tot = Vec::new();
        for i in 1..=23u32 {
            let sy = (i as f64) * 120.0;
            let opts = live_opts(1280, 720, 1.0, sy);
            let t0 = Instant::now();
            let res = r_live.try_paint_live_viewport_dirty(3, &opts, 1, 1, None, false);
            let _cap = match res {
                Some(Ok(LiveCapturePaint::Tile(tile))) => {
                    worker::raster_dirty_tile(&mut r_worker, tile, ImageFormat::Png, None).unwrap()
                }
                _ => {
                    let painted = r_live.paint_live_page(3, Area::Viewport, &opts).unwrap();
                    r_live.record_live_fb_meta(3, &opts, 1, 1, &painted);
                    worker::raster_capture(&mut r_worker, painted, Some(3), ImageFormat::Png, Backend::Cpu, None)
                        .unwrap()
                }
            };
            let tot = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 3 {
                scroll_tot.push(tot);
            }
        }

        // 3b: Area::Clip with non-identity transform (scale + translate)
        let clip_area = Area::Clip { x: 100.0, y: 120.0, width: 640.0, height: 360.0, scale: 1.5, beyond_viewport: false };
        let mut clip_paint = Vec::new();
        for i in 0..55u32 {
            let t0 = Instant::now();
            let p = r_live.paint_live_page(3, clip_area, &opts0).unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(p.hash);
            if i >= 5 {
                clip_paint.push(dt);
            }
        }
        println!(
            "BENCH3 scroll_step_120px_png={:.3}ms | clip_transform_paint={:.3}ms",
            median_ms(scroll_tot),
            median_ms(clip_paint),
        );
    }

    // =========================================================================
    // BENCH 4: mirror.rs apply_from_visit + retarget (2,000+ nodes + 50 KB CSS)
    // =========================================================================
    {
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html_dash);
        let mut big_css = String::with_capacity(55_000);
        for i in 0..800 {
            big_css.push_str(&format!(".unused-rule-{i} {{ color: #{:06x}; margin: {}px; padding: {}px; }}\n", i * 97, i % 10, i % 5));
        }
        let mut sheets_map = HashMap::new();
        sheets_map.insert("http://test/app.css".to_string(), big_css);

        let mut r = Renderer::new();
        let make_visit_snap = |dom: &Dom| Snapshot {
            base_url: "http://test/".into(),
            width: 1280,
            height: 720,
            device_scale_factor: 1.0,
            resource_scope: "bench4".into(),
            sheets: sheets_map.clone(),
            live: Some(Live { page: 4, tree: Arc::new(Tree { nodes: Vec::new() }), clip: None, interaction: None }),
            frames: Arc::new(FrameTableData { nonce: dom.frame_table(doc).nonce, entries: Default::default() }),
            ..Default::default()
        };

        let opts_html = RenderHtml { style_text: &|_| None, stylesheet_href: &|_| None, mark: None, adopted: None };
        let snap0 = make_visit_snap(&dom.borrow());
        {
            let d = dom.borrow();
            let mut visit = |cb: &mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)| {
                let _ = d.visit_render_tree(doc, &opts_html, &mut |n| cb(n));
                HashMap::new()
            };
            r.sync_layout_direct(&snap0, &f, &mut visit).unwrap();
        }

        let cell = dom.borrow().query_selector(doc, &parse_selectors("#c10").unwrap()).unwrap().unwrap();
        let text_node = dom.borrow().first_child(cell).unwrap().unwrap();
        let mut visit_times = Vec::new();
        for i in 0..45u32 {
            dom.borrow_mut().replace_data(text_node, 0, u32::MAX, &format!("val-{i}")).unwrap();
            let snap = make_visit_snap(&dom.borrow());
            let d = dom.borrow();
            let t0 = Instant::now();
            let mut visit = |cb: &mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)| {
                let _ = d.visit_render_tree(doc, &opts_html, &mut |n| cb(n));
                HashMap::new()
            };
            r.sync_layout_direct(&snap, &f, &mut visit).unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            if i >= 5 {
                visit_times.push(dt);
            }
        }
        println!("BENCH4 mirror_sync_layout_direct_2k_nodes={:.3}ms", median_ms(visit_times));
    }

    // =========================================================================
    // BENCH 5: Multi-Page PDF (150 links + 150 shadowed cards + repeat print)
    // =========================================================================
    {
        let html_pdf = build_pdf_html(150);
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html_pdf);
        let mut r = Renderer::new();
        let snap = make_snapshot(&dom.borrow(), doc, 5, 1280, 720, 1.0);
        r.sync_layout(&snap, &f).unwrap();

        let pdf_opts = PdfOptions::new(".pz-page", (816.0, 1056.0));
        let mut paint_ms = Vec::new();
        let mut write_ms = Vec::new();
        let mut total_ms = Vec::new();
        let mut pdf_bytes = 0usize;
        for i in 0..6u32 {
            let t0 = Instant::now();
            let painted = r.paint_pdf_page(5, (1280, 720), 1.0, &pdf_opts).unwrap();
            let tp = t0.elapsed().as_secs_f64() * 1000.0;
            let t1 = Instant::now();
            let out = r.write_pdf(painted).unwrap();
            let tw = t1.elapsed().as_secs_f64() * 1000.0;
            pdf_bytes = out.bytes.len();
            if i >= 1 {
                paint_ms.push(tp);
                write_ms.push(tw);
                total_ms.push(tp + tw);
            }
        }
        println!(
            "BENCH5 pdf_150_sections: paint={:.3}ms write={:.3}ms total={:.3}ms bytes={pdf_bytes}",
            median_ms(paint_ms),
            median_ms(write_ms),
            median_ms(total_ms),
        );
    }

    // =========================================================================
    // BENCH 6: Geometry (element_box + hit_candidates) + SIMD (YUV420p, RGB24, Compare, Small PNG)
    // =========================================================================
    {
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html_dash);
        let mut r = Renderer::new();
        let snap = make_snapshot(&dom.borrow(), doc, 6, 1280, 720, 1.0);
        r.sync_layout(&snap, &f).unwrap();

        let keys: Vec<u64> = dom
            .borrow()
            .query_selector_all(doc, &parse_selectors("tr, td, div, span").unwrap())
            .unwrap()
            .into_iter()
            .map(render_key)
            .collect();

        // 6a: Cold element_box across all ~1800 elements (invalidating cache via tiny text sync each iter)
        let mut box_times = Vec::new();
        let kpi = dom.borrow().query_selector(doc, &parse_selectors("#kpi0").unwrap()).unwrap().unwrap();
        let text_key = render_key(dom.borrow().first_child(kpi).unwrap().unwrap());
        for i in 0..25u32 {
            let s = format!("v{i}");
            let changes = [FastDomChange::Text { key: text_key, text: &s }];
            r.sync_dom_fast(6, &changes, (1280, 720, 1.0, false, false), false, &[]).unwrap();
            let t0 = Instant::now();
            let mut sum = 0.0f64;
            for &k in &keys {
                if let Some(b) = r.element_box(6, k) {
                    sum += b.x + b.y + b.width + b.height;
                }
            }
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(sum);
            if i >= 5 {
                box_times.push(dt);
            }
        }

        // 6b: hit_candidates x200
        r.ensure_hit_bounds(6);
        let mut hit_times = Vec::new();
        for i in 0..25u32 {
            let t0 = Instant::now();
            let mut hits = 0usize;
            for p in 0..100u32 {
                let probe = HitProbe {
                    x: 50.0 + ((p * 37) % 1180) as f64,
                    y: 50.0 + ((p * 53) % 620) as f64,
                    ignore_x: false,
                    window_scroll: (0.0, 0.0),
                };
                if let Some(v) = r.hit_candidates(6, &probe, &|_| (0.0, 0.0), &[]) {
                    hits += v.len();
                }
            }
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(hits);
            if i >= 5 {
                hit_times.push(dt);
            }
        }

        // 6c-f: Synthetic 1280x720 RGBA frame for encode_yuv420p, encode_rgb24, compare+diff, small PNG
        let mut rgba = vec![0u8; 1280 * 720 * 4];
        for (idx, px) in rgba.chunks_exact_mut(4).enumerate() {
            px[0] = ((idx * 17) & 0xff) as u8;
            px[1] = ((idx * 31) & 0xff) as u8;
            px[2] = ((idx * 53) & 0xff) as u8;
            px[3] = 255;
        }
        let img_a = RgbaImage { width: 1280, height: 720, data: rgba.clone() };
        let mut rgba_b = rgba;
        for px in rgba_b.chunks_exact_mut(4).step_by(97) {
            px[0] = px[0].wrapping_add(12);
        }
        let img_b = RgbaImage { width: 1280, height: 720, data: rgba_b };

        let mut yuv_ms = Vec::new();
        for i in 0..35u32 {
            let t0 = Instant::now();
            let out = encode_yuv420p(&img_a, 1280, 720);
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(out.len());
            if i >= 5 { yuv_ms.push(dt); }
        }

        let mut rgb_ms = Vec::new();
        for i in 0..35u32 {
            let t0 = Instant::now();
            let out = encode_rgb24(&img_a);
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(out.len());
            if i >= 5 { rgb_ms.push(dt); }
        }

        let mut cmp_ms = Vec::new();
        for i in 0..35u32 {
            let t0 = Instant::now();
            let res = compare(&img_a, &img_b, 2, None);
            let diff = diff_image(&img_a, &img_b, 2);
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box((res.diff_pixels, diff.data.len()));
            if i >= 5 { cmp_ms.push(dt); }
        }

        let small_img = RgbaImage { width: 200, height: 100, data: img_a.data[..200 * 100 * 4].to_vec() };
        let mut spng_ms = Vec::new();
        for i in 0..85u32 {
            let t0 = Instant::now();
            let out = encode_png(&small_img);
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(out.len());
            if i >= 5 { spng_ms.push(dt); }
        }

        println!(
            "BENCH6 element_box_1800={:.3}ms | hit_100={:.3}ms | yuv420p_720p={:.3}ms | rgb24_720p={:.3}ms | compare+diff_720p={:.3}ms | small_png_200x100={:.3}ms",
            median_ms(box_times),
            median_ms(hit_times),
            median_ms(yuv_ms),
            median_ms(rgb_ms),
            median_ms(cmp_ms),
            median_ms(spng_ms),
        );
    }
}
