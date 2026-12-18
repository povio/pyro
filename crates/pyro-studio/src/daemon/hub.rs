//! The engine's sink, one shadow copy of each frame's pixels, and the per-connection send state.
//!
//! Copy count of a pixel's way out: raster buffer -> shadow (damage rows only, on the browser
//! thread) -> message buffer (raw: that is the only other copy; others: a tight tile copy and the
//! encoder's output) -> kernel socket buffer. Coalescing needs the shadow: while a client is
//! behind, only a rectangle is remembered, and the pixels are read when the send happens.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Instant;

use super::proto::{self, Encoding, MsgHeader, Rect, WS_ROOM};
use crate::engine::{FrameId, FrameUpdate, Sink};

pub struct Shadow {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// What one connection knows of one frame.
#[derive(Default)]
pub struct Sub {
    /// Damage not sent yet (device px).
    pub pending: Rect,
    pub pending_full: bool,
    pub pending_cause_us: u32,
    pub pending_tag: u32,
    pub pending_recv_to_sink_us: u32,
    /// Tag the next update of this frame carries (set by an edit/input before it runs).
    pub next_tag: u32,
    pub next_tag_at: Option<Instant>,
    pub unacked: u32,
    pub seq: u32,
    /// Damage events merged into a pending rect (or held back by the unacked limit).
    pub coalesced: u64,
    pub sent: u64,
    pub max_unacked_seen: u32,
}

pub struct ConnState {
    pub subs: HashMap<FrameId, Sub>,
    /// Text messages to send before pixels, in order.
    pub ctrl: Vec<Vec<u8>>,
    pub closed: bool,
    pub encoding: Encoding,
    pub max_unacked: u32,
    /// 0: one tile per message; else the largest tile edge in device px.
    pub tile: u32,
    /// Pick the encoding per message (`pick_encoding`) instead of using `encoding`.
    pub auto: bool,
    /// Set once the connection proved itself; events go to authed connections only.
    pub authed: bool,
    /// The frame served last: the next job starts after it, so no frame starves another.
    pub last_served: Option<FrameId>,
    pub bytes: u64,
    pub msgs: u64,
    pub encode_us: u64,
    pub write_us: u64,
    pub max_write_us: u64,
}

pub struct Conn {
    pub state: Mutex<ConnState>,
    pub cv: Condvar,
}

impl Conn {
    pub fn new(encoding: Encoding, max_unacked: u32) -> Arc<Conn> {
        Arc::new(Conn { state: Mutex::new(ConnState { subs: HashMap::new(), ctrl: Vec::new(), closed: false, encoding, max_unacked, tile: 0, auto: false, authed: false, last_served: None, bytes: 0, msgs: 0, encode_us: 0, write_us: 0, max_write_us: 0 }), cv: Condvar::new() })
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, ConnState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn send_text(&self, text: &str) {
        self.lock().ctrl.push(proto::ws_text(text));
        self.cv.notify_all();
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.cv.notify_all();
    }

    /// Adds damage to `frame`'s pending rectangle.
    fn damage(&self, frame: FrameId, rect: Rect, full: bool, cause_us: u32) {
        let mut s = self.lock();
        let Some(sub) = s.subs.get_mut(&frame) else { return };
        if !sub.pending.is_empty() || sub.unacked > 0 {
            sub.coalesced += 1;
        }
        sub.pending = sub.pending.union(rect);
        sub.pending_full |= full;
        sub.pending_cause_us = sub.pending_cause_us.max(cause_us);
        if let Some(t) = sub.next_tag_at.take() {
            sub.pending_tag = sub.next_tag;
            sub.pending_recv_to_sink_us = t.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
            sub.next_tag = 0;
        }
        drop(s);
        self.cv.notify_all();
    }

    /// The client acknowledged message `seq` of `frame`: everything up to it is presented.
    pub fn ack(&self, frame: FrameId, seq: u32) {
        let mut s = self.lock();
        if let Some(sub) = s.subs.get_mut(&frame) {
            let outstanding = sub.seq.saturating_sub(seq);
            sub.unacked = sub.unacked.min(outstanding);
        }
        drop(s);
        self.cv.notify_all();
    }

    /// A message of at most `max_unacked` unacked ones per frame is ready: takes its job.
    fn take_job(s: &mut ConnState) -> Option<Job> {
        let max = s.max_unacked.max(1);
        let (enc, tile) = (s.encoding, s.tile);
        let mut ids: Vec<FrameId> = s.subs.keys().copied().collect();
        ids.sort_unstable();
        // Round robin: start after the frame served last, so a frame that is always dirty (a
        // video, an animation) cannot starve the ones with a higher id.
        if let Some(last) = s.last_served {
            let k = ids.iter().position(|i| *i > last).unwrap_or(0);
            ids.rotate_left(k);
        }
        let auto = s.auto;
        for id in ids {
            let sub = s.subs.get_mut(&id)?;
            if !sub.pending.is_empty() && sub.unacked < max {
                let job = Job {
                    frame: id,
                    rect: std::mem::take(&mut sub.pending),
                    full: std::mem::take(&mut sub.pending_full),
                    cause_us: std::mem::take(&mut sub.pending_cause_us),
                    tag: std::mem::take(&mut sub.pending_tag),
                    recv_to_sink_us: std::mem::take(&mut sub.pending_recv_to_sink_us),
                    seq: {
                        sub.seq += 1;
                        sub.seq
                    },
                    enc,
                    auto,
                    tile,
                };
                sub.unacked += 1;
                sub.sent += 1;
                sub.max_unacked_seen = sub.max_unacked_seen.max(sub.unacked);
                s.last_served = Some(id);
                return Some(job);
            }
        }
        None
    }

    /// Blocks until there is something to write: text messages, or a pixel job. `None`: closed.
    pub fn next_work(&self) -> Option<(Vec<Vec<u8>>, Option<Job>)> {
        let mut s = self.lock();
        loop {
            if s.closed {
                return None;
            }
            let ctrl = std::mem::take(&mut s.ctrl);
            let job = Self::take_job(&mut s);
            if !ctrl.is_empty() || job.is_some() {
                return Some((ctrl, job));
            }
            s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub struct Job {
    pub frame: FrameId,
    pub rect: Rect,
    pub full: bool,
    pub cause_us: u32,
    pub tag: u32,
    pub recv_to_sink_us: u32,
    pub seq: u32,
    pub enc: Encoding,
    /// Choose per message with [`pick_encoding`]; `enc` is then ignored.
    pub auto: bool,
    pub tile: u32,
}

/// Tiles of at least this many device pixels are worth the run-length encoder's time.
pub const RLE_MIN_AREA: u32 = 64 * 64;

/// The default encoding: run-length at dpr 2 and up (the pixels are four times as many and mostly
/// flat) and for big tiles, raw below (copying beats encoding there).
pub fn pick_encoding(dpr: f64, tile_w: u32, tile_h: u32) -> Encoding {
    if dpr >= 2.0 || tile_w * tile_h >= RLE_MIN_AREA {
        Encoding::Rle
    } else {
        Encoding::Raw
    }
}

#[derive(Default)]
pub struct Hub {
    /// Device pixel ratio per frame (the encoding choice needs it).
    pub dprs: Mutex<HashMap<FrameId, f64>>,
    pub frames: Mutex<HashMap<FrameId, Shadow>>,
    conns: Mutex<Vec<Weak<Conn>>>,
    pub updates: AtomicU64,
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        Arc::default()
    }

    pub fn attach(&self, conn: &Arc<Conn>) {
        let mut c = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|w| w.strong_count() > 0);
        c.push(Arc::downgrade(conn));
    }

    pub fn detach(&self, conn: &Arc<Conn>) {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).retain(|w| w.upgrade().is_some_and(|c| !Arc::ptr_eq(&c, conn)));
    }

    fn each(&self, mut f: impl FnMut(&Arc<Conn>)) {
        let list: Vec<Arc<Conn>> = self.conns.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
        for c in &list {
            f(c);
        }
    }

    /// Sends a text message to every authenticated connection (events).
    pub fn broadcast(&self, text: &str) {
        self.each(|c| {
            if c.lock().authed {
                c.send_text(text);
            }
        });
    }

    /// Subscribes `conn` to `frame`; the whole frame is pending when a picture exists already.
    pub fn subscribe(&self, conn: &Arc<Conn>, frame: FrameId) {
        let size = self.frames.lock().unwrap_or_else(|e| e.into_inner()).get(&frame).map(|s| (s.w, s.h));
        let mut s = conn.lock();
        let sub = s.subs.entry(frame).or_default();
        if let Some((w, h)) = size {
            sub.pending = Rect { x: 0, y: 0, w, h };
            sub.pending_full = true;
        }
        drop(s);
        conn.cv.notify_all();
    }

    /// Stops sending `frame` to `conn` (an off-screen frame); a later `subscribe` sends it whole again.
    pub fn unsubscribe(&self, conn: &Arc<Conn>, frame: FrameId) -> bool {
        conn.lock().subs.remove(&frame).is_some()
    }

    pub fn forget(&self, frame: FrameId) {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).remove(&frame);
        self.dprs.lock().unwrap_or_else(|e| e.into_inner()).remove(&frame);
        self.each(|c| {
            c.lock().subs.remove(&frame);
        });
    }

    /// Builds the binary message of `job` from the shadow (`None`: the frame is gone).
    pub fn build(&self, job: &Job) -> Option<Vec<u8>> {
        let t = Instant::now();
        let frames = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        let sh = frames.get(&job.frame)?;
        let rect = job.rect.clamp(sh.w, sh.h);
        if rect.is_empty() {
            return None;
        }
        // Room for a WebSocket header in front: the frame is finished in place.
        let mut out: Vec<u8> = Vec::with_capacity(proto::HEADER_LEN + 16 + rect.w as usize * rect.h as usize * 4 + 64);
        out.resize(WS_ROOM, 0);
        proto::write_header(
            &mut out,
            &MsgHeader {
                flags: if job.full { proto::FLAG_FULL } else { 0 },
                frame: job.frame,
                seq: job.seq,
                width: sh.w,
                height: sh.h,
                tile_count: 0,
                tag: job.tag,
                cause_us: job.cause_us,
                recv_to_sink_us: job.recv_to_sink_us,
                encode_us: 0,
            },
        );
        let dpr = self.dprs.lock().unwrap_or_else(|e| e.into_inner()).get(&job.frame).copied().unwrap_or(1.0);
        let mut rects = Vec::new();
        if job.tile == 0 {
            rects.push(rect);
        } else {
            let mut y = rect.y;
            while y < rect.y + rect.h {
                let th = job.tile.min(rect.y + rect.h - y);
                let mut x = rect.x;
                while x < rect.x + rect.w {
                    let tw = job.tile.min(rect.x + rect.w - x);
                    rects.push(Rect { x, y, w: tw, h: th });
                    x += tw;
                }
                y += th;
            }
        }
        let enc_of = |r: Rect| if job.auto { pick_encoding(dpr, r.w, r.h) } else { job.enc };
        let n = rects.len() as u32;
        if rects.len() < 4 || rects.iter().all(|r| enc_of(*r) == Encoding::Raw) {
            for r in &rects {
                proto::append_tile(&mut out, enc_of(*r), &sh.rgba, sh.w, *r);
            }
        } else {
            // Encoding is the cost of a message: tiles are independent, so they run side by side
            // (each into its own buffer, joined in order).
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8).min(rects.len());
            let per = rects.len().div_ceil(workers);
            let parts: Vec<Vec<u8>> = std::thread::scope(|sc| {
                let handles: Vec<_> = rects
                    .chunks(per)
                    .map(|chunk| {
                        let (rgba, fw) = (&sh.rgba, sh.w);
                        let enc_of = &enc_of;
                        sc.spawn(move || {
                            let mut v = Vec::new();
                            for r in chunk {
                                proto::append_tile(&mut v, enc_of(*r), rgba, fw, *r);
                            }
                            v
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
            });
            for p in parts {
                out.extend_from_slice(&p);
            }
        }
        drop(frames);
        proto::patch_header(&mut out, WS_ROOM, n, t.elapsed().as_micros().min(u128::from(u32::MAX)) as u32);
        Some(out)
    }
}

pub struct HubSink(pub Arc<Hub>);

impl Sink for HubSink {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let hub = &self.0;
        hub.updates.fetch_add(1, Ordering::Relaxed);
        let (w, h) = (u.width, u.height);
        let rect = {
            let mut frames = hub.frames.lock().unwrap_or_else(|e| e.into_inner());
            let sh = frames.entry(u.frame).or_insert_with(|| Shadow { w: 0, h: 0, rgba: Vec::new() });
            let whole = u.full || sh.w != w || sh.h != h || sh.rgba.len() != rgba.len();
            if whole {
                sh.w = w;
                sh.h = h;
                sh.rgba.clear();
                sh.rgba.extend_from_slice(rgba);
                Rect { x: 0, y: 0, w, h }
            } else {
                let d = Rect { x: u.damage.0, y: u.damage.1, w: u.damage.2, h: u.damage.3 }.clamp(w, h);
                let stride = w as usize * 4;
                for y in d.y..d.y + d.h {
                    let o = y as usize * stride + d.x as usize * 4;
                    let n = d.w as usize * 4;
                    sh.rgba[o..o + n].copy_from_slice(&rgba[o..o + n]);
                }
                d
            }
        };
        let cause_us = u.since_cause_ms.map_or(0, |ms| (ms * 1000.0) as u32);
        let full = rect.w == w && rect.h == h;
        hub.each(|c| c.damage(u.frame, rect, full, cause_us));
    }

    fn loaded(&self, frame: FrameId, ok: bool) {
        let text = serde_json::json!({"type": "loaded", "frame": frame, "ok": ok}).to_string();
        self.0.each(|c| {
            if c.lock().subs.contains_key(&frame) {
                c.send_text(&text);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn job_rect(conn: &Conn) -> Option<(u32, Rect)> {
        Conn::take_job(&mut conn.lock()).map(|j| (j.seq, j.rect))
    }

    #[test]
    fn slow_client_gets_bounded_unacked_and_coalesced_damage() {
        let conn = Conn::new(Encoding::Raw, 2);
        conn.lock().subs.insert(1, Sub::default());
        conn.damage(1, Rect { x: 0, y: 0, w: 10, h: 10 }, false, 100);
        assert_eq!(job_rect(&conn), Some((1, Rect { x: 0, y: 0, w: 10, h: 10 })));
        conn.damage(1, Rect { x: 50, y: 50, w: 10, h: 10 }, false, 100);
        assert_eq!(job_rect(&conn).map(|j| j.0), Some(2));
        // The client acks nothing: 500 more damage events never produce a third message.
        for i in 0..500u32 {
            conn.damage(1, Rect { x: i, y: 5, w: 3, h: 3 }, false, 100);
            assert!(job_rect(&conn).is_none(), "a third unacked message was released");
        }
        let s = conn.lock();
        let sub = &s.subs[&1];
        assert_eq!(sub.unacked, 2);
        assert_eq!(sub.pending, Rect { x: 0, y: 5, w: 502, h: 3 }, "the damage is one rectangle, not a queue");
        assert!(sub.coalesced >= 500);
        drop(s);
        // An ack of seq 1 frees one slot; the next message carries the union and is stale-free.
        conn.ack(1, 1);
        assert_eq!(job_rect(&conn), Some((3, Rect { x: 0, y: 5, w: 502, h: 3 })));
        assert!(job_rect(&conn).is_none());
        conn.ack(1, 3);
        assert_eq!(conn.lock().subs[&1].unacked, 0);
    }

    #[test]
    fn a_busy_frame_does_not_starve_the_others() {
        // Frame 1 is dirty again after every message; 2 and 3 are dirty once. The old lowest-id-first
        // scan served frame 1 every time and 2 and 3 never.
        let conn = Conn::new(Encoding::Raw, 64);
        for f in 1..=3 {
            conn.lock().subs.insert(f, Sub::default());
        }
        let mut order = Vec::new();
        for f in 1..=3 {
            conn.damage(f, Rect { x: 0, y: 0, w: 4, h: 4 }, false, 0);
        }
        for _ in 0..3 {
            conn.damage(1, Rect { x: 0, y: 0, w: 4, h: 4 }, false, 0);
            let j = Conn::take_job(&mut conn.lock()).unwrap();
            order.push(j.frame);
        }
        assert_eq!(order, vec![1, 2, 3]);
        conn.damage(1, Rect { x: 0, y: 0, w: 4, h: 4 }, false, 0);
        assert_eq!(Conn::take_job(&mut conn.lock()).map(|j| j.frame), Some(1));
    }

    #[test]
    fn auto_encoding_is_rle_at_dpr_two_or_for_big_tiles() {
        assert_eq!(pick_encoding(2.0, 8, 8), Encoding::Rle);
        assert_eq!(pick_encoding(1.0, 256, 256), Encoding::Rle);
        assert_eq!(pick_encoding(1.0, 16, 16), Encoding::Raw);
        assert_eq!(pick_encoding(1.0, 64, 64), Encoding::Rle);
    }

    #[test]
    fn parallel_tile_encoding_matches_the_serial_message() {
        let hub = Hub::new();
        let (w, h) = (300u32, 200u32);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i % 7) as u8 * 30, (i / w) as u8, 9, 255]).collect();
        hub.frames.lock().unwrap().insert(1, Shadow { w, h, rgba: rgba.clone() });
        let job = |auto, tile| Job { frame: 1, rect: Rect { x: 0, y: 0, w, h }, full: true, cause_us: 0, tag: 0, recv_to_sink_us: 0, seq: 1, enc: Encoding::Rle, auto, tile };
        let msg = hub.build(&job(false, 64)).unwrap();
        let (hd, tiles) = proto::parse(&msg[WS_ROOM..]).unwrap();
        assert_eq!(hd.tile_count, 20);
        let mut px = vec![0u8; rgba.len()];
        for t in &tiles {
            let tile = crate::daemon::encode::rle_decode(t.payload, t.rect.w, t.rect.h).unwrap();
            for y in 0..t.rect.h as usize {
                let o = ((t.rect.y as usize + y) * w as usize + t.rect.x as usize) * 4;
                px[o..o + t.rect.w as usize * 4].copy_from_slice(&tile[y * t.rect.w as usize * 4..(y + 1) * t.rect.w as usize * 4]);
            }
        }
        assert_eq!(px, rgba, "tiles come back in order and intact");
        // Auto at dpr 1 chooses per tile: whole 64x64 tiles run-length, the narrow edge ones raw.
        let msg2 = hub.build(&job(true, 64)).unwrap();
        let (_, tiles2) = proto::parse(&msg2[WS_ROOM..]).unwrap();
        assert!(tiles2.iter().any(|t| t.enc == Encoding::Rle) && tiles2.iter().any(|t| t.enc == Encoding::Raw));
    }

    #[test]
    fn frames_do_not_block_each_other() {
        let conn = Conn::new(Encoding::Raw, 1);
        conn.lock().subs.insert(1, Sub::default());
        conn.lock().subs.insert(2, Sub::default());
        conn.damage(1, Rect { x: 0, y: 0, w: 1, h: 1 }, false, 0);
        conn.damage(2, Rect { x: 0, y: 0, w: 1, h: 1 }, false, 0);
        assert!(job_rect(&conn).is_some());
        assert!(job_rect(&conn).is_some());
        conn.damage(1, Rect { x: 1, y: 1, w: 1, h: 1 }, false, 0);
        assert!(job_rect(&conn).is_none());
    }

    #[test]
    fn next_work_wakes_on_damage_and_stops_on_close() {
        let conn = Conn::new(Encoding::Raw, 2);
        conn.lock().subs.insert(1, Sub::default());
        let c2 = conn.clone();
        let t = std::thread::spawn(move || c2.next_work().map(|(_, j)| j.map(|j| j.frame)));
        std::thread::sleep(Duration::from_millis(50));
        conn.damage(1, Rect { x: 0, y: 0, w: 2, h: 2 }, false, 0);
        assert_eq!(t.join().unwrap(), Some(Some(1)));
        let c3 = conn.clone();
        let t = std::thread::spawn(move || c3.next_work().is_none());
        std::thread::sleep(Duration::from_millis(50));
        conn.close();
        assert!(t.join().unwrap());
    }
}
