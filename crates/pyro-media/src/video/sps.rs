//! The parts of an H.264 sequence parameter set WebCodecs decoding needs (ISO/IEC 14496-10 7.3.2.1.1):
//! the VUI colour description and the reordering depth.

#[derive(Clone, Copy, Debug)]
pub(super) struct SpsInfo {
    pub profile: u8,
    /// colour_primaries, transfer_characteristics and matrix_coefficients are all BT.709 (1) and
    /// video_full_range_flag is 0.
    pub bt709_limited: bool,
    /// matrix_coefficients of the VUI colour description, when it carries one.
    pub matrix: Option<u8>,
    /// video_full_range_flag of the VUI.
    pub full_range: bool,
    /// bitstream_restriction max_num_reorder_frames, when the VUI carries one.
    pub reorder: Option<u32>,
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at >> 3)?;
        self.at += 1;
        Some(u32::from(byte >> (7 - ((self.at - 1) & 7)) & 1))
    }

    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.u(zeros)?)) as u32)
    }

    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        Some(if k & 1 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.bit()? == 1)
    }
}

fn hrd(r: &mut Bits) -> Option<()> {
    let count = r.ue()?.checked_add(1)?;
    r.u(8)?;
    for _ in 0..count.min(32) {
        r.ue()?;
        r.ue()?;
        r.bit()?;
    }
    r.u(20)?;
    Some(())
}

/// `nal` is the SPS NAL unit with its header byte. Anything malformed or truncated reads as None.
pub(super) fn parse(nal: &[u8]) -> Option<SpsInfo> {
    // Remove emulation prevention bytes (00 00 03).
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal.get(1..)? {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        rbsp.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    let mut r = Bits { data: &rbsp, at: 0 };
    let profile = r.u(8)? as u8;
    r.u(16)?;
    r.ue()?;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = r.ue()?;
        if chroma == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.flag()? {
            let lists = if chroma != 3 { 8 } else { 12 };
            for i in 0..lists {
                if r.flag()? {
                    let (mut last, mut next) = (8i32, 8i32);
                    let size = if i < 6 { 16 } else { 64 };
                    for _ in 0..size {
                        if next != 0 {
                            // i64: an attacker's delta_scale can be any 32-bit value.
                            next = (i64::from(last) + i64::from(r.se()?)).rem_euclid(256) as i32;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()?.min(255) {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?;
    r.bit()?;
    r.ue()?;
    r.ue()?;
    if !r.flag()? {
        r.bit()?;
    }
    r.bit()?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let mut info = SpsInfo { profile, bt709_limited: false, matrix: None, full_range: false, reorder: None };
    if !r.flag()? {
        return Some(info);
    }
    // vui_parameters
    if r.flag()? && r.u(8)? == 255 {
        r.u(16)?;
        r.u(16)?;
    }
    if r.flag()? {
        r.bit()?;
    }
    if r.flag()? {
        r.u(3)?;
        let full_range = r.flag()?;
        info.full_range = full_range;
        if r.flag()? {
            let (primaries, transfer, matrix) = (r.u(8)?, r.u(8)?, r.u(8)?);
            info.matrix = Some(matrix as u8);
            info.bt709_limited = primaries == 1 && transfer == 1 && matrix == 1 && !full_range;
        }
    }
    if r.flag()? {
        r.ue()?;
        r.ue()?;
    }
    if r.flag()? {
        r.u(16)?;
        r.u(16)?;
        r.u(16)?;
        r.u(16)?;
        r.bit()?;
    }
    let nal_hrd = r.flag()?;
    if nal_hrd {
        hrd(&mut r)?;
    }
    let vcl_hrd = r.flag()?;
    if vcl_hrd {
        hrd(&mut r)?;
    }
    if nal_hrd || vcl_hrd {
        r.bit()?;
    }
    r.bit()?;
    if r.flag()? {
        r.bit()?;
        for _ in 0..4 {
            r.ue()?;
        }
        info.reorder = Some(r.ue()?);
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn reads_the_vui_colour_description_and_reorder_depth() {
        // OpenH264's baseline SPS with VuiConfig::bt709(): colour description 1/1/1, limited range.
        let sps = [0x67, 0x42, 0xc0, 0x1e, 0x8c, 0x68, 0x14, 0x1b, 0xf9, 0x66, 0xa0, 0x20, 0x20, 0x20, 0xf0, 0x88, 0x46, 0xa0];
        let info = parse(&sps).unwrap();
        assert!(info.bt709_limited);
        assert_eq!(info.reorder, Some(0));
        // x264 High profile SPS without a colour description, two reordered frames.
        let sps = [
            0x67, 0x64, 0x00, 0x0c, 0xac, 0xd9, 0x41, 0x41, 0xfb, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03,
            0x01, 0x48, 0xf1, 0x42, 0x99, 0x60,
        ];
        let info = parse(&sps).unwrap();
        assert!(!info.bt709_limited);
        assert_eq!(info.reorder, Some(2));
    }
}
