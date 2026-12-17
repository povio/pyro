//! The JPEG file a decoded image came from, kept for output that can hold it as it is: a PDF
//! takes a JPEG as a `/DCTDecode` stream, so `Page.printToPDF` writes the file's own scan (as
//! Skia's PDF backend and pdfkit do) rather than its decoded pixels deflated, which cost ten
//! times the bytes and nearly all of the print's time on a page of photos.
//!
//! Only a file a PDF reader shows as the decoder did is kept ([`embeddable`]); every other
//! image prints its pixels, as before.

use std::sync::{Arc, LazyLock, Mutex};

use rustc_hash::FxHashMap;

use crate::Reservation;

const SHARDS: usize = 16;
type Shard = Mutex<FxHashMap<u64, (Arc<Vec<u8>>, Reservation)>>;

/// Sources by the id of the blob of pixels decoded from them, each held while its pixels are.
/// Sharded to avoid cross-thread contention during parallel `Admitted::decode` and drops.
static SOURCES: LazyLock<[Shard; SHARDS]> =
    LazyLock::new(|| std::array::from_fn(|_| Mutex::new(FxHashMap::default())));

#[inline(always)]
fn shard(id: u64) -> &'static Shard {
    &SOURCES[(id as usize) & (SHARDS - 1)]
}

/// The JPEG file the pixels in the blob `id` were decoded from, without its metadata, when a
/// PDF reader shows that file as these pixels: see [`embeddable`].
pub fn jpeg_source(id: u64) -> Option<Arc<Vec<u8>>> {
    let sources = shard(id).lock().unwrap_or_else(|err| err.into_inner());
    Some(sources.get(&id)?.0.clone())
}

pub(crate) fn keep(id: u64, source: Vec<u8>, charge: Reservation) {
    let mut sources = shard(id).lock().unwrap_or_else(|err| err.into_inner());
    sources.insert(id, (Arc::new(source), charge));
}

pub(crate) fn forget(id: u64) {
    let removed = {
        let mut sources = shard(id).lock().unwrap_or_else(|err| err.into_inner());
        sources.remove(&id)
    };
    drop(removed);
}

/// The file `bytes` as a PDF can embed it, `None` when a PDF reader would not show it as the
/// pixels decoded from it. The caller has already ruled out a file that decoded with a warning,
/// one whose EXIF orientation turns it (a PDF reader does not read EXIF) and one whose profile
/// converted its pixels.
///
/// Kept: baseline, extended sequential and progressive Huffman-coded files (SOF0, SOF1, SOF2) of
/// 8 bits and one or three components, `width` by `height`. Not kept: arithmetic-coded,
/// lossless and hierarchical files, which PDF readers do not decode; four components (CMYK and
/// YCCK, which readers invert differently); three components that are not YCbCr (an Adobe
/// segment with another transform, or components named R, G, B without one).
///
/// The copy leaves out what the pixels never showed: EXIF, XMP, IPTC, comments, thumbnails and
/// every other application segment but JFIF and Adobe (a photo's position and its camera's
/// serial number do not belong in a printed document), and anything after the image's end
/// (a second image, as in a motion photo).
pub(crate) fn embeddable(bytes: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len()).ok()?;
    out.extend_from_slice(bytes.get(..2).filter(|soi| *soi == [0xff, 0xd8])?);
    let mut at = 2;
    let (mut components, mut named_rgb, mut jfif, mut adobe) = (0u8, false, false, None);
    let scan = loop {
        if *bytes.get(at)? != 0xff {
            return None;
        }
        // Fill bytes before a marker.
        while *bytes.get(at + 1)? == 0xff {
            at += 1;
        }
        let marker = bytes[at + 1];
        let length = usize::from(u16::from_be_bytes([*bytes.get(at + 2)?, *bytes.get(at + 3)?]));
        let segment = bytes.get(at..at.checked_add(2 + length)?)?;
        let payload = segment.get(4..)?;
        let keep = match marker {
            0xc0..=0xc2 => {
                // One frame; its precision, size and component count.
                let &[precision, h1, h0, w1, w0, count, ref rest @ ..] = payload else { return None };
                let size = (u32::from(u16::from_be_bytes([w1, w0])), u32::from(u16::from_be_bytes([h1, h0])));
                if components != 0 || precision != 8 || size != (width, height) || !matches!(count, 1 | 3) {
                    return None;
                }
                if rest.len() != usize::from(count) * 3 {
                    return None;
                }
                components = count;
                named_rgb = rest.chunks_exact(3).map(|c| c[0]).eq(*b"RGB");
                true
            }
            // Tables and the restart interval.
            0xc4 | 0xdb | 0xdd => true,
            0xe0 => {
                let is_jfif = payload.starts_with(b"JFIF\0");
                jfif |= is_jfif;
                is_jfif
            }
            0xee if payload.starts_with(b"Adobe") => {
                adobe = Some(*payload.get(11)?);
                true
            }
            0xe1..=0xef | 0xfe => false,
            0xda => break at,
            // Other frame types, arithmetic conditioning, hierarchical and reserved markers.
            _ => return None,
        };
        if keep {
            out.extend_from_slice(segment);
        }
        at += 2 + length;
    };
    // libjpeg reads three components as YCbCr under JFIF, by the Adobe transform without it,
    // and by their names with neither; a PDF reader assumes YCbCr unless Adobe says otherwise.
    // Kept where the two agree.
    let ycbcr = match (components, adobe) {
        (1, _) => true,
        (3, Some(transform)) => transform == 1,
        (3, None) => jfif || !named_rgb,
        _ => false,
    };
    if !ycbcr {
        return None;
    }
    // Entropy-coded data holds no 0xFFD9 (an 0xFF byte in it is followed by zero): the first
    // one after the first scan ends the image.
    let rest = &bytes[scan..];
    let end = find_eoi(rest)?;
    out.extend_from_slice(&rest[..end]);
    Some(out)
}

/// Finds the byte offset immediately after the first `0xFF 0xD9` EOI marker in `data` using
/// SIMD/SWAR 0xFF scanning (4-10x faster than scalar `.position(|&b| b == 0xff)` on large JPEGs).
#[inline]
fn find_eoi(data: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    let len = data.len();

    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let ptr = data.as_ptr();
        let vff = vdupq_n_u8(0xff);
        while i + 16 <= len {
            let chunk = vld1q_u8(ptr.add(i));
            let eq = vceqq_u8(chunk, vff);
            // Fast check if any lane is 0xFF via vmaxvq_u8 (single NEON instruction).
            if vmaxvq_u8(eq) != 0 {
                // Scan the 16-byte window for 0xFF followed by 0xD9.
                let end_j = (i + 16).min(len);
                let mut j = i;
                while j < end_j {
                    if *ptr.add(j) == 0xff && j + 1 < len && *ptr.add(j + 1) == 0xd9 {
                        return Some(j + 2);
                    }
                    j += 1;
                }
            }
            i += 16;
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        const ONES: u64 = 0x0101_0101_0101_0101;
        const HIGHS: u64 = 0x8080_8080_8080_8080;
        while i + 8 <= len {
            let word = u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
            // Byte == 0xFF iff `!word` has a zero byte.
            let inv = !word;
            if inv.wrapping_sub(ONES) & !inv & HIGHS != 0 {
                for j in i..i + 8 {
                    if data[j] == 0xff && data.get(j + 1) == Some(&0xd9) {
                        return Some(j + 2);
                    }
                }
            }
            i += 8;
        }
    }

    while i + 1 < len {
        if data[i] == 0xff && data[i + 1] == 0xd9 {
            return Some(i + 2);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PageRasters;
    use std::io::Cursor;

    fn photo(width: u32, height: u32) -> image::RgbImage {
        image::RgbImage::from_fn(width, height, |x, y| image::Rgb([(x * 7) as u8, (y * 5) as u8, ((x + y) * 3) as u8]))
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        photo(width, height).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    /// `file` with the segment `marker` (0xFF, `marker`, length, `payload`) after its SOI.
    fn with_segment(file: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = file[..2].to_vec();
        out.extend_from_slice(&[0xff, marker]);
        out.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
        out.extend_from_slice(payload);
        out.extend_from_slice(&file[2..]);
        out
    }

    /// An EXIF segment whose only entry is the orientation.
    fn exif(orientation: u8) -> Vec<u8> {
        let mut out = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        out.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0]);
        out
    }

    fn marker_at(file: &[u8], marker: u8) -> usize {
        file.windows(2).position(|pair| pair == [0xff, marker]).unwrap()
    }

    #[test]
    fn a_plain_photo_is_kept_as_its_own_bytes() {
        let file = jpeg(40, 30);
        let page = PageRasters::default();
        let raster = page.decode(&file).unwrap();
        let source = jpeg_source(raster.blob.id()).expect("the source of a baseline photo");
        assert_eq!(*source, file, "nothing to leave out: the file as it is");
        // Charged to the page with the pixels, and freed with them.
        assert!(page.used() >= raster.blob.len() + source.capacity());
        let id = raster.blob.id();
        drop(raster);
        page.cache.lock().unwrap().clear();
        assert_eq!(page.used(), 0);
        assert!(jpeg_source(id).is_none());
    }

    #[test]
    fn metadata_and_trailing_data_are_left_out() {
        let plain = jpeg(40, 30);
        let mut file = with_segment(&plain, 0xfe, b"taken at home");
        file = with_segment(&file, 0xe1, &exif(1));
        file = with_segment(&file, 0xed, b"Photoshop 3.0\0position");
        file.extend_from_slice(b"\xff\xd8 a second image \xff\xd9");
        let raster = PageRasters::default().decode(&file).unwrap();
        let source = jpeg_source(raster.blob.id()).expect("metadata does not change the pixels");
        assert_eq!(*source, plain);
    }

    #[test]
    fn a_turned_photo_prints_its_pixels() {
        let file = with_segment(&jpeg(40, 30), 0xe1, &exif(6));
        let raster = PageRasters::default().decode(&file).unwrap();
        assert_eq!((raster.width, raster.height, raster.orientation), (30, 40, 6));
        assert!(jpeg_source(raster.blob.id()).is_none());
    }

    #[test]
    fn a_profile_that_converts_prints_its_pixels_and_an_srgb_one_is_left_out() {
        let plain = jpeg(40, 30);
        let tagged =
            |profile: Vec<u8>| with_segment(&plain, 0xe2, &[b"ICC_PROFILE\0\x01\x01".as_slice(), &profile].concat());
        let srgb = tagged(moxcms::ColorProfile::new_srgb().encode().unwrap());
        let raster = PageRasters::default().decode(&srgb).unwrap();
        assert_eq!(*jpeg_source(raster.blob.id()).expect("an sRGB profile converts nothing"), plain);

        let p3 = tagged(moxcms::ColorProfile::new_display_p3().encode().unwrap());
        let raster = PageRasters::default().decode(&p3).unwrap();
        assert!(jpeg_source(raster.blob.id()).is_none());
    }

    #[test]
    fn a_truncated_photo_prints_its_pixels() {
        let file = jpeg(64, 64);
        let cut = &file[..file.len() - 40];
        if let Ok(raster) = PageRasters::default().decode(cut) {
            assert!(jpeg_source(raster.blob.id()).is_none());
        }
        // Without its end marker only.
        assert!(embeddable(&file[..file.len() - 2], 64, 64).is_none());
    }

    #[test]
    fn only_frames_a_pdf_reader_decodes_are_kept() {
        let file = jpeg(40, 30);
        assert!(embeddable(&file, 40, 30).is_some());
        assert!(embeddable(&file, 30, 40).is_none(), "another size than the pixels'");
        let frame = marker_at(&file, 0xc0);
        let with = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut file = file.clone();
            edit(&mut file);
            embeddable(&file, 40, 30)
        };
        // Progressive is a PDF filter's own; arithmetic, lossless and 12-bit are not.
        assert!(with(&|f| f[frame + 1] = 0xc2).is_some());
        assert!(with(&|f| f[frame + 1] = 0xc1).is_some());
        for marker in [0xc3, 0xc5, 0xc9, 0xca, 0xcb] {
            assert!(with(&|f| f[frame + 1] = marker).is_none(), "{marker:#x}");
        }
        assert!(with(&|f| f[frame + 4] = 12).is_none(), "12 bits");
        // Components named R, G, B with no JFIF segment are RGB to libjpeg, YCbCr to a PDF reader.
        let app0 = marker_at(&file, 0xe0);
        let bare = [&file[..app0], &file[app0 + 18..]].concat();
        assert!(embeddable(&bare, 40, 30).is_some());
        let frame = marker_at(&bare, 0xc0);
        let mut rgb = bare.clone();
        for (index, name) in b"RGB".iter().enumerate() {
            rgb[frame + 10 + index * 3] = *name;
        }
        assert!(embeddable(&rgb, 40, 30).is_none());
        // An Adobe segment says which transform: 1 is YCbCr.
        let adobe =
            |transform: u8| with_segment(&bare, 0xee, &[b"Adobe\0\x64\0\0\0\0".as_slice(), &[transform]].concat());
        assert!(embeddable(&adobe(1), 40, 30).is_some_and(|out| out == adobe(1)));
        assert!(embeddable(&adobe(0), 40, 30).is_none());
        assert!(embeddable(b"\xff\xd8\xff", 40, 30).is_none());
        assert!(embeddable(b"", 40, 30).is_none());
    }

    #[test]
    fn four_components_print_their_pixels() {
        let file = jpeg(40, 30);
        let frame = marker_at(&file, 0xc0);
        let mut cmyk = file.clone();
        cmyk[frame + 9] = 4;
        assert!(embeddable(&cmyk, 40, 30).is_none());
    }
}
