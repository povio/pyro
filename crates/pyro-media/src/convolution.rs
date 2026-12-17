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

struct Kernel {
    head: Vec<(usize, f32)>,
    partitions: Vec<Partition>,
}

impl Kernel {
    fn new(ir: &[f32], scale: f32, planner: &mut FftPlanner<f32>) -> Self {
        let head: Vec<(usize, f32)> =
            ir.iter().take(QUANTUM).enumerate().filter(|(_, x)| **x != 0.0).map(|(i, x)| (i, x * scale)).collect();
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
        Self { head, partitions }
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
            let slot = &mut self.input[self.index];
            for index in 0..count {
                let pos = self.filled + index;
                dst[offset + index] += self.pending[pos];
                let sample = src[offset + index];
                if pos & 1 == 0 {
                    slot[pos >> 1].re = sample;
                } else {
                    slot[pos >> 1].im = sample;
                }
            }
            offset += count;
            self.filled += count;
            if self.filled == p.size {
                self.finish_partition(p);
            }
        }
    }

    fn finish_partition(&mut self, p: &Partition) {
        self.filled = 0;
        let newest = &mut self.input[self.index];
        newest[p.size / 2..].fill(Complex32::default());
        rfft_forward(newest, &*p.forward, &p.twiddles, &mut self.scratch);
        self.work.fill(Complex32::default());
        let mut slot = self.index;
        for kernel in &p.kernels {
            let input = &self.input[slot];
            // Bin 0 packs DC (re) and Nyquist (im), which are purely real and multiply component-wise.
            self.work[0].re += input[0].re * kernel[0].re;
            self.work[0].im += input[0].im * kernel[0].im;
            complex_mac_slice(&mut self.work[1..], &input[1..], &kernel[1..]);
            slot = slot.checked_sub(1).unwrap_or(self.input.len() - 1);
        }
        rfft_inverse(&mut self.work, &*p.inverse, &p.twiddles, &mut self.scratch);
        let half = p.size / 2;
        for i in 0..half {
            let z0 = self.work[i];
            let z1 = self.work[half + i];
            self.pending[2 * i] = z0.re + self.overlap[2 * i];
            self.pending[2 * i + 1] = z0.im + self.overlap[2 * i + 1];
            self.overlap[2 * i] = z1.re;
            self.overlap[2 * i + 1] = z1.im;
        }
        self.index = (self.index + 1) % self.input.len();
    }
}

#[inline]
fn fir_head_add(head: &[(usize, f32)], samples: &[f32; QUANTUM * 2], dst: &mut [f32]) {
    let n = dst.len();
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let mut chunks = head.chunks_exact(4);
        let dst_ptr = dst.as_mut_ptr();
        let s_ptr = samples.as_ptr();
        for chunk in &mut chunks {
            let [(k0, v0), (k1, v1), (k2, v2), (k3, v3)] = *chunk else { unreachable!() };
            let mut i = 0;
            // SAFETY: `k <= QUANTUM`, `i + 4 <= n <= QUANTUM`, so `QUANTUM - k + i + 4 <= 2 * QUANTUM`.
            unsafe {
                let p0 = s_ptr.add(QUANTUM - k0);
                let p1 = s_ptr.add(QUANTUM - k1);
                let p2 = s_ptr.add(QUANTUM - k2);
                let p3 = s_ptr.add(QUANTUM - k3);
                while i + 8 <= n {
                    let mut d0 = vld1q_f32(dst_ptr.add(i));
                    let mut d1 = vld1q_f32(dst_ptr.add(i + 4));
                    d0 = vfmaq_n_f32(d0, vld1q_f32(p0.add(i)), v0);
                    d1 = vfmaq_n_f32(d1, vld1q_f32(p0.add(i + 4)), v0);
                    d0 = vfmaq_n_f32(d0, vld1q_f32(p1.add(i)), v1);
                    d1 = vfmaq_n_f32(d1, vld1q_f32(p1.add(i + 4)), v1);
                    d0 = vfmaq_n_f32(d0, vld1q_f32(p2.add(i)), v2);
                    d1 = vfmaq_n_f32(d1, vld1q_f32(p2.add(i + 4)), v2);
                    d0 = vfmaq_n_f32(d0, vld1q_f32(p3.add(i)), v3);
                    d1 = vfmaq_n_f32(d1, vld1q_f32(p3.add(i + 4)), v3);
                    vst1q_f32(dst_ptr.add(i), d0);
                    vst1q_f32(dst_ptr.add(i + 4), d1);
                    i += 8;
                }
                while i + 4 <= n {
                    let mut d = vld1q_f32(dst_ptr.add(i));
                    d = vfmaq_n_f32(d, vld1q_f32(p0.add(i)), v0);
                    d = vfmaq_n_f32(d, vld1q_f32(p1.add(i)), v1);
                    d = vfmaq_n_f32(d, vld1q_f32(p2.add(i)), v2);
                    d = vfmaq_n_f32(d, vld1q_f32(p3.add(i)), v3);
                    vst1q_f32(dst_ptr.add(i), d);
                    i += 4;
                }
                while i < n {
                    *dst_ptr.add(i) += *p0.add(i) * v0 + *p1.add(i) * v1 + *p2.add(i) * v2 + *p3.add(i) * v3;
                    i += 1;
                }
            }
        }
        for &(k, value) in chunks.remainder() {
            let mut i = 0;
            // SAFETY: as above.
            unsafe {
                let p = s_ptr.add(QUANTUM - k);
                while i + 4 <= n {
                    let d = vfmaq_n_f32(vld1q_f32(dst_ptr.add(i)), vld1q_f32(p.add(i)), value);
                    vst1q_f32(dst_ptr.add(i), d);
                    i += 4;
                }
                while i < n {
                    *dst_ptr.add(i) += *p.add(i) * value;
                    i += 1;
                }
            }
        }
        return;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut chunks = head.chunks_exact(4);
        for chunk in &mut chunks {
            let [(k0, v0), (k1, v1), (k2, v2), (k3, v3)] = *chunk else { unreachable!() };
            let s0 = &samples[QUANTUM - k0..];
            let s1 = &samples[QUANTUM - k1..];
            let s2 = &samples[QUANTUM - k2..];
            let s3 = &samples[QUANTUM - k3..];
            for i in 0..n {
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

struct Path {
    kernel: Arc<Kernel>,
    previous: Block,
    partitions: Vec<PartitionState>,
}
impl Path {
    fn new(kernel: Arc<Kernel>) -> Self {
        let partitions = kernel.partitions.iter().map(PartitionState::new).collect();
        Self { kernel, previous: [0.; QUANTUM], partitions }
    }

    fn add(&mut self, src: &[f32], dst: &mut [f32]) {
        let mut samples = [0.; QUANTUM * 2];
        samples[..QUANTUM].copy_from_slice(&self.previous);
        samples[QUANTUM..QUANTUM + src.len()].copy_from_slice(src);
        self.previous.copy_from_slice(&samples[src.len()..src.len() + QUANTUM]);
        fir_head_add(&self.kernel.head, &samples, dst);
        for (state, partition) in self.partitions.iter_mut().zip(&self.kernel.partitions) {
            state.add(partition, src, dst);
        }
    }
}

/// Shared-FFT 4-channel matrix state: computes `Lout = L*IR0 + R*IR2`, `Rout = L*IR1 + R*IR3`
/// with 2 forward FFTs and 2 inverse FFTs per partition instead of 4 forward + 4 inverse.
struct Matrix4Partition {
    index: usize,
    filled: usize,
    input_l: Vec<Vec<Complex32>>,
    input_r: Vec<Vec<Complex32>>,
    work_l: Vec<Complex32>,
    work_r: Vec<Complex32>,
    scratch: Vec<Complex32>,
    pending_l: Vec<f32>,
    pending_r: Vec<f32>,
    overlap_l: Vec<f32>,
    overlap_r: Vec<f32>,
}

impl Matrix4Partition {
    fn new(p: &Partition) -> Self {
        let zeros = vec![Complex32::default(); p.size];
        let scratch_len = p.forward.get_inplace_scratch_len().max(p.inverse.get_inplace_scratch_len());
        Self {
            index: 0,
            filled: 0,
            input_l: vec![zeros.clone(); p.kernels.len()],
            input_r: vec![zeros.clone(); p.kernels.len()],
            work_l: zeros.clone(),
            work_r: zeros,
            scratch: vec![Complex32::default(); scratch_len],
            pending_l: vec![0.; p.size],
            pending_r: vec![0.; p.size],
            overlap_l: vec![0.; p.size],
            overlap_r: vec![0.; p.size],
        }
    }

    fn add(
        &mut self,
        p0: &Partition,
        p1: &Partition,
        p2: &Partition,
        p3: &Partition,
        src_l: &[f32],
        src_r: &[f32],
        dst_l: &mut [f32],
        dst_r: &mut [f32],
    ) {
        let mut offset = 0;
        while offset < src_l.len() {
            let count = (p0.size - self.filled).min(src_l.len() - offset);
            let slot_l = &mut self.input_l[self.index];
            let slot_r = &mut self.input_r[self.index];
            for index in 0..count {
                let pos = self.filled + index;
                dst_l[offset + index] += self.pending_l[pos];
                dst_r[offset + index] += self.pending_r[pos];
                let sl = src_l[offset + index];
                let sr = src_r[offset + index];
                if pos & 1 == 0 {
                    slot_l[pos >> 1].re = sl;
                    slot_r[pos >> 1].re = sr;
                } else {
                    slot_l[pos >> 1].im = sl;
                    slot_r[pos >> 1].im = sr;
                }
            }
            offset += count;
            self.filled += count;
            if self.filled == p0.size {
                self.finish_partition(p0, p1, p2, p3);
            }
        }
    }

    fn finish_partition(&mut self, p0: &Partition, p1: &Partition, p2: &Partition, p3: &Partition) {
        self.filled = 0;
        let half = p0.size / 2;
        let newest_l = &mut self.input_l[self.index];
        newest_l[half..].fill(Complex32::default());
        rfft_forward(newest_l, &*p0.forward, &p0.twiddles, &mut self.scratch);

        let newest_r = &mut self.input_r[self.index];
        newest_r[half..].fill(Complex32::default());
        rfft_forward(newest_r, &*p0.forward, &p0.twiddles, &mut self.scratch);

        self.work_l.fill(Complex32::default());
        self.work_r.fill(Complex32::default());
        let mut slot = self.index;
        for k in 0..p0.kernels.len() {
            let in_l = &self.input_l[slot];
            let in_r = &self.input_r[slot];
            let k0 = &p0.kernels[k];
            let k1 = &p1.kernels[k];
            let k2 = &p2.kernels[k];
            let k3 = &p3.kernels[k];
            self.work_l[0].re += in_l[0].re * k0[0].re + in_r[0].re * k2[0].re;
            self.work_l[0].im += in_l[0].im * k0[0].im + in_r[0].im * k2[0].im;
            self.work_r[0].re += in_l[0].re * k1[0].re + in_r[0].re * k3[0].re;
            self.work_r[0].im += in_l[0].im * k1[0].im + in_r[0].im * k3[0].im;
            complex_mac_slice(&mut self.work_l[1..], &in_l[1..], &k0[1..]);
            complex_mac_slice(&mut self.work_l[1..], &in_r[1..], &k2[1..]);
            complex_mac_slice(&mut self.work_r[1..], &in_l[1..], &k1[1..]);
            complex_mac_slice(&mut self.work_r[1..], &in_r[1..], &k3[1..]);
            slot = slot.checked_sub(1).unwrap_or(self.input_l.len() - 1);
        }
        rfft_inverse(&mut self.work_l, &*p0.inverse, &p0.twiddles, &mut self.scratch);
        rfft_inverse(&mut self.work_r, &*p0.inverse, &p0.twiddles, &mut self.scratch);
        for i in 0..half {
            let zl0 = self.work_l[i];
            let zl1 = self.work_l[half + i];
            self.pending_l[2 * i] = zl0.re + self.overlap_l[2 * i];
            self.pending_l[2 * i + 1] = zl0.im + self.overlap_l[2 * i + 1];
            self.overlap_l[2 * i] = zl1.re;
            self.overlap_l[2 * i + 1] = zl1.im;

            let zr0 = self.work_r[i];
            let zr1 = self.work_r[half + i];
            self.pending_r[2 * i] = zr0.re + self.overlap_r[2 * i];
            self.pending_r[2 * i + 1] = zr0.im + self.overlap_r[2 * i + 1];
            self.overlap_r[2 * i] = zr1.re;
            self.overlap_r[2 * i + 1] = zr1.im;
        }
        self.index = (self.index + 1) % self.input_l.len();
    }
}

struct Matrix4State {
    kernels: [Arc<Kernel>; 4],
    prev_l: Block,
    prev_r: Block,
    partitions: Vec<Matrix4Partition>,
}

impl Matrix4State {
    fn new(kernels: [Arc<Kernel>; 4]) -> Self {
        let partitions = kernels[0].partitions.iter().map(Matrix4Partition::new).collect();
        Self { kernels, prev_l: [0.; QUANTUM], prev_r: [0.; QUANTUM], partitions }
    }

    fn render(&mut self, left: &[f32], right: &[f32], l: &mut [f32], r: &mut [f32]) {
        let mut sl = [0.; QUANTUM * 2];
        sl[..QUANTUM].copy_from_slice(&self.prev_l);
        sl[QUANTUM..QUANTUM + left.len()].copy_from_slice(left);
        self.prev_l.copy_from_slice(&sl[left.len()..left.len() + QUANTUM]);

        let mut sr = [0.; QUANTUM * 2];
        sr[..QUANTUM].copy_from_slice(&self.prev_r);
        sr[QUANTUM..QUANTUM + right.len()].copy_from_slice(right);
        self.prev_r.copy_from_slice(&sr[right.len()..right.len() + QUANTUM]);

        fir_head_add(&self.kernels[0].head, &sl, l);
        fir_head_add(&self.kernels[1].head, &sl, r);
        fir_head_add(&self.kernels[2].head, &sr, l);
        fir_head_add(&self.kernels[3].head, &sr, r);

        for (idx, state) in self.partitions.iter_mut().enumerate() {
            state.add(
                &self.kernels[0].partitions[idx],
                &self.kernels[1].partitions[idx],
                &self.kernels[2].partitions[idx],
                &self.kernels[3].partitions[idx],
                left,
                right,
                l,
                r,
            );
        }
    }

    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        let kernel_bytes: usize = self
            .kernels
            .iter()
            .map(|k| {
                k.head.capacity() * size_of::<(usize, f32)>()
                    + k.partitions
                        .iter()
                        .flat_map(|p| &p.kernels)
                        .map(|v| v.capacity() * size_of::<Complex32>())
                        .sum::<usize>()
            })
            .sum();
        let state_bytes: usize = self
            .partitions
            .iter()
            .map(|s| {
                (s.work_l.capacity()
                    + s.work_r.capacity()
                    + s.scratch.capacity()
                    + s.input_l.iter().map(Vec::capacity).sum::<usize>()
                    + s.input_r.iter().map(Vec::capacity).sum::<usize>())
                    * size_of::<Complex32>()
                    + (s.pending_l.capacity()
                        + s.pending_r.capacity()
                        + s.overlap_l.capacity()
                        + s.overlap_r.capacity())
                        * size_of::<f32>()
            })
            .sum();
        kernel_bytes + state_bytes
    }
}

pub struct Convolver {
    paths: Vec<Path>,
    matrix4: Option<Box<Matrix4State>>,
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
        if channels == 4 {
            let [k0, k1, k2, k3]: [Arc<Kernel>; 4] = kernels.try_into().ok()?;
            return Some(Self {
                paths: Vec::new(),
                matrix4: Some(Box::new(Matrix4State::new([k0, k1, k2, k3]))),
                impulse_channels: channels,
                impulse_length: length,
                stereo_tail: 0,
                mono_tail: 0,
            });
        }
        if channels == 1 {
            kernels.push(kernels[0].clone());
            kernels.push(kernels[0].clone());
        }
        Some(Self {
            paths: kernels.into_iter().map(Path::new).collect(),
            matrix4: None,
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
        if let Some(m4) = &mut self.matrix4 {
            // Lout = L*IR0 + R*IR2. Rout = L*IR1 + R*IR3 (shared input/output FFTs).
            m4.render(left, right, l, r);
        } else {
            self.paths[0].add(left, l);
            self.paths[1].add(right, r);
        }
    }
}

impl Convolver {
    /// Bytes in the long-lived DSP arrays (excluding shared FFT plans).
    pub fn heap_bytes(&self) -> usize {
        if let Some(m4) = &self.matrix4 {
            return m4.heap_bytes();
        }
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
