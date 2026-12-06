//! CSS Color 5 `@color-profile` ICC lookup and `color(--name ...)` resolution via `pyro_raster::icc`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use pyro_raster::icc::{IccRenderingIntent, SrgbProfileTransform};
use style::color::{AbsoluteColor, ColorSpace};
use style::stylesheets::{ColorProfileName, ColorProfileRenderingIntent};

struct CachedTransform {
    bytes: Weak<Vec<u8>>,
    transform: SrgbProfileTransform,
}

thread_local! {
    static TRANSFORM_CACHE: RefCell<HashMap<(usize, u8), CachedTransform>> = RefCell::new(HashMap::new());
}

fn to_icc_intent(intent: Option<ColorProfileRenderingIntent>) -> IccRenderingIntent {
    match intent.unwrap_or_default() {
        ColorProfileRenderingIntent::RelativeColorimetric => IccRenderingIntent::RelativeColorimetric,
        ColorProfileRenderingIntent::AbsoluteColorimetric => IccRenderingIntent::AbsoluteColorimetric,
        ColorProfileRenderingIntent::Perceptual => IccRenderingIntent::Perceptual,
        ColorProfileRenderingIntent::Saturation => IccRenderingIntent::Saturation,
    }
}

fn transform_for(bytes: &Arc<Vec<u8>>, intent: IccRenderingIntent) -> Option<SrgbProfileTransform> {
    let key = (Arc::as_ptr(bytes) as usize, intent as u8);
    if let Some(hit) = TRANSFORM_CACHE.with(|cache| {
        let cache = cache.borrow();
        let entry = cache.get(&key)?;
        let alive = entry.bytes.upgrade()?;
        Arc::ptr_eq(&alive, bytes).then(|| entry.transform.clone())
    }) {
        return Some(hit);
    }

    let transform = SrgbProfileTransform::new(bytes, intent)?;
    TRANSFORM_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= 64 {
            cache.retain(|_, v| v.bytes.strong_count() > 0);
        }
        cache.insert(
            key,
            CachedTransform {
                bytes: Arc::downgrade(bytes),
                transform: transform.clone(),
            },
        );
    });
    Some(transform)
}

/// Runs `f` with the document's active `@color-profile` ICC profiles installed for
/// `color(--name ...)` resolution. Returns `f()` directly when the document defines none.
pub(crate) fn with_document_color_profiles<R>(
    doc: &mut blitz_dom::BaseDocument,
    f: impl FnOnce(&mut blitz_dom::BaseDocument) -> R,
) -> R {
    if !doc.has_color_profiles() {
        return f(doc);
    }
    let mut active: Vec<(ColorProfileName, IccRenderingIntent, Arc<Vec<u8>>)> = Vec::new();
    for rule in doc.color_profile_rules() {
        let Some(url) = rule.src.as_ref().and_then(|s| s.url()) else {
            continue;
        };
        let Some(bytes) = doc.color_profile_bytes(url.as_str()) else {
            continue;
        };
        let intent = to_icc_intent(rule.rendering_intent);
        if let Some(existing) = active.iter_mut().find(|(name, _, _)| *name == rule.name) {
            existing.1 = intent;
            existing.2 = bytes.clone();
        } else {
            active.push((rule.name.clone(), intent, bytes.clone()));
        }
    }
    if active.is_empty() {
        return f(doc);
    }
    let resolver = |name: &ColorProfileName, channels: &[f32], alpha: f32| -> Option<AbsoluteColor> {
        let (_, intent, bytes) = active.iter().find(|(n, _, _)| n == name)?;
        let transform = transform_for(bytes, *intent)?;
        let [r, g, b] = transform.to_srgb(channels)?;
        Some(AbsoluteColor::new(
            ColorSpace::Srgb,
            Some(r),
            Some(g),
            Some(b),
            Some(alpha),
        ))
    };
    style::values::computed::color::with_color_profile_resolver(&resolver, || f(doc))
}
