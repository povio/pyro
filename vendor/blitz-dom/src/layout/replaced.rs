use crate::node::ElementData;
use markup5ever::{LocalName, local_name};
use taffy::{
    AvailableSpace, BoxSizing, CoreStyle, LayoutInput, LayoutOutput, MaybeMath, MaybeResolve,
    RequestedAxis, ResolveOrZero as _, RunMode, Size, SizingMode,
};

/// Whether an element is a replaced element laid out as a leaf box with an
/// intrinsic size. Note: `<object>` is deliberately excluded as its fallback
/// children should render when no resource is loaded.
pub(crate) fn is_replaced_element(tag_name: &LocalName) -> bool {
    *tag_name == local_name!("img")
        || *tag_name == local_name!("svg")
        || *tag_name == local_name!("canvas")
        || *tag_name == local_name!("video")
        || *tag_name == local_name!("audio")
        || *tag_name == local_name!("embed")
        || *tag_name == local_name!("iframe")
        || *tag_name == local_name!("frame")
}

/// Whether `element` is an `<input>` in the Image Button state: the one
/// input type that is replaced content, laid out like `<img>` at its
/// image's intrinsic size (HTML rendering, "image button"). The type
/// keyword is matched ASCII case-insensitively, as attribute keywords are.
pub(crate) fn is_image_input(element: &ElementData) -> bool {
    element.name.local == local_name!("input")
        && element
            .attr(local_name!("type"))
            .is_some_and(|value| value.eq_ignore_ascii_case("image"))
}

/// Whether `element` is laid out as a replaced element: a replaced tag
/// ([`is_replaced_element`]), an image button ([`is_image_input`]) or an
/// `<object>` showing an image ([`is_image_object`]).
pub(crate) fn is_replaced(element: &ElementData) -> bool {
    // pyro: a broken image with alt text is a box of that text (`ElementData::image_broken`),
    // unless its `content` replaces it with an image (WPT css-content
    // `element-replacement-image-alt`).
    if element.image_broken() && !is_content_image(element) {
        return false;
    }
    if element.name.local == local_name!("embed")
        && !embed_represents_content(element)
    {
        return false;
    }
    is_replaced_element(&element.name.local)
        || is_image_input(element)
        || is_image_object(element)
        || is_document_object(element)
        || is_content_image(element)
}

/// Whether `element` is treated as a replaced element for CSS display-type fixup
/// (CSS Display 3 §2.7, CSS Tables 3 §2.1: form controls like `<input>`, `<textarea>`, `<select>`,
/// `<progress>`, `<meter>`, plus replaced media/embedded elements).
pub(crate) fn is_replaced_for_display_fixup(element: &ElementData) -> bool {
    is_replaced(element)
        || matches!(
            element.name.local,
            local_name!("input")
                | local_name!("textarea")
                | local_name!("select")
                | local_name!("progress")
                | local_name!("meter")
        )
}

/// HTML "the embed element": an `<embed>` with neither a non-empty `src` nor a non-empty `type`
/// (and no loaded subdocument/image) represents nothing.
pub(crate) fn embed_represents_content(element: &ElementData) -> bool {
    !matches!(
        &element.special_data,
        crate::node::SpecialElementData::None
    ) || element
        .attr(local_name!("src"))
        .is_some_and(|v| !v.trim().is_empty())
        || element
            .attr(local_name!("type"))
            .is_some_and(|v| !v.trim().is_empty())
}

/// pyro: whether `element` is an `<object>` showing a nested document (the frame document the
/// render snapshot gives it as `srcdoc`): replaced content laid out and painted like `<iframe>`,
/// its children (the fallback) not rendered.
pub(crate) fn is_document_object(element: &ElementData) -> bool {
    element.name.local == local_name!("object")
        && matches!(&element.special_data, crate::node::SpecialElementData::SubDocument(_))
}

/// pyro: whether `element` shows the one image of its own `content` property
/// (`BaseDocument::flush_content_image`) in place of its children: replaced content laid out
/// and painted like `<img>`, once the image has loaded.
pub(crate) fn is_content_image(element: &ElementData) -> bool {
    element.content_gradient()
        || element.content_cross_fade()
        || element.content_image().is_some()
        && matches!(&element.special_data, crate::node::SpecialElementData::Image(image)
            if !matches!(**image, crate::node::ImageData::None))
}

/// pyro: whether `element` is an `<object>` that shows the image its `data`
/// names (`BaseDocument::load_image`): replaced content laid out and painted
/// like `<img>`, its children (the fallback) not rendered. Until the image
/// has loaded, or when it fails or the object holds no image, the children
/// render instead (HTML "the object element": its fallback content).
pub(crate) fn is_image_object(element: &ElementData) -> bool {
    element.name.local == local_name!("object")
        && !is_document_object(element)
        && (matches!(&element.special_data, crate::node::SpecialElementData::Image(image)
            if !matches!(**image, crate::node::ImageData::None))
            || crate::layout::pyro_natural_size(element).is_some())
}

/// pyro: whether an `<object>` loads its `data` as an image: its `type` says
/// an image, or without a `type` its URL's file extension names an image
/// format. Other objects keep their fallback content, but for those hosting a
/// document (pyro-dom `object_hosts_document`), whose frame document the render
/// snapshot gives as `srcdoc` ([`is_document_object`]).
pub(crate) fn object_loads_image(element: &ElementData) -> bool {
    if is_document_object(element) {
        return false;
    }
    match element.attr(local_name!("type")).map(str::trim) {
        Some(mime) if !mime.is_empty() => mime.get(..6).is_some_and(|m| m.eq_ignore_ascii_case("image/")),
        _ => crate::layout::pyro_natural_size(element).is_some()
            || element.attr(local_name!("data")).is_some_and(|data| {
            // pyro: a `data:` URL says its type (HTML "the object element" takes the resource's
            // type): `data:image/...` is an image (WPT css-contain `contain-size-replaced-001`).
            let trimmed = data.trim_start();
            if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
                return trimmed[5..].trim_start().get(..6).is_some_and(|m| m.eq_ignore_ascii_case("image/"));
            }
            let path = data.split(['?', '#']).next().unwrap_or_default();
            let extension = path.rsplit_once('.').map_or("", |(_, ext)| ext);
            ["svg", "svgz", "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif", "jxl"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        }),
    }
}

/// pyro: whether an `<object>` shows a loaded `image`: a raster image or an SVG, also one with no
/// natural size or ratio, drawn at the default object size as Chromium does (WPT css-sizing
/// `aspect-ratio/replaced-element-021`; the owner's "follow Chrome": WPT CSS2
/// `replaced-intrinsic-002`, which every browser fails, passed only because its fallback text
/// lay under the reference's green square, and fails now as in Chromium).
pub(crate) fn object_shows_image(image: &crate::node::ImageData) -> bool {
    match image {
        crate::node::ImageData::Raster(_) => true,
        #[cfg(feature = "svg")]
        crate::node::ImageData::Svg(_) | crate::node::ImageData::InlineSvgPending(_) => true,
        crate::node::ImageData::None => false,
    }
}

/// pyro: whether a replaced element has a natural aspect ratio: a loaded raster image, an SVG
/// image with a natural width and height or a `viewBox`, a canvas. `aspect-ratio: auto <ratio>`
/// then means that ratio (css-sizing-4 §5.1); without one it means `<ratio>`.
pub(crate) fn has_natural_ratio(element: &ElementData) -> bool {
    use crate::node::{ImageData, SpecialElementData};
    // pyro: or the natural size pyro-dom reports (`natural=W,H`: a video with its metadata, an
    // image pyro-dom has loaded), by which it is sized.
    if pyro_size_ratio(element).is_some() {
        return true;
    }
    match &element.special_data {
        SpecialElementData::Image(image) => match &**image {
            ImageData::Raster(image) => image.width > 0 && image.height > 0,
            #[cfg(feature = "svg")]
            ImageData::Svg(svg) => {
                matches!((svg.intrinsic_width(), svg.intrinsic_height()), (Some(w), Some(h)) if w > 0.0 && h > 0.0)
                    || svg.viewbox_aspect_ratio().is_some()
            }
            #[cfg(feature = "svg")]
            ImageData::InlineSvgPending(dims) => {
                matches!((dims.intrinsic_width(), dims.intrinsic_height()), (Some(w), Some(h)) if w > 0.0 && h > 0.0)
                    || dims.viewbox_aspect_ratio().is_some()
            }
            ImageData::None => false,
        },
        SpecialElementData::SubDocument(sub_doc)
            if matches!(&*element.name.local, "embed" | "object") =>
        {
            subdoc_svg_ratio(sub_doc.as_ref()).is_some()
        }
        _ => element.name.local == local_name!("canvas"),
    }
}

#[cfg(feature = "svg")]
pub(crate) fn subdoc_svg_intrinsic_sizes(sub_doc: &dyn crate::Document) -> Option<super::IntrinsicSizes> {
    let inner = sub_doc.inner();
    let root = inner.root_element();
    let svg_el = root.element_data().filter(|e| e.name.local == local_name!("svg"))?;
    let parse_len = |name: LocalName| -> Option<f32> {
        let raw = svg_el.attr(name)?.trim();
        let num = raw.strip_suffix("px").unwrap_or(raw).trim();
        let val = num.parse::<f32>().ok()?;
        (val.is_finite() && val >= 0.0).then_some(val)
    };
    let width = parse_len(local_name!("width"));
    let height = parse_len(local_name!("height"));
    let ratio = match (width, height) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
        _ => {
            let frag_override = inner.url().fragment().filter(|f| !f.is_empty()).and_then(|frag| {
                if crate::node::svg::is_svg_view_fragment(frag) {
                    crate::node::svg::svg_view_aspect_ratio(frag)
                } else {
                    inner.nodes.iter().find_map(|(_, n)| {
                        let el = n.element_data()?;
                        (el.name.local == local_name!("view") && el.attr(local_name!("id")) == Some(frag))
                            .then(|| el.attr(local_name!("viewBox")).and_then(crate::node::svg::view_box_aspect_ratio))
                            .flatten()
                    })
                }
            });
            match frag_override {
                Some(r) => r,
                None => svg_el
                    .attr(local_name!("viewBox"))
                    .and_then(crate::node::svg::view_box_aspect_ratio)
                    .flatten(),
            }
        }
    };
    Some(super::IntrinsicSizes { width, height, ratio })
}

#[cfg(not(feature = "svg"))]
pub(crate) fn subdoc_svg_intrinsic_sizes(_sub_doc: &dyn crate::Document) -> Option<super::IntrinsicSizes> {
    None
}

fn subdoc_svg_ratio(sub_doc: &dyn crate::Document) -> Option<f32> {
    subdoc_svg_intrinsic_sizes(sub_doc).and_then(|s| s.ratio)
}

/// pyro: the natural aspect ratio of a replaced element that has one (see [`has_natural_ratio`];
/// a canvas's is its `width` and `height` attributes', 300 by 150 without them), in physical
/// axes.
pub(crate) fn natural_ratio(element: &ElementData) -> Option<f32> {
    use crate::node::{ImageData, SpecialElementData};
    let usable = |ratio: f32| (ratio.is_finite() && ratio > 0.0).then_some(ratio);
    if let Some(ratio) = pyro_size_ratio(element) {
        return Some(ratio);
    }
    match &element.special_data {
        SpecialElementData::Image(image) => match &**image {
            ImageData::Raster(image) => {
                let (dx, dy) = image.shown_density(false);
                usable((image.width as f32 / dx) / (image.height as f32 / dy))
            }
            #[cfg(feature = "svg")]
            ImageData::Svg(svg) => match (svg.intrinsic_width(), svg.intrinsic_height()) {
                (Some(width), Some(height)) if width > 0.0 && height > 0.0 => usable(width / height),
                _ => svg.viewbox_aspect_ratio().and_then(usable),
            },
            #[cfg(feature = "svg")]
            ImageData::InlineSvgPending(dims) => match (dims.intrinsic_width(), dims.intrinsic_height()) {
                (Some(width), Some(height)) if width > 0.0 && height > 0.0 => usable(width / height),
                _ => dims.viewbox_aspect_ratio().and_then(usable),
            },
            ImageData::None => None,
        },
        SpecialElementData::SubDocument(sub_doc)
            if matches!(&*element.name.local, "embed" | "object") =>
        {
            subdoc_svg_ratio(sub_doc.as_ref()).and_then(usable)
        }
        _ if element.name.local == local_name!("canvas") => {
            if let Some((w, h)) = element.canvas_data().and_then(|c| c.placeholder_size) {
                return usable(w as f32 / h as f32);
            }
            let attr = |name| element.attr(name).and_then(|value| value.trim().parse::<f32>().ok());
            usable(attr(local_name!("width")).unwrap_or(300.0) / attr(local_name!("height")).unwrap_or(150.0))
        }
        _ => None,
    }
}

/// pyro: the ratio of the natural size pyro-dom reports for `element` (`natural=W,H`), when both
/// sides are positive.
fn pyro_size_ratio(element: &ElementData) -> Option<f32> {
    let (w, h) = crate::layout::pyro_natural_size(element)?;
    let ratio = w / h;
    (w > 0.0 && h > 0.0 && ratio.is_finite()).then_some(ratio)
}

/// pyro: whether `element` is laid out as an atomic inline box when inline-level:
/// an inline box tag ([`is_inline_box_element`]) or an `<object>` showing an image or a document.
pub(crate) fn is_inline_box(element: &ElementData) -> bool {
    if element.image_broken() && !is_content_image(element) {
        return false;
    }
    if element.name.local == local_name!("embed") && !embed_represents_content(element) {
        return false;
    }
    is_inline_box_element(&element.name.local)
        || is_image_object(element)
        || is_document_object(element)
        || is_content_image(element)
        // pyro: a MathML `math` root and fraction are atomic inlines (`layout::math`; one that is
        // not built as a box holds its children's inline layout, as an inline-block would).
        || crate::layout::math::is_atomic_inline(element)
}

/// The intrinsic dimensions of a replaced element per CSS Images 3
/// (https://drafts.csswg.org/css-images/#intrinsic-dimensions): an intrinsic
/// width, an intrinsic height, and an intrinsic aspect ratio, each of which
/// may independently be absent.
#[derive(Debug, Clone, Copy, Default)]
pub struct IntrinsicSizes {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub ratio: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
pub struct ReplacedContext {
    /// The element's intrinsic dimensions, each possibly absent.
    pub intrinsic_sizes: IntrinsicSizes,
    /// The default object size (https://drafts.csswg.org/css-images/#default-object-size)
    /// used to fill in dimensions the intrinsic sizes leave unresolved. 300x150
    /// for most replaced elements; zero for an image with no loaded resource.
    pub default_object_size: taffy::Size<f32>,
    /// pyro: `aspect-ratio` is a `<ratio>` without `auto`: the ratio is between `box-sizing`
    /// boxes (a border box under `box-sizing: border-box`), not content boxes (css-sizing-4 §5.1;
    /// WPT css-sizing `aspect-ratio/replaced-element-031..033`)
    pub ratio_in_box_sizing_box: bool,
    /// pyro: an inline `<svg>` root: with a natural ratio and no natural size, it contributes no
    /// width to its container's intrinsic sizes, or the default object width when its width is a
    /// percentage (Chromium and WebKit; WPT css-sizing `svg-intrinsic-size-006`).
    pub svg_root: bool,
    /// pyro: a `<video>` with no loaded media/poster: with an explicit `aspect-ratio` (such as
    /// the presentational hint from `width`/`height` attributes) and no natural size, it
    /// stretches to a definite available width (CSSWG #7524).
    pub video_no_media: bool,
}

/// Whether a height/width value is violating it's min- and max- constraints
/// The min- and max- constraints cannot both be violated because the max
/// constraint if floored by the min constraint (min constraint takes priority)
enum Violation {
    /// Constraints are not violated
    None,
    /// Min constraint is violated
    Min,
    /// Max constraint is violated
    Max,
}

pub fn compute_replaced_layout(
    inputs: LayoutInput,
    style: &(impl CoreStyle + taffy::BlockItemStyle),
    resolve_calc_value: impl Fn(*const (), f32) -> f32,
    context: &ReplacedContext,
) -> LayoutOutput {
    let LayoutInput {
        known_dimensions,
        parent_size,
        available_space,
        sizing_mode,
        run_mode,
        axis: requested_axis,
        ..
    } = inputs;

    let padding = style
        .padding()
        .resolve_or_zero(parent_size.width, &resolve_calc_value);
    let border = style
        .border()
        .resolve_or_zero(parent_size.width, &resolve_calc_value);
    let padding_border = padding + border;
    let pb_sum = Size {
        width: padding_border.left + padding_border.right,
        height: padding_border.top + padding_border.bottom,
    };
    let box_sizing_adjustment = if style.box_sizing() == BoxSizing::BorderBox {
        pb_sum
    } else {
        Size::ZERO
    };

    // The scrollable overflow rect is measured from the client area's
    // top-left corner: the content-box size offset by the start padding. A
    // scroll container's own padding at the end of the content is part of its
    // scrollable overflow region, so it is included. Boxes that are not scroll
    // containers do not extend their overflow region by their own padding.
    let is_scroll_container = {
        let overflow = style.overflow();
        overflow.x.is_scroll_container() || overflow.y.is_scroll_container()
    };
    let is_rtl = style.direction() == taffy::Direction::Rtl;
    let overflow_rect_for = |content_box_size: Size<f32>| {
        let start_padding = if is_rtl { padding.right } else { padding.left };
        let end_padding = if is_rtl { padding.left } else { padding.right };
        let client_width = content_box_size.width + padding.left + padding.right;
        taffy::ScrollableOverflow::new(
            taffy::Rect {
                left: 0.0,
                right: if is_rtl {
                    client_width
                } else {
                    start_padding
                        + content_box_size.width
                        + if is_scroll_container {
                            end_padding
                        } else {
                            0.0
                        }
                },
                top: 0.0,
                bottom: padding.top
                    + content_box_size.height
                    + if is_scroll_container {
                        padding.bottom
                    } else {
                        0.0
                    },
            },
            taffy::Point {
                x: is_scroll_container && is_rtl,
                y: false,
            },
        )
    };

    // Return early if both width and height are known
    if run_mode == RunMode::ComputeSize {
        if let Size {
            width: Some(width),
            height: Some(height),
        } = known_dimensions
        {
            return LayoutOutput::from_outer_size(Size {
                width: width.max(pb_sum.width),
                height: height.max(pb_sum.height),
            });
        }
    }

    // Use aspect_ratio from style, fall back to inherent aspect ratio (if any).
    //
    // A degenerate ratio -- zero, infinite, or NaN -- is discarded. Transferring
    // such a ratio between axes computes `width / ratio` or `height * ratio`,
    // which yields an infinite (ratio == 0) or NaN (ratio is NaN) size in the
    // other axis. CSS Sizing 4 4.1 says a degenerate ratio behaves as `auto`,
    // so each source is filtered *before* the fallback: a degenerate style
    // ratio falls back to the inherent one (that is what `auto` means for a
    // replaced element), and only if both are degenerate or absent does the
    // element get no preferred aspect ratio at all.
    let is_usable_ratio = |ratio: &f32| ratio.is_finite() && *ratio > 0.0;
    let intrinsic = context.intrinsic_sizes;
    let style_aspect_ratio = style.aspect_ratio().filter(is_usable_ratio);
    let aspect_ratio: Option<f32> = style_aspect_ratio.or(intrinsic.ratio.filter(is_usable_ratio));
    // pyro: what the box the ratio is between is larger than the content box by
    // (`ReplacedContext::ratio_in_box_sizing_box`)
    let ratio_outset = if style_aspect_ratio.is_some() && context.ratio_in_box_sizing_box {
        box_sizing_adjustment
    } else {
        Size::ZERO
    };
    let apply_ratio = |size: Size<Option<f32>>| {
        size.maybe_add(ratio_outset)
            .maybe_apply_aspect_ratio(aspect_ratio)
            .maybe_sub(ratio_outset)
            .map(|size| size.map(|size| size.max(0.0)))
    };

    // Concrete object size per the CSS default sizing algorithm with no
    // specified size (https://drafts.csswg.org/css-images/#default-sizing):
    // missing intrinsic dimensions are derived from the aspect ratio when
    // possible, otherwise taken from the default object size. An element with
    // only an intrinsic aspect ratio uses the stretch-fit width in normal flow
    // (CSS2 §10.3.2) when the available width is definite; shrink-to-fit
    // contexts (min/max-content) contain it within the default object size.
    //
    // Only the intrinsic ratio participates here: the `aspect-ratio` property
    // affects the sizing of the box, not the natural dimensions of its content.
    let intrinsic_ratio = intrinsic.ratio.filter(is_usable_ratio);
    let default_size = context.default_object_size;
    let inherent_size = match (intrinsic.width, intrinsic.height) {
        (Some(w), Some(h)) => Size {
            width: w,
            height: if h == 0.0 {
                intrinsic_ratio.map_or(0.0, |r| w / r)
            } else {
                h
            },
        },
        (Some(w), None) => Size {
            width: w,
            height: intrinsic_ratio
                .map(|r| w / r)
                .unwrap_or(default_size.height),
        },
        (None, Some(h)) => Size {
            width: intrinsic_ratio.map(|r| h * r).unwrap_or(default_size.width),
            height: h,
        },
        (None, None) => match intrinsic_ratio {
            Some(ratio) => {
                // A ratio-only replaced element stretches to fit the width it is laid out
                // in: the available width if definite, else (under a max-content constraint)
                // its containing block, per CSS2 §10.3.2.
                // pyro: less its borders and padding (and margins: the available width is
                // without them, Taffy's parents subtract them), as a stretch-fit size is (CSS
                // Sizing 4 §5.1; Chromium): the content box was the whole width, and the box
                // overflowed it by its padding (WPT CSS2 `replaced-intrinsic-003`).
                let margins = || {
                    style
                        .margin()
                        .resolve_or_zero(parent_size.width, &resolve_calc_value)
                        .horizontal_axis_sum()
                };
                let stretch_fit_width = {
                    match available_space.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MaxContent => parent_size.width.map(|width| width - margins()),
                    AvailableSpace::MinContent => None,
                    }
                    .map(|width| (width - pb_sum.width).max(0.0))
                };
                if let Some(width) = stretch_fit_width {
                    Size {
                        width,
                        height: width / ratio,
                    }
                } else {
                    Size::ZERO
                }
            }
            None => default_size,
        },
    };
    // The `aspect-ratio` property coerces the natural height to match the natural width, in the
    // box-sizing box (https://github.com/w3c/csswg-drafts/issues/11236).
    let inherent_size = match style_aspect_ratio {
        Some(ratio) => {
            let height = (inherent_size.width + box_sizing_adjustment.width) / ratio;
            // pyro: a box that cannot be as short as the ratio makes it (its padding and border
            // are taller) is as short as they are, and its width follows from that height (WPT
            // css-sizing `aspect-ratio/box-sizing-squashed`: 80 by 40, not 60 by 40).
            if ratio_outset.height > 0.0 && height < ratio_outset.height {
                Size {
                    width: (ratio_outset.height * ratio - box_sizing_adjustment.width).max(0.0),
                    height: (ratio_outset.height - box_sizing_adjustment.height).max(0.0),
                }
            } else {
                Size { width: inherent_size.width, height: (height - box_sizing_adjustment.height).max(0.0) }
            }
        }
        None => inherent_size,
    };
    // pyro: `ReplacedContext::svg_root` without a natural size, under an intrinsic constraint.
    let inherent_size = match aspect_ratio {
        // A ratio from `aspect-ratio` alone makes it ratio-only too: it stretches to fit a definite
        // width.
        // Only a container's intrinsic sizing (no known containing block width) leaves it out; flex
        // items measured in a known container are sized as before (WPT css-flexbox
        // `svg-root-as-flex-item-002`, `flex-aspect-ratio-img-row-015`).
        Some(ratio) if (context.svg_root || intrinsic_ratio.is_some()) && intrinsic.width.is_none() && intrinsic.height.is_none() => {
            match available_space.width {
                AvailableSpace::Definite(width) if context.svg_root && intrinsic_ratio.is_none() => {
                    let width = (width - pb_sum.width).max(0.0);
                    Size { width, height: width / ratio }
                }
                AvailableSpace::MinContent | AvailableSpace::MaxContent if parent_size.width.is_none() => {
                    let width = if style.size().width.tag() == taffy::CompactLength::PERCENT_TAG {
                        default_size.width
                    } else {
                        0.0
                    };
                    Size { width, height: width / ratio }
                }
                _ => inherent_size,
            }
        }
        Some(ratio) if context.video_no_media && style_aspect_ratio.is_some() && intrinsic.width.is_none() && intrinsic.height.is_none() && intrinsic_ratio.is_none() => {
            match available_space.width {
                AvailableSpace::Definite(width) => {
                    let width = (width - pb_sum.width).max(0.0);
                    Size { width, height: width / ratio }
                }
                _ => inherent_size,
            }
        }
        _ => inherent_size,
    };

    // Percentages are only resolved against zero in the inline axis.
    // See https://www.w3.org/TR/css-sizing-3/#replaced-percentage-min-contribution
    let basis_for_max_and_preferred = Size {
        width: if available_space.width == AvailableSpace::MinContent {
            Some(0.0)
        } else {
            parent_size.width
        },
        height: parent_size.height,
    };

    // `stretch` fills the containing block (less margins) when its size is definite, and
    // behaves as `auto` otherwise. The content size can't be negative.
    // See https://drafts.csswg.org/css-sizing-4/#stretch-fit-sizing
    let margin = style
        .margin()
        .resolve_or_zero(parent_size.width, &resolve_calc_value);
    let stretch_size = Size {
        width: parent_size
            .width
            .filter(|_| available_space.width.is_definite())
            .map(|width| (width - margin.horizontal_axis_sum() - pb_sum.width).max(0.0)),
        height: parent_size
            .height
            .filter(|_| available_space.height.is_definite())
            .map(|height| (height - margin.vertical_axis_sum() - pb_sum.height).max(0.0)),
    };

    // Resolve sizes
    let size_style = style.size();
    // (pyro: no smaller than nothing: a `border-box` size under its padding and border is as
    // small as they are, `ratio_outset` then gives the other axis from that: WPT css-sizing
    // `aspect-ratio/box-sizing-squashed`.)
    let floor_zero = |size: Size<Option<f32>>| size.map(|size| size.map(|size| size.max(0.0)));
    let style_size = floor_zero(
        size_style
            .maybe_resolve(basis_for_max_and_preferred, &resolve_calc_value)
            .maybe_sub(box_sizing_adjustment),
    );
    let style_size = Size {
        width: if size_style.width.is_stretch() {
            stretch_size.width
        } else {
            style_size.width
        },
        height: if size_style.height.is_stretch() {
            stretch_size.height
        } else {
            style_size.height
        },
    };
    let min_size = floor_zero(
        style
            .min_size()
            .maybe_resolve(parent_size, &resolve_calc_value)
            .maybe_sub(box_sizing_adjustment),
    );
    let max_size = floor_zero(
        style
            .max_size()
            .maybe_resolve(basis_for_max_and_preferred, &resolve_calc_value)
            .maybe_max(min_size.maybe_add(box_sizing_adjustment))
            .maybe_sub(box_sizing_adjustment),
    );

    // pyro: `min-content`, `max-content` and `fit-content` in min/max sizes. A replaced
    // element's content size in an axis is its natural size there, or the size the aspect
    // ratio gives from its definite size in the other axis (clamped by that axis' lengths),
    // as Chromium has it (csswg-drafts#3973, WPT css-sizing `replaced-*-min-content`).
    let (min_style, max_style) = (style.min_size_keyword(), style.max_size_keyword());
    let is_content_keyword = |d: taffy::Dimension| d.is_sizing_keyword() && !d.is_stretch();
    let mut min_size = min_size;
    let mut max_size = max_size;
    if min_style.width.is_stretch() { min_size.width = stretch_size.width; }
    if max_style.width.is_stretch() { max_size.width = stretch_size.width; }
    if min_style.height.is_stretch() { min_size.height = stretch_size.height; }
    if max_style.height.is_stretch() { max_size.height = stretch_size.height; }
    if is_content_keyword(min_style.width)
        || is_content_keyword(max_style.width)
        || is_content_keyword(min_style.height)
        || is_content_keyword(max_style.height)
    {
        let content_width = style_size.height.or(Some(inherent_size.height).filter(|_| min_size.height.is_some() || max_size.height.is_some()))
            .map(|h| h.maybe_clamp(min_size.height, max_size.height))
            .zip(aspect_ratio)
            .map(|(h, ratio)| h * ratio)
            .unwrap_or(inherent_size.width);
        let content_height = style_size.width.or(Some(inherent_size.width).filter(|_| min_size.width.is_some() || max_size.width.is_some()))
            .map(|w| w.maybe_clamp(min_size.width, max_size.width))
            .zip(aspect_ratio)
            .map(|(w, ratio)| w / ratio)
            .unwrap_or(inherent_size.height);
        if is_content_keyword(min_style.width) {
            min_size.width = Some(content_width);
        }
        if is_content_keyword(min_style.height) {
            min_size.height = Some(content_height);
        }
        if is_content_keyword(max_style.width) {
            max_size.width = Some(content_width.maybe_max(min_size.width));
        }
        if is_content_keyword(max_style.height) {
            max_size.height = Some(content_height.maybe_max(min_size.height));
        }
        // A keyword minimum wins over a length maximum too (WPT css-sizing
        // `replaced-aspect-ratio-stretch-fit-003`: `min-width: max-content; max-width: 50px`).
        max_size = max_size.maybe_max(min_size);
    }

    // For ContentSize mode, ignore preferred/min size styles in the axis being measured: the
    // parent layout algorithm applies them itself, and content-based measurement should return
    // the content size (the intrinsic size for replaced elements). Constraints in the opposite
    // axis are retained as they transfer through the aspect ratio (transferred size suggestion).
    let mut style_size = style_size;
    if sizing_mode == SizingMode::ContentSize {
        match requested_axis {
            RequestedAxis::Horizontal => {
                style_size.width = None;
                min_size.width = None;
                // A min-content width (a flex item's content size suggestion)
                // is converted through the ratio only by min/max heights, not
                // the preferred one: Chromium shrinks a `height: 140px;
                // width: auto` logo to its natural width, not 140px * ratio.
                if available_space.width == AvailableSpace::MinContent {
                    style_size.height = None;
                }
            }
            RequestedAxis::Vertical => {
                style_size.height = None;
                min_size.height = None;
            }
            RequestedAxis::Both => {}
        }
    }

    // As above for a height the parent resolved (a flex row item's definite
    // or stretched height): a min-content width does not transfer it.
    let known_dimensions = if sizing_mode == SizingMode::ContentSize
        && requested_axis == RequestedAxis::Horizontal
        && available_space.width == AvailableSpace::MinContent
        && known_dimensions.width.is_none()
    {
        Size { width: None, height: None }
    } else {
        known_dimensions
    };

    // Known dimensions are the parent's current sizing inputs. Clamp them before transferring
    // an aspect ratio so provisional cross-axis sizes do not bypass replaced-element limits.
    if known_dimensions.width.is_some() | known_dimensions.height.is_some() {
        // Style max sizes without the available-space fallback: available space must not
        // constrain the aspect-ratio transfer of parent-resolved dimensions.
        let style_max_size = max_size.maybe_max(min_size);

        let content_box_known_dimensions = known_dimensions.maybe_sub(pb_sum);
        let transferred = content_box_known_dimensions
            .maybe_clamp(min_size, style_max_size);
        let transferred = apply_ratio(transferred).unwrap_or(inherent_size);

        // Known axes are authoritative (already resolved by the parent); only the axis
        // derived via aspect-ratio transfer (or falling back to the intrinsic size) is
        // clamped by this element's min/max sizes.
        let size = content_box_known_dimensions
            .unwrap_or(transferred.maybe_clamp(min_size, style_max_size));

        let size = size.map(|s| s.max(0.0));
        return LayoutOutput::from_sizes(size + pb_sum, overflow_rect_for(size));
    }

    if style_size.width.is_some() || style_size.height.is_some() {
        let preferred = style_size.maybe_clamp(min_size, max_size);
        let size = apply_ratio(preferred).unwrap_or(inherent_size).maybe_clamp(min_size, max_size);
        return LayoutOutput::from_sizes(size + pb_sum, overflow_rect_for(size));
    }

    // Floor size at zero
    let size = inherent_size.map(|s| s.max(0.0));

    // Violations
    let width_violation = if size.width < min_size.width.unwrap_or(0.0) {
        Violation::Min
    } else if size.width > max_size.width.unwrap_or(f32::INFINITY) {
        Violation::Max
    } else {
        Violation::None
    };

    let height_violation = if size.height < min_size.height.unwrap_or(0.0) {
        Violation::Min
    } else if size.height > max_size.height.unwrap_or(f32::INFINITY) {
        Violation::Max
    } else {
        Violation::None
    };

    // Without an intrinsic aspect ratio, each axis is clamped independently
    let Some(aspect_ratio) = aspect_ratio else {
        let size = size.maybe_clamp(min_size, max_size);
        return LayoutOutput::from_sizes(size + pb_sum, overflow_rect_for(size));
    };
    // pyro: when the ratio is between the `box-sizing` boxes (`ratio_outset`) the table is worked in
    // those, as CSS2 § 10.4 has it with the ratio's own sizes (WPT css-sizing
    // `aspect-ratio/replaced-element-042`, `box-sizing-squashed`); with none these are the
    // content box's.
    let to_height = |width: f32| (width + ratio_outset.width) / aspect_ratio - ratio_outset.height;
    let to_width = |height: f32| (height + ratio_outset.height) * aspect_ratio - ratio_outset.width;


    // Clamp following rules in table at
    // https://www.w3.org/TR/CSS22/visudet.html#min-max-widths
    let size = match (width_violation, height_violation) {
        // No constraint violation
        (Violation::None, Violation::None) => size,
        // w > max-width
        (Violation::Max, Violation::None) => {
            let max_width = max_size.width.unwrap();
            Size {
                width: max_width,
                height: to_height(max_width).maybe_max(min_size.height),
            }
        }
        // w < min-width
        (Violation::Min, Violation::None) => {
            let min_width = min_size.width.unwrap();
            Size {
                width: min_width,
                height: to_height(min_width).maybe_min(max_size.height),
            }
        }
        // h > max-height
        (Violation::None, Violation::Max) => {
            let max_height = max_size.height.unwrap();
            Size {
                width: to_width(max_height).maybe_max(min_size.width),
                height: max_height,
            }
        }
        // h < min-height
        (Violation::None, Violation::Min) => {
            let min_height = min_size.height.unwrap();
            Size {
                width: to_width(min_height).maybe_min(max_size.width),
                height: min_height,
            }
        }
        // (w > max-width) and (h > max-height)
        (Violation::Max, Violation::Max) => {
            let max_width = max_size.width.unwrap();
            let max_height = max_size.height.unwrap();
            if (max_width + ratio_outset.width) / (size.width + ratio_outset.width)
                <= (max_height + ratio_outset.height) / (size.height + ratio_outset.height)
            {
                Size {
                    width: max_width,
                    height: to_height(max_width).maybe_max(min_size.height),
                }
            } else {
                Size {
                    width: to_width(max_height).maybe_max(min_size.width),
                    height: max_height,
                }
            }
        }
        // (w < min-width) and (h < min-height)
        (Violation::Min, Violation::Min) => {
            let min_width = min_size.width.unwrap();
            let min_height = min_size.height.unwrap();
            if (min_width + ratio_outset.width) / (size.width + ratio_outset.width)
                <= (min_height + ratio_outset.height) / (size.height + ratio_outset.height)
            {
                Size {
                    width: to_width(min_height).maybe_min(max_size.width),
                    height: min_height,
                }
            } else {
                Size {
                    width: min_width,
                    height: to_height(min_width).maybe_min(max_size.height),
                }
            }
        }
        // (w < min-width) and (h > max-height)
        (Violation::Min, Violation::Max) => {
            let min_width = min_size.width.unwrap();
            let max_height = max_size.height.unwrap();
            Size {
                width: min_width,
                height: max_height,
            }
        }
        // (w < min-width) and (h > max-height)
        (Violation::Max, Violation::Min) => {
            let max_width = max_size.width.unwrap();
            let min_height = min_size.height.unwrap();
            Size {
                width: max_width,
                height: min_height,
            }
        }
    };
    // (A box-sizing box smaller than its padding and border is as small as they are.)
    let size = size.map(|s| s.max(0.0));

    LayoutOutput::from_sizes(size + pb_sum, overflow_rect_for(size))
}

/// Inline-level elements that are laid out as atomic inline boxes (with their own
/// layout box) rather than being flattened into the surrounding text layout.
pub(crate) fn is_inline_box_element(tag_name: &LocalName) -> bool {
    is_replaced_element(tag_name)
        || *tag_name == local_name!("input")
        || *tag_name == local_name!("textarea")
        || *tag_name == local_name!("button")
        || *tag_name == local_name!("select")
        || *tag_name == local_name!("progress")
        || *tag_name == local_name!("meter")
}
