//! Zero-latency convolution with a fixed 128-frame head and variable render blocks.
//! The first quantum of the impulse is a direct FIR. Later partitions use
//! overlap-add: a partition of size N starts N samples into the impulse, so
//! its input block is complete before its first output is due.
use rustfft::{num_complex::Complex32, Fft, FftPlanner};
use std::sync::Arc;

pub const QUANTUM: usize = 128;
const MAX_PARTITION: usize = 4096;
type Block = [f32; QUANTUM];

struct Partition {
    size: usize,
    kernels: Vec<Vec<Complex32>>,
    twiddles: Vec<Complex32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
}

/// Packs `2 * size` real samples into `size` complex values, runs the half-size
/// forward FFT, and unpacks the `size + 1` real-input spectrum bins into
/// `buf[0..size]` (with DC in `buf[0].re` and Nyquist in `buf[0].im`).
fn rfft_forward(buf: &mut [Complex32], forward: &dyn Fft<f32>, twiddles: &[Complex32], scratch: &mut [Complex32]) {
    forward.process_with_scratch(buf, scratch);
    let n = buf.len();
    let dc = buf[0].re + buf[0].im;
    let nyq = buf[0].re - buf[0].im;
    buf[0] = Complex32::new(dc, nyq);
    for k in 1..n / 2 {
        let a = buf[k];
        let b = buf[n - k].conj();
        let even = (a + b) * 0.5;
        let odd = Complex32::new(a.im - b.im, b.re - a.re) * 0.5;
        let w = twiddles[k];
        buf[k] = even + w * odd;
        buf[n - k] = (even - w * odd).conj();
    }
    if n >= 2 {
        buf[n / 2] = buf[n / 2].conj();
    }
}

/// Packs `buf[0..size]` (DC/Nyquist in `buf[0]`, positive bins in `1..size`)
/// into a half-size complex spectrum (scaled by 2 to match `1 / (2 * size)`
/// kernel normalization) and runs the half-size inverse FFT, yielding
/// `2 * size` interleaved real samples `(even, odd)` in `buf`.
fn rfft_inverse(buf: &mut [Complex32], inverse: &dyn Fft<f32>, twiddles: &[Complex32], scratch: &mut [Complex32]) {
    let n = buf.len();
    let dc = buf[0].re;
    let nyq = buf[0].im;
    buf[0] = Complex32::new(dc + nyq, dc - nyq);
    for k in 1..n / 2 {
        let a = buf[k];
        let b = buf[n - k].conj();
        let sum = a + b;
        let diff = a - b;
        // i * conj(twiddles[k]) * diff
        let w = twiddles[k].conj();
        let rot = w * diff;
        let odd = Complex32::new(-rot.im, rot.re);
        buf[k] = sum + odd;
        buf[n - k] = (sum - odd).conj();
    }
    if n >= 2 {
        let mid = buf[n / 2].conj();
        buf[n / 2] = mid * 2.0;
    }
    inverse.process_with_scratch(buf, scratch);
}

struct HeadFft {
    kernel: Vec<Complex32>,
    twiddles: Vec<Complex32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
}

struct Kernel {
    head: Vec<(usize, f32)>,
    head_fft: Option<HeadFft>,
    partitions: Vec<Partition>,
}

impl Kernel {
    fn new(ir: &[f32], scale: f32, planner: &mut FftPlanner<f32>) -> Self {
        let head: Vec<(usize, f32)> =
            ir.iter().take(QUANTUM).enumerate().filter(|(_, x)| **x != 0.0).map(|(i, x)| (i, x * scale)).collect();
        let head_fft = if head.len() >= 16 {
            let size = QUANTUM;
            let forward = planner.plan_fft_forward(size);
            let inverse = planner.plan_fft_inverse(size);
            let twiddles: Vec<Complex32> = (0..size / 2)
                .map(|k| {
                    let angle = -std::f32::consts::PI * (k as f32) / (size as f32);
                    Complex32::new(angle.cos(), angle.sin())
                })
                .collect();
            let mut scratch = vec![Complex32::default(); forward.get_inplace_scratch_len()];
            let mut spectrum = vec![Complex32::default(); size];
            let normalization = scale / (2 * size) as f32;
            for (i, &tap) in ir.iter().take(QUANTUM).enumerate() {
                let val = tap * normalization;
                if i & 1 == 0 {
                    spectrum[i >> 1].re = val;
                } else {
                    spectrum[i >> 1].im = val;
                }
            }
            rfft_forward(&mut spectrum, &*forward, &twiddles, &mut scratch);
            Some(HeadFft { kernel: spectrum, twiddles, forward, inverse })
        } else {
            None
        };
        let mut partitions = Vec::new();
        let mut offset = QUANTUM;
        while offset < ir.len() {
            let size = offset.min(MAX_PARTITION);
            // At the largest partition size continue with a frequency-domain
            // delay line. This bounds the cost of any individual FFT.
            let end = if size == MAX_PARTITION { ir.len() } else { (offset + size).min(ir.len()) };
            let forward = planner.plan_fft_forward(size);
            let inverse = planner.plan_fft_inverse(size);
            let twiddles: Vec<Complex32> = (0..size / 2)
                .map(|k| {
                    let angle = -std::f32::consts::PI * (k as f32) / (size as f32);
                    Complex32::new(angle.cos(), angle.sin())
                })
                .collect();
            let mut scratch = vec![Complex32::default(); forward.get_inplace_scratch_len()];
            let mut kernels = Vec::new();
            let normalization = scale / (2 * size) as f32;
            for taps in ir[offset..end].chunks(size) {
                let mut spectrum = vec![Complex32::default(); size];
                for (i, &tap) in taps.iter().enumerate() {
                    let val = tap * normalization;
                    if i & 1 == 0 {
                        spectrum[i >> 1].re = val;
                    } else {
                        spectrum[i >> 1].im = val;
                    }
                }
                rfft_forward(&mut spectrum, &*forward, &twiddles, &mut scratch);
                kernels.push(spectrum);
            }
            partitions.push(Partition { size, kernels, twiddles, forward, inverse });
            offset = end;
        }
        Self { head, head_fft, partitions }
    }
}

struct PartitionState {
    index: usize,
    filled: usize,
    input: Vec<Vec<Complex32>>,
    work: Vec<Complex32>,
    scratch: Vec<Complex32>,
    pending: Vec<f32>,
    overlap: Vec<f32>,
}

#[inline]
fn complex_mac_slice(work: &mut [Complex32], input: &[Complex32], kernel: &[Complex32]) {
    let len = work.len().min(input.len()).min(kernel.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let mut i = 0;
        let w_ptr = work.as_mut_ptr() as *mut f32;
        let in_ptr = input.as_ptr() as *const f32;
        let k_ptr = kernel.as_ptr() as *const f32;
        // SAFETY: `Complex32` is `#[repr(C)]` `(f32, f32)` and `i + 4 <= len` keeps 8-float `vld2q_f32`/`vst2q_f32` in bounds.
        unsafe {
            while i + 4 <= len {
                let xv = vld2q_f32(in_ptr.add(i * 2));
                let hv = vld2q_f32(k_ptr.add(i * 2));
                let wv = vld2q_f32(w_ptr.add(i * 2));
                let re = vfmsq_f32(vfmaq_f32(wv.0, xv.0, hv.0), xv.1, hv.1);
                let im = vfmaq_f32(vfmaq_f32(wv.1, xv.0, hv.1), xv.1, hv.0);
                vst2q_f32(w_ptr.add(i * 2), float32x4x2_t(re, im));
                i += 4;
            }
            while i < len {
                *work.get_unchecked_mut(i) += *input.get_unchecked(i) * *kernel.get_unchecked(i);
                i += 1;
            }
            return;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for ((out, x), h) in work[..len].iter_mut().zip(&input[..len]).zip(&kernel[..len]) {
        *out += x * h;
    }
}

#[inline]
fn complex_slice_as_f32(s: &[Complex32]) -> &[f32] {
    // SAFETY: `Complex32` is `#[repr(C)]` `{ re: f32, im: f32 }`, so `len` elements are `2 * len` contiguous `f32`s.
    unsafe { std::slice::from_raw_parts(s.as_ptr() as *const f32, s.len() * 2) }
}

#[inline]
fn complex_slice_as_f32_mut(s: &mut [Complex32]) -> &mut [f32] {
    // SAFETY: `Complex32` is `#[repr(C)]` `{ re: f32, im: f32 }`, so `len` elements are `2 * len` contiguous `f32`s.
    unsafe { std::slice::from_raw_parts_mut(s.as_mut_ptr() as *mut f32, s.len() * 2) }
}

/// Accumulates `sum_k input[slot_k][1..] * kernels[k][1..]` into `work[1..]` using register tiling
/// so `work` is written once instead of reloaded/stored per FDL slot.
#[inline]
fn fdl_accumulate(work: &mut [Complex32], inputs: &[Vec<Complex32>], kernels: &[Vec<Complex32>], newest_slot: usize) {
    let n_slots = kernels.len();
    let len = work.len();
    if n_slots == 0 || len == 0 {
        return;
    }
    // Bin 0 packs DC (re) and Nyquist (im), purely real.
    let mut dc = 0.0f32;
    let mut nyq = 0.0f32;
    let mut slot = newest_slot;
    for kernel in kernels {
        let inp = &inputs[slot];
        dc += inp[0].re * kernel[0].re;
        nyq += inp[0].im * kernel[0].im;
        slot = slot.checked_sub(1).unwrap_or(inputs.len() - 1);
    }
    work[0] = Complex32::new(dc, nyq);

    if n_slots == 1 {
        let inp = &inputs[newest_slot];
        let ker = &kernels[0];
        work[1..].fill(Complex32::default());
        complex_mac_slice(&mut work[1..], &inp[1..], &ker[1..]);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        // Pre-order pointers in slot order on stack (max typical FDL <= 64; fall back if larger).
        if n_slots <= 64 {
            let mut in_ptrs = [std::ptr::null::<f32>(); 64];
            let mut k_ptrs = [std::ptr::null::<f32>(); 64];
            let mut s = newest_slot;
            for j in 0..n_slots {
                in_ptrs[j] = inputs[s].as_ptr() as *const f32;
                k_ptrs[j] = kernels[j].as_ptr() as *const f32;
                s = s.checked_sub(1).unwrap_or(inputs.len() - 1);
            }
            let w_ptr = work.as_mut_ptr() as *mut f32;
            let mut i = 1usize;
            // SAFETY: every input/kernel/work slice has length `len`, and `Complex32` is `#[repr(C)] (f32, f32)`.
            unsafe {
                while i + 4 <= len {
                    let mut re = vdupq_n_f32(0.0);
                    let mut im = vdupq_n_f32(0.0);
                    let off = i * 2;
                    for j in 0..n_slots {
                        let xv = vld2q_f32((*in_ptrs.get_unchecked(j)).add(off));
                        let hv = vld2q_f32((*k_ptrs.get_unchecked(j)).add(off));
                        re = vfmsq_f32(vfmaq_f32(re, xv.0, hv.0), xv.1, hv.1);
                        im = vfmaq_f32(vfmaq_f32(im, xv.0, hv.1), xv.1, hv.0);
                    }
                    vst2q_f32(w_ptr.add(off), float32x4x2_t(re, im));
                    i += 4;
                }
                while i < len {
                    let mut acc = Complex32::default();
                    let mut s = newest_slot;
                    for kernel in kernels {
                        acc += *inputs[s].get_unchecked(i) * *kernel.get_unchecked(i);
                        s = s.checked_sub(1).unwrap_or(inputs.len() - 1);
                    }
                    *work.get_unchecked_mut(i) = acc;
                    i += 1;
                }
            }
            return;
        }
    }

    work[1..].fill(Complex32::default());
    let mut slot = newest_slot;
    for kernel in kernels {
        let input = &inputs[slot];
        complex_mac_slice(&mut work[1..], &input[1..], &kernel[1..]);
        slot = slot.checked_sub(1).unwrap_or(inputs.len() - 1);
    }
}
impl PartitionState {
    fn new(p: &Partition) -> Self {
        let zeros = vec![Complex32::default(); p.size];
        let scratch_len = p.forward.get_inplace_scratch_len().max(p.inverse.get_inplace_scratch_len());
        Self {
            index: 0,
            filled: 0,
            input: vec![zeros.clone(); p.kernels.len()],
            work: zeros,
            scratch: vec![Complex32::default(); scratch_len],
            pending: vec![0.; p.size],
            overlap: vec![0.; p.size],
        }
    }

    fn add(&mut self, p: &Partition, src: &[f32], dst: &mut [f32]) {
        let mut offset = 0;
        while offset < src.len() {
            let count = (p.size - self.filled).min(src.len() - offset);
            let d = &mut dst[offset..offset + count];
            let pend = &self.pending[self.filled..self.filled + count];
            for (o, &v) in d.iter_mut().zip(pend) {
                *o += v;
            }
            let slot_f32 = complex_slice_as_f32_mut(&mut self.input[self.index]);
            slot_f32[self.filled..self.filled + count].copy_from_slice(&src[offset..offset + count]);
            offset += count;
            self.filled += count;
            if self.filled == p.size {
                self.finish_partition(p);
            }
        }
    }

    fn add_with_precomputed_rfft(&mut self, p: &Partition, spectrum: &[Complex32], dst: &mut [f32]) {
        for (o, &v) in dst.iter_mut().zip(&self.pending[..p.size]) {
            *o += v;
        }
        self.filled = 0;
        self.input[self.index].copy_from_slice(spectrum);
        self.finish_after_forward(p);
    }

    fn finish_partition(&mut self, p: &Partition) {
        self.filled = 0;
        let newest = &mut self.input[self.index];
        newest[p.size / 2..].fill(Complex32::default());
        rfft_forward(newest, &*p.forward, &p.twiddles, &mut self.scratch);
        self.finish_after_forward(p);
    }

    fn finish_after_forward(&mut self, p: &Partition) {
        fdl_accumulate(&mut self.work, &self.input, &p.kernels, self.index);
        rfft_inverse(&mut self.work, &*p.inverse, &p.twiddles, &mut self.scratch);
        let work_f32 = complex_slice_as_f32(&self.work);
        let (first, second) = work_f32.split_at(p.size);
        for ((p_out, &w), &ov) in self.pending.iter_mut().zip(first).zip(&self.overlap) {
            *p_out = w + ov;
        }
        self.overlap.copy_from_slice(second);
        self.index = (self.index + 1) % self.input.len();
    }
}

struct Path {
    kernel: Arc<Kernel>,
    previous: Block,
    head_work: Vec<Complex32>,
    head_scratch: Vec<Complex32>,
    head_overlap: Block,
    head_fft_valid: bool,
    partitions: Vec<PartitionState>,
}
impl Path {
    fn new(kernel: Arc<Kernel>) -> Self {
        let partitions = kernel.partitions.iter().map(PartitionState::new).collect();
        let (head_work, head_scratch) = if let Some(hf) = &kernel.head_fft {
            let slen = hf.forward.get_inplace_scratch_len().max(hf.inverse.get_inplace_scratch_len());
            (vec![Complex32::default(); QUANTUM], vec![Complex32::default(); slen])
        } else {
            (Vec::new(), Vec::new())
        };
        Self {
            kernel,
            previous: [0.; QUANTUM],
            head_work,
            head_scratch,
            head_overlap: [0.; QUANTUM],
            head_fft_valid: true,
            partitions,
        }
    }

    fn add(&mut self, src: &[f32], dst: &mut [f32]) {
        if let Some(hf) = &self.kernel.head_fft {
            if src.len() == QUANTUM {
                let wf = complex_slice_as_f32_mut(&mut self.head_work);
                wf[..QUANTUM].copy_from_slice(src);
                wf[QUANTUM..].fill(0.0);
                rfft_forward(&mut self.head_work, &*hf.forward, &hf.twiddles, &mut self.head_scratch);
                // Reuse the 256-real forward RFFT for Partition 0 (size == QUANTUM) when aligned.
                let mut part_start = 0;
                if let (Some(state0), Some(part0)) = (self.partitions.first_mut(), self.kernel.partitions.first()) {
                    if part0.size == QUANTUM && state0.filled == 0 {
                        state0.add_with_precomputed_rfft(part0, &self.head_work, dst);
                        part_start = 1;
                    }
                }
                // Bin 0 packs DC (re) and Nyquist (im), purely real.
                self.head_work[0].re *= hf.kernel[0].re;
                self.head_work[0].im *= hf.kernel[0].im;
                for (w, &k) in self.head_work[1..].iter_mut().zip(&hf.kernel[1..]) {
                    *w *= k;
                }
                rfft_inverse(&mut self.head_work, &*hf.inverse, &hf.twiddles, &mut self.head_scratch);
                if self.head_fft_valid {
                    let wf = complex_slice_as_f32(&self.head_work);
                    for ((d, &y), &ov) in dst.iter_mut().zip(&wf[..QUANTUM]).zip(&self.head_overlap) {
                        *d += y + ov;
                    }
                    self.head_overlap.copy_from_slice(&wf[QUANTUM..]);
                    self.previous.copy_from_slice(src);
                } else {
                    self.head_overlap.copy_from_slice(&complex_slice_as_f32(&self.head_work)[QUANTUM..]);
                    self.add_head_direct(src, dst);
                    self.head_fft_valid = true;
                }
                for (state, partition) in self.partitions[part_start..].iter_mut().zip(&self.kernel.partitions[part_start..]) {
                    state.add(partition, src, dst);
                }
                return;
            }
            self.head_fft_valid = false;
        }
        self.add_head_direct(src, dst);
        for (state, partition) in self.partitions.iter_mut().zip(&self.kernel.partitions) {
            state.add(partition, src, dst);
        }
    }

    fn add_head_direct(&mut self, src: &[f32], dst: &mut [f32]) {
        let mut samples = [0.; QUANTUM * 2];
        samples[..QUANTUM].copy_from_slice(&self.previous);
        samples[QUANTUM..QUANTUM + src.len()].copy_from_slice(src);
        self.previous.copy_from_slice(&samples[src.len()..src.len() + QUANTUM]);
        let mut chunks = self.kernel.head.chunks_exact(4);
        for chunk in &mut chunks {
            let [(k0, v0), (k1, v1), (k2, v2), (k3, v3)] = *chunk else { unreachable!() };
            let s0 = &samples[QUANTUM - k0..];
            let s1 = &samples[QUANTUM - k1..];
            let s2 = &samples[QUANTUM - k2..];
            let s3 = &samples[QUANTUM - k3..];
            for i in 0..dst.len() {
                dst[i] += s0[i] * v0 + s1[i] * v1 + s2[i] * v2 + s3[i] * v3;
            }
        }
        for &(k, value) in chunks.remainder() {
            for (output, input) in dst.iter_mut().zip(&samples[QUANTUM - k..]) {
                *output += input * value;
            }
        }
    }
}

pub struct Convolver {
    paths: Vec<Path>,
    impulse_channels: usize,
    impulse_length: usize,
    stereo_tail: usize,
    mono_tail: usize,
}

impl Convolver {
    /// The caller has acquired the immutable impulse channels from an AudioBuffer.
    pub fn new(impulse: &[Vec<f32>], sample_rate: f64, normalize: bool) -> Option<Self> {
        let length = impulse.first()?.len();
        let channels = impulse.len();
        if !matches!(channels, 1 | 2 | 4) || length == 0 || impulse.iter().any(|c| c.len() != length) {
            return None;
        }
        let mut scale = 1.;
        if normalize {
            let energy = impulse.iter().flatten().map(|&v| f64::from(v).powi(2)).sum::<f64>();
            let rms = (energy / (channels as f64 * length as f64)).sqrt();
            let power = if rms.is_finite() { rms.max(0.000125) } else { 0.000125 };
            scale = 0.00125 * (44100. / sample_rate) / power;
            if channels == 4 {
                scale *= 0.5;
            }
        }
        let mut planner = FftPlanner::new();
        let mut kernels: Vec<_> =
            impulse.iter().map(|ch| Arc::new(Kernel::new(ch, scale as f32, &mut planner))).collect();
        if channels == 1 {
            kernels.push(kernels[0].clone());
            kernels.push(kernels[0].clone());
        }
        Some(Self {
            paths: kernels.into_iter().map(Path::new).collect(),
            impulse_channels: channels,
            impulse_length: length,
            stereo_tail: 0,
            mono_tail: 0,
        })
    }

    /// A mono impulse preserves the input width and honors channelInterpretation
    /// when its mono response contributes to a later stereo quantum. Stereo
    /// impulses route input channels independently; four channels form a matrix.
    pub fn render(&mut self, left: &Block, right: Option<&Block>, speakers: bool, out: &mut [Block; 2]) -> usize {
        let [l, r] = out;
        self.render_block(left, right.map(|channel| channel.as_slice()), speakers, l, r)
    }

    /// Render equally sized channel slices without padding or delaying the output.
    pub fn render_block(
        &mut self,
        left: &[f32],
        right: Option<&[f32]>,
        speakers: bool,
        l: &mut [f32],
        r: &mut [f32],
    ) -> usize {
        assert_eq!(left.len(), l.len());
        assert_eq!(left.len(), r.len());
        assert!(right.is_none_or(|channel| channel.len() == left.len()));
        let stereo_output = self.impulse_channels != 1 || right.is_some() || self.stereo_tail > 0;
        for (index, ((input, l), r)) in
            left.chunks(QUANTUM).zip(l.chunks_mut(QUANTUM)).zip(r.chunks_mut(QUANTUM)).enumerate()
        {
            let start = index * QUANTUM;
            self.render_chunk(
                input,
                right.map(|channel| &channel[start..start + input.len()]),
                speakers,
                stereo_output,
                l,
                r,
            );
        }
        if stereo_output {
            2
        } else {
            1
        }
    }

    fn render_chunk(
        &mut self,
        left: &[f32],
        right: Option<&[f32]>,
        speakers: bool,
        stereo_output: bool,
        l: &mut [f32],
        r: &mut [f32],
    ) {
        const SILENCE: Block = [0.; QUANTUM];
        let silence = &SILENCE[..left.len()];
        let stereo = right.is_some();
        l.fill(0.);
        r.fill(0.);
        if self.impulse_channels == 1 {
            if !stereo || self.mono_tail > 0 {
                self.paths[0].add(if stereo { silence } else { left }, l);
                if stereo_output && speakers {
                    r.copy_from_slice(l);
                }
            }
            if stereo_output {
                self.paths[1].add(if stereo { left } else { silence }, l);
                self.paths[2].add(right.unwrap_or(silence), r);
            }
            self.mono_tail = if stereo { self.mono_tail.saturating_sub(left.len()) } else { self.impulse_length - 1 };
            self.stereo_tail =
                if stereo { self.impulse_length - 1 } else { self.stereo_tail.saturating_sub(left.len()) };
            return;
        }

        let right = right.unwrap_or(left);
        self.paths[0].add(left, l);
        if self.impulse_channels == 4 {
            // Lout = L*IR0 + R*IR2. Rout = L*IR1 + R*IR3.
            self.paths[1].add(left, r);
            self.paths[2].add(right, l);
            self.paths[3].add(right, r);
        } else {
            self.paths[1].add(right, r);
        }
    }
}

impl Convolver {
    /// Bytes in the long-lived DSP arrays (excluding shared FFT plans).
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        let kernel_bytes: usize = self.paths[..self.impulse_channels]
            .iter()
            .map(|p| {
                p.kernel.head.capacity() * size_of::<(usize, f32)>()
                    + p.kernel
                        .partitions
                        .iter()
                        .flat_map(|partition| &partition.kernels)
                        .map(|v| v.capacity() * size_of::<Complex32>())
                        .sum::<usize>()
            })
            .sum();
        kernel_bytes
            + self
                .paths
                .iter()
                .flat_map(|p| &p.partitions)
                .map(|s| {
                    (s.work.capacity() + s.scratch.capacity() + s.input.iter().map(Vec::capacity).sum::<usize>())
                        * size_of::<Complex32>()
                        + (s.pending.capacity() + s.overlap.capacity()) * size_of::<f32>()
                })
                .sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irregular_blocks_match_direct_convolution() {
        let mut impulse = vec![0.; 8301];
        let taps = [(0, 1.), (73, -0.5), (127, 0.25), (128, 0.5), (511, -0.25), (4096, 0.25), (8300, 0.5)];
        for (delay, gain) in taps {
            impulse[delay] = gain;
        }
        let mut signal: Vec<_> = (0..789).map(|index| (index % 23) as f32 / 23.).collect();
        signal.resize(signal.len() + impulse.len() - 1, 0.);
        let mut engine = Convolver::new(&[impulse], 48000., false).unwrap();
        let mut start = 0;
        for size in [1, 63, 129, 511, 128, 37].into_iter().cycle() {
            let end = (start + size).min(signal.len());
            let mut left = vec![0.; end - start];
            let mut right = left.clone();
            assert_eq!(engine.render_block(&signal[start..end], None, true, &mut left, &mut right), 1);
            for (frame, sample) in (start..end).zip(left) {
                let expected: f32 =
                    taps.iter().filter_map(|&(delay, gain)| frame.checked_sub(delay).map(|i| signal[i] * gain)).sum();
                assert!((sample - expected).abs() < 2e-5, "frame {frame}: {sample} != {expected}");
            }
            start = end;
            if start == signal.len() {
                break;
            }
        }
    }

    #[test]
    fn stereo_tail_counts_frames_not_quanta() {
        let mut impulse = vec![0.; 131];
        impulse[130] = 1.;
        let mut engine = Convolver::new(&[impulse], 48000., false).unwrap();
        assert_eq!(engine.render_block(&[0.], Some(&[1.]), true, &mut [0.], &mut [0.]), 2);
        assert_eq!(engine.render_block(&[0.; 129], None, true, &mut [0.; 129], &mut [0.; 129]), 2);
        let mut right = [0.];
        assert_eq!(engine.render_block(&[0.], None, true, &mut [0.], &mut right), 2);
        assert!((right[0] - 1.).abs() < 1e-6);
        assert_eq!(engine.render_block(&[0.], None, true, &mut [0.], &mut right), 1);
    }
}
