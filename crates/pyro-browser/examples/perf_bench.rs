//! Standalone release benchmark harness for `crates/pyro-browser` Phase 2 improvements (#1-#6).
//!
//! Run with:
//!   CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-browser --example perf_bench

use pyro_browser::{BrowserThread, NavigateOpts, NetLoader, PageEvent, PageId, PageObserver, StaticLoader};
use pyro_js::Realm;
use std::cell::Cell;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct NoFetch;
impl pyro_render::Fetcher for NoFetch {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err(format!("{url}: offline")));
    }
}

fn new_browser_thread() -> BrowserThread {
    pyro_layout::install(Arc::new(NoFetch));
    BrowserThread::new().unwrap()
}

fn eval(realm: &Realm, source: &str) -> String {
    let scope = realm.scope().unwrap();
    scope
        .eval(source, Some("perf_bench.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&scope).text()))
        .to_string()
        .unwrap()
}

fn main_realm(t: &BrowserThread, page: PageId) -> Realm {
    t.browser.page(page).unwrap().main_frame.main_realm().unwrap().clone()
}

fn settle(t: &mut BrowserThread) {
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(10)));
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&width.to_be_bytes());
    b.extend_from_slice(&height.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0]);
    b
}

/// #1: O(F^2) frame-tree attach/query/rAF/detach (150 iframes x 2 runs).
fn bench_1_iframe_tree() -> Duration {
    let mut t = new_browser_thread();
    let page = t.browser.create_page().unwrap();
    let realm = main_realm(&t, page);
    settle(&mut t);

    // Warmup
    eval(
        &realm,
        "const f = document.createElement('iframe'); document.body.appendChild(f); f.remove();",
    );
    settle(&mut t);

    let start = Instant::now();
    for _ in 0..2 {
        let len = eval(
            &realm,
            r#"
            globalThis.__frames = [];
            for (let i = 0; i < 150; i++) {
                const f = document.createElement('iframe');
                f.name = 'f' + i;
                document.body.appendChild(f);
                __frames.push(f);
            }
            window.length + ':' + (window[0] !== undefined) + ':' + (window[149] !== undefined)
            "#,
        );
        assert_eq!(len, "150:true:true");
        let count = t.browser.frames(page).len();
        assert_eq!(count, 151);
        eval(&realm, "requestAnimationFrame(() => {});");
        settle(&mut t);
        eval(
            &realm,
            r#"
            for (const f of __frames) f.remove();
            __frames = [];
            String(window.length)
            "#,
        );
        settle(&mut t);
        assert_eq!(t.browser.frames(page).len(), 1);
    }
    start.elapsed()
}

/// #2a: Cross-origin scriptless iframes (parent never reads contentWindow): 50 iframes x 3 runs.
fn bench_2a_cross_origin_iframes() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    let mut html = String::from("<!doctype html><body>");
    for i in 0..50 {
        html.push_str(&format!("<iframe src='http://other.test/child{i}.html'></iframe>"));
        loader.insert(
            &format!("http://other.test/child{i}.html"),
            "text/html",
            "<!doctype html><p>static child</p>",
            Duration::ZERO,
        );
    }
    html.push_str("</body>");
    loader.insert("http://parent.test/", "text/html", &html, Duration::ZERO);
    t.browser.set_loader(Some(loader));

    // Warmup
    let wp = t.browser.create_page().unwrap();
    t.browser.navigate(wp, NavigateOpts::address_bar("http://parent.test/")).unwrap();
    settle(&mut t);
    t.browser.close_page(wp);

    let start = Instant::now();
    for _ in 0..3 {
        let page = t.browser.create_page().unwrap();
        t.browser.navigate(page, NavigateOpts::address_bar("http://parent.test/")).unwrap();
        settle(&mut t);
        assert_eq!(t.browser.frames(page).len(), 51);
        t.browser.close_page(page);
    }
    start.elapsed()
}

/// #2b: Cross-origin iframes where parent read `contentWindow` before commit (exercises shield_proxy).
fn bench_2b_cross_origin_shield_handed() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://parent.test/", "text/html", "<!doctype html><body></body>", Duration::ZERO);
    loader.insert("http://other.test/child.html", "text/html", "<!doctype html><p>x-origin</p>", Duration::ZERO);
    t.browser.set_loader(Some(loader));

    let start = Instant::now();
    for _ in 0..3 {
        let page = t.browser.create_page().unwrap();
        t.browser.navigate(page, NavigateOpts::address_bar("http://parent.test/")).unwrap();
        settle(&mut t);
        let realm = main_realm(&t, page);
        eval(
            &realm,
            r#"
            globalThis.__wins = [];
            for (let i = 0; i < 25; i++) {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                __wins.push(f.contentWindow);
                f.src = 'http://other.test/child.html';
            }
            "#,
        );
        settle(&mut t);
        assert_eq!(t.browser.frames(page).len(), 26);
        t.browser.close_page(page);
    }
    start.elapsed()
}

/// #3: Browser::checkpoint() with 12 idle pages (6 blank + 6 with 2 child iframes) + 1 active page running 1,500 timers.
fn bench_3_checkpoint_idle_pages() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    loader.insert(
        "http://idle.test/frames",
        "text/html",
        "<!doctype html><body><iframe src='about:blank'></iframe><iframe src='about:blank'></iframe></body>",
        Duration::ZERO,
    );
    loader.insert("http://active.test/", "text/html", "<!doctype html><body><p>active</p></body>", Duration::ZERO);
    t.browser.set_loader(Some(loader));

    for _ in 0..6 {
        let _p = t.browser.create_page().unwrap();
    }
    for _ in 0..6 {
        let p = t.browser.create_page().unwrap();
        t.browser.navigate(p, NavigateOpts::address_bar("http://idle.test/frames")).unwrap();
    }
    let active = t.browser.create_page().unwrap();
    t.browser.navigate(active, NavigateOpts::address_bar("http://active.test/")).unwrap();
    settle(&mut t);

    let realm = main_realm(&t, active);
    let start = Instant::now();
    eval(
        &realm,
        r#"
        globalThis.count = 0;
        for (let i = 0; i < 1500; i++) {
            setTimeout(() => { count++; }, 0);
        }
        "#,
    );
    settle(&mut t);
    let elapsed = start.elapsed();
    assert_eq!(eval(&realm, "String(count)"), "1500");
    elapsed
}

/// #4: 4,000 DOM nodes + 200 distinct CSS background-image URLs triggering images::dispatch_image.
fn bench_4_css_bg_images_large_dom() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    let png = png_bytes(16, 16);
    let mut html = String::with_capacity(200_000);
    html.push_str("<!doctype html><body>");
    for i in 0..3800 {
        html.push_str(&format!("<div id='n{i}'><span>item {i}</span></div>"));
    }
    for i in 0..200 {
        let url = format!("http://site.test/bg_{i}.png");
        loader.insert_bytes(&url, "image/png", &png, Duration::ZERO);
        html.push_str(&format!(
            "<div id='bg{i}' style='width:20px;height:20px;background-image:url(/bg_{i}.png)'></div>"
        ));
    }
    html.push_str("</body>");
    loader.insert("http://site.test/", "text/html", &html, Duration::ZERO);
    t.browser.set_loader(Some(loader));

    let start = Instant::now();
    for _ in 0..3 {
        let page = t.browser.create_page().unwrap();
        t.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
        settle(&mut t);
        let realm = main_realm(&t, page);
        let w = eval(&realm, "String(document.getElementById('bg0').getBoundingClientRect().width)");
        assert_eq!(w, "20");
        settle(&mut t);
        t.browser.close_page(page);
    }
    start.elapsed()
}

/// #5a: Real loopback HTTP with Content-Length split HTML + 60ms delay on tail and subresources.
fn bench_5a_streaming_content_length_html() -> Duration {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let head_part = "<!doctype html><html><head><link rel=\"stylesheet\" href=\"/style.css\"><script src=\"/app.js\"></script></head><body><p>head</p>";
    let tail_part = format!("{}<p id=\"end\">done</p></body></html>", "<div>padding block for html body</div>".repeat(1200));
    let full_len = head_part.len() + tail_part.len();
    let head_arc = Arc::new(head_part.to_string());
    let tail_arc = Arc::new(tail_part);

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let head_arc = head_arc.clone();
            let tail_arc = tail_arc.clone();
            std::thread::spawn(move || loop {
                let mut buf = Vec::new();
                let mut b = [0u8; 1];
                while !buf.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut b) {
                        Ok(1) => buf.push(b[0]),
                        _ => return,
                    }
                }
                let req = String::from_utf8_lossy(&buf);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                match path {
                    "/" => {
                        let resp_head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {full_len}\r\nCache-Control: no-store\r\n\r\n"
                        );
                        if stream.write_all(resp_head.as_bytes()).is_err() {
                            return;
                        }
                        if stream.write_all(head_arc.as_bytes()).is_err() {
                            return;
                        }
                        let _ = stream.flush();
                        std::thread::sleep(Duration::from_millis(60));
                        if stream.write_all(tail_arc.as_bytes()).is_err() {
                            return;
                        }
                        let _ = stream.flush();
                    }
                    "/style.css" => {
                        std::thread::sleep(Duration::from_millis(60));
                        let body = "body { color: rgb(1, 2, 3); }";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n{body}",
                            body.len()
                        );
                        if stream.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                    }
                    "/app.js" => {
                        std::thread::sleep(Duration::from_millis(60));
                        let body = "globalThis.__app = 1;";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n{body}",
                            body.len()
                        );
                        if stream.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                    }
                    _ => {
                        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                        if stream.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });

    struct LoadFlag(Cell<bool>);
    impl PageObserver for LoadFlag {
        fn on_page_event(&self, _: PageId, event: &PageEvent) {
            if matches!(event, PageEvent::FrameLoaded { .. }) {
                self.0.set(true);
            }
        }
    }

    let mut t = new_browser_thread();
    let flag = Rc::new(LoadFlag(Cell::new(false)));
    t.browser.set_observer(Some(flag.clone()));
    let client = pyro_net::NetClient::new(pyro_net::NetConfig::default()).unwrap();
    t.browser.set_loader(Some(Rc::new(NetLoader::new(client))));
    let page = t.browser.create_page().unwrap();
    settle(&mut t);

    let url = format!("{origin}/");
    let start = Instant::now();
    for _ in 0..5 {
        flag.0.set(false);
        t.browser.navigate(page, NavigateOpts::address_bar(&url)).unwrap();
        t.run_until(Some(Instant::now() + Duration::from_secs(5)), |_| flag.0.get());
        assert!(flag.0.get(), "streaming page failed to load");
        assert_eq!(eval(&main_realm(&t, page), "String(globalThis.__app)"), "1");
    }
    start.elapsed()
}

/// #5b: 150 sequential StaticLoader navigations to a 64 KB HTML page with 4 subresources.
fn bench_5b_static_loader_navigations() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    let png = png_bytes(8, 8);
    let mut html = String::with_capacity(70_000);
    html.push_str("<!doctype html><html><head><link rel='stylesheet' href='/s1.css'><link rel='stylesheet' href='/s2.css'></head><body>");
    html.push_str("<img src='/i1.png'><img src='/i2.png'>");
    for i in 0..1000 {
        html.push_str(&format!("<p class='p'>Paragraph content line number {i} with some text.</p>"));
    }
    html.push_str("</body></html>");
    loader.insert("http://static.test/", "text/html", &html, Duration::ZERO);
    loader.insert("http://static.test/s1.css", "text/css", ".p { margin: 2px; }", Duration::ZERO);
    loader.insert("http://static.test/s2.css", "text/css", "body { padding: 4px; }", Duration::ZERO);
    loader.insert_bytes("http://static.test/i1.png", "image/png", &png, Duration::ZERO);
    loader.insert_bytes("http://static.test/i2.png", "image/png", &png, Duration::ZERO);
    t.browser.set_loader(Some(loader));

    let page = t.browser.create_page().unwrap();
    // Warmup
    t.browser.navigate(page, NavigateOpts::address_bar("http://static.test/")).unwrap();
    settle(&mut t);

    let start = Instant::now();
    for _ in 0..150 {
        t.browser.navigate(page, NavigateOpts::address_bar("http://static.test/")).unwrap();
        settle(&mut t);
    }
    start.elapsed()
}

/// #6a: 50 child-frame navigation commits (10 iframes x 5 rounds).
fn bench_6a_child_frame_nav_commits() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://site.test/", "text/html", "<!doctype html><body></body>", Duration::ZERO);
    for r in 0..5 {
        loader.insert(
            &format!("http://site.test/r{r}.html"),
            "text/html",
            &format!("<!doctype html><body><p>round {r}</p><script>globalThis.r = {r};</script></body>"),
            Duration::ZERO,
        );
    }
    t.browser.set_loader(Some(loader));

    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("http://site.test/")).unwrap();
    settle(&mut t);
    let realm = main_realm(&t, page);
    eval(
        &realm,
        r#"
        globalThis.__ifs = [];
        for (let i = 0; i < 10; i++) {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            __ifs.push(f);
        }
        "#,
    );
    settle(&mut t);

    let start = Instant::now();
    for r in 0..5 {
        eval(
            &realm,
            &format!("for (const f of __ifs) f.src = 'http://site.test/r{r}.html';"),
        );
        settle(&mut t);
    }
    start.elapsed()
}

/// #6b: 500 calls to Page::update_frame_documents() with 12 child frames (~12 KB HTML + style each).
fn bench_6b_update_frame_documents() -> Duration {
    let mut t = new_browser_thread();
    let loader = Rc::new(StaticLoader::default());
    let mut child_html = String::from("<!doctype html><html><head><style>.c { color: navy; padding: 2px; }</style></head><body>");
    for i in 0..200 {
        child_html.push_str(&format!("<div class='c'>child row {i} payload text here</div>"));
    }
    child_html.push_str("</body></html>");
    let mut parent_html = String::from("<!doctype html><body>");
    for i in 0..12 {
        parent_html.push_str(&format!("<iframe id='f{i}' src='http://docs.test/c{i}.html'></iframe>"));
        loader.insert(&format!("http://docs.test/c{i}.html"), "text/html", &child_html, Duration::ZERO);
    }
    parent_html.push_str("</body>");
    loader.insert("http://docs.test/", "text/html", &parent_html, Duration::ZERO);
    t.browser.set_loader(Some(loader));

    let page = t.browser.create_page().unwrap();
    t.browser.navigate(page, NavigateOpts::address_bar("http://docs.test/")).unwrap();
    settle(&mut t);
    let realm = main_realm(&t, page);

    // Prime snapshot cache once
    let _ = t.browser.page(page).unwrap().update_frame_documents();

    let start = Instant::now();
    for i in 0..500 {
        if i % 10 == 0 {
            eval(&realm, &format!("document.getElementById('f0').contentDocument.body.firstChild.textContent = 'tick {i}';"));
        }
        let _ = t.browser.page(page).unwrap().update_frame_documents();
    }
    start.elapsed()
}

fn main() {
    let cases: &[(&str, fn() -> Duration)] = &[
        ("1_iframe_tree_attach_detach", bench_1_iframe_tree),
        ("2a_cross_origin_iframes_50x3", bench_2a_cross_origin_iframes),
        ("2b_cross_origin_shield_25x3", bench_2b_cross_origin_shield_handed),
        ("3_checkpoint_idle_1500_timers", bench_3_checkpoint_idle_pages),
        ("4_css_bg_images_4k_dom_x3", bench_4_css_bg_images_large_dom),
        ("5a_streaming_content_len_5x", bench_5a_streaming_content_length_html),
        ("5b_static_loader_nav_150x", bench_5b_static_loader_navigations),
        ("6a_child_frame_commits_50x", bench_6a_child_frame_nav_commits),
        ("6b_update_frame_docs_500x", bench_6b_update_frame_documents),
    ];

    println!("{:<34} {:>12}", "BENCHMARK", "ELAPSED_MS");
    println!("{}", "-".repeat(48));
    for (name, f) in cases {
        let d = f();
        println!("{:<34} {:>10.2} ms", name, d.as_secs_f64() * 1000.0);
    }
}
