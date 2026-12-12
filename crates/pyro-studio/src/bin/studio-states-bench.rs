//! Measurements of States: `studio-states-bench [app url]` (`PYRO_BIN` or a built `pyro` next
//! to the repository's target folder; `N` sets the rounds, default 20). Without an app URL it
//! serves a small page itself. Prints the time to materialize each State (cold, then with
//! nothing changed, then after editing the base), State open -> first pixels at three
//! viewports at once (and one by one), and Reset to state -> pixels. The plan's target: a
//! State from a fork opens in under 300 ms.

#[cfg(not(unix))]
fn main() {
    eprintln!("studio-states-bench needs fork mode (unix)");
}

#[cfg(unix)]
fn main() {
    bench::run();
}

#[cfg(unix)]
mod bench {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use pyro_studio::engine::{FrameId, FrameSpec, FrameUpdate, Sink};
    use pyro_studio::states::model::*;
    use pyro_studio::states::server::find_pyro;
    use pyro_studio::states::{LiveFrame, Phase, StatesCore};

    const PAGE: &str = r#"<!doctype html><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><title>Bench app</title>
<style>body{font:16px sans-serif;margin:16px;background:#fff;color:#111}
@media (prefers-color-scheme: dark){body{background:#101820;color:#eee}}
#list li{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}</style>
<h1>Pandas</h1><div id=st>loading</div><ul id=list></ul><input id=q placeholder=Search>
<script>
fetch('/api/items').then(r=>{ if(!r.ok) throw new Error('error '+r.status); return r.json() }).then(items=>{
  document.getElementById('st').textContent = items.length+' items';
  document.getElementById('list').innerHTML = items.map(i=>'<li>'+i.name+'</li>').join('');
}).catch(e=>{ document.getElementById('st').textContent = String(e.message) });
</script>"#;

    fn serve_app() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || handle(stream));
            }
        });
        format!("http://127.0.0.1:{port}/")
    }

    fn handle(mut s: TcpStream) {
        let mut buf = [0u8; 4096];
        let n = s.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let path = req.split_whitespace().nth(1).unwrap_or("/");
        let items: Vec<String> = (0..40).map(|i| format!("{{\"name\":\"Panda number {i}\"}}")).collect();
        let (ctype, body) = if path.starts_with("/api/items") {
            ("application/json", format!("[{}]", items.join(",")))
        } else {
            ("text/html; charset=utf-8", PAGE.to_owned())
        };
        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    }

    #[derive(Clone, Default)]
    struct Collect(Arc<(Mutex<Vec<(Instant, FrameId)>>, Condvar)>);

    impl Sink for Collect {
        fn frame(&self, u: &FrameUpdate, _rgba: &[u8]) {
            self.0 .0.lock().unwrap().push((Instant::now(), u.frame));
            self.0 .1.notify_all();
        }
        fn loaded(&self, _: FrameId, _: bool) {}
    }

    impl Collect {
        fn count(&self) -> usize {
            self.0 .0.lock().unwrap().len()
        }
        /// When each of `frames` first got pixels at or after index `from`.
        fn firsts(&self, from: usize, frames: &[FrameId]) -> Option<Vec<Instant>> {
            let end = Instant::now() + Duration::from_secs(20);
            let mut g = self.0 .0.lock().unwrap();
            loop {
                let got: Vec<Option<Instant>> = frames.iter().map(|f| g[from..].iter().find(|(_, x)| x == f).map(|(t, _)| *t)).collect();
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
    }

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    fn stats(name: &str, mut v: Vec<f64>) {
        if v.is_empty() {
            println!("{name:<56} no samples");
            return;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        println!("{name:<56} n={:<3} p50 {:>7.1} ms   p95 {:>7.1} ms   max {:>7.1} ms", v.len(), p(0.5), p(0.95), v[v.len() - 1]);
    }

    fn uptime() -> String {
        std::process::Command::new("uptime").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default()
    }

    fn mock(url: &str, status: u16, json: Option<serde_json::Value>) -> Mock {
        Mock {
            matcher: MockMatch { method: Some("GET".into()), url: url.into(), regex: false },
            respond: Some(Respond { status: Some(status), json, ..Respond::default() }),
            ..Mock::default()
        }
    }

    const SIZES: [(&str, u32, u32, bool); 3] = [("phone", 390, 844, true), ("tablet", 820, 1180, true), ("desktop", 1280, 900, false)];

    pub fn run() {
        let n: usize = std::env::var("N").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        let url = std::env::args().nth(1).unwrap_or_else(serve_app);
        let bin = find_pyro().expect("a pyro binary (PYRO_BIN)");
        println!("pyro: {}\napp: {url}\nload before: {}", bin.display(), uptime());
        let worktree = std::env::temp_dir().join(format!("pyro-states-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&worktree);
        std::fs::create_dir_all(&worktree).unwrap();
        let core = StatesCore::new(&worktree, Some(bin));
        core.set_app_url(Some(&url));

        let mut home = core.create("Home", None).unwrap();
        home.route = Some("/".into());
        core.update(home).unwrap();
        let mut empty = core.create("Home, empty", Some("home")).unwrap();
        empty.network = vec![mock("/api/items", 200, Some(serde_json::json!([])))];
        core.update(empty).unwrap();
        let mut error = core.create("Home, error", Some("home")).unwrap();
        error.network = vec![mock("/api/items", 500, None)];
        core.update(error).unwrap();
        let mut dark = core.create("Home, dark, form filled", Some("home")).unwrap();
        dark.environment.color_scheme = Some("dark".into());
        dark.ui.forms.insert("#q".into(), FormValue::Text("pandas".into()));
        core.update(dark).unwrap();

        let report = |label: &str, statuses: &[pyro_studio::states::StateStatus]| {
            println!("\n{label}");
            for s in statuses {
                println!("  {:<26} {:<8} {:>8.1} ms{}{}", s.id, format!("{:?}", s.phase), s.build_ms, if s.cached { "  (cached)" } else { "" }, if s.message.is_empty() { String::new() } else { format!("  {}", s.message) });
            }
        };
        let t = Instant::now();
        let st = core.materialize(None);
        report(&format!("materialize, cold (server start + root boot + 4 States): {:.1} ms in all", ms(t.elapsed())), &st);
        assert!(st.iter().all(|s| s.phase == Phase::Ready));
        let t = Instant::now();
        let st = core.materialize(None);
        report(&format!("materialize again, nothing changed: {:.2} ms", ms(t.elapsed())), &st);
        let mut home = core.get("home").unwrap();
        home.notes = "edited".into();
        home.network = vec![mock("/api/other", 200, None)];
        core.update(home).unwrap();
        let t = Instant::now();
        let st = core.materialize(None);
        report(&format!("materialize after editing the base (it and 3 derived rebuild): {:.1} ms in all", ms(t.elapsed())), &st);

        let sink = Collect::default();
        let mut next: FrameId = 0;
        let mut id = || {
            next += 1;
            next
        };
        let spec = |i: usize| FrameSpec { url: String::new(), width: SIZES[i].1, height: SIZES[i].2, scale: 2.0, mobile: SIZES[i].3 };
        println!();
        for state in ["home", "home-empty", "home-dark-form-filled"] {
            // One page, to warm the State's template.
            let f = id();
            let before = sink.count();
            let _warm = core.open(state, spec(2), f, 0.0, Box::new(sink.clone())).unwrap();
            sink.firsts(before, &[f]).unwrap();
            drop(_warm);
            for (i, size) in SIZES.iter().enumerate() {
                let mut v = Vec::new();
                for _ in 0..n {
                    let (f, before, t) = (id(), sink.count(), Instant::now());
                    let frame = core.open(state, spec(i), f, 0.0, Box::new(sink.clone())).unwrap();
                    if let Some(at) = sink.firsts(before, &[f]) {
                        v.push(ms(at[0].duration_since(t)));
                    }
                    drop(frame);
                }
                stats(&format!("open -> pixels, {state}, {} {}x{} @2x", size.0, size.1, size.2), v);
            }
            let mut v = Vec::new();
            for _ in 0..n {
                let ids = [id(), id(), id()];
                let (before, t) = (sink.count(), Instant::now());
                let frames: Vec<LiveFrame> = std::thread::scope(|scope| {
                    let opens: Vec<_> = (0..3)
                        .map(|i| {
                            let (core, sink, spec) = (&core, sink.clone(), spec(i));
                            scope.spawn(move || core.open(state, spec, ids[i], 0.0, Box::new(sink)).unwrap())
                        })
                        .collect();
                    opens.into_iter().map(|o| o.join().unwrap()).collect()
                });
                if let Some(at) = sink.firsts(before, &ids) {
                    v.push(ms(at.into_iter().max().unwrap().duration_since(t)));
                }
                drop(frames);
                std::thread::sleep(Duration::from_millis(50));
            }
            stats(&format!("open -> pixels, {state}, 3 viewports at once"), v);
            println!();
        }

        // Reset to state: type into the page, then reset; time to the new pixels.
        for (i, size) in SIZES.iter().enumerate() {
            let f = id();
            let before = sink.count();
            let frame = core.open("home-dark-form-filled", spec(i), f, 0.0, Box::new(sink.clone())).unwrap();
            sink.firsts(before, &[f]).unwrap();
            let mut v = Vec::new();
            for _ in 0..n {
                frame.text("x").unwrap();
                std::thread::sleep(Duration::from_millis(60));
                let (before, t) = (sink.count(), Instant::now());
                frame.reset().unwrap();
                if let Some(at) = sink.firsts(before, &[f]) {
                    v.push(ms(at[0].duration_since(t)));
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            stats(&format!("reset to state -> pixels, {} {}x{} @2x", size.0, size.1, size.2), v);
        }
        println!("\nload after: {}", uptime());
        core.shutdown();
        let _ = std::fs::remove_dir_all(&worktree);
    }
}
