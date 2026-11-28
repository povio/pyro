//! getDisplayMedia(): what a capture of the page may show. The frame is made by the renderer that paints
//! `drawElementImage`. Content the page must not read back (a cross-origin no-CORS image, a cross-origin
//! frame, an origin-unclean canvas) must not reach the stream: the painter leaves it out, or, were it to report
//! the paint as tainted, the frame is opaque black (`display_pixels`, unit-tested in media_stream.rs); what
//! `:visited` would reveal must not appear at all. Each case below checks that no pixel of that content, in
//! its own colour, is in the captured frame.
use super::*;

/// A whole 2x2 opaque red PNG.
const RED_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0, 114, 182, 13, 36, 0, 0, 0,
    17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 132, 25, 96, 12, 0, 71, 202, 7, 249, 103, 89, 110, 183, 0, 0, 0, 0, 73,
    69, 78, 68, 174, 66, 96, 130,
];

/// Serves `routes` (path, content type, body) from a thread until the returned flag is set; any other path is 404.
fn serve_routes(
    routes: Vec<(&'static str, &'static str, Vec<u8>)>,
) -> (std::net::SocketAddr, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 && request.len() < 8192 => request.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let line = String::from_utf8_lossy(&request).lines().next().unwrap_or("").to_owned();
            let path = line.split(' ').nth(1).unwrap_or("/").split('?').next().unwrap_or("/").to_owned();
            let (status, kind, body) = match routes.iter().find(|(p, _, _)| *p == path) {
                Some((_, kind, body)) => ("200 OK", *kind, body.clone()),
                None => ("404 Not Found", "text/plain", b"no".to_vec()),
            };
            // (No CORS headers anywhere: whatever another origin serves is opaque to this page.)
            let head = format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (address, stop)
}

/// A trusted click: the page's transient activation, which getDisplayMedia() needs and consumes.
fn click(h: &mut Harness) {
    for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
        h.page("Input.dispatchMouseEvent", json!({"type": kind, "x": 5, "y": 5, "button": "left", "buttons": buttons, "clickCount": 1}));
    }
}

/// Captures one frame of the page (one click, one getDisplayMedia(), ImageCapture.grabFrame()), draws it to a
/// canvas and counts what it shows: "pixels,black,red,green,blue" (black: (0,0,0,255); red: (255,0,0);
/// green: (0,255,0); blue: (0,0,255)).
fn capture(h: &mut Harness) -> String {
    click(h);
    let r = h.page(
        "Runtime.evaluate",
        json!({"expression": r#"(async () => {
            const stream = await navigator.mediaDevices.getDisplayMedia({ video: true });
            const track = stream.getVideoTracks()[0];
            const bitmap = await new ImageCapture(track).grabFrame();
            track.stop();
            const canvas = document.createElement('canvas');
            canvas.width = bitmap.width; canvas.height = bitmap.height;
            const ctx = canvas.getContext('2d');
            ctx.drawImage(bitmap, 0, 0);
            const d = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
            let black = 0, red = 0, green = 0, blue = 0;
            for (let i = 0; i < d.length; i += 4) {
              if (d[i] === 0 && d[i + 1] === 0 && d[i + 2] === 0 && d[i + 3] === 255) black++;
              if (d[i] === 255 && d[i + 1] === 0 && d[i + 2] === 0) red++;
              if (d[i] === 0 && d[i + 1] === 255 && d[i + 2] === 0) green++;
              if (d[i] === 0 && d[i + 1] === 0 && d[i + 2] === 255) blue++;
            }
            return [d.length / 4, black, red, green, blue].join(',');
          })()"#, "awaitPromise": true, "returnByValue": true}),
    );
    r["result"]["result"]["value"].as_str().unwrap_or_else(|| panic!("{r}")).to_owned()
}

/// (pixels, black, red, green, blue) of a [`capture`].
fn counts(text: &str) -> (u64, u64, u64, u64, u64) {
    let n: Vec<u64> = text.split(',').map(|n| n.parse().unwrap()).collect();
    (n[0], n[1], n[2], n[3], n[4])
}

/// A same-origin page with a red block shows it; the same page with a cross-origin no-CORS image or a
/// cross-origin frame in view is captured all black (nothing, not even the red block, outlives the taint);
/// a `:visited` colour never shows.
#[test]
fn a_display_capture_is_black_where_the_page_may_not_read_back_and_never_shows_visited_colours() {
    // The embedder's switch (the picker's auto-accept); before any page exists.
    pyro_webapi::set_fake_media_devices(true);
    let (other, stop_other) = serve_routes(vec![
        ("/red.png", "image/png", RED_PNG.to_vec()),
        ("/frame.html", "text/html", b"<!doctype html><body style='margin:0;background:#00ff00'><p>other origin</p>".to_vec()),
    ]);
    let main_html = "<!doctype html><style>\
        html{min-height:100vh}body{margin:0;background:#fff;min-height:100vh}\
        #block{position:absolute;left:0;top:0;width:60px;height:60px;background:#00f}\
        a#visit{position:absolute;left:100px;top:0;display:block;width:50px;height:50px}\
        a#visit:visited{background:#0f0}\
        </style><div id=block></div><a id=visit href=''>self</a><div id=extra></div>";
    let (main, stop_main) = serve_routes(vec![("/", "text/html", main_html.as_bytes().to_vec())]);
    let mut h = Harness::new();
    h.page("Page.enable", json!({}));
    let events = h.page_with_events("Page.navigate", json!({"url": format!("http://{main}/")}));
    if !events.iter().any(|e| e["method"] == "Page.loadEventFired") {
        h.until_event(|m| m["method"] == "Page.loadEventFired");
    }

    // 1. Nothing cross-origin in view: the blue block is there, and the visited link (its own URL is visited)
    // shows no :visited colour.
    let clean = capture(&mut h);
    let (pixels, _, red, green, blue) = counts(&clean);
    assert!(pixels > 0, "{clean}");
    assert!(blue >= 3000, "the block is captured: {clean}");
    assert_eq!((red, green), (0, 0), "a :visited colour is not exposed: {clean}");

    // 2. A cross-origin no-CORS red image in view: none of its red reaches the frame (left out, or all black).
    let r = h.page(
        "Runtime.evaluate",
        json!({"expression": format!(
            "new Promise(r => {{ const i = new Image(); i.onload = r; i.onerror = r; i.style.cssText = 'position:absolute;left:200px;top:0;width:40px;height:40px'; i.src = 'http://{other}/red.png'; document.body.append(i); }})"),
            "awaitPromise": true}),
    );
    assert!(r.get("error").is_none(), "{r}");
    let tainted = capture(&mut h);
    let (pixels, black, red, green, _) = counts(&tainted);
    assert!(black == pixels || (red, green) == (0, 0), "the other origin's image is not exposed: {tainted}");

    // 3. The same for a cross-origin frame (green page) without the image.
    h.page("Runtime.evaluate", json!({"expression": "document.querySelector('img').remove(); 1", "returnByValue": true}));
    let r = h.page(
        "Runtime.evaluate",
        json!({"expression": format!(
            "new Promise(r => {{ const f = document.createElement('iframe'); f.onload = r; f.style.cssText = 'position:absolute;left:200px;top:100px;width:100px;height:100px;border:0'; f.src = 'http://{other}/frame.html'; document.body.append(f); }})"),
            "awaitPromise": true}),
    );
    assert!(r.get("error").is_none(), "{r}");
    let framed = capture(&mut h);
    let (pixels, black, red, green, _) = counts(&framed);
    assert!(black == pixels || (red, green) == (0, 0), "the other origin's frame is not exposed: {framed}");

    // 4. An origin-unclean canvas (a cross-origin image drawn on it, over a red fill): its red is not exposed.
    let r = h.page(
        "Runtime.evaluate",
        json!({"expression": format!(
            "new Promise(r => {{ const i = new Image(); i.onload = () => {{ const c = document.createElement('canvas'); c.width = 40; c.height = 40; c.style.cssText = 'position:absolute;left:400px;top:0'; const x = c.getContext('2d'); x.fillStyle = '#f00'; x.fillRect(0, 0, 40, 40); x.drawImage(i, 0, 0, 10, 10); document.body.append(c); r(); }}; i.onerror = r; i.src = 'http://{other}/red.png'; }})"),
            "awaitPromise": true}),
    );
    assert!(r.get("error").is_none(), "{r}");
    let canvas = capture(&mut h);
    let (pixels, black, red, green, _) = counts(&canvas);
    assert!(black == pixels || (red, green) == (0, 0), "an unclean canvas is not exposed: {canvas}");

    stop_other.store(true, std::sync::atomic::Ordering::Relaxed);
    stop_main.store(true, std::sync::atomic::Ordering::Relaxed);
}
