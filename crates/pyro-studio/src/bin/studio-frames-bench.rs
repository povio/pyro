//! Measurements of State frames driven by the inspector and the edit session
//! (`studio-frames-bench [app url]`, `PYRO_BIN` or a built `pyro`; `N` sets the rounds, default 60;
//! `W`, `H` the viewport, default 2560x1800). Opens three State frames of a page at once and
//! prints: hover hit-test, inspect (one CDP call), layers, and a style edit through the edit
//! session to pixels on all three frames (dirty tiles against whole viewports). Without an app URL
//! it serves a page itself.

#[cfg(not(unix))]
fn main() {
    eprintln!("studio-frames-bench needs fork mode (unix)");
}

#[cfg(unix)]
fn main() {
    bench::run();
}

#[cfg(unix)]
mod bench {
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use pyro_studio::edit::{EditIntent, EditSession, Target};
    use pyro_studio::engine::{FrameId, FrameSpec, FrameUpdate, Sink};
    use pyro_studio::frames::{Host, Remotes};
    use pyro_studio::host::FrameHost;
    use pyro_studio::inspect;
    use pyro_studio::states::server::find_pyro;
    use pyro_studio::states::{LiveFrame, Phase, StatesCore};

    const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Bench app</title>
<style>body{font:16px sans-serif;margin:16px;background:#fff;color:#111}
h1{margin:0 0 12px}
#list li{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}
.card{padding:12px;margin:8px 0;border:1px solid #ccc;border-radius:8px}
.card:hover{background:#eef}</style>
<h1>Pandas</h1><p id=lead>Edit this paragraph's colour</p><div id=cards></div><ul id=list></ul>
<script>
document.getElementById('cards').innerHTML=Array.from({length:60},(_,i)=>'<div class=card data-n='+i+'><h2>Card '+i+'</h2><p>Some text for card '+i+'</p><button>Open</button></div>').join('');
document.getElementById('list').innerHTML=Array.from({length:40},(_,i)=>'<li>Panda number '+i+'</li>').join('');
</script>"#;

    fn serve_app() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s: TcpStream = stream;
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf);
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len());
                });
            }
        });
        format!("http://127.0.0.1:{port}/")
    }

    #[derive(Clone, Default)]
    struct Collect(Arc<(Mutex<HashMap<FrameId, Vec<Instant>>>, Condvar)>);

    impl Sink for Collect {
        fn frame(&self, u: &FrameUpdate, _rgba: &[u8]) {
            self.0 .0.lock().unwrap().entry(u.frame).or_default().push(Instant::now());
            self.0 .1.notify_all();
        }
        fn loaded(&self, _: FrameId, _: bool) {}
    }

    impl Collect {
        fn count(&self, f: FrameId) -> usize {
            self.0 .0.lock().unwrap().get(&f).map_or(0, Vec::len)
        }
        /// When each of `frames` got a frame after its `from` count.
        fn after(&self, frames: &[(FrameId, usize)], within: Duration) -> Option<Vec<Instant>> {
            let end = Instant::now() + within;
            let mut g = self.0 .0.lock().unwrap();
            loop {
                let got: Vec<Option<Instant>> = frames.iter().map(|(f, from)| g.get(f).and_then(|v| v.get(*from).copied())).collect();
                if got.iter().all(Option::is_some) {
                    return Some(got.into_iter().flatten().collect());
                }
                let now = Instant::now();
                if now >= end {
                    return None;
                }
                g = self.0 .1.wait_timeout(g, end - now).unwrap().0;
            }
        }
        fn quiet(&self, f: FrameId) {
            loop {
                let n = self.count(f);
                std::thread::sleep(Duration::from_millis(150));
                if self.count(f) == n {
                    return;
                }
            }
        }
    }

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    fn stats(name: &str, mut v: Vec<f64>) {
        if v.is_empty() {
            println!("{name:<58} no samples");
            return;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        println!("{name:<58} n={:<3} p50 {:>7.2} ms   p95 {:>7.2} ms   max {:>7.2} ms", v.len(), p(0.5), p(0.95), v[v.len() - 1]);
    }

    fn uptime() -> String {
        std::process::Command::new("uptime").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default()
    }

    pub fn run() {
        let n: usize = std::env::var("N").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
        let (w, h): (u32, u32) = (std::env::var("W").ok().and_then(|s| s.parse().ok()).unwrap_or(2560), std::env::var("H").ok().and_then(|s| s.parse().ok()).unwrap_or(1800));
        let url = std::env::args().nth(1).unwrap_or_else(serve_app);
        let bin = find_pyro().expect("a pyro binary (PYRO_BIN)");
        println!("pyro: {}\napp: {url}\nviewport: {w}x{h} CSS px at scale 1, 3 State frames\nload before: {}", bin.display(), uptime());
        let worktree = std::env::temp_dir().join(format!("pyro-frames-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&worktree);
        std::fs::create_dir_all(&worktree).unwrap();
        let core = StatesCore::new(&worktree, Some(bin));
        core.set_app_url(Some(&url));
        let mut home = core.create("Home", None).unwrap();
        home.route = Some("/".into());
        core.update(home).unwrap();
        for name in ["B", "C"] {
            core.create(name, Some("home")).unwrap();
        }
        assert!(core.materialize(None).iter().all(|s| s.phase == Phase::Ready));

        let sink = Collect::default();
        let remotes = Remotes::new();
        let engine = pyro_studio::engine::Engine::start(Box::new(sink.clone())).expect("engine");
        let host = Host::new(engine, remotes);
        let mut keep: Vec<Arc<LiveFrame>> = Vec::new();
        let frames: Vec<FrameId> = [("home", 1), ("b", 2), ("c", 3)]
            .iter()
            .map(|(id, f)| {
                let spec = FrameSpec { url: String::new(), width: w, height: h, scale: 1.0, mobile: false };
                let live = Arc::new(core.open(id, spec, *f, 0.0, Box::new(sink.clone())).expect("open"));
                host.remotes.register(*f, live.clone(), None);
                keep.push(live);
                *f
            })
            .collect();
        for &f in &frames {
            while host.query(f, "document.querySelectorAll('#list li').length".into()).unwrap() == "0" {
                std::thread::sleep(Duration::from_millis(20));
            }
            sink.quiet(f);
        }
        let f0 = frames[0];

        // Hover hit-test: what the canvas asks on each pointer move in Select mode.
        let mut hits = Vec::new();
        for i in 0..n * 5 {
            let (x, y) = (40.0 + (i * 37 % 2400) as f64, 40.0 + (i * 53 % 1700) as f64);
            let t = Instant::now();
            let hit = host.hit_test(f0, x, y);
            hits.push(ms(t.elapsed()));
            assert!(hit.is_some());
        }
        stats("hover hit-test, one State frame (elementFromPoint)", hits);

        // Inspect: one CDP call.
        let card = host.hit_test(f0, 100.0, 200.0).expect("a card").path;
        let mut ins = Vec::new();
        let mut lay = Vec::new();
        for _ in 0..n {
            let t = Instant::now();
            inspect::inspect(&host, f0, &card).unwrap();
            ins.push(ms(t.elapsed()));
            let t = Instant::now();
            inspect::layers(&host, f0).unwrap();
            lay.push(ms(t.elapsed()));
        }
        stats("inspect (box model, computed, matched rules)", ins);
        stats("layers (element tree)", lay);
        let mut rs = Vec::new();
        for _ in 0..n {
            let t = Instant::now();
            inspect::rects(&host, f0, &[card.clone(), vec![1, 0], vec![1, 1]]).unwrap();
            rs.push(ms(t.elapsed()));
        }
        stats("rects (3 elements)", rs);

        // Style edits through the edit session, to pixels on every frame of the set.
        let edit_rounds = |set_name: &str, frames: &[FrameId]| {
            let f0 = frames[0];
            for (label, property, path) in [("text colour (h1, expect dirty tiles)", "color", vec![1u32, 0]), ("background of a card", "background-color", card.clone())] {
                let mut s = EditSession::new(frames.to_vec());
                let t = Target::locate(&host, f0, &path, None).unwrap();
                let before: Vec<_> = frames.iter().map(|f| host.render_stats(*f).unwrap_or_default()).collect();
                let mut all = Vec::new();
                let mut per: Vec<Vec<f64>> = vec![Vec::new(); frames.len()];
                for i in 0..n {
                    let from: Vec<(FrameId, usize)> = frames.iter().map(|f| (*f, sink.count(*f))).collect();
                    let value = format!("rgb({}, {}, {})", 20 + i % 200, 80, 120);
                    let t0 = Instant::now();
                    s.apply(&host, vec![EditIntent::SetStyle { target: t.clone(), property: property.into(), value }], true).unwrap();
                    let Some(at) = sink.after(&from, Duration::from_secs(5)) else {
                        println!("round {i}: pixels did not arrive on all frames in 5 s");
                        continue;
                    };
                    for (k, a) in at.iter().enumerate() {
                        per[k].push(ms(a.duration_since(t0)));
                    }
                    all.push(ms(at.iter().max().unwrap().duration_since(t0)));
                    // As a person edits: a pause between two edits.
                    std::thread::sleep(Duration::from_millis(60));
                }
                let after: Vec<_> = frames.iter().map(|f| host.render_stats(*f).unwrap_or_default()).collect();
                let tiles: u64 = after.iter().zip(&before).map(|(a, b)| a.tiles - b.tiles).sum();
                let fulls: u64 = after.iter().zip(&before).map(|(a, b)| a.fulls - b.fulls).sum();
                stats(&format!("{set_name}: style edit -> pixels: {label}"), all);
                if frames.len() > 1 {
                    for (k, v) in per.into_iter().enumerate() {
                        stats(&format!("   frame {}", k + 1), v);
                    }
                }
                println!("   frames painted: {tiles} dirty tiles, {fulls} whole viewports");
                s.clear(&host).unwrap();
                for &f in frames {
                    sink.quiet(f);
                }
            }
        };
        edit_rounds("3 State frames", &frames);
        // The same edits on one Live frame (in this process), for reference.
        let live_before = sink.0 .0.lock().unwrap().len();
        let live = host.engine.open(FrameSpec { url: url.clone(), width: w, height: h, scale: 1.0, mobile: false }).expect("live frame");
        let _ = live_before;
        while host.query(live, "document.querySelectorAll('#list li').length".into()).map_or(true, |v| v == "0") {
            std::thread::sleep(Duration::from_millis(20));
        }
        sink.quiet(live);
        edit_rounds("1 Live frame", &[live]);
        println!("load after: {}", uptime());
        drop(keep);
        host.remotes.clear();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&worktree);
    }
}
