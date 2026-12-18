//! SVG image data and CSS intrinsic sizing for SVG.

use std::sync::Arc;

use usvg::roxmltree;

/// Dimensions declared on the root `<svg>` element, before any resolution.
///
/// Unlike [`usvg::Tree::size`], which always produces a concrete size, this
/// preserves what the SVG actually declared: absent attributes are `None` and
/// percentage lengths are kept unresolved.
#[derive(Debug, Clone, Copy, Default)]
pub struct SvgIntrinsicDimensions {
    /// The root `width` attribute, if declared. Percentages are unresolved.
    pub width: Option<svgtypes::Length>,
    /// The root `height` attribute, if declared. Percentages are unresolved.
    pub height: Option<svgtypes::Length>,
    /// The root `viewBox`, if declared and valid.
    pub view_box: Option<usvg::NonZeroRect>,
    /// The root `preserveAspectRatio` (default `xMidYMid meet`).
    pub preserve_aspect_ratio: svgtypes::AspectRatio,
    /// Whether the root declared a `viewBox` with a zero width or height,
    /// which disables rendering of the element per the SVG spec.
    pub degenerate_view_box: bool,
    /// pyro: the root's `background-color` (attribute or `style` declaration). usvg paints it
    /// over the `viewBox` only; a browser paints the root's background over the whole viewport
    /// (the canvas), so an image drawn letterboxed shows it in the bands too.
    pub root_background: Option<svgtypes::Color>,
}

impl SvgIntrinsicDimensions {
    fn from_attrs<'a>(mut get_attr: impl FnMut(&str) -> Option<&'a str>) -> Self {
        let parse_length = |val: &str| -> Option<svgtypes::Length> {
            val.parse::<svgtypes::Length>()
                .ok()
                .filter(|l| l.number >= 0.0 && l.number.is_finite())
        };
        // Parsed manually rather than via `svgtypes::ViewBox`, which rejects
        // zero sizes: a zero `viewBox` width/height is distinguished from an
        // invalid `viewBox` as it disables rendering of the element.
        let view_box_dims = get_attr("viewBox").and_then(|s| {
            let mut numbers = svgtypes::NumberListParser::from(s);
            let x = numbers.next()?.ok()? as f32;
            let y = numbers.next()?.ok()? as f32;
            let w = numbers.next()?.ok()? as f32;
            let h = numbers.next()?.ok()? as f32;
            (numbers.next().is_none() && w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0)
                .then_some((x, y, w, h))
        });
        let view_box =
            view_box_dims.and_then(|(x, y, w, h)| usvg::NonZeroRect::from_xywh(x, y, w, h));
        let degenerate_view_box = view_box_dims.is_some_and(|(_, _, w, h)| w == 0.0 || h == 0.0);
        let preserve_aspect_ratio = get_attr("preserveAspectRatio")
            .and_then(|s| s.parse().ok())
            .unwrap_or_default();

        let root_background = get_attr("style")
            .and_then(|style| {
                style.split(';').rev().find_map(|declaration| {
                    let (name, value) = declaration.split_once(':')?;
                    // pyro: or the `background` shorthand when it is a colour alone.
                    let name = name.trim();
                    let value = value.trim();
                    match name {
                        "background-color" => Some(value.parse::<svgtypes::Color>().ok()),
                        "background" => Some(value.parse::<svgtypes::Color>().ok()),
                        _ => None,
                    }
                })
            })
            .flatten()
            .or_else(|| {
                get_attr("background-color").and_then(|value| value.parse::<svgtypes::Color>().ok())
            });

        Self {
            root_background,
            width: get_attr("width").and_then(parse_length),
            height: get_attr("height").and_then(parse_length),
            view_box,
            preserve_aspect_ratio,
            degenerate_view_box,
        }
    }

    /// Extract the `width`/`height`/`viewBox` attributes declared on the root
    /// element of an already-parsed SVG document, with absent attributes as
    /// `None` and percentages unresolved. [`usvg::Tree`] does not preserve
    /// these (it always resolves to a concrete size), so they are read from
    /// the XML document here.
    pub fn from_xmltree(doc: &roxmltree::Document) -> Self {
        let root = doc.root_element();
        Self::from_attrs(|name| root.attribute(name))
    }

    /// Extract the `width`/`height`/`viewBox`/`preserveAspectRatio` attributes
    /// directly from an `<svg>` DOM element in O(1) without serializing or
    /// parsing XML.
    pub fn from_element(el: &super::ElementData) -> Self {
        use markup5ever::local_name;
        Self::from_attrs(|name| match name {
            "width" => el.attr(local_name!("width")),
            "height" => el.attr(local_name!("height")),
            "viewBox" => el.attr(local_name!("viewBox")),
            "preserveAspectRatio" => el.attr(local_name!("preserveAspectRatio")),
            _ => None,
        })
    }

    /// The intrinsic width in CSS px, present only when the root `<svg>`
    /// declared an absolute (non-percentage, non-font-relative) `width`.
    pub fn intrinsic_width(&self) -> Option<f32> {
        self.width.and_then(absolute_length_px)
    }

    /// The intrinsic height in CSS px, present only when the root `<svg>`
    /// declared an absolute (non-percentage, non-font-relative) `height`.
    pub fn intrinsic_height(&self) -> Option<f32> {
        let raw_w = self.intrinsic_width();
        let height = self.height.and_then(absolute_length_px)?;
        let zero_beside_ratio = height == 0.0
            && raw_w.is_some_and(|w| w > 0.0)
            && self.viewbox_aspect_ratio().is_some_and(|r| r.is_finite() && r > 0.0);
        (!zero_beside_ratio).then_some(height)
    }

    /// The aspect ratio of the root `<svg>`'s `viewBox`, if it declares one.
    pub fn viewbox_aspect_ratio(&self) -> Option<f32> {
        self.view_box
            .map(|view_box| view_box.width() / view_box.height())
    }

    /// The intrinsic aspect ratio from declared dimensions or `viewBox`, falling
    /// back to `100x100` (`1.0` when both are absent) without requiring a parsed
    /// `usvg::Tree`.
    pub fn aspect_ratio(&self) -> f32 {
        match (self.intrinsic_width(), self.intrinsic_height()) {
            (Some(w), Some(h)) => w / h,
            _ => self.viewbox_aspect_ratio().unwrap_or_else(|| {
                let w = self.intrinsic_width().unwrap_or(100.0);
                let h = self.intrinsic_height().unwrap_or(100.0);
                w / h
            }),
        }
    }
}

/// A parsed SVG image.
///
/// usvg always resolves the root `<svg>` to a concrete [`usvg::Tree::size`],
/// falling back to the `viewBox` size when `width`/`height` are absent or given
/// as percentages. For CSS sizing purposes, however, such an SVG has *no*
/// intrinsic width/height (only an intrinsic aspect ratio). The accessors on
/// this type resolve the CSS intrinsic dimensions from the declared root
/// attributes, which are captured at parse time.
#[derive(Debug, Clone)]
pub struct SvgImageData {
    pub(crate) resources: Option<std::sync::Weak<crate::util::SvgResourceMap>>,
    /// The parsed SVG tree.
    pub tree: Arc<SvgTree>,
    /// The dimensions declared on the root `<svg>` element.
    pub intrinsic_dimensions: SvgIntrinsicDimensions,
    /// pyro: the source of an inline `<svg>` without a `viewBox`, whose content
    /// is laid out in its CSS box (see [`Self::sized`]).
    pub inline_source: Option<Arc<crate::util::SvgSource<str>>>,
    /// pyro: the document an SVG image was loaded from, which an inline `<svg>` with CSS
    /// `mask-image` layers of it embeds (`svg_css`).
    pub source: Option<Arc<crate::util::SvgSource<[u8]>>>,
    /// pyro: the source of an SVG image with a `<foreignObject>`, which is rendered as a document
    /// of its own (`BaseDocument::svg_image_documents`) to draw its HTML content.
    pub foreign_source: Option<Arc<crate::util::SvgSource<str>>>,
    /// pyro: an inline `<svg>` whose source depends on its laid-out size (a `view-box` reference box of a root
    /// sized in percentages or not at all): painted from a source serialized again at that size
    /// (`BaseDocument::inline_svg_at_viewport`).
    pub viewport_dependent: bool,
    /// pyro: `Content-DPR` density for an SVG image response (default `1.0`).
    pub density: f32,
    /// pyro: link parameters from the URL fragment directive (`#:~:param(...)`).
    pub fragment_params: Vec<(String, String)>,
    /// pyro: whether this SVG or an embedded SVG `<image>` contains SMIL `<set>` elements.
    pub has_smil_images: bool,
}

/// pyro: an SVG image's source with its root `<svg>`'s CSS background colour (the last `background`
/// or `background-color` declaration of its `style` attribute, names in any case) drawn as a
/// full-size `<rect>` under its content: an image's root element paints its background over the
/// whole canvas (WPT css-ui `box-sizing-*`, whose images are only that). usvg paints a
/// `background-color` itself, but only one named in lowercase (it matches names case-sensitively):
/// that one is left to it (drawing it here too painted it twice). `None` when there is none.
fn root_background_painted(text: &str, doc: &roxmltree::Document) -> Option<String> {
    let root = doc.root_element();
    let style = root.attribute("style")?;
    let (name, color) = style
        .split(';')
        .filter_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            let name = name.trim();
            (name.eq_ignore_ascii_case("background") || name.eq_ignore_ascii_case("background-color"))
                .then(|| (name, value.trim()))
                .filter(|(_, value)| value.parse::<svgtypes::Color>().is_ok())
        })
        .last()?;
    if name == "background-color" {
        return None;
    }
    // Under the first child (an empty root has nothing to paint over the background anyway; the
    // background alone is then inserted before the closing tag).
    let at = match root.first_child() {
        Some(child) => child.range().start,
        None => {
            let end = root.range().end;
            let closing = text[..end].rfind("</")?;
            if closing <= root.range().start { return None; }
            closing
        }
    };
    let rect = format!("<rect xmlns=\"http://www.w3.org/2000/svg\" width=\"100%\" height=\"100%\" fill=\"{}\"/>", color.replace('"', ""));
    Some(format!("{}{}{}", &text[..at], rect, &text[at..]))
}

#[derive(Debug)]
pub struct SvgTree {
    _storage: pyro_raster::Reservation,
    pub(crate) shape_alpha: std::sync::Mutex<Option<(u32, u32, Arc<(Vec<u8>, pyro_raster::Reservation)>)>>,
    pub(crate) page: pyro_raster::PageRasters,
    pub(crate) embedded: Vec<pyro_raster::Reservation>,
    parsed: usvg::Tree,
    pub(crate) external_images: Vec<Arc<crate::util::SvgResource>>,
}

fn tree_storage(tree: &usvg::Tree) -> usize {
    use std::mem::{size_of, size_of_val};
    fn group_bytes(group: &usvg::Group, visited: &mut std::collections::HashSet<*const usvg::Group>) -> usize {
        if !visited.insert(group) { return 0; }
        crate::util::ensure_stack(|| {
            let mut bytes = size_of::<usvg::Group>().saturating_add(size_of_val(group.children()));
            for node in group.children() {
                bytes = bytes.saturating_add(node.id().len()).saturating_add(match node {
                    usvg::Node::Group(child) => group_bytes(child, visited),
                    usvg::Node::Path(path) => size_of::<usvg::Path>() + size_of_val(path.data().points()) + size_of_val(path.data().verbs()),
                    usvg::Node::Image(_) => size_of::<usvg::Image>(),
                    usvg::Node::Text(text) => size_of::<usvg::Text>() + size_of_val(text.chunks()) + text.chunks().iter().map(|chunk| chunk.text().len() + size_of_val(chunk.spans())).sum::<usize>(),
                });
                node.subroots(|root| bytes = bytes.saturating_add(group_bytes(root, visited)));
            }
            bytes
        })
    }
    size_of::<SvgTree>().saturating_add(group_bytes(tree.root(), &mut Default::default()))
}

impl std::ops::Deref for SvgTree {
    type Target = usvg::Tree;
    fn deref(&self) -> &Self::Target { &self.parsed }
}

impl SvgImageData {
    /// Parse an SVG image from raw data, capturing both the rendered
    /// [`usvg::Tree`] and the declared root dimensions from a single XML
    /// parse.
    ///
    pub(crate) fn from_xml_bytes(data: &[u8], options: &usvg::Options, page: &pyro_raster::PageRasters) -> Result<Self, usvg::Error> {
        let text = std::str::from_utf8(data).map_err(|_| usvg::Error::NotAnUtf8Str)?;
        let xml_options = roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        };
        let doc = roxmltree::Document::parse_with_options(text, xml_options)
            .map_err(usvg::Error::ParsingFailed)?;
        // pyro: the root's CSS background paints the image's canvas (usvg draws none).
        let with_background = root_background_painted(text, &doc);
        let parsed;
        let (text, doc) = match &with_background {
            Some(source) => {
                let xml_options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
                parsed = roxmltree::Document::parse_with_options(source, xml_options)
                    .map_err(usvg::Error::ParsingFailed)?;
                (source.as_str(), &parsed)
            }
            None => (text, &doc),
        };
        let doc = doc;
        let intrinsic_dimensions = SvgIntrinsicDimensions::from_xmltree(doc);
        let tree = match usvg::Tree::from_xmltree(doc, options) {
            Ok(tree) => tree,
            // pyro: a root `width` or `height` of zero is a natural size of zero, not an invalid image
            // (browsers lay it out at that size, its `viewBox` ratio kept, and draw its content in the box
            // they give it): the content is parsed as of an SVG without a size (WPT
            // `grid-item-aspect-ratio-stretch-3`, `grid-item-no-aspect-ratio-stretch-4..6`).
            Err(usvg::Error::InvalidSize) => {
                let zero = |length: Option<svgtypes::Length>| length.is_some_and(|length| length.number == 0.0);
                let root_el = doc.root_element();
                let neg_or_zero = |name: &str| {
                    root_el
                        .attribute(name)
                        .and_then(|s| s.parse::<svgtypes::Length>().ok())
                        .is_some_and(|l| l.number <= 0.0)
                };
                if !zero(intrinsic_dimensions.width)
                    && !zero(intrinsic_dimensions.height)
                    && !neg_or_zero("width")
                    && !neg_or_zero("height")
                {
                    return Err(usvg::Error::InvalidSize);
                }
                let mut drop_attrs: Vec<&str> = Vec::new();
                if zero(intrinsic_dimensions.width) || neg_or_zero("width") {
                    drop_attrs.push("width");
                }
                if zero(intrinsic_dimensions.height) || neg_or_zero("height") {
                    drop_attrs.push("height");
                }
                if drop_attrs.is_empty() {
                    drop_attrs.extend(["width", "height"]);
                }
                let without =
                    root_attrs_replaced(text, &[], &drop_attrs).ok_or(usvg::Error::InvalidSize)?;
                let xml_options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
                let doc = roxmltree::Document::parse_with_options(&without, xml_options)
                    .map_err(usvg::Error::ParsingFailed)?;
                usvg::Tree::from_xmltree(&doc, options)?
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            tree: Arc::new(SvgTree { _storage: page.reserve(tree_storage(&tree)).map_err(|_| usvg::Error::ElementsLimitReached)?, parsed: tree, external_images: Vec::new(), page: page.clone(), embedded: Vec::new(), shape_alpha: Default::default() }),
            resources: None,
            intrinsic_dimensions,
            inline_source: None,
            source: None,
            foreign_source: None,
            viewport_dependent: false,
            density: 1.0,
            fragment_params: Vec::new(),
            has_smil_images: false,
        })
    }

    /// pyro: re-parses this SVG image with `link-parameters` (and any `url()` modifier `param()`
    /// and URL fragment `#:~:param(...)` parameters) substituted into `env()` expressions.
    /// Precedence (lowest to highest): `element_params` < `self.fragment_params` < `url_params`.
    pub fn for_link_parameters(
        &self,
        element_params: &style::values::computed::LinkParameters,
        url_params: Option<&[style::url::UrlParamModifier]>,
        current_color: Option<&style::color::AbsoluteColor>,
    ) -> Option<SvgImageData> {
        if element_params.0.is_empty() && url_params.is_none_or(|p| p.is_empty()) {
            return None;
        }
        let source = self.source.as_deref()?;
        let mut owned_vals: Vec<String> = Vec::new();
        let mut entries: Vec<(String, String)> = Vec::new();
        let resolve_val = |syntax: Option<&str>, val: &str| -> String {
            if syntax.is_some()
                && val.eq_ignore_ascii_case("currentcolor")
                && let Some(cc) = current_color
            {
                use style_traits::ToCss;
                return cc.to_css_string();
            }
            val.to_string()
        };
        for p in element_params.0.iter() {
            entries.push((
                p.name.0.to_string(),
                resolve_val(p.syntax.as_deref(), &p.value.0),
            ));
        }
        for (k, v) in &self.fragment_params {
            entries.push((k.clone(), v.clone()));
        }
        if let Some(up) = url_params {
            for p in up {
                entries.push((
                    p.name.clone(),
                    resolve_val(p.syntax.as_deref(), &p.value),
                ));
            }
        }
        let _ = &mut owned_vals;
        let merged: Vec<(&str, &str)> = entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut svg = crate::util::parse_svg_resources_with_params(
            source,
            self.resources.as_ref().and_then(|map| map.upgrade()).as_ref(),
            &self.tree.page,
            &merged,
        )
        .ok()?;
        svg.source = self.source.clone();
        svg.fragment_params = self.fragment_params.clone();
        svg.density = self.density;
        if let Some(ref inline_src) = self.inline_source {
            if let Some(resolved) = crate::util::resolve_svg_env_vars(inline_src, &merged) {
                svg.inline_source = crate::util::SvgSource::copy(&resolved, &self.tree.page);
            } else {
                svg.inline_source = Some(inline_src.clone());
            }
        }
        Some(svg)
    }

    /// pyro: the image drawn for an element whose used colour scheme is dark (`dark`), when the
    /// image uses `light-dark()` and its own `color-scheme` allows dark: parsed again with each
    /// `light-dark()` its dark colour (WPT css-borders `border-image-color-scheme`). `None`
    /// otherwise: the image as loaded is the light one.
    pub fn for_color_scheme(&self, dark: bool) -> Option<SvgImageData> {
        let source = self.source.as_deref().filter(|_| dark)?;
        // pyro: its `prefers-color-scheme` media blocks follow the embedding element's used colour
        // scheme too (WPT css/mediaqueries `prefers-color-scheme-svg-image`), whatever its own
        // `color-scheme`; its `light-dark()` colours only where that allows dark.
        let media = crate::svg_refs::find_bytes(source, b"prefers-color-scheme").is_some();
        let light_dark = crate::svg_refs::find_bytes(source, b"light-dark(").is_some()
            && crate::svg_refs::allows_dark_scheme(source);
        if !media && !light_dark {
            return None;
        }
        let media_source = if media { crate::svg_refs::resolve_scheme_media(source, true) } else { None };
        let source_now = media_source.as_deref().unwrap_or(source);
        let dark_source = if light_dark {
            crate::svg_refs::resolve_light_dark(source_now, true).unwrap_or_else(|| source_now.to_vec())
        } else {
            source_now.to_vec()
        };
        let mut svg = crate::util::parse_svg_resources(&dark_source, self.resources.as_ref().and_then(|map| map.upgrade()).as_ref(), &self.tree.page).ok()?;
        svg.source = self.source.clone();
        Some(svg)
    }

    /// pyro: an inline `<svg>` without a `viewBox`, parsed again for a CSS box
    /// `width` x `height` (CSS px): its viewport is the box, so user units are
    /// CSS px and percentages (a `<use>` of a `<symbol>` sized `100%` by default)
    /// resolve against the box. Parsed alone, usvg resolves them against
    /// 100x100 and then shrinks the tree to its content's bounds, which drew
    /// sprite icons too large. `None` for other images, or an empty box.
    pub fn sized(&self, width: f32, height: f32) -> Option<SvgImageData> {
        self.sized_at_time(width, height, None)
    }

    pub fn sized_at_time(&self, width: f32, height: f32, time_ms: Option<f64>) -> Option<SvgImageData> {
        let source = self.inline_source.as_deref()?;
        if !(width > 0.0 && height > 0.0) {
            return None;
        }
        let source = with_root_size(source, width, height)?;
        let resources = self.resources.as_ref().and_then(|map| map.upgrade());
        match time_ms {
            Some(ms) => crate::util::parse_svg_resources_at_time(
                source.as_bytes(),
                resources.as_ref(),
                &self.tree.page,
                (ms / 1000.0).max(0.0),
            )
            .ok(),
            None => crate::util::parse_svg_resources(
                source.as_bytes(),
                resources.as_ref(),
                &self.tree.page,
            )
            .ok(),
        }
    }

    /// The intrinsic width in CSS px, present only when the root `<svg>`
    /// declared an absolute (non-percentage) `width`.
    pub fn intrinsic_width(&self) -> Option<f32> {
        self.declared_width()
    }

    /// The intrinsic height in CSS px, present only when the root `<svg>`
    /// declared an absolute (non-percentage) `height`.
    pub fn intrinsic_height(&self) -> Option<f32> {
        let height = self.declared_height();
        height.filter(|&height| !self.zero_beside_ratio(height, self.declared_width()))
    }

    /// pyro: a zero `height` beside a non-zero `width` is no natural height when a `viewBox` gives
    /// the ratio, as in Blink: `width="20px" height="0px" viewBox="0 0 50 100"` is 20px wide and
    /// 40px tall (WPT css-grid `grid-item-aspect-ratio-stretch-4`), but a zero `width` beside a
    /// height stays (`width="0px" height="20px"` is 0px wide: `-stretch-3`).
    fn zero_beside_ratio(&self, length: f32, other: Option<f32>) -> bool {
        length == 0.0 && other.is_some_and(|other| other > 0.0) && self.viewbox_aspect_ratio().is_some_and(|r| r.is_finite() && r > 0.0)
    }

    fn declared_width(&self) -> Option<f32> {
        use svgtypes::LengthUnit;
        let declared = self
            .intrinsic_dimensions
            .width
            .is_some_and(|len| len.unit != LengthUnit::Percent);
        // pyro: an absolute length is the natural width as declared; usvg's resolved size is not
        // it when the height is missing (it took the content's bounds: 46px for `width="20px"`
        // with a circle sized in percentages; WPT `grid-item-no-aspect-ratio-stretch-*`).
        if let Some(px) = self.intrinsic_dimensions.width.and_then(absolute_length_px) {
            return Some(px);
        }
        declared.then(|| self.tree.size().width())
    }

    fn declared_height(&self) -> Option<f32> {
        use svgtypes::LengthUnit;
        let declared = self
            .intrinsic_dimensions
            .height
            .is_some_and(|len| len.unit != LengthUnit::Percent);
        // pyro: as for the width
        if let Some(px) = self.intrinsic_dimensions.height.and_then(absolute_length_px) {
            return Some(px);
        }
        declared.then(|| self.tree.size().height())
    }

    /// The aspect ratio of the root `<svg>`'s `viewBox`, if it declares one.
    pub fn viewbox_aspect_ratio(&self) -> Option<f32> {
        self.intrinsic_dimensions.viewbox_aspect_ratio()
    }

    /// The transform from the rendered tree (in [`usvg::Tree::size`] units) to a
    /// viewport of the given size, applying the root `viewBox` and
    /// `preserveAspectRatio`. Without a `viewBox` the tree is stretched to fill it.
    pub fn viewport_transform(&self, width: f32, height: f32) -> usvg::Transform {
        let size = self.tree.size();
        let stretch = usvg::Transform::from_scale(width / size.width(), height / size.height());
        let Some(view_box) = self.intrinsic_dimensions.view_box else {
            return stretch;
        };
        let aspect = self.intrinsic_dimensions.preserve_aspect_ratio;
        // usvg has already mapped the `viewBox` onto `Tree::size`, so undo that first.
        let view_box_to_tree = view_box_transform(view_box, aspect, size.width(), size.height());
        match view_box_to_tree.invert() {
            Some(tree_to_view_box) => {
                view_box_transform(view_box, aspect, width, height).pre_concat(tree_to_view_box)
            }
            None => stretch,
        }
    }

    /// The root `width` attribute resolved against a containing block width:
    /// percentages resolve against the containing block (`None` if it is
    /// indefinite) and an absent attribute is `None`.
    ///
    /// This is only appropriate for an inline `<svg>` element, where the
    /// attributes behave as presentation attributes. SVG used as an image
    /// (e.g. `<img src>` or a background) must use [`Self::intrinsic_width`],
    /// as its intrinsic dimensions are context-free per CSS.
    pub fn resolved_width(&self, container_width: Option<f32>) -> Option<f32> {
        use svgtypes::LengthUnit;
        match self.intrinsic_dimensions.width {
            Some(len) if len.unit != LengthUnit::Percent => Some(self.tree.size().width()),
            Some(len) => container_width.map(|cw| cw * (len.number as f32) / 100.0),
            None => None,
        }
    }

    /// The root `height` attribute resolved against a containing block height.
    /// See [`Self::resolved_width`].
    pub fn resolved_height(&self, container_height: Option<f32>) -> Option<f32> {
        use svgtypes::LengthUnit;
        match self.intrinsic_dimensions.height {
            Some(len) if len.unit != LengthUnit::Percent => Some(self.tree.size().height()),
            Some(len) => container_height.map(|ch| ch * (len.number as f32) / 100.0),
            None => None,
        }
    }

    /// The intrinsic aspect ratio of the SVG: the ratio of its declared
    /// `width`/`height` when both are absolute lengths, otherwise the
    /// `viewBox` ratio, otherwise the ratio of the resolved
    /// [`usvg::Tree::size`] (which is always non-zero).
    pub fn aspect_ratio(&self) -> f32 {
        match (self.intrinsic_width(), self.intrinsic_height()) {
            (Some(w), Some(h)) => w / h,
            _ => self.viewbox_aspect_ratio().unwrap_or_else(|| {
                let size = self.tree.size();
                size.width() / size.height()
            }),
        }
    }

    /// The intrinsic dimensions of the SVG resolved per CSS replaced element
    /// sizing: a missing dimension is computed from the declared one and the
    /// intrinsic aspect ratio; if neither is declared, the resolved
    /// [`usvg::Tree::size`] is used as a fallback.
    pub fn intrinsic_size(&self) -> (f32, f32) {
        let aspect_ratio = self.aspect_ratio();
        match (self.intrinsic_width(), self.intrinsic_height()) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w / aspect_ratio),
            (None, Some(h)) => (h * aspect_ratio, h),
            (None, None) => {
                // No intrinsic dimensions. If there is an intrinsic aspect ratio, apply
                // the CSS default sizing algorithm: contain within the default object
                // size of 300x150. Otherwise fall back to the resolved tree size.
                if self.viewbox_aspect_ratio().is_some() {
                    let scale = (300.0 / aspect_ratio).min(150.0);
                    (scale * aspect_ratio, scale)
                } else {
                    let size = self.tree.size();
                    (size.width(), size.height())
                }
            }
        }
    }
}

impl crate::BaseDocument {
    /// pyro: an element of an inline `<svg>` that the page's CSS references by `url(#id)` from a
    /// box (`clip-path: url(#c)` naming a `<clipPath>`, `mask-image: url(#m)` a `<mask>`), as an
    /// SVG document of its own for usvg: the outermost `<svg>` around the element, serialized as
    /// inline SVG is for usvg, in `<defs>` (so none of it is drawn and all of it can be
    /// referenced), then `content`, which references the element, in a viewport `width` x
    /// `height` (user units: percentages in the element's content resolve against it). Parsed as
    /// inline SVG is. `None` when the element is in no `<svg>`, or the document does not parse.
    pub fn svg_reference_document(
        &self,
        element: blitz_traits::node_id::NodeId,
        content: &str,
        width: f32,
        height: f32,
    ) -> Option<SvgImageData> {
        use markup5ever::{local_name, ns};
        let mut root = None;
        let mut next = Some(element);
        while let Some(id) = next {
            let node = self.get_node(id)?;
            let Some(data) = node.element_data() else {
                break;
            };
            if data.name.ns != ns!(svg) {
                break;
            }
            if data.name.local == local_name!("svg") {
                root = Some(node);
            }
            next = node.parent;
        }
        let root = root?;
        let source = self.with_cross_svg_references(self.with_svg_sprites(root.svg_source(Some(&self.stylist))));
        let source = with_root_attrs(&source, &[("width", "100%".to_string()), ("height", "100%".to_string())])
            .unwrap_or(source);
        // pyro: `content` in a group anyrender_svg knows a box's reference by (its masks of
        // opaque shapes are drawn as the shapes).
        let document = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
             width=\"{width}\" height=\"{height}\"><defs>{source}</defs><g id=\"__pyro_box_reference\">{content}</g></svg>"
        );
        crate::util::parse_svg_resources(document.as_bytes(), Some(&self.svg_images_for_paint()), &self.raster_budget).ok()
    }
}

/// Map a `viewBox` onto a viewport of the given size per `preserveAspectRatio`.
fn view_box_transform(
    view_box: usvg::NonZeroRect,
    aspect: svgtypes::AspectRatio,
    width: f32,
    height: f32,
) -> usvg::Transform {
    use svgtypes::Align;

    let sx = width / view_box.width();
    let sy = height / view_box.height();
    let (sx, sy) = if aspect.align == Align::None {
        (sx, sy)
    } else if aspect.slice {
        (sx.max(sy), sx.max(sy))
    } else {
        (sx.min(sy), sx.min(sy))
    };
    let (align_x, align_y) = match aspect.align {
        Align::None | Align::XMinYMin => (0.0, 0.0),
        Align::XMidYMin => (0.5, 0.0),
        Align::XMaxYMin => (1.0, 0.0),
        Align::XMinYMid => (0.0, 0.5),
        Align::XMidYMid => (0.5, 0.5),
        Align::XMaxYMid => (1.0, 0.5),
        Align::XMinYMax => (0.0, 1.0),
        Align::XMidYMax => (0.5, 1.0),
        Align::XMaxYMax => (1.0, 1.0),
    };
    let tx = (width - view_box.width() * sx) * align_x - view_box.x() * sx;
    let ty = (height - view_box.height() * sy) * align_y - view_box.y() * sy;
    usvg::Transform::from_row(sx, 0.0, 0.0, sy, tx, ty)
}

impl SvgImageData {
    /// pyro: an SVG image as loaded from `url`, `source` its data, `self` that data parsed. A
    /// fragment naming a `<view>` element (`sprite.svg#icon`) shows the document through the
    /// view's `viewBox` and `preserveAspectRatio` (SVG 2 §5.8.3, as Chromium draws SVG sprites):
    /// the root takes them, so the image gets the view's aspect ratio. An image with no
    /// `viewBox` keeps its source: its content is laid out in the box it is
    /// drawn in (the concrete object size: a background's size, an `<img>`'s content box), as
    /// an inline `<svg>` without a `viewBox` is ([`Self::sized`]), so percentages (a `100%`
    /// rect, a `10%` stroke) resolve against that box rather than against usvg's 100x100.
    pub fn for_url(self, source: &[u8], url: &str) -> Self {
        let Ok(text) = std::str::from_utf8(source) else {
            return self;
        };
        let raw_fragment = url.split_once('#').map(|(_, fragment)| fragment).filter(|fragment| !fragment.is_empty());
        let (element_fragment, fragment_params) = raw_fragment
            .map(crate::util::parse_fragment_directive_params)
            .unwrap_or((None, Vec::new()));
        // pyro: an `svgView(...)` fragment is the root's own `viewBox`, `preserveAspectRatio` and
        // `transform` (SVG 2 §5.8.3), not an element id; an invalid one is no fragment at all.
        let svg_view = element_fragment.filter(|fragment| is_svg_view_fragment(fragment));
        let fragment = element_fragment.filter(|fragment| !is_svg_view_fragment(fragment));
        // pyro: the element the fragment names is the document's `:target` (WPT css-masking
        // `mask-image-url-image-hash`): usvg's style sheets know no `:target`, so it is written
        // as that id selector.
        let targeted = fragment.and_then(|fragment| with_target(text, fragment));
        let text = targeted.as_deref().unwrap_or(text);
        let timed = (svg_view.is_none())
            .then(|| element_fragment.and_then(parse_temporal_media_fragment))
            .flatten()
            .and_then(|t_s| eval_smil_sets_at_time(text, t_s).0);
        let text = timed.as_deref().unwrap_or(text);
        let viewed = fragment
            .and_then(|fragment| with_view(text, fragment))
            .or_else(|| svg_view.and_then(|fragment| with_svg_view(text, fragment)));
        let param_refs: Vec<(&str, &str)> = fragment_params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (mut svg, text) = match viewed.as_deref().or(timed.as_deref()).or(targeted.as_deref()) {
            Some(viewed) => match crate::util::parse_svg_resources_with_params(viewed.as_bytes(), None, &self.tree.page, &param_refs) {
                Ok(svg) => (svg, viewed),
                Err(_) => (self, text),
            },
            None if !param_refs.is_empty() => match crate::util::parse_svg_resources_with_params(text.as_bytes(), None, &self.tree.page, &param_refs) {
                Ok(svg) => (svg, text),
                Err(_) => (self, text),
            },
            None => (self, text),
        };
        svg.fragment_params = fragment_params;
        if targeted.is_some() || timed.is_some() || viewed.is_some() {
            const MAX_KEPT_SOURCE: usize = 256 << 10;
            if text.len() <= MAX_KEPT_SOURCE {
                svg.source = crate::util::SvgSource::copy(text.as_bytes(), &svg.tree.page);
            }
        }
        // pyro: W3C Media Fragment spatial crop (`#xywh=[pixel:|percent:]x,y,w,h`).
        // The last valid `xywh=` in the fragment wins (Media Fragments 1.0 §5.1).
        // Never apply `xywh=` when the fragment is an `svgView(...)` (SVG2 §16.3.2).
        if svg_view.is_none()
            && let Some(mf) = element_fragment.and_then(parse_spatial_media_fragment)
        {
            if svg.intrinsic_width() == Some(0.0) || svg.intrinsic_height() == Some(0.0) {
                svg.intrinsic_dimensions.degenerate_view_box = true;
                svg.inline_source = None;
                return svg;
            }
            let (nat_w, nat_h) = match (svg.intrinsic_width(), svg.intrinsic_height(), svg.intrinsic_dimensions.view_box) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some(vb)) => (w, w * vb.height() / vb.width()),
                (None, Some(h), Some(vb)) => (h * vb.width() / vb.height(), h),
                (None, None, Some(vb)) => (vb.width(), vb.height()),
                _ => (300.0, 150.0),
            };
            let (cx, cy, cx2, cy2) = if mf.percent {
                (
                    (mf.x / 100.0 * nat_w).clamp(0.0, nat_w),
                    (mf.y / 100.0 * nat_h).clamp(0.0, nat_h),
                    ((mf.x + mf.w) / 100.0 * nat_w).clamp(0.0, nat_w),
                    ((mf.y + mf.h) / 100.0 * nat_h).clamp(0.0, nat_h),
                )
            } else {
                (
                    mf.x.clamp(0.0, nat_w),
                    mf.y.clamp(0.0, nat_h),
                    (mf.x + mf.w).clamp(0.0, nat_w),
                    (mf.y + mf.h).clamp(0.0, nat_h),
                )
            };
            let (cw, ch) = (cx2 - cx, cy2 - cy);
            if cw <= 0.0 || ch <= 0.0 {
                svg.intrinsic_dimensions.degenerate_view_box = true;
                svg.inline_source = None;
                return svg;
            }
            let (vx, vy, vw, vh) = if let Some(vb) = svg.intrinsic_dimensions.view_box {
                let t = view_box_transform(vb, svg.intrinsic_dimensions.preserve_aspect_ratio, nat_w, nat_h);
                if let Some(inv) = t.invert() {
                    let p0 = usvg::tiny_skia_path::Point::from_xy(cx, cy);
                    let p1 = usvg::tiny_skia_path::Point::from_xy(cx2, cy2);
                    let mut pts = [p0, p1];
                    inv.map_points(&mut pts);
                    (pts[0].x, pts[0].y, (pts[1].x - pts[0].x).max(0.0), (pts[1].y - pts[0].y).max(0.0))
                } else {
                    (cx, cy, cw, ch)
                }
            } else {
                (cx, cy, cw, ch)
            };
            if vw <= 0.0 || vh <= 0.0 {
                svg.intrinsic_dimensions.degenerate_view_box = true;
                svg.inline_source = None;
                return svg;
            }
            if let Some(cropped) = with_root_attrs(text, &[("viewBox", format!("{vx} {vy} {vw} {vh}"))])
                && let Ok(parsed) = crate::util::parse_svg_resources(cropped.as_bytes(), None, &svg.tree.page)
            {
                return parsed;
            }
        }
        // pyro: so does one with a zero `width` or `height` (no natural ratio), as Blink draws it:
        // the concrete object size is its viewport, unscaled (a `width="0" height="20"` circle of
        // `r="50%"` stretched to 350x250 is a circle; WPT css-grid
        // `grid-item-no-aspect-ratio-stretch-*`). One with natural dimensions is scaled.
        let (width, height) = (svg.intrinsic_width(), svg.intrinsic_height());
        let no_natural_ratio = (width.is_none() && height.is_none()) || width == Some(0.0) || height == Some(0.0);
        if svg.intrinsic_dimensions.view_box.is_none() && no_natural_ratio && !svg.intrinsic_dimensions.degenerate_view_box {
            svg.inline_source = crate::util::SvgSource::copy(text, &svg.tree.page);
        }
        svg
    }
}

#[derive(Clone, Copy, Debug)]
struct MediaFragmentRect {
    percent: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Parses a SMIL clock value (e.g. `0.2s`, `200ms`, `3min`, `1h`, `00:00:03`, `0.5`) into seconds.
fn parse_smil_clock(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("indefinite") {
        return None;
    }
    if let Some(v) = s.strip_suffix("ms") {
        let n = v.trim().parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n / 1000.0);
    }
    if let Some(v) = s.strip_suffix('s') {
        let n = v.trim().parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n);
    }
    if let Some(v) = s.strip_suffix("min") {
        let n = v.trim().parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n * 60.0);
    }
    if let Some(v) = s.strip_suffix('h') {
        let n = v.trim().parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n * 3600.0);
    }
    if s.contains(':') {
        let mut parts = s.split(':').map(|p| p.trim().parse::<f64>().ok());
        let first = parts.next()??;
        let second = parts.next()??;
        return match (parts.next(), parts.next()) {
            (None, None) => (first >= 0.0 && second >= 0.0).then_some(first * 60.0 + second),
            (Some(Some(third)), None) => {
                (first >= 0.0 && second >= 0.0 && third >= 0.0).then_some(first * 3600.0 + second * 60.0 + third)
            }
            _ => None,
        };
    }
    let n = s.parse::<f64>().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// Parses the start time (in seconds) of the last `t=[npt:]start[,end]` temporal media fragment
/// (W3C Media Fragments URI 1.0 §4.2.1).
fn parse_temporal_media_fragment(fragment: &str) -> Option<f64> {
    let mut last = None;
    for part in fragment.split('&') {
        let Some(rest) = part.strip_prefix("t=") else {
            continue;
        };
        let rest = rest.strip_prefix("npt:").unwrap_or(rest);
        let start_str = rest.split(',').next().unwrap_or("");
        let t = if start_str.is_empty() {
            0.0
        } else {
            parse_smil_clock(start_str)?
        };
        last = Some(t);
    }
    last
}

/// Evaluates SMIL `<set>` elements in `source` at `time_s` (seconds), rewriting target element
/// attributes for active or frozen intervals. Returns `(rewritten, has_any_set)`.
pub(crate) fn eval_smil_sets_at_time(source: &str, time_s: f64) -> (Option<String>, bool) {
    if !source.contains("<set") {
        return (None, false);
    }
    let Ok(doc) = roxmltree::Document::parse_with_options(
        source,
        roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    ) else {
        return (None, false);
    };
    let mut has_set = false;
    // Target element index + attribute name -> replacement value (later <set> wins).
    let mut overrides: Vec<(roxmltree::NodeId, &str, &str)> = Vec::new();
    for node in doc.descendants().filter(|n| {
        n.is_element()
            && n.tag_name().name() == "set"
            && matches!(n.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg"))
    }) {
        has_set = true;
        let Some(attr_name) = node.attribute("attributeName").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(to) = node.attribute("to") else {
            continue;
        };
        let href = node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")));
        let target = if let Some(h) = href {
            let Some(id) = h.trim().strip_prefix('#') else { continue };
            doc.descendants().find(|n| n.is_element() && n.attribute("id") == Some(id))
        } else {
            node.parent_element()
        };
        let Some(target) = target else {
            continue;
        };
        let begins: Vec<f64> = match node.attribute("begin") {
            Some(list) => list.split(';').filter_map(parse_smil_clock).collect(),
            None => vec![0.0],
        };
        let Some(begin) = begins.into_iter().filter(|&b| b <= time_s).reduce(f64::max) else {
            continue;
        };
        let dur_end = node
            .attribute("dur")
            .and_then(parse_smil_clock)
            .filter(|&d| d > 0.0)
            .map(|d| begin + d);
        let attr_end = node
            .attribute("end")
            .and_then(|list| list.split(';').filter_map(parse_smil_clock).filter(|&e| e >= begin).reduce(f64::min));
        let end = match (dur_end, attr_end) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let active = end.is_none_or(|e| time_s < e);
        let freeze = node.attribute("fill").is_some_and(|f| f.trim().eq_ignore_ascii_case("freeze"));
        let frozen = !active && freeze && end.is_some_and(|e| time_s >= e && e > begin);
        if !active && !frozen {
            continue;
        }
        if let Some(existing) = overrides.iter_mut().find(|(tid, name, _)| *tid == target.id() && *name == attr_name) {
            existing.2 = to;
        } else {
            overrides.push((target.id(), attr_name, to));
        }
    }
    if overrides.is_empty() {
        return (None, has_set);
    }
    let escape_xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
    };
    // Build sorted non-overlapping byte edits on `source`.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut inserts: Vec<(usize, String)> = Vec::new();
    for (tid, attr_name, to) in overrides {
        let Some(el) = doc.get_node(tid) else { continue };
        let escaped = escape_xml(to);
        if let Some(existing) = el.attributes().find(|a| a.name() == attr_name && a.namespace().is_none()) {
            let r = existing.range_value();
            edits.push((r.start, r.end, escaped));
        } else {
            let range = el.range();
            let slice = &source[range.start..range.end];
            // Find end of opening tag outside quotes.
            let mut quote = None;
            if let Some(gt) = slice.char_indices().find_map(|(i, c)| match (quote, c) {
                (None, '"' | '\'') => { quote = Some(c); None }
                (Some(q), c) if c == q => { quote = None; None }
                (None, '>') => Some(range.start + i),
                _ => None,
            }) {
                let insert_at = if gt > range.start && source.as_bytes()[gt - 1] == b'/' {
                    gt - 1
                } else {
                    gt
                };
                if let Some(entry) = inserts.iter_mut().find(|(pos, _)| *pos == insert_at) {
                    entry.1.push_str(&format!(" {attr_name}=\"{escaped}\""));
                } else {
                    inserts.push((insert_at, format!(" {attr_name}=\"{escaped}\"")));
                }
            }
        }
    }
    for (pos, text) in inserts {
        edits.push((pos, pos, text));
    }
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = source.to_owned();
    for (start, end, rep) in edits {
        out.replace_range(start..end, &rep);
    }
    (Some(out), has_set)
}

/// Parses the last valid `xywh=[pixel:|percent:]x,y,w,h` spatial dimension from a URL fragment
/// per W3C Media Fragments URI 1.0 §4.2.1 & §5.1.
fn parse_spatial_media_fragment(fragment: &str) -> Option<MediaFragmentRect> {
    let mut last = None;
    for part in fragment.split('&') {
        let Some(rest) = part.strip_prefix("xywh=") else {
            continue;
        };
        let (percent, coords) = if let Some(c) = rest.strip_prefix("percent:") {
            (true, c)
        } else if let Some(c) = rest.strip_prefix("pixel:") {
            (false, c)
        } else {
            (false, rest)
        };
        let mut nums = [0.0f32; 4];
        let mut count = 0;
        let mut valid = true;
        for s in coords.split(',') {
            if count >= 4 || s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                valid = false;
                break;
            }
            let Ok(v) = s.parse::<u32>() else {
                valid = false;
                break;
            };
            nums[count] = v as f32;
            count += 1;
        }
        if valid && count == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            last = Some(MediaFragmentRect {
                percent,
                x: nums[0],
                y: nums[1],
                w: nums[2],
                h: nums[3],
            });
        }
    }
    last
}

/// pyro: `source` with its style sheets' `:target` written as `#fragment`, when `fragment` is a
/// plain identifier; `None` when nothing changes. `simplecss` (used by `usvg`) does not support
/// `:not(...)`, so `:not(:target)` is rewritten to an attribute selector on all elements whose
/// `id` is not `fragment`.
fn with_target(source: &str, fragment: &str) -> Option<String> {
    let plain = fragment.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !fragment.starts_with(|c: char| c.is_ascii_digit());
    if !plain || !source.contains(":target") {
        return None;
    }
    let mut out = if source.contains(":not(:target)") {
        let tagged = tag_non_target_svg_elements(source, fragment);
        tagged.replace(":not(:target)", "[data-pyro-not-target=\"1\"]")
    } else {
        source.to_string()
    };
    if out.contains(":target") {
        out = out.replace(":target", &format!("#{fragment}"));
    }
    Some(out)
}

/// Inserts ` data-pyro-not-target="1"` on every XML opening tag in `source` whose `id` attribute
/// is not `fragment`, skipping comments, PIs, CDATA, closing tags, and `<style>`/`<script>` text.
fn tag_non_target_svg_elements(source: &str, fragment: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len() + 128);
    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let end = source[i + 4..].find("-->").map_or(bytes.len(), |p| i + 4 + p + 3);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<![CDATA[") {
            let end = source[i + 9..].find("]]>").map_or(bytes.len(), |p| i + 9 + p + 3);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<?") {
            let end = source[i + 2..].find("?>").map_or(bytes.len(), |p| i + 2 + p + 2);
            i = end;
            continue;
        }
        if bytes.get(i + 1).is_some_and(|&b| b == b'/' || b == b'!') {
            let end = source[i + 1..].find('>').map_or(bytes.len(), |p| i + 1 + p + 1);
            i = end;
            continue;
        }
        // Opening element tag `<name ...>`
        let name_start = i + 1;
        let mut name_end = name_start;
        while name_end < bytes.len() && !bytes[name_end].is_ascii_whitespace() && !matches!(bytes[name_end], b'>' | b'/') {
            name_end += 1;
        }
        if name_end == name_start {
            i += 1;
            continue;
        }
        // Scan to closing `>` respecting attribute quotes.
        let mut j = name_end;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let attrs = &source[name_end..j];
        if tag_id_attr(attrs) != Some(fragment) {
            out.push_str(&source[last..name_end]);
            out.push_str(" data-pyro-not-target=\"1\"");
            last = name_end;
        }
        let tag_name = &source[name_start..name_end];
        i = j + 1;
        if (tag_name.eq_ignore_ascii_case("style") || tag_name.eq_ignore_ascii_case("script"))
            && !attrs.trim_end().ends_with('/')
        {
            let close_pat = format!("</{tag_name}");
            if let Some(rel) = source[i..].find(&close_pat) {
                i += rel;
            }
        }
    }
    out.push_str(&source[last..]);
    out
}

fn tag_id_attr(attrs: &str) -> Option<&str> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'/' | b'>') {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let val = if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let v = &attrs[vs..i];
                if i < bytes.len() {
                    i += 1;
                }
                v
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &attrs[vs..i]
            };
            if name == "id" || name.ends_with(":id") {
                return Some(val);
            }
        }
    }
    None
}

/// Whether a URL fragment is an SVG view specification (`svgView(...)`, spaces allowed inside).
pub(crate) fn is_svg_view_fragment(fragment: &str) -> bool {
    decoded_fragment(fragment).trim_start().starts_with("svgView(")
}

/// A URL fragment with its percent-escapes decoded (`%3B` is a semicolon, as SVG 2 §5.8.3 has
/// it for lists of URLs).
fn decoded_fragment(fragment: &str) -> String {
    percent_encoding::percent_decode_str(fragment).decode_utf8_lossy().into_owned()
}

/// pyro: `source` with its root showing the view an `svgView(...)` fragment specifies (SVG 2
/// §5.8.3, https://svgwg.org/svg2-draft/linking.html#SVGFragmentIdentifiers): the root takes its
/// `viewBox` and `preserveAspectRatio`, and its `transform` is applied to the view. The
/// attributes are in any order and separated by `;` (spaces allowed); the last of a kind wins.
/// A `viewBox` or `preserveAspectRatio` that does not parse is ignored (a `viewBox` of a
/// negative size too; one of no size disables rendering, as it does on an element), an unknown
/// attribute, or anything after the `)` but a time segment (`&t=...`), makes the whole fragment
/// invalid: `None`, the document as it is, like Chromium.
/// Parses `#svgView(...)` attributes into `(name, value)` pairs, or `None` if invalid.
fn parse_svg_view_attrs(fragment: &str) -> Option<Vec<(&'static str, String)>> {
    let fragment = decoded_fragment(fragment);
    let rest = fragment.trim_start().strip_prefix("svgView(")?;
    // The `)` that closes `svgView(`: parentheses of the attributes nest inside it.
    let mut depth = 1;
    let close = rest.char_indices().find_map(|(i, c)| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(i)
    })?;
    let (body, after) = (&rest[..close], rest[close + 1..].trim_start());
    if !(after.is_empty() || after.starts_with("&t=")) {
        return None;
    }
    let mut depth = 0;
    let mut items = Vec::new();
    let mut start = 0;
    for (i, c) in body.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ';' if depth == 0 => {
                items.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(&body[start..]);
    let mut attrs: Vec<(&'static str, String)> = Vec::new();
    let mut set = |name: &'static str, value: String| {
        attrs.retain(|(existing, _)| *existing != name);
        attrs.push((name, value));
    };
    for item in items.iter().map(|item| item.trim()).filter(|item| !item.is_empty()) {
        let (name, args) = item.split_once('(')?;
        let args = args.trim().strip_suffix(')')?.trim();
        match name.trim() {
            "viewBox" => {
                if let Some(view_box) = valid_view_box(args) {
                    set("viewBox", view_box);
                }
            }
            "preserveAspectRatio" => {
                if args.parse::<svgtypes::AspectRatio>().is_ok() {
                    set("preserveAspectRatio", args.to_string());
                }
            }
            "transform" => {
                if args.parse::<svgtypes::Transform>().is_ok() {
                    set("transform", args.to_string());
                }
            }
            "zoomAndPan" => {}
            _ => return None,
        }
    }
    Some(attrs)
}

pub(crate) fn with_svg_view(source: &str, fragment: &str) -> Option<String> {
    let attrs = parse_svg_view_attrs(fragment)?;
    with_root_attrs(source, &attrs)
}

fn parse_view_box_rect(value: &str) -> Option<[f64; 4]> {
    let numbers: Vec<f64> = value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|n| !n.is_empty())
        .map(|n| n.parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect::<Option<_>>()?;
    let [x, y, w, h] = numbers[..] else {
        return None;
    };
    (w >= 0.0 && h >= 0.0).then_some([x, y, w, h])
}

/// A view's `viewBox` value as the root's attribute: four numbers, not of a negative size (one of
/// no size is valid: it disables rendering). Anything else is as if not specified.
fn valid_view_box(value: &str) -> Option<String> {
    let [x, y, w, h] = parse_view_box_rect(value)?;
    Some(format!("{x} {y} {w} {h}"))
}

/// pyro: returns `Some(Some(w / h))` for a positive `viewBox`, `Some(None)` for a valid degenerate
/// (`w == 0 || h == 0`) `viewBox`, and `None` when `value` is invalid.
pub(crate) fn view_box_aspect_ratio(value: &str) -> Option<Option<f32>> {
    let [_, _, w, h] = parse_view_box_rect(value)?;
    Some((w > 0.0 && h > 0.0).then(|| (w / h) as f32))
}

/// pyro: aspect ratio from an `#svgView(viewBox(...))` fragment, if valid.
pub(crate) fn svg_view_aspect_ratio(fragment: &str) -> Option<Option<f32>> {
    let attrs = parse_svg_view_attrs(fragment)?;
    attrs
        .iter()
        .find(|(name, _)| *name == "viewBox")
        .and_then(|(_, value)| view_box_aspect_ratio(value))
}

/// pyro: applies a `#view` or `#svgView(...)` fragment to an SVG document string.
pub(crate) fn apply_svg_fragment(source: &str, fragment: &str) -> Option<String> {
    if is_svg_view_fragment(fragment) {
        with_svg_view(source, fragment)
    } else {
        with_view(source, fragment)
    }
}

/// pyro: `source` with its root showing the `<view>` whose id is `fragment`: the root takes the
/// view's `viewBox` and `preserveAspectRatio`. `None` without such a view (or with neither valid).
fn with_view(source: &str, fragment: &str) -> Option<String> {
    if !source.contains("<view") {
        return None;
    }
    let xml_options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(source, xml_options).ok()?;
    let view = doc
        .descendants()
        .find(|n| n.has_tag_name("view") && n.attribute("id") == Some(fragment))?;
    // A `viewBox` that is not valid is as if not specified: the root's applies (SVG 2 coords.html
    // #ViewBoxAttribute), with the view's `preserveAspectRatio`.
    let mut attrs = Vec::new();
    if let Some(view_box) = view.attribute("viewBox").and_then(valid_view_box) {
        attrs.push(("viewBox", view_box));
    }
    if let Some(aspect) = view.attribute("preserveAspectRatio").filter(|a| a.parse::<svgtypes::AspectRatio>().is_ok()) {
        attrs.push(("preserveAspectRatio", aspect.to_string()));
    }
    if attrs.is_empty() {
        return None;
    }
    with_root_attrs(source, &attrs)
}

/// pyro: `source` (an SVG document whose root is `<svg`) with the root's
/// `width` and `height` attributes set to `width` x `height`.
fn with_root_size(source: &str, width: f32, height: f32) -> Option<String> {
    with_root_attrs(
        source,
        &[("width", width.to_string()), ("height", height.to_string())],
    )
}

/// pyro: `source` (an SVG document whose root is `<svg`) with the root's attributes named in
/// `attrs` set to their values there (first, in that order); its other attributes are kept.
pub(crate) fn with_root_attrs(source: &str, set: &[(&str, String)]) -> Option<String> {
    root_attrs_replaced(source, set, &[])
}

/// pyro: `source` with the root's attributes named in `set` set (first, in that order) and those named in
/// `drop` removed; its other attributes are kept.
fn root_attrs_replaced(source: &str, set: &[(&str, String)], drop: &[&str]) -> Option<String> {
    let start = source.find("<svg")?;
    // The end of the root's start tag: the first `>` outside an attribute value.
    let mut quote = None;
    let end = source[start..].char_indices().find_map(|(i, c)| {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Some(start + i),
            _ => {}
        }
        None
    })?;
    let tag = &source[start + 4..end];
    let mut attrs = String::with_capacity(tag.len() + 32);
    let mut rest = tag;
    // Drops the attributes being set, keeps every other attribute.
    while let Some(i) = rest.find(|c: char| c.is_ascii_whitespace()) {
        attrs.push_str(&rest[..i]);
        let after = rest[i..].trim_start();
        let name_end = after.find(|c: char| c == '=' || c.is_ascii_whitespace() || c == '/').unwrap_or(after.len());
        let name = &after[..name_end];
        let value_end = after[name_end..]
            .strip_prefix('=')
            .and_then(|v| {
                let q = v.chars().next().filter(|q| *q == '"' || *q == '\'')?;
                v[1..].find(q).map(|e| name_end + 1 + 1 + e + 1)
            })
            .unwrap_or(name_end);
        if set.iter().any(|(set_name, _)| *set_name == name) || drop.contains(&name) {
            rest = &after[value_end..];
        } else {
            attrs.push(' ');
            attrs.push_str(&after[..value_end]);
            rest = &after[value_end..];
        }
    }
    attrs.push_str(rest);
    let mut root = String::from("<svg");
    for (name, value) in set {
        let value = value.replace('&', "&amp;").replace('"', "&quot;");
        root.push_str(&format!(" {name}=\"{value}\""));
    }
    Some(format!(
        "{}{root}{attrs}{}",
        &source[..start],
        &source[end..]
    ))
}

#[cfg(test)]
mod sized_tests {
    use super::{with_root_size, with_svg_view};

    #[test]
    fn svg_view_sets_the_root_attributes() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200"><rect/></svg>"#;
        let viewed = with_svg_view(source, "svgView(viewBox(100,0,100,100)%3BpreserveAspectRatio(none);transform(scale(2)))&t=0").unwrap();
        assert!(viewed.contains(r#"viewBox="100 0 100 100""#), "{viewed}");
        assert!(viewed.contains(r#"preserveAspectRatio="none""#), "{viewed}");
        assert!(viewed.contains(r#"transform="scale(2)""#), "{viewed}");
        // An unknown function, or other trailing text, invalidates the fragment.
        assert!(with_svg_view(source, "svgView(bogus(1))").is_none());
        assert!(with_svg_view(source, "svgView(viewBox(0,0,1,1))&xywh=0,0,1,1").is_none());
        // A viewBox of a negative size is ignored.
        let ignored = with_svg_view(source, "svgView(viewBox(0,0,-1,1))").unwrap();
        assert!(ignored.contains(r#"viewBox="0 0 200 200""#), "{ignored}");
    }

    #[test]
    fn the_root_gets_the_box_size_and_keeps_its_other_attributes() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" stroke-width="1.8" height='24' class="a>b"><rect width="50%"/></svg>"#;
        assert_eq!(
            with_root_size(source, 16.0, 20.5).unwrap(),
            r#"<svg width="16" height="20.5" xmlns="http://www.w3.org/2000/svg" stroke-width="1.8" class="a>b"><rect width="50%"/></svg>"#
        );
    }
}

/// pyro: one `url()` of an element that may name an element of another SVG document
/// ([`reference_candidates`]).
pub(crate) enum ReferenceCandidate<'a> {
    /// A computed `clip-path` or `filter` URL, and its request URL modifiers.
    Url(&'a style::servo_arc::Arc<url::Url>, Option<&'a style::url::RequestUrlModifiers>),
    /// The URL written in an SVG element's `filter` or `mask` attribute (not a fragment alone).
    Attr(&'a str),
}

/// pyro: the `url()`s of an element's computed `clip-path` and `filter`, then of an SVG element's
/// `clip-path`, `filter` and `mask` attributes when they name another document: what [`super::ElementData::reference_images`] has an entry for, in order.
pub(crate) fn reference_candidates<'a>(
    element: &'a super::ElementData,
    style: &'a style::properties::ComputedValues,
) -> Vec<ReferenceCandidate<'a>> {
    use style::url::ComputedUrl;
    use style::values::computed::basic_shape::ClipPath;
    use style::values::generics::effects::GenericFilter;
    use style::values::generics::svg::SVGPaintKind;
    use style::values::generics::url::GenericUrlOrNone;
    let mut out = Vec::new();
    let svg = element.name.ns == markup5ever::ns!(svg);
    let has_url_attr = |name: &'static str| {
        svg && element
            .attr(markup5ever::LocalName::from(name))
            .is_some_and(|value| value.trim_start().starts_with("url("))
    };
    // An SVG element's presentation attributes have URLs resolved against the placeholder base
    // during hint parsing; skip their computed values here so the attribute URL loop resolves
    // them against the document base.
    if let (ClipPath::Url(ComputedUrl::Valid(url, modifiers)), false) = (style.get_clip_path(), has_url_attr("clip-path")) {
        out.push(ReferenceCandidate::Url(url, modifiers.as_deref()));
    }
    if !has_url_attr("filter") {
        for filter in style.get_effects().filter.0.iter() {
            if let GenericFilter::Url(ComputedUrl::Valid(url, modifiers)) = filter {
                if url.as_str().starts_with("data:text/css;charset=utf-8;base64,") {
                    continue;
                }
                out.push(ReferenceCandidate::Url(url, modifiers.as_deref()));
            }
        }
    }
    if svg {
        let svg_style = style.get_inherited_svg();
        for (name, paint) in [("fill", &svg_style.fill), ("stroke", &svg_style.stroke)] {
            if !has_url_attr(name)
                && let SVGPaintKind::PaintServer(ComputedUrl::Valid(url, modifiers)) = &paint.kind
            {
                out.push(ReferenceCandidate::Url(url, modifiers.as_deref()));
            }
        }
        let has_marker_shorthand = has_url_attr("marker");
        for (name, marker) in [
            ("marker-start", &svg_style.marker_start),
            ("marker-mid", &svg_style.marker_mid),
            ("marker-end", &svg_style.marker_end),
        ] {
            if !has_url_attr(name)
                && !has_marker_shorthand
                && let GenericUrlOrNone::Url(ComputedUrl::Valid(url, modifiers)) = marker
            {
                out.push(ReferenceCandidate::Url(url, modifiers.as_deref()));
            }
        }
    }
    if svg {
        for attr in element.attrs().iter() {
            let name: &str = attr.name.local.as_ref();
            if attr.name.ns != markup5ever::ns!()
                || !matches!(
                    name,
                    "filter"
                        | "mask"
                        | "clip-path"
                        | "fill"
                        | "stroke"
                        | "marker-start"
                        | "marker-mid"
                        | "marker-end"
                        | "marker"
                )
            {
                continue;
            }
            if let Some(url) = attr_reference_url(&attr.value) {
                out.push(ReferenceCandidate::Attr(url));
            }
        }
    }
    out
}

/// Returns the byte index of the closing `)` of `url(...)` in `after` (the slice immediately
/// after `"url("`), respecting quoted strings and balanced nested parentheses.
pub(crate) fn find_url_closing_paren(after: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut depth = 1usize;
    let mut escaped = false;
    for (i, ch) in after.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The URL of an attribute value that starts with a `url()` naming an element of another document
/// (possibly followed by a paint fallback such as `url(res.svg#g) red`).
fn attr_reference_url(value: &str) -> Option<&str> {
    let after = value.trim().strip_prefix("url(")?;
    let end = find_url_closing_paren(after)?;
    let inner = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
    (!inner.starts_with('#') && inner.contains('#')).then_some(inner)
}

/// pyro: whether an element's stored reference documents are not those its style and
/// attributes name now (they are fetched again then, `flush_svg_references_from_style`).
pub(crate) fn references_out_of_sync(
    element: &super::ElementData,
    style: &style::properties::ComputedValues,
) -> bool {
    let candidates = reference_candidates(element, style);
    if candidates.len() != element.reference_images().len() {
        return true;
    }
    std::iter::zip(candidates, element.reference_images().iter()).any(|(candidate, stored)| {
        match (candidate, stored) {
            // pyro: or another request for it (its modifiers changed).
            (ReferenceCandidate::Url(url, modifiers), Some(data)) => {
                **url != *data.url || !crate::net::asks_same_request(&data.options, modifiers)
            }
            (ReferenceCandidate::Url(..), None) => true,
            // Resolved against the document's base: the stored URL ends with what is written.
            (ReferenceCandidate::Attr(raw), Some(data)) => {
                let stored = data.url.as_str();
                stored != raw && !stored.ends_with(raw.trim_start_matches("./"))
            }
            // An attribute URL that does not resolve stays without an entry.
            (ReferenceCandidate::Attr(_), None) => false,
        }
    })
}

/// pyro: the element of id `id` in the SVG document `source`: its local name and its `attr`
/// attribute. For a `<clipPath>`, `<mask>` or `<filter>` of another document that a `url()`
/// names (`clip-path: url(shapes.svg#clip)`).
pub fn svg_source_element(source: &[u8], id: &str, attr: &str) -> Option<(String, Option<String>)> {
    let text = std::str::from_utf8(source).ok()?;
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(text, options).ok()?;
    let node = doc.descendants().find(|node| node.is_element() && node.attribute("id") == Some(id))?;
    Some((node.tag_name().name().to_string(), node.attribute(attr).map(str::to_string)))
}

/// pyro: the SVG document `source` as markup that can be a child of another SVG document's
/// `<defs>`: from its root's start tag on (without the XML declaration and document type).
/// Its root fills its viewport: a document of resources often has a root of no size
/// (`<svg width="0" height="0">`), which usvg does not parse, and whose content it would drop.
pub(crate) fn embeddable_svg(source: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(source).ok()?;
    let start = text.find("<svg")?;
    with_root_attrs(text[start..].trim_end(), &[("width", "100%".to_string()), ("height", "100%".to_string())])
}

impl SvgImageData {
    /// pyro: [`crate::BaseDocument::svg_reference_document`] for an element of another SVG
    /// document, `source` (`clip-path: url(shapes.svg#clip)` on a box): that document in
    /// `<defs>`, then `content`, which references the element by `url(#id)`.
    pub fn reference_document_from_source(source: &[u8], content: &str, width: f32, height: f32, page: &pyro_raster::PageRasters) -> Option<SvgImageData> {
        let source = embeddable_svg(source)?;
        let source = source.as_str();
        let document = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
             width=\"{width}\" height=\"{height}\"><defs>{source}</defs><g id=\"__pyro_box_reference\">{content}</g></svg>"
        );
        crate::util::parse_svg_resources(document.as_bytes(), None, page).ok()
    }
}

/// pyro: an SVG length in an absolute unit (user units are CSS px) in CSS px; `None` for percentages and
/// font-relative units.
fn absolute_length_px(length: svgtypes::Length) -> Option<f32> {
    use svgtypes::LengthUnit;
    let scale = match length.unit {
        LengthUnit::None | LengthUnit::Px => 1.0,
        LengthUnit::In => 96.0,
        LengthUnit::Cm => 96.0 / 2.54,
        LengthUnit::Mm => 96.0 / 25.4,
        LengthUnit::Pt => 4.0 / 3.0,
        LengthUnit::Pc => 16.0,
        LengthUnit::Em | LengthUnit::Ex | LengthUnit::Percent => return None,
    };
    let px = (length.number * scale) as f32;
    let px = if px.is_finite() && (px - px.round()).abs() < 1e-4 { px.round() } else { px };
    (px.is_finite() && px >= 0.0).then_some(px)
}

#[cfg(test)]
mod root_background_tests {
    use super::{root_background_painted, roxmltree};

    fn painted(svg: &str) -> Option<String> {
        let doc = roxmltree::Document::parse(svg).expect("xml");
        root_background_painted(svg, &doc)
    }

    #[test]
    fn background_color_in_any_case_but_usvgs_own() {
        let svg = |style: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" style="{style}"><g/></svg>"#);
        // usvg paints a lowercase `background-color` itself: not drawn again.
        assert_eq!(painted(&svg("background-color: red")), None);
        // It does not see other cases: drawn here.
        assert!(painted(&svg("BACKGROUND-COLOR: red")).is_some_and(|s| s.contains(r#"fill="red""#)));
        assert!(painted(&svg("Background: lime")).is_some_and(|s| s.contains(r#"fill="lime""#)));
        // The last declaration wins.
        assert_eq!(painted(&svg("BACKGROUND-COLOR: red; background-color: blue")), None);
        assert!(painted(&svg("background-color: red; background: blue")).is_some_and(|s| s.contains(r#"fill="blue""#)));
    }
}
