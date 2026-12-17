use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;

use crate::audio;
use crate::cenc::{self, BlockCipher, SampleEnc, Scheme};
use crate::convolution::{Convolver, QUANTUM};
use crate::mse_buffer::{CodedBuffer, MediaType};
use crate::video::{self, Player};

struct AesBench(aes::Aes128);

impl AesBench {
    fn new(key: &[u8; 16]) -> Self {
        use aes::cipher::KeyInit;
        Self(aes::Aes128::new_from_slice(key).unwrap())
    }
}

impl BlockCipher for AesBench {
    fn encrypt_block(&self, block: &mut [u8; 16]) {
        use aes::cipher::BlockEncrypt;
        self.0.encrypt_block(aes::Block::from_mut_slice(block));
    }
    fn decrypt_block(&self, block: &mut [u8; 16]) {
        use aes::cipher::BlockDecrypt;
        self.0.decrypt_block(aes::Block::from_mut_slice(block));
    }
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        use aes::cipher::BlockEncrypt;
        // SAFETY: `aes::Block` is `GenericArray<u8, U16>`, layout-identical to `[u8; 16]`.
        let slice = unsafe { std::slice::from_raw_parts_mut(blocks.as_mut_ptr().cast::<aes::Block>(), blocks.len()) };
        self.0.encrypt_blocks(slice);
    }
    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        use aes::cipher::BlockDecrypt;
        // SAFETY: `aes::Block` is `GenericArray<u8, U16>`, layout-identical to `[u8; 16]`.
        let slice = unsafe { std::slice::from_raw_parts_mut(blocks.as_mut_ptr().cast::<aes::Block>(), blocks.len()) };
        self.0.decrypt_blocks(slice);
    }
}

fn bench_ms(label: &str, iters: usize, mut f: impl FnMut()) {
    // Warmup
    f();
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let dt = t0.elapsed();
    let total_ms = dt.as_secs_f64() * 1e3;
    let per_iter_us = dt.as_secs_f64() * 1e6 / iters as f64;
    println!("BENCH {label:<44} total={total_ms:8.2} ms  per_iter={per_iter_us:9.2} us  (iters={iters})");
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Synthetic fragmented MP4 init + single-track fragment generator for MSE benchmarks.
fn make_fmp4_init() -> Vec<u8> {
    let mut w = crate::mux::mp4::FragmentWriter::new();
    let v = w.add_video(640, 360, *b"avc1");
    // Minimal valid avcC (Baseline 66, level 30, 1 SPS + 1 PPS)
    let sps: &[u8] = &[0x67, 0x42, 0xc0, 0x1e, 0x8c, 0x68, 0x14, 0x1b, 0xf9, 0x66, 0xa0];
    let pps: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    w.set_config(v, avcc);
    w.push(v, crate::mux::mp4::Sample { data: vec![0xaa; 32], time_us: 0, duration_us: 33_333, key: true });
    w.flush(false).into_iter().next().unwrap()
}

fn make_fmp4_segment(start_frame: usize, count: usize, gop: usize, payload_byte: u8) -> Vec<u8> {
    let mut w = crate::mux::mp4::FragmentWriter::new();
    let v = w.add_video(640, 360, *b"avc1");
    let sps: &[u8] = &[0x67, 0x42, 0xc0, 0x1e, 0x8c, 0x68, 0x14, 0x1b, 0xf9, 0x66, 0xa0];
    let pps: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    w.set_config(v, avcc);
    for i in 0..count {
        let frame = start_frame + i;
        w.push(
            v,
            crate::mux::mp4::Sample {
                data: vec![payload_byte; 24],
                time_us: frame as u64 * 33_333,
                duration_us: 33_333,
                key: frame % gop == 0,
            },
        );
    }
    let parts = w.flush(true);
    // parts[0] = init, parts[1] = moof+mdat
    parts.into_iter().nth(1).unwrap()
}

#[test]
#[ignore]
fn bench_all_phase2() {
    println!("=== pyro-media Phase 2 Benchmark Suite ===");

    // ------------------------------------------------------------------
    // 1. MSE TrackBuffer / CodedBuffer
    // ------------------------------------------------------------------
    {
        let ty = MediaType::parse("video/mp4; codecs=\"avc1.42c01e\"").unwrap();
        let init = make_fmp4_init();
        let mut buf = CodedBuffer::new(ty.clone());
        buf.append(&init).unwrap();
        // Append 24,000 samples (400 segments of 60 frames = ~13 minutes of 30fps video)
        for seg in 0..400 {
            let frag = make_fmp4_segment(seg * 60, 60, 30, (seg & 0xff) as u8);
            buf.append(&frag).unwrap();
        }
        assert_eq!(buf.track_buffers()[0].samples().len(), 24_000);

        bench_ms("1a_mse_ranges_24k_samples", 1_000, || {
            black_box(buf.ranges(false));
        });

        let mid_frag = make_fmp4_segment(12_000, 600, 30, 0x55);
        bench_ms("1b_mse_abr_replace_600_in_24k", 20, || {
            buf.reset_parser();
            buf.append(&mid_frag).unwrap();
        });

        let small_frag = make_fmp4_segment(12_000, 60, 30, 0x77);
        bench_ms("1c_mse_remove_and_reappend_60_in_24k", 50, || {
            let t0 = 12_000.0 * 0.033333;
            let t1 = 12_060.0 * 0.033333;
            buf.remove(t0, t1);
            buf.reset_parser();
            buf.append(&small_frag).unwrap();
        });

        // O(log N) sample_at vs O(N) linear scan
        let track0 = &buf.track_buffers()[0];
        let query_t = 12_345.0 * 0.033333;
        bench_ms("1e_mse_sample_at_linear_scan_24k", 2_000, || {
            let samples = track0.samples();
            let hit = samples
                .iter()
                .enumerate()
                .filter(|(_, b)| b.sample.pts <= query_t && query_t < b.sample.pts + b.sample.duration)
                .max_by(|(_, a), (_, b)| a.sample.pts.total_cmp(&b.sample.pts))
                .map(|(i, _)| i);
            black_box(hit);
        });
        bench_ms("1f_mse_sample_at_indexed_24k", 2_000, || {
            black_box(track0.sample_at(query_t));
        });

        // WebM ingest bench
        let webm = fixture("vpx/vp8.webm");
        if let Some(wty) = MediaType::parse("video/webm; codecs=\"vp8\"") {
            bench_ms("1d_mse_webm_append_vp8", 200, || {
                let mut wb = CodedBuffer::new(wty.clone());
                let _ = black_box(wb.append(&webm));
            });
        }
    }

    // ------------------------------------------------------------------
    // 2. AV1 / AVIF Decoding
    // ------------------------------------------------------------------
    #[cfg(feature = "av1")]
    {
        let av1_mp4 = Bytes::from(fixture("frames-av1.mp4"));
        bench_ms("2a_av1_player_decode_10_frames", 40, || {
            let mut p = Player::open(av1_mp4.clone()).unwrap();
            for i in 0..10 {
                black_box(p.frame_at(i as f64 * 0.1));
            }
        });
        let track = video::demux::video_track(&av1_mp4).unwrap();
        let pkts: Vec<&[u8]> = track.samples.iter().map(|s| &av1_mp4[s.offset..s.offset + s.size]).collect();
        let cfg = video::PacketConfig::parse("av01.0.04M.08", None).unwrap();
        bench_ms("2b_av1_packet_decode_10_frames", 40, || {
            let mut dec = cfg.decoder().unwrap();
            for (i, pkt) in pkts.iter().enumerate() {
                black_box(dec.decode(pkt, i as u64).unwrap());
            }
            black_box(dec.flush().unwrap());
        });
    }

    // ------------------------------------------------------------------
    // 3. YUV -> RGBA Color Pipeline (1920x1080)
    // ------------------------------------------------------------------
    {
        use crate::video::yuv::{self, Matrix, OutputTransfer, Picture, Plane};
        let (w, h) = (1920usize, 1080usize);
        let (cw, ch) = (w / 2, h / 2);
        let y8: Vec<u8> = (0..w * h).map(|i| (16 + (i * 17) % 219) as u8).collect();
        let u8p: Vec<u8> = (0..cw * ch).map(|i| (16 + (i * 29) % 224) as u8).collect();
        let v8p: Vec<u8> = (0..cw * ch).map(|i| (16 + (i * 43) % 224) as u8).collect();
        let pic8 = |matrix: Matrix| Picture {
            width: w,
            height: h,
            y: Plane { data: &y8, stride: w },
            uv: Some((Plane { data: &u8p, stride: cw }, Plane { data: &v8p, stride: cw })),
            ss: (1, 1),
            depth: 8,
            full_range: false,
            matrix,
        };
        bench_ms("3a_yuv_1080p_8bit_preserve_bt709", 40, || {
            black_box(yuv::to_rgba(&pic8(Matrix::Bt709), OutputTransfer::Preserve));
        });
        bench_ms("3b_yuv_1080p_8bit_bt709_to_srgb", 40, || {
            black_box(yuv::to_rgba(&pic8(Matrix::Bt709), OutputTransfer::Bt709ToSrgb));
        });
        bench_ms("3c_yuv_1080p_8bit_bt601_to_srgb", 20, || {
            black_box(yuv::to_rgba(&pic8(Matrix::Bt601), OutputTransfer::Bt601ToSrgb));
        });
        bench_ms("3d_yuv_1080p_8bit_bt2020_srgb_p3", 20, || {
            black_box(yuv::to_rgba_bt2020(&pic8(Matrix::Bt2020)));
        });

        let y10: Vec<u8> = (0..w * h).flat_map(|i| (64u16 + ((i * 17) % 876) as u16).to_le_bytes()).collect();
        let u10: Vec<u8> = (0..cw * ch).flat_map(|i| (64u16 + ((i * 29) % 896) as u16).to_le_bytes()).collect();
        let v10: Vec<u8> = (0..cw * ch).flat_map(|i| (64u16 + ((i * 43) % 896) as u16).to_le_bytes()).collect();
        let pic10 = |matrix: Matrix| Picture {
            width: w,
            height: h,
            y: Plane { data: &y10, stride: w * 2 },
            uv: Some((Plane { data: &u10, stride: cw * 2 }, Plane { data: &v10, stride: cw * 2 })),
            ss: (1, 1),
            depth: 10,
            full_range: false,
            matrix,
        };
        bench_ms("3e_yuv_1080p_10bit_preserve_bt709", 15, || {
            black_box(yuv::to_rgba(&pic10(Matrix::Bt709), OutputTransfer::Preserve));
        });
        bench_ms("3f_yuv_1080p_10bit_bt2020_srgb_p3", 10, || {
            black_box(yuv::to_rgba_bt2020(&pic10(Matrix::Bt2020)));
        });
    }

    // ------------------------------------------------------------------
    // 4. Web Audio Convolver
    // ------------------------------------------------------------------
    {
        let make_ir = |len: usize, chs: usize| -> Vec<Vec<f32>> {
            (0..chs)
                .map(|c| {
                    (0..len)
                        .map(|i| ((((i * 31 + c * 17) % 997) as f32 / 997.0) - 0.5) * (-3.0 * i as f32 / len as f32).exp())
                        .collect()
                })
                .collect()
        };
        let block_l: [f32; QUANTUM] = std::array::from_fn(|i| ((i as f32) * 0.1).sin());
        let block_r: [f32; QUANTUM] = std::array::from_fn(|i| ((i as f32) * 0.13).cos());
        let mut out = [[0.0f32; QUANTUM]; 2];
        let quanta = 1875; // 5 seconds at 48 kHz

        let mut conv_short = Convolver::new(&make_ir(1024, 2), 48_000.0, false).unwrap();
        bench_ms("4a_convolver_stereo_ir1024_5s", 5, || {
            for _ in 0..quanta {
                black_box(conv_short.render(&block_l, Some(&block_r), true, &mut out));
            }
        });

        let mut conv_long = Convolver::new(&make_ir(96_000, 2), 48_000.0, false).unwrap();
        bench_ms("4b_convolver_stereo_ir96k_5s", 3, || {
            for _ in 0..quanta {
                black_box(conv_long.render(&block_l, Some(&block_r), true, &mut out));
            }
        });

        let mut conv_4ch = Convolver::new(&make_ir(48_000, 4), 48_000.0, false).unwrap();
        bench_ms("4c_convolver_4ch_ir48k_5s", 3, || {
            for _ in 0..quanta {
                black_box(conv_4ch.render(&block_l, Some(&block_r), true, &mut out));
            }
        });
    }

    // ------------------------------------------------------------------
    // 5. Common Encryption (cenc / cbcs)
    // ------------------------------------------------------------------
    {
        let cipher = AesBench::new(&[0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c]);
        let payload = vec![0x42u8; 4 << 20]; // 4 MiB
        let enc_cenc = SampleEnc {
            scheme: Scheme::Cenc,
            kid: [0; 16],
            iv: vec![1, 2, 3, 4, 5, 6, 7, 8],
            subsamples: vec![],
            crypt_blocks: 0,
            skip_blocks: 0,
        };
        let enc_cbcs = SampleEnc {
            scheme: Scheme::Cbcs,
            kid: [0; 16],
            iv: vec![9; 16],
            subsamples: vec![],
            crypt_blocks: 0,
            skip_blocks: 0,
        };
        bench_ms("5a_cenc_aes_ctr_4MiB", 20, || {
            black_box(cenc::decrypt(&enc_cenc, &cipher, &payload).unwrap());
        });
        bench_ms("5b_cbcs_aes_cbc_4MiB", 20, || {
            black_box(cenc::decrypt(&enc_cbcs, &cipher, &payload).unwrap());
        });
    }

    // ------------------------------------------------------------------
    // 6. Audio Resampling & Decoding
    // ------------------------------------------------------------------
    {
        let short_sig: Vec<f32> = (0..4410).map(|i| (i as f32 * 0.05).sin()).collect();
        let long_sig: Vec<f32> = (0..88_200).map(|i| (i as f32 * 0.05).sin()).collect();
        bench_ms("6a_audio_resample_0.1s_stereo_44k_48k", 200, || {
            black_box(audio::resample(&short_sig, 44_100, 48_000));
            black_box(audio::resample(&short_sig, 44_100, 48_000));
        });
        bench_ms("6b_audio_resample_2s_stereo_44k_48k", 30, || {
            black_box(audio::resample(&long_sig, 44_100, 48_000));
            black_box(audio::resample(&long_sig, 44_100, 48_000));
        });
        let sig96: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.02).sin()).collect();
        bench_ms("6c_audio_resample_0.1s_96k_to_8k", 50, || {
            black_box(audio::resample(&sig96, 96_000, 8_000));
        });
        let mp3 = fixture("sine.mp3");
        let opus = fixture("sine.opus");
        bench_ms("6d_audio_decode_mp3_and_opus", 80, || {
            black_box(audio::decode(&mp3).unwrap());
            black_box(audio::decode(&opus).unwrap());
        });
    }

    // ------------------------------------------------------------------
    // 7. Video PacketDecoder GOP Seek, Player Scrub & Annex B Scan
    // ------------------------------------------------------------------
    #[cfg(feature = "vpx")]
    {
        let vp9_mp4 = Bytes::from(fixture("vpx/vp9.mp4"));
        let track = video::demux::video_track(&vp9_mp4).unwrap();
        let pkts: Vec<&[u8]> = track.samples.iter().map(|s| &vp9_mp4[s.offset..s.offset + s.size]).collect();
        let cfg = video::PacketConfig::parse("vp09.00.31.08", None).unwrap();
        let last = pkts.len() - 1;
        // Baseline style: dec.decode converts EVERY intermediate frame to RGBA
        bench_ms("7a_vpx_packet_gop_seek_all_rgba", 30, || {
            let mut dec = cfg.decoder().unwrap();
            let mut target = None;
            for (i, pkt) in pkts.iter().enumerate() {
                for f in dec.decode(pkt, i as u64).unwrap() {
                    if f.tag == last as u64 {
                        target = Some(f);
                    }
                }
            }
            black_box(target);
        });
        // Optimized: decode_matching skips RGBA conversion for non-target reference frames
        bench_ms("7a_vpx_packet_gop_seek_matching", 30, || {
            let mut dec = cfg.decoder().unwrap();
            let mut target = None;
            for (i, pkt) in pkts.iter().enumerate() {
                for f in dec.decode_matching(pkt, i as u64, |t| t == last as u64).unwrap() {
                    target = Some(f);
                }
            }
            black_box(target);
        });
        bench_ms("7b_vpx_player_scrub_vp9", 30, || {
            let mut p = Player::open(vp9_mp4.clone()).unwrap();
            let n = p.frame_count();
            for idx in [0, n - 1, n / 2, n - 1, 0, n / 2, n - 1, 0] {
                black_box(p.frame_at(p.frame_time(idx)));
            }
        });
    }
    #[cfg(feature = "h264")]
    {
        let mut annexb = vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 0x8c, 0x68, 0x14, 0x1b, 0xf9, 0x66, 0xa0];
        annexb.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        annexb.extend_from_slice(&[0, 0, 0, 1, 0x65]);
        annexb.extend(std::iter::repeat_n(0x42u8, 256 * 1024));
        let cfg = video::PacketConfig::parse("avc1.42c01e", None).unwrap();
        bench_ms("7c_h264_annexb_windows3_256KB", 500, || {
            black_box(annexb[30..].windows(3).position(|w| w == [0, 0, 1]));
        });
        bench_ms("7c_h264_annexb_is_key_256KB", 500, || {
            black_box(cfg.is_key(&annexb));
        });
    }
}
