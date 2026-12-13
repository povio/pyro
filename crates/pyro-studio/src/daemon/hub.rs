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
        Arc::new(Conn { state: Mutex::new(ConnState { subs: HashMap::new(), ctrl: Vec::new(), closed: false, encoding, max_unacked, tile: 0, bytes: 0, msgs: 0, encode_us: 0, write_us: 0, max_write_us: 0 }), cv: Condvar::new() })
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
                    tile,
                };
                sub.unacked += 1;
                sub.sent += 1;
                sub.max_unacked_seen = sub.max_unacked_seen.max(sub.unacked);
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
    pub tile: u32,
}

#[derive(Default)]
pub struct Hub {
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

    pub fn forget(&self, frame: FrameId) {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).remove(&frame);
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
        let mut n = 0;
        if job.tile == 0 {
            proto::append_tile(&mut out, job.enc, &sh.rgba, sh.w, rect);
            n = 1;
        } else {
            let mut y = rect.y;
            while y < rect.y + rect.h {
                let th = job.tile.min(rect.y + rect.h - y);
                let mut x = rect.x;
                while x < rect.x + rect.w {
                    let tw = job.tile.min(rect.x + rect.w - x);
                    proto::append_tile(&mut out, job.enc, &sh.rgba, sh.w, Rect { x, y, w: tw, h: th });
                    n += 1;
                    x += tw;
                }
                y += th;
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
