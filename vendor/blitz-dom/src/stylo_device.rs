//! Management of the Stylo [`Device`]: constructing it from shell state and
//! coalescing changes to it (viewport resizes, zoom, color-scheme and media
//! type changes) so that the stylist device is rebuilt at most once per
//! [`resolve`](crate::BaseDocument::resolve), no matter how many changes
//! occurred since the last resolve.

use std::sync::{Arc, Mutex};

use bitflags::bitflags;
use blitz_traits::shell::{ColorScheme, Pointer, Viewport};
use parley::FontContext;
use selectors::matching::QuirksMode;
use style::device::Device;
use style::device::servo::MediaData;
use style::media_queries::MediaType;
use style::properties::ComputedValues;
use style::properties::style_structs::Font;
use style::queries::values::PrefersColorScheme;
use style::servo::media_features::PointerCapabilities;

use crate::font_metrics::BlitzFontMetricsProvider;

bitflags! {
    /// The set of changes to the [`Device`] that have accumulated since the
    /// stylist device was last rebuilt. Only the *latest* values matter (they
    /// live on [`BaseDocument`](crate::BaseDocument)); these flags record
    /// which kinds of change occurred so that the flush can do the right
    /// amount of invalidation work.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub(crate) struct DeviceChanges: u8 {
        /// The CSS pixel viewport size changed (window resize, zoom, or hidpi
        /// scale change).
        const VIEWPORT_SIZE = 0b0000_0001;
        /// The total scale factor (hidpi scale * zoom) changed. Requires
        /// invalidating cached inline layouts (text is shaped at a specific
        /// scale), recomputing every node's transform and scrollable overflow
        /// (kept in device pixels) and a redraw.
        const SCALE = 0b0000_0010;
        /// The preferred color scheme changed.
        const COLOR_SCHEME = 0b0000_0100;
        /// The media type (e.g. screen/print) changed.
        const MEDIA_TYPE = 0b0000_1000;
        /// Primary pointer precision or hover support changed.
        const INPUT = 0b0001_0000;
        /// Forced colors mode changed.
        const FORCED_COLORS = 0b0010_0000;
    }
}

impl DeviceChanges {
    /// Compute the [`DeviceChanges`] implied by moving from viewport `old` to
    /// viewport `new`.
    pub(crate) fn from_viewports(old: &Viewport, new: &Viewport) -> Self {
        let mut changes = Self::empty();
        if old.logical_size() != new.logical_size() {
            changes |= Self::VIEWPORT_SIZE;
        }
        if old.scale_f64() != new.scale_f64() {
            changes |= Self::SCALE;
        }
        if old.color_scheme != new.color_scheme {
            changes |= Self::COLOR_SCHEME;
        }
        if old.input != new.input {
            changes |= Self::INPUT;
        }
        changes
    }
}

pub(crate) fn make_device(
    viewport: &Viewport,
    layout_size: Option<(f32, f32)>,
    media_type: MediaType,
    environment: crate::MediaEnvironment,
    font_ctx: Arc<Mutex<FontContext>>,
) -> Device {
    let (width, height) = layout_size.unwrap_or_else(|| viewport.logical_size());
    let viewport_size = euclid::Size2D::new(width, height);
    let screen = environment.screen.map(|(w, h)| (w as f32, h as f32)).unwrap_or((width, height));
    let device_size = euclid::Size2D::new(screen.0, screen.1) * viewport.scale();
    let device_pixel_ratio = euclid::Scale::new(viewport.scale());

    let mut pointer = match viewport.input.pointer {
        Pointer::None => PointerCapabilities::empty(),
        Pointer::Fine => PointerCapabilities::FINE,
        Pointer::Coarse => PointerCapabilities::COARSE,
    };
    if viewport.input.hover {
        pointer |= PointerCapabilities::HOVER;
    }
    Device::new(
        ComputedValues::initial_values_with_font_override(Font::initial_values()),
        Box::new(BlitzFontMetricsProvider { font_ctx }),
        "Submit".into(),
        MediaData {
            media_type,
            viewport_size,
            device_size,
            device_pixel_ratio,
            quirks_mode: QuirksMode::NoQuirks,
            prefers_color_scheme: match viewport.color_scheme {
                ColorScheme::Light => PrefersColorScheme::Light,
                ColorScheme::Dark => PrefersColorScheme::Dark,
            },
            primary_pointer_capabilities: pointer,
            prefers_reduced_motion: environment.reduced_motion,
            prefers_reduced_transparency: false,
            prefers_reduced_data: false,
            prefers_contrast: Default::default(),
            device_posture_folded: environment.device_posture_folded,
            forced_colors: if environment.forced_colors {
                style::values::specified::color::ForcedColors::Active
            } else {
                style::values::specified::color::ForcedColors::None
            },
            all_pointer_capabilities: pointer,
        },
    )
}
