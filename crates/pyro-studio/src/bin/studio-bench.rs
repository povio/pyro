//! Headless measurements for the engine spike: `studio-bench <url> [out-dir]`.
//! Opens the URL in three frames (phone, tablet, desktop), then times hit tests, a style edit
//! to pixels on all three frames, and frames after pointer moves.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Mouse, Sink};

#[derive(Default)]
struct Seen {
    updates: Vec<(Instant, FrameUpdate)>,
    last: HashMap<FrameId, (u32, u32, Vec<u8>)>,
    loaded: HashMap<FrameId, bool>,
}

#[derive(Clone, Default)]
struct Collect(Arc<(Mutex<Seen>, Condvar)>);

impl Sink for Collect {
    fn frame(&self, update: &FrameUpdate, rgba: &[u8]) {
        let mut s = self.0 .0.lock().unwrap();
        s.updates.push((Instant::now(), update.clone()));
        s.last.insert(update.frame, (update.width, update.height, rgba.to_vec()));
        self.0 .1.notify_all();
    }
    fn loaded(&self, frame: FrameId, ok: bool) {
        self.0 .0.lock().unwrap().loaded.insert(frame, ok);
        self.0 .1.notify_all();
    }
}

impl Collect {
    /// Waits until `done` holds or `timeout` passes; whether it held.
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
    /// Waits until no frame arrived for `quiet`.
    fn settle(&self, quiet: Duration, timeout: Duration) {
        let end = Instant::now() + timeout;
        loop {
            let n = self.0 .0.lock().unwrap().updates.len();
            std::thread::sleep(quiet);
            if self.0 .0.lock().unwrap().updates.len() == n || Instant::now() >= end {
                return;
            }
        }
    }
    fn count(&self) -> usize {
        self.0 .0.lock().unwrap().updates.len()
    }
}

fn stats(name: &str, unit: &str, mut v: Vec<f64>) {
    if v.is_empty() {
        println!("{name:<44} no samples");
        return;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    println!(
        "{name:<44} n={:<4} p50 {:>8.3} {unit}   p95 {:>8.3} {unit}   max {:>8.3} {unit}",
        v.len(),
        p(0.5),
        p(0.95),
        v[v.len() - 1]
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("usage: studio-bench <url> [out-dir]");
    let out = args.next();
    let scale: f64 = std::env::var("SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(2.0);
    let sink = Collect::default();
    let t0 = Instant::now();
    let engine = Engine::start(Box::new(sink.clone())).expect("engine");
    println!("engine start                                 {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);

    let all = [("phone", 390, 844, true), ("tablet", 820, 1180, true), ("desktop", 1280, 900, false)];
    let only: Option<usize> = std::env::var("ONLY").ok().and_then(|s| s.parse().ok());
    let sizes: Vec<_> = match only {
        Some(i) => vec![all[i]; 3],
        None => all.to_vec(),
    };
    let t0 = Instant::now();
    let frames: Vec<FrameId> = sizes
        .iter()
        .map(|&(_, width, height, mobile)| {
            engine.open(FrameSpec { url: url.clone(), width, height, scale, mobile }).expect("open")
        })
        .collect();
    let loaded = sink.wait(Duration::from_secs(30), |s| frames.iter().all(|f| s.loaded.contains_key(f)));
    println!("3 frames loaded: {loaded}                        {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
    sink.settle(Duration::from_millis(700), Duration::from_secs(15));
    println!("first paints settled                         {:.1} ms, {} frames rendered", t0.elapsed().as_secs_f64() * 1000.0, sink.count());
    {
        let s = sink.0 .0.lock().unwrap();
        for (i, f) in frames.iter().enumerate() {
            let full: Vec<f64> = s.updates.iter().filter(|(_, u)| u.frame == *f && u.full).map(|(_, u)| u.paint_ms + u.raster_ms).collect();
            if let Some((w, h, _)) = s.last.get(f) {
                println!("  {:<8} {}x{} device px, ok={:?}", sizes[i].0, w, h, s.loaded.get(f));
            }
            drop(full);
        }
    }

    // Hit tests at a grid of points of each frame.
    let mut hit_us = Vec::new();
    let mut target = None;
    for (i, &f) in frames.iter().enumerate() {
        let (_, w, h, _) = sizes[i];
        for gy in 1..10 {
            for gx in 1..10 {
                let (x, y) = (f64::from(w) * f64::from(gx) / 10.0, f64::from(h) * f64::from(gy) / 10.0);
                let t = Instant::now();
                let hit = engine.hit_test(f, x, y);
                hit_us.push(t.elapsed().as_secs_f64() * 1e6);
                if i == 2 && target.is_none() {
                    // Something small with text: a good edit target.
                    target = hit.filter(|h| h.rect.2 < 400.0 && h.rect.3 < 120.0 && h.rect.2 > 20.0);
                }
            }
        }
    }
    stats("hit test (round trip from another thread)", "us", hit_us);
    let Some(target) = target else {
        println!("no edit target found");
        return;
    };
    println!("edit target: <{}> class=\"{}\" rect={:?} path={:?} src={:?}", target.tag, target.classes, target.rect, target.path, target.source);

    // A style edit on all three frames, to pixels on all three.
    let colors = ["rgb(220, 31, 38)", "rgb(20, 110, 220)", "rgb(16, 150, 90)", "rgb(240, 170, 0)"];
    let mut all3 = Vec::new();
    let mut per_frame: Vec<Vec<f64>> = vec![Vec::new(); 3];
    let mut paint: Vec<Vec<f64>> = vec![Vec::new(); 3];
    let mut raster: Vec<Vec<f64>> = vec![Vec::new(); 3];
    let mut tiles = 0;
    let mut fulls = 0;
    for round in 0..40 {
        let before = sink.count();
        let t = Instant::now();
        let n = match std::env::var("EDIT").as_deref() {
            Ok("text") => {
                let src = format!(
                    "(function(p){{let e=document.documentElement;for(const i of p){{e=e.children[i]}}e.firstChild.data='Edit {round}';return 1}})({:?})",
                    target.path
                );
                frames.iter().filter(|f| engine.eval(**f, src.clone()).is_ok()).count() as u32
            }
            Ok("class") => {
                let src = format!(
                    "(function(p){{let e=document.documentElement;for(const i of p){{e=e.children[i]}}e.classList.toggle('underline');return 1}})({:?})",
                    target.path
                );
                frames.iter().filter(|f| engine.eval(**f, src.clone()).is_ok()).count() as u32
            }
            // A change of the layout: every frame is a whole repaint.
            Ok("layout") => engine.set_style(frames.clone(), target.path.clone(), "padding-top".into(), format!("{}px", 4 + round % 4 * 6)),
            _ => engine.set_style(frames.clone(), target.path.clone(), "background-color".into(), colors[round % colors.len()].into()),
        };
        let got = sink.wait(Duration::from_secs(5), |s| {
            frames.iter().all(|f| s.updates[before..].iter().any(|(_, u)| u.frame == *f))
        });
        if !got {
            println!("round {round}: edit reached {n} frames, pixels did not arrive on all in 5 s");
            continue;
        }
        let s = sink.0 .0.lock().unwrap();
        let mut last = t;
        for (i, f) in frames.iter().enumerate() {
            let (at, u) = s.updates[before..].iter().find(|(_, u)| u.frame == *f).unwrap();
            last = last.max(*at);
            per_frame[i].push(at.duration_since(t).as_secs_f64() * 1000.0);
            paint[i].push(u.paint_ms);
            raster[i].push(u.raster_ms);
            if u.full {
                fulls += 1;
            } else {
                tiles += 1;
            }
        }
        all3.push(last.duration_since(t).as_secs_f64() * 1000.0);
        drop(s);
        sink.settle(Duration::from_millis(30), Duration::from_millis(300));
        // As the app does for its selection outline: where the element is now, in every frame.
        if std::env::var_os("RECT").is_some() {
            for &f in &frames {
                let _ = engine.rect(f, target.path.clone());
            }
        }
        // As a person edits: with a pause between two edits (`GAP_MS`).
        if let Some(gap) = std::env::var("GAP_MS").ok().and_then(|s| s.parse().ok()) {
            std::thread::sleep(Duration::from_millis(gap));
        }
    }
    println!("style edit: {tiles} dirty-tile frames, {fulls} full frames");
    // Dirty tiles against a full repaint of the same state (a resize by a pixel and back).
    if std::env::var_os("VERIFY").is_some() {
        for (i, &f) in frames.iter().enumerate() {
            let (_, w, h, _) = sizes[i];
            let tiled = sink.0 .0.lock().unwrap().last.get(&f).cloned().unwrap();
            for width in [w + 1, w] {
                let before = sink.count();
                engine.resize(f, width, h, scale);
                sink.wait(Duration::from_secs(5), |s| s.updates[before..].iter().any(|(_, u)| u.frame == f));
                sink.settle(Duration::from_millis(100), Duration::from_secs(2));
            }
            let full = sink.0 .0.lock().unwrap().last.get(&f).cloned().unwrap();
            let differ = tiled.2.chunks(4).zip(full.2.chunks(4)).filter(|(a, b)| a != b).count();
            println!("verify {}: {}x{} vs {}x{}, {} px differ", sizes[i].0, tiled.0, tiled.1, full.0, full.1, differ);
        }
    }
    stats("style edit -> pixels, all 3 frames", "ms", all3);
    for i in 0..3 {
        stats(&format!("  {}: edit -> pixels", sizes[i].0), "ms", per_frame[i].clone());
        stats(&format!("  {}: paint", sizes[i].0), "ms", paint[i].clone());
        stats(&format!("  {}: raster", sizes[i].0), "ms", raster[i].clone());
    }

    // Pointer moves over the desktop frame: frames that hover causes.
    let before = sink.count();
    let (_, w, h, _) = sizes[2];
    for k in 0..60 {
        let x = f64::from(w) * (0.1 + 0.8 * f64::from(k) / 60.0);
        engine.mouse(frames[2], Mouse::Move, x, f64::from(h) * 0.3, 0.0, 0.0);
        std::thread::sleep(Duration::from_millis(16));
    }
    sink.settle(Duration::from_millis(100), Duration::from_secs(2));
    {
        let s = sink.0 .0.lock().unwrap();
        let hover: Vec<&FrameUpdate> = s.updates[before..].iter().map(|(_, u)| u).collect();
        println!("60 pointer moves caused {} frames ({} full)", hover.len(), hover.iter().filter(|u| u.full).count());
        stats("  pointer move -> pixels", "ms", hover.iter().filter_map(|u| u.since_cause_ms).collect());
        stats("  frame cost (paint + raster)", "ms", hover.iter().map(|u| u.paint_ms + u.raster_ms).collect());
    }

    // A full repaint of each frame (resize by one pixel and back).
    if let Some(dir) = out {
        std::fs::create_dir_all(&dir).unwrap();
        let s = sink.0 .0.lock().unwrap();
        for (i, f) in frames.iter().enumerate() {
            if let Some((w, h, data)) = s.last.get(f) {
                let png = pyro_render::encode_png(&pyro_render::RgbaImage { width: *w, height: *h, data: data.clone() });
                let path = format!("{dir}/{}.png", sizes[i].0);
                std::fs::write(&path, png).unwrap();
                println!("wrote {path}");
            }
        }
    }
    {
        let s = sink.0 .0.lock().unwrap();
        for (i, f) in frames.iter().enumerate() {
            let full: Vec<f64> = s.updates.iter().filter(|(_, u)| u.frame == *f && u.full).map(|(_, u)| u.paint_ms + u.raster_ms).collect();
            stats(&format!("full frame cost, {}", sizes[i].0), "ms", full);
        }
    }
}
