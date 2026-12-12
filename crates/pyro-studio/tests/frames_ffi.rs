//! What the Swift shell does, through the FFI objects: `Studio` and `States` over one canvas with
//! a Live frame and a State frame. Select (hit test), inspect and edit work on the State frame
//! with no call beyond what the Live frame takes; Before pixels of both kinds are held; Reset to
//! state brings the pending overrides back through `edit_maintain`.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pyro_studio::ffi::{FrameInfo, FrameListener, Studio, ViewMode};
use pyro_studio::frames::Remotes;
use pyro_studio::states::server::find_pyro;
use pyro_studio::states_ffi::States;

const PAGE: &str = r#"<!doctype html><html><head><meta charset=utf-8><title>t</title>
<style>body{margin:0;font-family:sans-serif}.card{margin:10px 20px;padding:8px;width:300px;height:80px;background:#369}.card:hover{background:rgb(200,30,30)}</style></head>
<body><div class="card" id="c1" tabindex="0"><h1 style="margin:0">Title</h1></div><p class="note">Note</p></body></html>"#;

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

#[derive(Default)]
struct Listener {
    frames: AtomicU32,
    loaded: AtomicU32,
}
impl FrameListener for Listener {
    fn frame(&self, _: FrameInfo) {
        self.frames.fetch_add(1, Ordering::Relaxed);
    }
    fn frames_done(&self) {}
    fn loaded(&self, _: u32, ok: bool) {
        if ok {
            self.loaded.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn select_inspect_and_edit_work_on_state_frames_through_the_ffi() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary");
        return;
    };
    let url = serve_app();
    let worktree = std::env::temp_dir().join(format!("pyro-frames-ffi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&worktree);
    std::fs::create_dir_all(&worktree).unwrap();

    let listener = Arc::new(Listener::default());
    let studio = Studio::with_remotes(listener.clone(), Remotes::new()).unwrap();
    let states = States::new_attached(worktree.to_string_lossy().into_owned(), Some(bin.to_string_lossy().into_owned()), listener.clone(), studio.clone());

    let live = studio.open(url.clone(), 600, 400, 1.0, false).unwrap();
    states.set_app_url(Some(url));
    states.create_state("Home".into(), None).unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&states.get_state("home".into()).unwrap()).unwrap();
    json["route"] = "/".into();
    states.update_state(json.to_string()).unwrap();
    let built = states.materialize(vec![]);
    assert!(built.iter().all(|s| format!("{:?}", s.phase) == "Ready"), "{built:?}");
    let state = 100;
    states.open_frame(state, "home".into(), 600, 400, 1.0, false, 0.0).unwrap();
    wait("both frames", || listener.loaded.load(Ordering::Relaxed) >= 1 && listener.frames.load(Ordering::Relaxed) >= 2);
    std::thread::sleep(Duration::from_millis(400));

    // Select and inspect, with the State frame's id like the Live frame's.
    for f in [live, state] {
        let hit = studio.hit_test(f, 100.0, 90.0).unwrap_or_else(|| panic!("no hit in frame {f}"));
        assert_eq!((hit.tag.as_str(), hit.id.as_str()), ("div", "c1"), "frame {f}");
        let layers = studio.layers(f).unwrap();
        assert!(layers.iter().any(|l| l.id == "c1"), "frame {f}");
        let i = studio.inspect(f, hit.path.clone()).unwrap();
        assert_eq!(i.padding.left, 8.0, "frame {f}");
        assert!(i.rules.iter().any(|r| r.selector == ".card"), "frame {f}");
        assert_eq!(studio.rect(f, hit.path.clone()).unwrap().width, hit.width);
        assert!(studio.generation(f).is_some());
    }

    // An edit made with the State frame selected lands in both frames, and both keep a "before".
    let r = studio.edit_style(state, vec![vec![1, 0]], "background-color".into(), "rgb(255, 0, 0)".into(), false).unwrap();
    assert_eq!((r.applied, r.missing, r.changes), (2, 0, 1), "one element in each of the two frames");
    for f in [live, state] {
        assert_eq!(studio.eval(f, "document.getElementById('c1').style.backgroundColor".into()).unwrap(), "\"rgb(255, 0, 0)\"", "frame {f}");
    }
    let mut before: Vec<u32> = studio.edit_before().into_iter().map(|b| b.frame).collect();
    before.sort_unstable();
    assert_eq!(before, vec![live, state], "Split has the before pixels of both kinds");
    assert!(studio.edit_before().iter().all(|b| b.surface != 0));
    studio.edit_view(ViewMode::Before).unwrap();
    assert_eq!(studio.eval(state, "document.getElementById('c1').style.backgroundColor".into()).unwrap(), "\"\"");
    studio.edit_view(ViewMode::After).unwrap();
    // Forced hover and dark on the State frame.
    assert!(studio.edit_force(state, vec![1, 0], pyro_studio::ffi::StateForce::Hover));
    assert_eq!(studio.eval(state, "document.getElementById('c1').matches(':hover')".into()).unwrap(), "true");
    studio.edit_dark(state, Some(true));
    assert_eq!(studio.eval(state, "matchMedia('(prefers-color-scheme: dark)').matches".into()).unwrap(), "true");
    studio.edit_dark(state, None);
    studio.edit_force(state, vec![1, 0], pyro_studio::ffi::StateForce::None);
    // set_style reaches both kinds.
    assert_eq!(studio.set_style(vec![live, state], vec![1, 1], "color".into(), "rgb(0, 128, 0)".into()), 2);

    // Reset to state: the fork has none of the overrides; `edit_maintain` puts them back.
    states.reset_frame(state).unwrap();
    wait("the overrides to come back", || {
        studio.edit_maintain();
        studio.eval(state, "document.getElementById('c1').style.backgroundColor".into()).is_ok_and(|v| v == "\"rgb(255, 0, 0)\"")
    });
    // Undo and clear take the State frame's pending changes off too.
    studio.edit_undo().unwrap();
    assert_eq!(studio.eval(state, "document.getElementById('c1').style.backgroundColor".into()).unwrap(), "\"\"");
    studio.edit_redo().unwrap();
    studio.edit_clear().unwrap();
    assert!(studio.edit_before().is_empty());
    assert_eq!(studio.eval(state, "document.getElementById('c1').getAttribute('style')".into()).unwrap(), "null");
    states.shutdown();
    let _ = std::fs::remove_dir_all(&worktree);
}
