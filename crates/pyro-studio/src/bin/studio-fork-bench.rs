//! Measurements of forked frames over shared memory: `studio-fork-bench <pyro binary> [app url]`.
//! Materializes a base State (the app booted) and a derived State (a project opened), then
//! times, at device scale 2 for phone, tablet and desktop: opening a State to its first pixels
//! (one frame, and three at once), a style edit to pixels, and frames per second while the page
//! changes every frame. `N` sets the rounds (default 30).

#[cfg(not(unix))]
fn main() {
    eprintln!("studio-fork-bench needs fork mode (unix)");
}

#[cfg(unix)]
fn main() {
    bench::run();
}

#[cfg(unix)]
mod bench {
    use std::path::Path;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use pyro_studio::engine::{FrameId, FrameSpec, FrameUpdate, Sink};
    use pyro_studio::remote::{RemoteFrame, Server};
    use serde_json::json;

    #[derive(Default)]
    struct Seen {
        updates: Vec<(Instant, FrameUpdate)>,
        /// A checksum of each frame's pixels as read from the mapping (the read is part of the cost).
        sums: Vec<u64>,
        /// The fork's copy of each frame into the file (inside `FrameUpdate::raster_ms`).
        copy_ms: Vec<f64>,
    }

    #[derive(Clone, Default)]
    struct Collect(Arc<(Mutex<Seen>, Condvar)>);

    impl Sink for Collect {
        fn frame(&self, update: &FrameUpdate, rgba: &[u8]) {
            // What a canvas does with a frame: reads the damaged rows.
            let (x, y, w, h) = update.damage;
            let stride = update.width as usize * 4;
            let mut sum = 0u64;
            for row in y as usize..(y + h) as usize {
                let at = row * stride + x as usize * 4;
                sum = rgba[at..at + w as usize * 4].chunks_exact(8).fold(sum, |s, c| {
                    s.wrapping_mul(31).wrapping_add(u64::from_le_bytes(c.try_into().unwrap()))
                });
            }
            let mut s = self.0 .0.lock().unwrap();
            s.updates.push((Instant::now(), update.clone()));
            s.sums.push(sum);
            s.copy_ms.push(pyro_studio::remote::last_copy_ms(update.frame));
            self.0 .1.notify_all();
        }
        fn loaded(&self, _frame: FrameId, _ok: bool) {}
    }

    impl Collect {
        fn wait(&self, timeout: Duration, mut done: impl FnMut(&Seen) -> bool) -> bool {
            let end = Instant::now() + timeout;
            let mut s = self.0 .0.lock().unwrap();
            loop {
                if done(&s) {
                    return true;
                }
                let now = Instant::now();
                if now >= end {
                    return false;
                }
                s = self.0 .1.wait_timeout(s, end - now).unwrap().0;
            }
        }
        fn settle(&self, quiet: Duration, timeout: Duration) {
            let end = Instant::now() + timeout;
            loop {
                let n = self.count();
                std::thread::sleep(quiet);
                if self.count() == n || Instant::now() >= end {
                    return;
                }
            }
        }
        fn count(&self) -> usize {
            self.0 .0.lock().unwrap().updates.len()
        }
        /// When `frame`'s first update from `from` on arrived, and the update.
        /// (and the fork's copy time of that update, which `raster_ms` has folded in).
        fn first(&self, from: usize, frame: FrameId) -> Option<(Instant, FrameUpdate, f64)> {
            let s = self.0 .0.lock().unwrap();
            let at = s.updates[from..].iter().position(|(_, u)| u.frame == frame)? + from;
            Some((s.updates[at].0, s.updates[at].1.clone(), s.copy_ms[at]))
        }
    }

    /// What the fork spent on each frame, apart: its paint (the browser thread), its raster (the
    /// render thread) and its copy into the shared file.
    #[derive(Default)]
    struct Parts {
        paint: Vec<f64>,
        raster: Vec<f64>,
        copy: Vec<f64>,
    }

    impl Parts {
        fn push(&mut self, u: &FrameUpdate, copy: f64) {
            self.paint.push(u.paint_ms);
            self.raster.push((u.raster_ms - copy).max(0.0));
            self.copy.push(copy);
        }
        fn print(self) {
            stats("      in the fork: paint (browser thread)", "ms", self.paint);
            stats("      in the fork: raster (render thread)", "ms", self.raster);
            stats("      in the fork: copy into the file", "ms", self.copy);
        }
    }

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    fn stats(name: &str, unit: &str, mut v: Vec<f64>) {
        if v.is_empty() {
            println!("{name:<58} no samples");
            return;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        println!(
            "{name:<58} n={:<4} p50 {:>8.2} {unit}   p95 {:>8.2} {unit}   max {:>8.2} {unit}",
            v.len(),
            p(0.5),
            p(0.95),
            v[v.len() - 1]
        );
    }

    const SIZES: [(&str, u32, u32, bool); 3] =
        [("phone", 390, 844, true), ("tablet", 820, 1180, true), ("desktop", 1280, 900, false)];

    fn spec(url: &str, i: usize) -> FrameSpec {
        let (_, width, height, mobile) = SIZES[i];
        FrameSpec { url: url.to_owned(), width, height, scale: 2.0, mobile }
    }

    pub fn run() {
        let mut args = std::env::args().skip(1);
        let bin = args.next().expect("usage: studio-fork-bench <pyro binary> [app url]");
        let url = args.next().unwrap_or_else(|| "http://127.0.0.1:5301/".into());
        let n: usize = std::env::var("N").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
        let sink = Collect::default();
        let dyn_sink = || -> Box<dyn Sink> { Box::new(sink.clone()) };

        let t = Instant::now();
        let server = Server::spawn(Path::new(&bin)).expect("server");
        println!("server up{:>60.1} ms", ms(t.elapsed()));
        let t = Instant::now();
        let base = server.register_state(&url, (1280, 900), None, json!([])).expect("base State");
        println!("base State materialized (app booted once){:>28.1} ms", ms(t.elapsed()));
        let t = Instant::now();
        let setup = json!([
            { "act": { "locator": { "text": "Acme web", "nth": 0 }, "action": "click" } },
            { "check": { "locator": { "text": "Acme web", "nth": 0 }, "assert": "visible" } },
        ]);
        let derived = server.register_state(&url, (1280, 900), Some(base), setup).expect("derived State");
        println!("derived State materialized (fork of base + its steps){:>16.1} ms", ms(t.elapsed()));

        let mut next_id: FrameId = 0;
        let mut id = || {
            next_id += 1;
            next_id
        };

        // 1. Open a State -> first pixels in the sink.
        for (state_name, state) in [("base", base), ("derived", derived)] {
            // The first open of a State's template pays for its first fork.
            let (f, before, t) = (id(), sink.count(), Instant::now());
            let frame = server.open(state, f, &spec(&url, 2), 0.0, dyn_sink()).expect("open");
            sink.wait(Duration::from_secs(20), |s| s.updates[before..].iter().any(|(_, u)| u.frame == f));
            println!("\n{state_name}: first open {:.1} ms", ms(t.elapsed()));
            drop(frame);
            for (i, size) in SIZES.iter().enumerate() {
                let (mut open, mut engine) = (Vec::new(), Parts::default());
                let mut shape = (0, 0);
                for _ in 0..n {
                    let (f, before, t) = (id(), sink.count(), Instant::now());
                    let frame = server.open(state, f, &spec(&url, i), 0.0, dyn_sink()).expect("open");
                    if sink.wait(Duration::from_secs(20), |s| s.updates[before..].iter().any(|(_, u)| u.frame == f)) {
                        let (at, u, copy) = sink.first(before, f).unwrap();
                        open.push(ms(at.duration_since(t)));
                        engine.push(&u, copy);
                        shape = (u.width, u.height);
                    }
                    drop(frame);
                }
                stats(&format!("  {state_name}: open -> pixels, {} {}x{}", size.0, shape.0, shape.1), "ms", open);
                engine.print();
            }
            // The canvas's case: one State opened in three frames at once.
            let mut all = Vec::new();
            for _ in 0..n {
                let ids = [id(), id(), id()];
                let (before, t) = (sink.count(), Instant::now());
                let frames: Vec<RemoteFrame> = std::thread::scope(|scope| {
                    let opens: Vec<_> = (0..3)
                        .map(|i| {
                            let (server, sink, spec) = (&server, dyn_sink(), spec(&url, i));
                            scope.spawn(move || server.open(state, ids[i], &spec, 0.0, sink).expect("open"))
                        })
                        .collect();
                    opens.into_iter().map(|o| o.join().unwrap()).collect()
                });
                if sink.wait(Duration::from_secs(20), |s| {
                    ids.iter().all(|f| s.updates[before..].iter().any(|(_, u)| u.frame == *f))
                }) {
                    let last = ids.iter().map(|f| sink.first(before, *f).unwrap().0).max().unwrap();
                    all.push(ms(last.duration_since(t)));
                }
                drop(frames);
                // (Lets the templates fork their spares again, as between two actions of a person.)
                std::thread::sleep(Duration::from_millis(50));
            }
            stats(&format!("  {state_name}: open -> pixels in 3 frames at once"), "ms", all);
        }

        // 2. A style edit -> pixels: three frames of the derived State, kept open.
        let ids = [id(), id(), id()];
        // EDIT_STATE=base: the edits on the base State (nothing clicked, so nothing hovered).
        let edit_state = if std::env::var("EDIT_STATE").as_deref() == Ok("base") { base } else { derived };
        let frames: Vec<RemoteFrame> =
            (0..3).map(|i| server.open(edit_state, ids[i], &spec(&url, i), 0.0, dyn_sink()).expect("open")).collect();
        sink.settle(Duration::from_millis(300), Duration::from_secs(10));
        // PAUSE=1: the app's infinite animations (the overview's pulsing status icons) off, as in a
        // design tool's idle page; a page with an animation running is painted whole every frame.
        if std::env::var_os("PAUSE").is_some() {
            let off = "document.head.appendChild(Object.assign(document.createElement('style'), { textContent: '*, *::before, *::after { animation: none !important }' })); document.getAnimations().length";
            for (i, frame) in frames.iter().enumerate() {
                println!("{}animations left after PAUSE, {}: {:?}", if i == 0 { "\n" } else { "" }, SIZES[i].0, frame.eval(off));
            }
            sink.settle(Duration::from_millis(300), Duration::from_secs(5));
        }
        // The edit's target: the first heading in view (an <h1> when the State has one).
        let pick = "(() => { const h = [...document.querySelectorAll('h1,h2,h3,[role=heading]')].find((e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.bottom > 0 && r.top < innerHeight; }); window.__edit = h; return h ? `<${h.localName}> \"${h.textContent.slice(0, 40)}\" ${JSON.stringify(h.getBoundingClientRect())} page ${innerWidth}x${document.documentElement.scrollHeight}, ${document.getElementsByTagName('*').length} elements` : null })()";
        for (i, frame) in frames.iter().enumerate() {
            println!("{}style edit target, {}: {:?}", if i == 0 { "\n" } else { "" }, SIZES[i].0, frame.eval(pick));
        }
        sink.settle(Duration::from_millis(100), Duration::from_secs(2));
        let colors = ["rgb(220, 31, 38)", "rgb(20, 110, 220)", "rgb(16, 150, 90)", "rgb(240, 170, 0)"];
        // EDIT=attr: the same edit as a `style` attribute (what the in-process engine's `set_style` writes).
        let as_attr = std::env::var("EDIT").as_deref() == Ok("attr");
        let edit = |round: usize| {
            let color = colors[round % colors.len()];
            if as_attr {
                format!("window.__edit.setAttribute('style', 'background-color: {color}'); 1")
            } else {
                format!("window.__edit.style.backgroundColor = '{color}'; 1")
            }
        };
        for (i, size) in SIZES.iter().enumerate() {
            let (mut to_pixels, mut engine, mut area) = (Vec::new(), Parts::default(), Vec::new());
            let (mut tiles, mut fulls) = (0, 0);
            for round in 0..n.max(40) {
                let (before, t) = (sink.count(), Instant::now());
                frames[i].eval(&edit(round)).expect("edit");
                if !sink.wait(Duration::from_secs(5), |s| s.updates[before..].iter().any(|(_, u)| u.frame == ids[i])) {
                    println!("round {round}: no pixels in 5 s");
                    continue;
                }
                let (at, u, copy) = sink.first(before, ids[i]).unwrap();
                to_pixels.push(ms(at.duration_since(t)));
                engine.push(&u, copy);
                area.push(f64::from(u.damage.2) * f64::from(u.damage.3) * 100.0 / (f64::from(u.width) * f64::from(u.height)));
                if u.full {
                    fulls += 1;
                } else {
                    tiles += 1;
                }
                sink.settle(Duration::from_millis(15), Duration::from_millis(200));
            }
            stats(&format!("  edit -> pixels, {} ({tiles} dirty tiles, {fulls} full)", size.0), "ms", to_pixels);
            engine.print();
            stats("      damage, share of the frame", "% ", area);
        }
        let (mut all3, mut tiles, mut fulls) = (Vec::new(), 0, 0);
        for round in 0..n.max(40) {
            let src = edit(round + 1);
            let (before, t) = (sink.count(), Instant::now());
            std::thread::scope(|scope| {
                for frame in &frames {
                    let src = &src;
                    scope.spawn(move || frame.eval(src).expect("edit"));
                }
            });
            if !sink.wait(Duration::from_secs(5), |s| {
                ids.iter().all(|f| s.updates[before..].iter().any(|(_, u)| u.frame == *f))
            }) {
                println!("round {round}: pixels did not arrive on all in 5 s");
                continue;
            }
            let firsts: Vec<_> = ids.iter().map(|f| sink.first(before, *f).unwrap()).collect();
            all3.push(ms(firsts.iter().map(|(at, _, _)| *at).max().unwrap().duration_since(t)));
            fulls += firsts.iter().filter(|(_, u, _)| u.full).count();
            tiles += firsts.iter().filter(|(_, u, _)| !u.full).count();
            sink.settle(Duration::from_millis(15), Duration::from_millis(200));
        }
        stats(&format!("  edit -> pixels on all 3 frames ({tiles} dirty tiles, {fulls} full)"), "ms", all3);

        // 3. Frames per second while the page changes every frame (desktop, 2560x1800).
        // (The colours are rgb(): a CSSOM write of hsl() keeps the specified value apart from the
        // `style` attribute, which is not a change a dirty tile applies: that frame is whole.)
        // (a) The client changes the page, waits for the pixels, changes it again.
        for (what, script) in [
            ("a heading's background", "window.__edit.style.backgroundColor = `rgb(${N % 256}, 120, 200)`; 1"),
            ("the whole viewport (root background)", "document.documentElement.style.backgroundColor = `rgb(${N % 256}, 120, 200)`; document.body.style.backgroundColor = 'transparent'; 1"),
        ] {
            let (mut per_frame, mut engine) = (Vec::new(), Parts::default());
            let (mut tiles, mut fulls) = (0, 0);
            let started = Instant::now();
            let mut round = 0;
            while started.elapsed() < Duration::from_secs(3) {
                round += 1;
                let (before, t) = (sink.count(), Instant::now());
                frames[2].eval(&script.replace("N", &(round * 7 % 360).to_string())).expect("change");
                if !sink.wait(Duration::from_secs(5), |s| s.updates[before..].iter().any(|(_, u)| u.frame == ids[2])) {
                    continue;
                }
                let (at, u, copy) = sink.first(before, ids[2]).unwrap();
                per_frame.push(ms(at.duration_since(t)));
                engine.push(&u, copy);
                if u.full {
                    fulls += 1;
                } else {
                    tiles += 1;
                }
            }
            let fps = per_frame.len() as f64 / started.elapsed().as_secs_f64();
            println!("\nchanging {what} every frame, client-driven: {fps:.0} frames/s ({tiles} dirty tiles, {fulls} full)");
            stats("  change -> pixels", "ms", per_frame);
            engine.print();
            sink.settle(Duration::from_millis(50), Duration::from_millis(500));
        }
        // (b) The page changes itself on a timer; frames come as fast as they are acked.
        for (what, target) in [("a heading's background", "window.__edit"), ("the whole viewport", "document.documentElement")] {
            let start = format!(
                "window.__n = 0; window.__t = setInterval(() => {{ {target}.style.backgroundColor = `rgb(${{++window.__n * 7 % 256}}, 120, 200)` }}, 1); 1"
            );
            frames[2].eval(&start).expect("start");
            std::thread::sleep(Duration::from_millis(200));
            let (before, t) = (sink.count(), Instant::now());
            std::thread::sleep(Duration::from_secs(3));
            let took = t.elapsed().as_secs_f64();
            let (count, engine, tiles) = {
                let s = sink.0 .0.lock().unwrap();
                let mine: Vec<&FrameUpdate> = s.updates[before..].iter().map(|(_, u)| u).filter(|u| u.frame == ids[2]).collect();
                let mut engine = Parts::default();
                let copies: Vec<f64> = s.updates[before..]
                    .iter()
                    .zip(&s.copy_ms[before..])
                    .filter(|((_, u), _)| u.frame == ids[2])
                    .map(|(_, c)| *c)
                    .collect();
                for (u, c) in mine.iter().zip(copies) {
                    engine.push(u, c);
                }
                (mine.len(), engine, mine.iter().filter(|u| !u.full).count())
            };
            let ticks = frames[2].eval("clearInterval(window.__t); window.__n").ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
            println!(
                "\nchanging {what} on a 1 ms timer, page-driven: {:.0} frames/s ({tiles} dirty tiles of {count}; the timer ran {:.0}/s)",
                count as f64 / took,
                ticks / (took + 0.2)
            );
            engine.print();
            sink.settle(Duration::from_millis(50), Duration::from_millis(500));
        }
        drop(frames);
        let sums = sink.0 .0.lock().unwrap().sums.iter().fold(0u64, |a, b| a ^ b);
        println!("\n{} frames delivered (pixel checksum {sums:016x})", sink.count());
    }
}
