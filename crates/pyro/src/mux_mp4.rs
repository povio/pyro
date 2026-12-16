use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::process::ExitCode;

use serde_json::Value;

const AUDIO_RATE: u32 = 48_000;

struct SceneSpec {
    frames: usize,
    chunks: Vec<String>,
    repeats: Option<Vec<usize>>,
    audio: Option<String>,
    lead_sec: f64,
}

struct SceneReader {
    chunks: VecDeque<String>,
    current: Option<BufReader<File>>,
    frame_bytes: usize,
    repeats: Option<VecDeque<usize>>,
    remaining_repeat: usize,
    cached_frame: Vec<u8>,
}

impl SceneReader {
    fn open(spec: &SceneSpec, frame_bytes: usize) -> Self {
        let repeats = spec.repeats.as_ref().map(|r| r.iter().copied().collect());
        let cached_frame = if repeats.is_some() { vec![0u8; frame_bytes] } else { Vec::new() };
        Self {
            chunks: spec.chunks.iter().cloned().collect(),
            current: None,
            frame_bytes,
            repeats,
            remaining_repeat: 0,
            cached_frame,
        }
    }

    fn read_raw_frame(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let mut offset = 0usize;
        while offset < self.frame_bytes {
            if self.current.is_none() {
                let next_path = self.chunks.pop_front().ok_or_else(|| "unexpected EOF across raw YUV chunks".to_string())?;
                let f = File::open(&next_path).map_err(|e| format!("open {next_path}: {e}"))?;
                self.current = Some(BufReader::with_capacity(1 << 20, f));
            }
            let reader = self.current.as_mut().expect("opened");
            let n = reader.read(&mut buf[offset..]).map_err(|e| format!("read YUV chunk: {e}"))?;
            if n == 0 {
                self.current = None;
            } else {
                offset += n;
            }
        }
        Ok(())
    }

    fn read_frame(&mut self, buf: &mut [u8]) -> Result<(), String> {
        if self.repeats.is_some() {
            if self.remaining_repeat == 0 {
                let count = self
                    .repeats
                    .as_mut()
                    .expect("checked")
                    .pop_front()
                    .ok_or_else(|| "unexpected EOF in repeats RLE".to_string())?;
                if count == 0 {
                    return Err("repeat count must be >= 1".into());
                }
                self.read_raw_frame(buf)?;
                self.cached_frame.copy_from_slice(buf);
                self.remaining_repeat = count - 1;
                return Ok(());
            }
            buf.copy_from_slice(&self.cached_frame);
            self.remaining_repeat -= 1;
            return Ok(());
        }
        self.read_raw_frame(buf)
    }
}

fn mix_resampler_into(audio: &pyro_media::audio::Decoded, start_sample: usize, dst: &mut [f32]) {
    let src_len = audio.len();
    if src_len == 0 || audio.channels.is_empty() || start_sample >= dst.len() {
        return;
    }
    let num_ch = audio.channels.len() as f32;
    let src_rate = f64::from(audio.sample_rate.max(1));
    let dst_rate = f64::from(AUDIO_RATE);
    let out_len = ((src_len as f64 * dst_rate) / src_rate).round() as usize;

    let mono = |idx: usize| -> f32 {
        let clamped = idx.min(src_len - 1);
        let sum: f32 = audio.channels.iter().map(|ch| ch[clamped]).sum();
        sum / num_ch
    };

    for i in 0..out_len {
        let dst_idx = start_sample + i;
        if dst_idx >= dst.len() {
            break;
        }
        let pos = (i as f64) * src_rate / dst_rate;
        let idx = pos as usize;
        let frac = (pos - idx as f64) as f32;
        let s0 = mono(idx);
        let s1 = mono((idx + 1).min(src_len - 1));
        dst[dst_idx] += s0 + (s1 - s0) * frac;
    }
}

fn apply_fade(frame: &mut [u8], y_len: usize, scale_q8: u32) {
    if scale_q8 >= 256 {
        return;
    }
    let inv = 256 - scale_q8;
    for y in &mut frame[..y_len] {
        *y = ((u32::from(*y) * scale_q8 + 16 * inv + 128) >> 8) as u8;
    }
    for uv in &mut frame[y_len..] {
        *uv = ((u32::from(*uv) * scale_q8 + 128 * inv + 128) >> 8) as u8;
    }
}

fn blend_frames(a: &[u8], b: &[u8], out: &mut [u8], weight_b_q8: u32) {
    let weight_a_q8 = 256 - weight_b_q8;
    for ((&pa, &pb), po) in a.iter().zip(b.iter()).zip(out.iter_mut()) {
        *po = ((u32::from(pa) * weight_a_q8 + u32::from(pb) * weight_b_q8 + 128) >> 8) as u8;
    }
}

pub fn audio_duration_main(args: &[String]) -> ExitCode {
    let Some(path) = args.first() else {
        eprintln!("pyro audio-duration: missing audio path");
        return ExitCode::from(2);
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("pyro audio-duration: read {path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let decoded = match pyro_media::audio::decode(&bytes) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("pyro audio-duration: decode {path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let secs = decoded.len() as f64 / f64::from(decoded.sample_rate.max(1));
    println!("{secs:.6}");
    ExitCode::SUCCESS
}

pub fn mux_mp4_main(args: &[String]) -> ExitCode {
    let Some(manifest_path) = args.first() else {
        eprintln!("pyro mux-mp4: missing manifest path");
        return ExitCode::from(2);
    };
    if let Err(e) = run_mux(manifest_path) {
        eprintln!("pyro mux-mp4: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run_mux(manifest_path: &str) -> Result<(), String> {
    let raw = std::fs::read_to_string(manifest_path).map_err(|e| format!("read {manifest_path}: {e}"))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("parse {manifest_path}: {e}"))?;

    let width = v["width"].as_u64().ok_or("missing width")? as u32;
    let height = v["height"].as_u64().ok_or("missing height")? as u32;
    let fps = v["fps"].as_f64().unwrap_or(30.0);
    let default_bitrate = ((u64::from(width) * u64::from(height) * 13 / 10).clamp(1_200_000, 14_000_000)) as u32;
    let bitrate = v["bitrate"].as_u64().map_or(default_bitrate, |b| b as u32);
    let xfade_sec = v["xfadeSec"].as_f64().unwrap_or(0.45);
    let fade_in_sec = v["fadeInSec"].as_f64().unwrap_or(0.6);
    let fade_out_sec = v["fadeOutSec"].as_f64().unwrap_or(0.8);
    let output_path = v["output"].as_str().ok_or("missing output")?;

    let raw_scenes = v["scenes"].as_array().ok_or("missing scenes")?;
    if raw_scenes.is_empty() {
        return Err("scenes must not be empty".into());
    }
    let mut scenes = Vec::with_capacity(raw_scenes.len());
    for sc in raw_scenes {
        let frames = sc["frames"].as_u64().ok_or("scene missing frames")? as usize;
        let chunks = sc["chunks"]
            .as_array()
            .ok_or("scene missing chunks")?
            .iter()
            .map(|c| c.as_str().ok_or("chunk path must be string").map(str::to_string))
            .collect::<Result<Vec<_>, _>>()?;
        let repeats = match sc.get("repeats").and_then(Value::as_array) {
            Some(arr) => Some(
                arr.iter()
                    .map(|r| r.as_u64().ok_or("repeat count must be integer").map(|n| n as usize))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            None => None,
        };
        let audio = sc["audio"].as_str().map(str::to_string);
        let lead_sec = sc["leadSec"].as_f64().unwrap_or(0.0);
        scenes.push(SceneSpec { frames, chunks, repeats, audio, lead_sec });
    }

    let n = scenes.len();
    let base_xfade = (xfade_sec * fps).round().max(0.0) as usize;
    let xfade_between = |k: usize| -> usize {
        if k + 1 >= n || base_xfade == 0 {
            0
        } else {
            let cap = scenes[k].frames.min(scenes[k + 1].frames).saturating_sub(1);
            base_xfade.min(cap)
        }
    };

    let mut start_frames = vec![0usize; n];
    for k in 1..n {
        start_frames[k] = start_frames[k - 1] + scenes[k - 1].frames - xfade_between(k - 1);
    }
    let total_frames = start_frames[n - 1] + scenes[n - 1].frames;
    let total_dur_sec = total_frames as f64 / fps;

    // 1. Mix & encode Opus audio track (48 kHz mono).
    let total_samples = (total_dur_sec * f64::from(AUDIO_RATE)).ceil() as usize + 960;
    let mut audio_buf = vec![0.0f32; total_samples];
    for (k, sc) in scenes.iter().enumerate() {
        let Some(audio_path) = &sc.audio else {
            continue;
        };
        let bytes = std::fs::read(audio_path).map_err(|e| format!("read {audio_path}: {e}"))?;
        let decoded = pyro_media::audio::decode(&bytes).map_err(|e| format!("decode {audio_path}: {e}"))?;
        let start_sec = (start_frames[k] as f64 / fps) + sc.lead_sec;
        let start_sample = (start_sec * f64::from(AUDIO_RATE)).round().max(0.0) as usize;
        mix_resampler_into(&decoded, start_sample, &mut audio_buf);
    }

    let max_abs = audio_buf.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    if max_abs > 0.01 {
        let gain = (0.90 / max_abs).min(4.0);
        for s in &mut audio_buf {
            *s = (*s * gain).clamp(-0.98, 0.98);
        }
    }

    let mut audio_enc = pyro_media::audio::encode::PacketEncoder::new(&pyro_media::audio::encode::EncoderConfig {
        codec: "opus".into(),
        sample_rate: AUDIO_RATE,
        channels: 1,
        bitrate: Some(128_000),
        constant_bitrate: false,
        frame_duration: 20_000,
        complexity: 6,
        packet_loss: 0,
        fec: false,
        dtx: false,
        signal: "voice".into(),
        application: "audio".into(),
        format: "opus".into(),
    })?;
    let mut audio_packets = audio_enc.encode(0, AUDIO_RATE, 1, &audio_buf)?;
    audio_packets.extend(audio_enc.flush()?);

    // 2. Open video encoder + MP4 fragment muxer.
    let mut video_enc = pyro_media::video::encode::PacketEncoder::new(&pyro_media::video::encode::EncoderConfig {
        codec: "avc1.640034".into(),
        width,
        height,
        bitrate: Some(bitrate),
        framerate: Some(fps),
        bitrate_mode: "variable".into(),
        format: "avc".into(),
        temporal_layers: 0,
    })?;

    let mut muxer = pyro_media::mux::mp4::FragmentWriter::new();
    let vid_track = muxer.add_video(width, height, *b"avc1");
    let aud_track = muxer.add_audio(1);
    if let Some(desc) = audio_enc.description() {
        muxer.set_config(aud_track, desc.to_vec());
    }

    let out_file = File::create(output_path).map_err(|e| format!("create {output_path}: {e}"))?;
    let mut writer = BufWriter::with_capacity(1 << 20, out_file);

    let y_len = (width * height) as usize;
    let frame_bytes = y_len + y_len / 2;
    let fade_in_frames = (fade_in_sec * fps).round().max(0.0) as usize;
    let fade_out_frames = (fade_out_sec * fps).round().max(0.0) as usize;
    let gop = (fps.round() as usize * 2).max(1);
    let frame_dur_us = (1_000_000.0 / fps).round() as u64;

    let mut cur_reader = SceneReader::open(&scenes[0], frame_bytes);
    let mut frame_a = vec![0u8; frame_bytes];
    let mut frame_b = vec![0u8; frame_bytes];
    let mut frame_out = vec![0u8; frame_bytes];
    let mut audio_idx = 0usize;
    let mut out_frame_idx = 0usize;

    let mut emit_frame = |buf: &mut [u8], f_idx: usize| -> Result<(), String> {
        if fade_in_frames > 0 && f_idx < fade_in_frames {
            let s = (((f_idx + 1) * 256) / fade_in_frames).min(256) as u32;
            apply_fade(buf, y_len, s);
        }
        if fade_out_frames > 0 && f_idx + fade_out_frames >= total_frames {
            let rem = total_frames - f_idx;
            let s = ((rem * 256) / fade_out_frames).min(256) as u32;
            apply_fade(buf, y_len, s);
        }

        let ts_us = ((f_idx as f64) * 1_000_000.0 / fps).round() as i64;
        let is_key = f_idx % gop == 0;
        let pkt = video_enc.encode(ts_us, Some(frame_dur_us), is_key, buf)?;
        if let Some(desc) = pkt.description {
            muxer.set_config(vid_track, desc);
        }
        muxer.push(
            vid_track,
            pyro_media::mux::mp4::Sample {
                data: pkt.data,
                time_us: ts_us.max(0) as u64,
                duration_us: frame_dur_us,
                key: pkt.key,
            },
        );
        while let Some(apkt) = audio_packets.get(audio_idx) {
            if apkt.timestamp > ts_us {
                break;
            }
            muxer.push(
                aud_track,
                pyro_media::mux::mp4::Sample {
                    data: apkt.data.to_vec(),
                    time_us: apkt.timestamp.max(0) as u64,
                    duration_us: apkt.duration.max(1),
                    key: true,
                },
            );
            audio_idx += 1;
        }
        if (f_idx + 1) % gop == 0 {
            for part in muxer.flush(false) {
                writer.write_all(&part).map_err(|e| format!("write MP4 fragment: {e}"))?;
            }
        }
        Ok(())
    };

    for k in 0..n {
        let lead_xf = if k == 0 { 0 } else { xfade_between(k - 1) };
        let tail_xf = xfade_between(k);
        let pure_frames = scenes[k].frames - lead_xf - tail_xf;

        for _ in 0..pure_frames {
            cur_reader.read_frame(&mut frame_out)?;
            emit_frame(&mut frame_out, out_frame_idx)?;
            out_frame_idx += 1;
        }

        if tail_xf > 0 {
            let mut next_reader = SceneReader::open(&scenes[k + 1], frame_bytes);
            for j in 0..tail_xf {
                cur_reader.read_frame(&mut frame_a)?;
                next_reader.read_frame(&mut frame_b)?;
                let w = (((j + 1) * 256) / (tail_xf + 1)) as u32;
                blend_frames(&frame_a, &frame_b, &mut frame_out, w);
                emit_frame(&mut frame_out, out_frame_idx)?;
                out_frame_idx += 1;
            }
            cur_reader = next_reader;
        }
    }

    while let Some(apkt) = audio_packets.get(audio_idx) {
        muxer.push(
            aud_track,
            pyro_media::mux::mp4::Sample {
                data: apkt.data.to_vec(),
                time_us: apkt.timestamp.max(0) as u64,
                duration_us: apkt.duration.max(1),
                key: true,
            },
        );
        audio_idx += 1;
    }

    for part in muxer.flush(true) {
        writer.write_all(&part).map_err(|e| format!("write final MP4 fragment: {e}"))?;
    }
    writer.flush().map_err(|e| format!("flush MP4: {e}"))?;
    Ok(())
}
