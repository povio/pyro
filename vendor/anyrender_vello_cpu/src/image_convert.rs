//! Conversion of [`peniko::ImageData`] to vello_cpu [`Pixmap`]s.

use std::sync::Arc;
use vello_common::pixmap::PixelMetadata;
use vello_cpu::Pixmap;

/// Convert a [`peniko::ImageData`] to a premultiplied RGBA8 [`Pixmap`].
///
/// Equivalent to `ImageSource::from_peniko_image_data`, but computes an exact
/// transparency hint for already-premultiplied images.
///
/// # Panics
///
/// Panics if `image` has a `width` or `height` greater than `u16::MAX`.
pub(crate) fn convert_image(image: &peniko::ImageData) -> Arc<Pixmap> {
    assert!(
        image.width <= u16::MAX as u32 && image.height <= u16::MAX as u32,
        "The image is too big. Its width and height can be no larger than {} pixels.",
        u16::MAX,
    );
    let width = image.width.try_into().unwrap();
    let height = image.height.try_into().unwrap();

    let data = image.data.data();
    let pixel_bytes = data.len() & !3;
    let mut bytes = Vec::with_capacity(pixel_bytes);
    bytes.extend_from_slice(&data[..pixel_bytes]);

    match image.format {
        peniko::ImageFormat::Rgba8 => {}
        peniko::ImageFormat::Bgra8 => {
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        format => unimplemented!("Unsupported image format: {format:?}"),
    }

    // Premultiply non-premultiplied RGBA8 data with exact round-to-nearest (`(c * a + 127) / 255`),
    // matching `pyro_canvas::premultiply` and avoiding `vello_common`'s `(c * a + 255) >> 8` tail.
    let (alpha_type, may_have_transparency) = match image.alpha_type {
        peniko::ImageAlphaType::AlphaPremultiplied => {
            let has_alpha = bytes.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
            (peniko::ImageAlphaType::AlphaPremultiplied, has_alpha)
        }
        peniko::ImageAlphaType::Alpha => {
            let mut has_alpha = false;
            for p in bytes.chunks_exact_mut(4) {
                let a = u32::from(p[3]);
                if a != 255 {
                    has_alpha = true;
                    if a == 0 {
                        p[..3].fill(0);
                    } else {
                        for c in &mut p[..3] {
                            *c = ((u32::from(*c) * a + 127) / 255) as u8;
                        }
                    }
                }
            }
            (peniko::ImageAlphaType::AlphaPremultiplied, has_alpha)
        }
    };

    Arc::new(Pixmap::from_parts(
        bytes,
        width,
        height,
        PixelMetadata::new(alpha_type, may_have_transparency),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};

    fn image(pixels: &[[u8; 4]]) -> ImageData {
        ImageData {
            data: Blob::new(Arc::new(pixels.concat())),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: pixels.len() as u32,
            height: 1,
        }
    }

    #[test]
    fn premultiply() {
        let pixmap = convert_image(&image(&[[100, 150, 200, 128], [10, 20, 30, 255]]));
        assert!(pixmap.may_have_transparency());
        let px = pixmap.data()[0];
        assert_eq!((px.r, px.g, px.b, px.a), (50, 75, 100, 128));
        let px = pixmap.data()[1];
        assert_eq!((px.r, px.g, px.b, px.a), (10, 20, 30, 255));
    }

    #[test]
    fn premultiply_bgra_opaque() {
        let mut img = image(&[[1, 2, 3, 255]; 20]);
        img.format = ImageFormat::Bgra8;
        let pixmap = convert_image(&img);
        assert!(!pixmap.may_have_transparency());
        let px = pixmap.data()[0];
        assert_eq!((px.r, px.g, px.b, px.a), (3, 2, 1, 255));
    }
}
