//! Local and DedicatedWorker media source attachment and presentation of the retained coded frames.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::*;
use crate::media_source::{SharedBuffer, WorkerSourceBridge, WorkerUpdate};
use pyro_media::mse_buffer::TrackBuffer;
use pyro_media::video::{Frame, PacketConfig, PacketPixels};

pub(super) struct Source {
    realm: WeakRealm,
    wrapper: Persistent,
}

pub(crate) fn register(s: &Scope<'_>, page: &PageDom, url: String, value: Value<'_>) {
    page.media
        .source_urls
        .borrow_mut()
        .insert(url, Rc::new(Source { realm: s.realm().downgrade(), wrapper: Persistent::new(s, value) }));
}

fn owner(page: &Rc<PageDom>, url: &str) -> Option<Rc<PageDom>> {
    if page.media.source_urls.borrow().contains_key(url) {
        return Some(page.clone());
    }
    page.hooks()?.frame_tree().into_iter().find(|p| {
        p.origin_key() == page.origin_key()
            && p.cookie_partition_key() == page.cookie_partition_key()
            && p.cookie_site_context() == page.cookie_site_context()
            && p.media.source_urls.borrow().contains_key(url)
    })
}

pub(crate) fn clear_urls(page: &PageDom) {
    page.media.source_urls.borrow_mut().clear();
}

pub(crate) fn revoke(page: &Rc<PageDom>, url: &str) {
    if let Some(p) = owner(page, url) {
        p.media.source_urls.borrow_mut().remove(url);
    }
}

#[derive(Default)]
pub(super) struct Presentation {
    video_buffer: Option<SharedBuffer>,
    audio_buffer: Option<SharedBuffer>,
    frame: Option<Frame>,
    audio: Option<(f64, pyro_media::audio::Decoded)>,
    decoder: Option<(usize, Arc<pyro_media::mse::Track>, pyro_media::audio::packet::PacketDecoder)>,
    video_decoder: Option<(usize, Arc<pyro_media::mse::Track>, pyro_media::video::PacketDecoder)>,
    /// EME: the keys of the element's `MediaKeys`, which its Common Encryption samples decrypt with.
    keys: Option<crate::eme::SharedKeys>,
}

/// The access unit of `sample` as the decoder takes it: a protected sample decrypted with the key of its
/// key ID (`pyro_media::cenc`); `None` while that key is missing, or for ciphertext that does not parse.
fn clear_data(sample: &pyro_media::mse::Sample, keys: Option<&crate::eme::SharedKeys>) -> Option<Bytes> {
    let Some(enc) = sample.enc.as_deref().filter(|enc| !enc.is_clear()) else { return Some(sample.data.clone()) };
    let key = keys?.borrow().key(&enc.kid)?;
    pyro_media::cenc::decrypt(enc, &crate::eme::Aes::new(&key), &sample.data).map(Bytes::from)
}

/// Whether `sample` is protected and its key is not known: EME "waiting for key".
fn lacks_key(sample: &pyro_media::mse::Sample, keys: Option<&crate::eme::SharedKeys>) -> bool {
    sample.enc.as_deref().filter(|enc| !enc.is_clear()).is_some_and(|enc| {
        !keys.is_some_and(|keys| keys.borrow().key(&enc.kid).is_some())
    })
}

fn index_at(track: &TrackBuffer, t: f64) -> Option<usize> {
    track.sample_at(t)
}

impl Presentation {
    /// How far before a buffered range the position may be and still play it: the largest fudge room
    /// of the tracks, so a seek to the 3.298333 s of a test manifest reaches a segment whose first
    /// frame is at 3.2983333 s, and data that starts a frame after a truncated duration is reached.
    pub(super) fn seek_fudge(&self) -> f64 {
        let buffers = self.video_buffer.iter().chain(self.audio_buffer.iter());
        buffers
            .flat_map(|b| {
                b.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .track_buffers()
                    .iter()
                    .map(|t| t.fudge_room())
                    .collect::<Vec<_>>()
            })
            .fold(0., f64::max)
    }

    pub(super) fn set_keys(&mut self, keys: Option<crate::eme::SharedKeys>) {
        self.keys = keys;
        // What was decoded with the previous keys is stale.
        self.frame = None;
        self.audio = None;
        self.decoder = None;
        self.video_decoder = None;
    }

    /// The protected sample presented at `t`, in either track, has no key: playback cannot proceed.
    pub(super) fn key_missing(&self, t: f64) -> bool {
        let tracks = self.video_buffer.iter().chain(self.audio_buffer.iter());
        tracks.into_iter().any(|buffer| {
            // Clear playback: a track whose configuration has no `protection` has no protected sample,
            // so the position lookup below (a linear scan in a gap) is skipped.
            buffer.lock().unwrap_or_else(|e| e.into_inner()).track_buffers().iter().filter(|track| track.track().protection.is_some()).any(|track| {
                let samples = track.samples();
                // Within the start fudge of the first buffered range the position precedes its first sample.
                let at = index_at(track, t).or_else(|| {
                    (0..samples.len())
                        .filter(|&i| samples[i].sample.pts > t && samples[i].sample.pts - t < 1.0)
                        .min_by(|&a, &b| samples[a].sample.pts.total_cmp(&samples[b].sample.pts))
                });
                at.is_some_and(|i| lacks_key(&samples[i].sample, self.keys.as_ref()))
            })
        })
    }

    /// The configuration of the selected track at this presentation time. While
    /// waiting in a gap, retain the dimensions of the preceding coded picture.
    pub(super) fn dimensions(&self, time: f64) -> (u32, u32) {
        for buffer in self.video_buffer.iter() {
            let buffer = buffer.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(track) = buffer.track_buffers().iter().find(|t| t.track().width > 0) {
                let samples = track.samples();
                let sample = samples
                    .iter()
                    .filter(|s| s.sample.pts <= time)
                    .max_by(|a, b| a.sample.pts.total_cmp(&b.sample.pts))
                    .or_else(|| samples.iter().min_by(|a, b| a.sample.pts.total_cmp(&b.sample.pts)));
                let config = sample.map_or(track.track(), |s| &*s.config);
                return (config.width, config.height);
            }
        }
        (0, 0)
    }

    pub(super) fn frame(&mut self, t: f64) -> Option<Frame> {
        for b in self.video_buffer.iter() {
            let b = b.lock().unwrap_or_else(|e| e.into_inner());
            for track in b.track_buffers().iter().filter(|tr| tr.track().width > 0) {
                let samples = track.samples();
                let i = match index_at(track, t) {
                    Some(i) => i,
                    // If playback has moved past the last video sample (e.g. an audio track
                    // extends longer or the element ended), keep displaying the final video frame.
                    None if samples.last().is_some_and(|last| t >= last.sample.pts + last.sample.duration) => {
                        samples.len() - 1
                    }
                    None => continue,
                };
                let target = &samples[i];
                if let Some(frame) = self.frame.as_ref().filter(|f| f.time == target.sample.pts) {
                    return Some(frame.clone());
                }
                let start =
                    (0..=i).rev().find(|&n| samples[n].sample.key && Arc::ptr_eq(&samples[n].config, &target.config))?;
                let (decode_from, mut decoder) = match self.video_decoder.take() {
                    Some((next, config, decoder))
                        if next <= i && start < next && Arc::ptr_eq(&config, &target.config) =>
                    {
                        (next, decoder)
                    }
                    _ => {
                        let desc = (!target.config.description.is_empty()).then_some(&target.config.description[..]);
                        (start, PacketConfig::parse(&target.config.codec, desc)?.decoder()?)
                    }
                };
                let target_tag = i as u64;
                let mut decoded = None;
                let mut fed_end = decode_from;
                for (j, s) in samples
                    .iter()
                    .enumerate()
                    .skip(decode_from)
                    .take_while(|(_, s)| Arc::ptr_eq(&s.config, &target.config))
                {
                    let data = clear_data(&s.sample, self.keys.as_ref())?;
                    fed_end = j + 1;
                    decoded = decoder
                        .decode_matching(&data, j as u64, |tag| tag == target_tag)
                        .ok()?
                        .into_iter()
                        .find(|f| f.tag == target_tag);
                    if decoded.is_some() {
                        break;
                    }
                }
                let f = match decoded {
                    Some(f) => {
                        self.video_decoder = Some((fed_end, target.config.clone(), decoder));
                        f
                    }
                    None => decoder
                        .flush_matching(|tag| tag == target_tag)
                        .ok()?
                        .into_iter()
                        .find(|f| f.tag == target_tag)?,
                };
                let PacketPixels::Rgba(rgba) = f.pixels else {
                    return None;
                };
                let frame =
                    Frame { index: i, time: target.sample.pts, width: f.width, height: f.height, rgba: rgba.into(), display_p3: None };
                self.frame = Some(frame.clone());
                return Some(frame);
            }
        }
        None
    }

    pub(super) fn audio_at(&mut self, t: f64, seeking: bool) {
        use pyro_media::audio::packet::{PacketAudio, PacketDecoder};
        for buffer in self.audio_buffer.iter() {
            let buffer = buffer.lock().unwrap_or_else(|e| e.into_inner());
            for track in buffer.track_buffers().iter().filter(|tr| tr.track().sample_rate > 0) {
                let Some(i) = index_at(track, t) else { continue };
                let samples = track.samples();
                let c = &samples[i].config;
                if self.audio.as_ref().is_some_and(|a| a.0 == samples[i].sample.pts) {
                    return;
                }
                let (start, mut decoder) = match self.decoder.take() {
                    Some((next, config, decoder)) if !seeking && next <= i && Arc::ptr_eq(&config, c) => (next, decoder),
                    _ => {
                        let desc = (!c.description.is_empty()).then_some(&c.description[..]);
                        let Ok(decoder) = PacketDecoder::new(&c.codec, c.sample_rate, c.channels, desc)
                        else {
                            continue;
                        };
                        // Prime the AAC overlap window when entering at a new position.
                        (i.saturating_sub(1), decoder)
                    }
                };
                for s in &samples[start..=i] {
                    if !Arc::ptr_eq(&s.config, c) {
                        continue;
                    }
                    let Some(data) = clear_data(&s.sample, self.keys.as_ref()) else { continue };
                    if let Ok(Some(p)) = decoder.decode((s.sample.pts * 1e6).round() as i64, data) {
                        if let PacketAudio::Planar(pcm) = p.audio {
                            self.audio = Some((s.sample.pts, pcm));
                        }
                    }
                }
                self.decoder = Some((i + 1, c.clone(), decoder));
                return;
            }
        }
        self.decoder = None;
        self.video_decoder = None;
        self.audio = None;
    }
}

enum AttachmentSource {
    Local(Rc<Source>),
    Worker { id: u64, bridge: Arc<WorkerSourceBridge> },
}

static NEXT_WORKER_ATTACH_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Active main-thread media elements attached to DedicatedWorker `MediaSource`s.
    static WORKER_ATTACHMENTS: RefCell<HashMap<u64, (std::rc::Weak<PageDom>, NodeId, u32)>> =
        RefCell::new(HashMap::new());
}

pub(super) struct Attachment {
    source: AttachmentSource,
    pub(super) presentation: Presentation,
    pub(super) buffered: Vec<(f64, f64)>,
    pub(super) seekable: Vec<(f64, f64)>,
    pub(super) ended: bool,
    loaded_data: bool,
    /// EME: `waitingforkey` was fired for the stall that is still going on.
    waiting_key: bool,
}

impl Attachment {
    pub(super) fn video_frame(&mut self, position: f64, duration: f64) -> Option<Frame> {
        // The final frame remains visible with the clock parked at the exclusive range end.
        let position = if self.ended && position == duration && position > 0. {
            // The next double below (f64::next_down needs Rust 1.86).
            f64::from_bits(position.to_bits() - 1)
        } else {
            position
        };
        self.presentation.frame(position)
    }

    pub(super) fn reset_waiting_key(&mut self) {
        self.waiting_key = false;
    }

    pub(super) fn detach(self) {
        match self.source {
            AttachmentSource::Local(source) => {
                if let Some(realm) = source.realm.upgrade() {
                    if let Ok(s) = realm.scope() {
                        if let Some(o) = source.wrapper.get(&s).as_object() {
                            let _ = crate::media_source::detach(&s, o);
                        }
                    }
                }
            }
            AttachmentSource::Worker { id, bridge } => {
                WORKER_ATTACHMENTS.with(|m| m.borrow_mut().remove(&id));
                bridge.detach_from_main();
            }
        }
    }
}

fn ranges(v: Value<'_>) -> JsResult<Vec<(f64, f64)>> {
    let a = v.as_object().ok_or(JsError::ContextDestroyed)?;
    let len = a.get_atom("length")?.to_number()? as u32;
    (0..len / 2).map(|i| Ok((a.get_index(i * 2)?.to_number()?, a.get_index(i * 2 + 1)?.to_number()?))).collect()
}

fn apply_update(p: &Rc<PageDom>, node: NodeId, gen: u32, update: WorkerUpdate) {
    if p.is_disposed() || peek(p, node, |st| st.generation != gen || st.mse.is_none()) {
        return;
    }
    let WorkerUpdate { status, duration, buffered, seekable, metadata, ended, buffers, encrypted } = update;
    let video_buffer = buffers
        .iter()
        .find(|b| b.lock().unwrap_or_else(|e| e.into_inner()).track_buffers().iter().any(|t| t.track().width > 0))
        .cloned();
    let audio_buffer = buffers
        .iter()
        .find(|b| b.lock().unwrap_or_else(|e| e.into_inner()).track_buffers().iter().any(|t| t.track().sample_rate > 0))
        .cloned();
    let t = now(p);
    let mut events = Vec::new();
    let mut source_failed = false;
    with(p, node, |st| {
        st.fold(t);
        let keys = st.keys.clone();
        let m = st.mse.as_mut().unwrap();
        m.buffered = buffered;
        m.seekable = seekable;
        m.ended = ended;
        m.presentation = Presentation { video_buffer, audio_buffer, keys, ..Default::default() };
        if duration != st.duration && !(duration.is_nan() && st.duration.is_nan()) {
            st.duration = duration;
            events.push("durationchange");
        }
        if metadata && st.ready == HAVE_NOTHING {
            st.ready = HAVE_METADATA;
            events.push("loadedmetadata");
        }
        if (status == "decode" || status == "network") && st.error.is_none() {
            source_failed = st.ready == HAVE_NOTHING;
            if !source_failed {
                st.error_serial = st.error_serial.wrapping_add(1);
                st.error = Some((
                    if status == "decode" { 3 } else { 2 },
                    "MediaSource end of stream error",
                    st.error_serial,
                ));
                events.push("error");
            }
        }
    });
    for (init_data_type, init_data) in encrypted {
        queue(p, node, gen, move |p| crate::eme::fire_encrypted(p, node, init_data_type, &init_data));
    }
    let initialized = events.contains(&"loadedmetadata");
    let truncated = events.contains(&"durationchange")
        && peek(p, node, |st| st.ready >= HAVE_METADATA && duration.is_finite() && st.position > duration);
    for event in events {
        queue_event(p, node, gen, event);
    }
    if source_failed {
        queue(p, node, gen, move |p| {
            let pending = with(p, node, |st| {
                if st.error.is_none() {
                    st.error_serial = st.error_serial.wrapping_add(1);
                    st.error = Some((4, "MediaSource end of stream error", st.error_serial));
                }
                st.network = 3; // NETWORK_NO_SOURCE
                if let Some(attachment) = st.mse.take() {
                    attachment.detach();
                }
                std::mem::take(&mut st.pending_play)
            });
            crate::input::fire_simple(p, node, "error", false, false);
            crate::media::reject_all(
                pending,
                "NotSupportedError",
                "Failed to load because no supported source was found.",
            );
        });
        return;
    }
    if truncated {
        seek(p, node, duration);
    } else if initialized {
        let start = with(p, node, |st| std::mem::take(&mut st.default_start));
        if start != 0. {
            seek(p, node, start);
        }
    }
    refresh(p, node);
}

fn handle_worker_termination(id: u64) {
    let entry = WORKER_ATTACHMENTS.with(|m| m.borrow_mut().remove(&id));
    let Some((weak, node, gen)) = entry else { return };
    let Some(p) = weak.upgrade() else { return };
    if p.is_disposed() || peek(&p, node, |st| st.generation != gen || st.mse.is_none()) {
        return;
    }
    let (should_error, detach_now) = with(&p, node, |st| {
        let Some(m) = st.mse.as_ref() else { return (false, false) };
        if st.ready == HAVE_NOTHING {
            if st.error.is_none() {
                st.error_serial = st.error_serial.wrapping_add(1);
                st.network = NETWORK_NO_SOURCE;
                st.error = Some((4, "DedicatedWorker terminated before MediaSource opened", st.error_serial));
                return (true, true);
            }
            return (false, true);
        }
        if !m.ended && st.error.is_none() {
            st.error_serial = st.error_serial.wrapping_add(1);
            st.error = Some((3, "DedicatedWorker terminated during playback", st.error_serial));
            return (true, false);
        }
        (false, false)
    });
    if detach_now {
        with(&p, node, |st| st.mse.take());
    }
    if should_error {
        queue_event(&p, node, gen, "error");
        let plays = with(&p, node, |st| std::mem::take(&mut st.pending_play));
        reject_all(plays, "NotSupportedError", "The element has no supported sources.");
    }
}

pub(super) fn attach_handle(page: &Rc<PageDom>, node: NodeId, gen: u32, bridge: Arc<WorkerSourceBridge>) -> bool {
    let Some(main_poster) = page.hooks().and_then(|h| h.remote_poster()) else {
        return false;
    };
    let id = NEXT_WORKER_ATTACH_ID.fetch_add(1, Ordering::Relaxed);
    {
        let mut guard = bridge.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.attached || !guard.worker_alive {
            return false;
        }
        guard.attached = true;
        let poster = main_poster.clone();
        guard.to_main = Some(Box::new(move |update| {
            poster(Box::new(move || match update {
                Some(u) => {
                    let entry = WORKER_ATTACHMENTS.with(|m| m.borrow().get(&id).cloned());
                    if let Some((weak, node, gen)) = entry {
                        if let Some(p) = weak.upgrade() {
                            apply_update(&p, node, gen, u);
                        }
                    }
                }
                None => handle_worker_termination(id),
            }));
        }));
    }
    WORKER_ATTACHMENTS.with(|m| m.borrow_mut().insert(id, (Rc::downgrade(page), node, gen)));
    with(page, node, |st| {
        st.mse = Some(Attachment {
            source: AttachmentSource::Worker { id, bridge: bridge.clone() },
            presentation: Default::default(),
            buffered: vec![],
            seekable: vec![],
            ended: false,
            loaded_data: false,
            waiting_key: false,
        });
        st.network = NETWORK_LOADING;
    });
    set_delaying(page, node, false);
    {
        let guard = bridge.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cb) = guard.to_worker.as_ref() {
            cb(true);
        }
    }
    true
}

pub(super) fn lookup(page: &Rc<PageDom>, url: &str) -> Option<Rc<Source>> {
    let owner = owner(page, url)?;
    let source = owner.media.source_urls.borrow().get(url).cloned();
    source
}

pub(super) fn attach_source(page: &Rc<PageDom>, node: NodeId, gen: u32, source: Rc<Source>) -> bool {
    let run = || -> JsResult<bool> {
        let realm = source.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
        let s = realm.scope()?;
        let object = source.wrapper.get(&s).as_object().ok_or(JsError::ContextDestroyed)?;
        let weak = Rc::downgrade(page);
        let weak_source = Rc::downgrade(&source);
        let cb = s.function("mediaSourceChanged", move |s, _, a| {
            let (Some(p), Some(source)) = (weak.upgrade(), weak_source.upgrade()) else { return Ok(s.undefined()) };
            let status = a.get(0).to_string()?;
            let duration = a.get(1).to_number()?;
            let buffered = ranges(a.get(2))?;
            let seekable = ranges(a.get(3))?;
            let metadata = a.get(4).to_bool();
            let ended = a.get(5).to_bool();
            let object = source.wrapper.get(s).as_object().ok_or(JsError::ContextDestroyed)?;
            let buffers = crate::media_source::presentation(s, object)?;
            let encrypted = crate::media_source::take_encrypted(s, object)?;
            apply_update(
                &p,
                node,
                gen,
                WorkerUpdate { status, duration, buffered, seekable, metadata, ended, buffers, encrypted },
            );
            Ok(s.undefined())
        })?;
        with(page, node, |st| {
            st.mse = Some(Attachment {
                source: AttachmentSource::Local(source.clone()),
                presentation: Default::default(),
                buffered: vec![],
                seekable: vec![],
                ended: false,
                loaded_data: false,
                waiting_key: false,
            });
            st.network = NETWORK_LOADING;
        });
        let el = node_value(&s, page, Some(node)).unwrap_or_else(|_| s.null());
        let attached = crate::media_source::attach(&s, object, cb.value(), el);
        if !matches!(attached, Ok(true)) {
            with(page, node, |st| st.mse.take());
            return attached;
        }
        set_delaying(page, node, false);
        Ok(true)
    };
    run().unwrap_or(false)
}

pub(super) fn attach(page: &Rc<PageDom>, node: NodeId, gen: u32, url: &str) -> Option<bool> {
    let source = lookup(page, url)?;
    Some(attach_source(page, node, gen, source))
}

pub(super) fn refresh(p: &Rc<PageDom>, node: NodeId) {
    let t = now(p);
    let mut size_change = None;
    let mut waiting_key = false;
    let Some((gen, old, ready, first, playing)) = with(p, node, |st| {
        let position = st.position_at(t);
        let m = st.mse.as_mut()?;
        if st.ready < HAVE_METADATA {
            return None;
        }
        let size = m.presentation.dimensions(position);
        if size != st.video {
            st.video = size;
            size_change = Some(size);
        }
        let old = st.ready;
        // Chrome's SourceBufferStream seeks to the start of the first buffered
        // range when it begins within kSeekToStartFudgeRoom (1 s, strictly less) of the
        // position, so a first PTS a fraction after 0 (edit list, composition
        // offset) does not stall playback in HAVE_METADATA.
        const START_FUDGE: f64 = 1.0;
        let first_start = m.buffered.first().map(|r| r.0);
        let fudge = m.presentation.seek_fudge();
        let covered = m.buffered.iter().any(|&(a, b)| a - fudge <= position && (position < b || m.ended && b == st.duration && position == b))
            || first_start.is_some_and(|a| position <= a && a < START_FUDGE && m.buffered[0].1 > a);
        // EME: data is there but its key is not (a protected sample at the position): the element
        // stays at HAVE_METADATA and fires `waitingforkey` until a session provides the key.
        let blocked = covered && m.presentation.key_missing(position);
        waiting_key = blocked && !m.waiting_key;
        m.waiting_key = blocked;
        let covered = covered && !blocked;
        let ready = if covered {
            if m.ended {
                HAVE_ENOUGH_DATA
            } else {
                HAVE_FUTURE_DATA
            }
        } else if blocked && m.loaded_data {
            HAVE_CURRENT_DATA
        } else {
            HAVE_METADATA
        };
        let first = covered && !m.loaded_data;
        m.loaded_data |= covered;
        if covered {
            m.presentation.audio_at(position, st.seeking);
        }
        st.ready = ready;
        Some((st.generation, old, ready, first, !st.paused))
    }) else {
        return;
    };
    if waiting_key {
        queue_event(p, node, gen, "waitingforkey");
    }
    if let Some((width, height)) = size_change {
        let size = (width > 0 && height > 0).then_some((f64::from(width), f64::from(height)));
        p.dom.borrow_mut().set_natural_size(node, size);
        queue_event(p, node, gen, "resize");
    }
    if ready >= HAVE_CURRENT_DATA {
        if let Some(serial) = peek(p, node, |st| st.seeking.then_some(st.seek_serial)) {
            complete_seek(p, node, gen, serial);
        }
    }
    if first {
        queue_event(p, node, gen, "loadeddata");
    }
    if old < HAVE_FUTURE_DATA && ready >= HAVE_FUTURE_DATA {
        queue_event(p, node, gen, "canplay");
        if playing {
            queue(p, node, gen, move |p| notify_playing(p, node, gen));
        }
    }
    if old < HAVE_ENOUGH_DATA && ready == HAVE_ENOUGH_DATA {
        queue_event(p, node, gen, "canplaythrough");
        if peek(p, node, |st| st.can_autoplay && st.paused)
            && attr(p, node, "autoplay")
            && may_play(p, node)
            && !p.automatic_features_sandboxed()
        {
            with(p, node, |st| {
                st.paused = false;
                st.show_poster = false;
            });
            queue_event(p, node, gen, "play");
            queue(p, node, gen, move |p| notify_playing(p, node, gen));
        }
    }
    if playing && old >= HAVE_FUTURE_DATA && ready < HAVE_FUTURE_DATA {
        queue_event(p, node, gen, "timeupdate");
        queue_event(p, node, gen, "waiting");
    }
    sync_clock(p, node);
    update_pin(p, node);
    want_frame(p, node);
}

#[cfg(feature = "test-hooks")]
impl PageDom {
    /// Decoded output held by a headless media element at its presentation position.
    pub fn media_audio_channel(&self, node: NodeId) -> Option<(f64, u32, Vec<f32>)> {
        let elements = self.media.elements.borrow();
        let (time, pcm) = elements.get(&node)?.mse.as_ref()?.presentation.audio.as_ref()?;
        Some((*time, pcm.sample_rate, pcm.channels.first()?.clone()))
    }
}
