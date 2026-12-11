use super::ElementCx;
use crate::color::{Color, ToColorColor as _};
use anyrender::PaintScene;
use blitz_dom::CopyStyleGetters;
use blitz_dom::local_name;
use kurbo::{Affine, BezPath, Cap, Circle, Join, Point, RoundedRect, Stroke, Vec2};
use peniko::Fill;
use style::dom::TElement as _;

impl ElementCx<'_, '_> {
    pub(super) fn draw_input(&self, scene: &mut impl PaintScene) {
        if self.element.name.ns != blitz_dom::ns!(html) {
            return;
        }
        if matches!(&**self.node.local_name(), "progress" | "meter") {
            if *self.node.local_name() == *"meter"
                && *self.style.get_box().get_appearance() == style::computed_values::appearance::T::Base
            {
                return;
            }
            self.draw_bar_widget(scene);
            return;
        }
        if self.node.local_name() == "audio" && self.node.attr(local_name!("controls")).is_some() {
            self.draw_audio_controls(scene);
            return;
        }
        if self.node.local_name() == "select" {
            self.draw_select_text(scene);
            self.draw_select_arrow(scene);
            return;
        }
        if self.node.local_name() != "input" {
            return;
        }
        if self.node.attr(local_name!("type")).is_some_and(|t| t.eq_ignore_ascii_case("range")) {
            self.draw_bar_widget(scene);
            return;
        }
        if self.node.attr(local_name!("type")).is_some_and(|t| t.eq_ignore_ascii_case("color")) {
            if *self.style.get_box().get_appearance() == style::computed_values::appearance::T::Base {
                self.draw_color_swatch(scene);
            }
            return;
        }
        let Some(checked) = self.element.checkbox_input_checked() else {
            return;
        };
        // pyro: `appearance: none` draws no native checkbox or radio (CSS UI 4), only the box.
        if self.native_appearance_none() {
            return;
        }

        let type_attr = self.node.attr(local_name!("type"));
        let disabled = self.node.attr(local_name!("disabled")).is_some();

        // pyro: `accent-color` when it is a colour (Stylo parses it for servo since lane F1), else
        // the text colour as before.
        let accent_color = if disabled {
            Color::from_rgba8(209, 209, 209, 255)
        } else {
            self.accent_color().unwrap_or_else(|| self.style.clone_color().as_srgb_color())
        };

        let unrounded = self.node.unrounded_layout().size;
        let width = (unrounded.width.round() as f64) * self.scale;
        let height = (unrounded.height.round() as f64) * self.scale;
        let min_dimension = width.min(height);
        let scale = (min_dimension - 4.0).max(0.0) / 16.0;

        let frame = kurbo::Rect::new(0.0, 0.0, width, height).to_rounded_rect(scale * 2.0);
        let mut coeffs = self.transform.as_coeffs();
        let transform = if coeffs[1] == 0.0 && coeffs[2] == 0.0 {
            coeffs[4] = coeffs[4].round();
            coeffs[5] = coeffs[5].round();
            Affine::new(coeffs)
        } else {
            self.transform
        };

        let is_switch = self.element.attrs().iter().any(|a| &*a.name.local == "switch");
        match type_attr {
            Some("checkbox") if is_switch => {
                let rtl = !self.style.writing_mode.is_bidi_ltr();
                let track = kurbo::Rect::new(0.0, 0.0, width, height).to_rounded_rect(height / 2.0);
                draw_switch(scene, checked, rtl, track, transform, accent_color, self.scale);
            }
            Some("checkbox") => {
                draw_checkbox(scene, checked, frame, transform, accent_color, scale);
            }
            Some("radio") => {
                let center = frame.center();
                draw_radio_button(scene, checked, center, transform, accent_color, scale);
            }
            _ => {}
        }
    }
}

fn draw_checkbox(
    scene: &mut impl PaintScene,
    checked: bool,
    frame: RoundedRect,
    transform: Affine,
    accent_color: Color,
    scale: f64,
) {
    if checked {
        scene.fill(Fill::NonZero, transform, accent_color, None, &frame);
        //Tick code derived from masonry
        let mut path = BezPath::new();
        path.move_to((2.0, 9.0));
        path.line_to((6.0, 13.0));
        path.line_to((14.0, 2.0));

        path.apply_affine(Affine::translate(Vec2 { x: 2.0, y: 1.0 }).then_scale(scale));

        let style = Stroke {
            width: 2.0 * scale,
            join: Join::Round,
            miter_limit: 10.0,
            start_cap: Cap::Round,
            end_cap: Cap::Round,
            dash_pattern: Default::default(),
            dash_offset: 0.0,
        };

        scene.stroke(&style, transform, Color::WHITE, None, &path);
    } else {
        scene.fill(Fill::NonZero, transform, Color::WHITE, None, &frame);
        scene.stroke(&Stroke::default(), transform, accent_color, None, &frame);
    }
}

fn draw_switch(
    scene: &mut impl PaintScene,
    checked: bool,
    rtl: bool,
    track: RoundedRect,
    transform: Affine,
    accent_color: Color,
    scale: f64,
) {
    let rect = track.rect();
    let track_color = if checked { accent_color } else { Color::from_rgba8(142, 142, 147, 255) };
    scene.fill(Fill::NonZero, transform, track_color, None, &track);
    let pad = 2.0 * scale;
    let r = (rect.height() / 2.0 - pad).max(1.0);
    let thumb_on_right = checked != rtl;
    let cx = if thumb_on_right { rect.x1 - pad - r } else { rect.x0 + pad + r };
    let cy = rect.y0 + rect.height() / 2.0;
    let thumb = Circle::new((cx, cy), r);
    scene.fill(Fill::NonZero, transform, Color::WHITE, None, &thumb);
}

fn draw_radio_button(
    scene: &mut impl PaintScene,
    checked: bool,
    center: Point,
    transform: Affine,
    accent_color: Color,
    scale: f64,
) {
    let outer_ring = Circle::new(center, 8.0 * scale);
    let gap = Circle::new(center, 6.0 * scale);
    let inner_circle = Circle::new(center, 4.0 * scale);
    if checked {
        scene.fill(Fill::NonZero, transform, accent_color, None, &outer_ring);
        scene.fill(Fill::NonZero, transform, Color::WHITE, None, &gap);
        scene.fill(Fill::NonZero, transform, accent_color, None, &inner_circle);
    } else {
        const GRAY: Color = color::palette::css::GRAY;
        scene.fill(Fill::NonZero, transform, GRAY, None, &outer_ring);
        scene.fill(Fill::NonZero, transform, Color::WHITE, None, &gap);
    }
}

impl ElementCx<'_, '_> {
    /// pyro: paints the selected option's label text inside a native drop-down `<select>`
    /// (laid out by `blitz-dom` in `ElementData::select_label_layout`), clipped away from the
    /// drop-down arrow when native appearance draws one, and vertically centred to match the
    /// baseline `layout/mod.rs` reports.
    fn draw_select_text(&self, scene: &mut impl PaintScene) {
        let Some(label) = self.element.select_label_layout() else {
            return;
        };
        if blitz_dom::select_is_listbox(self.element)
            || matches!(
                *self.style.get_box().get_appearance(),
                style::computed_values::appearance::T::BaseSelect
                    | style::computed_values::appearance::T::Base
            )
        {
            return;
        }
        let s = self.scale;
        let has_arrow = !self.native_appearance_none();
        let content = self.frame.content_box;
        let padding = self.frame.padding_box;
        let wm = self.style.writing_mode;
        let options = crate::text::TextPaintOptions {
            scale: s,
            brush_override: None,
            shadows: true,
        };

        let align_content = taffy::BlockContainerStyle::align_content(&self.node.layout_style());
        if wm.is_vertical() {
            let end_is_top = !wm.is_inline_tb();
            let y0 = if has_arrow {
                content.y0.max(padding.y0 + if end_is_top { 17.0 * s } else { 4.0 * s })
            } else {
                content.y0
            };
            let y1 = if has_arrow {
                content.y1.min(padding.y1 - if end_is_top { 4.0 * s } else { 17.0 * s })
            } else {
                content.y1
            };
            let x0 = content.x0;
            let x1 = content.x1;
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            let clip = kurbo::Rect::new(x0, y0, x1, y1);
            scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
            let free = ((x1 - x0) / s - label.layout.height() as f64 / s) as f32;
            let block_offset = if align_content.keyword() == taffy::AlignContentKeyword::Normal {
                (free / 2.0).floor().max(0.0) as f64 * s
            } else {
                taffy::compute_block_align_content_offset(align_content, free) as f64 * s
            };
            let sideways_lr = self
                .node
                .layout_data()
                .writing_mode
                .contains(style::logical_geometry::WritingMode::WRITING_MODE_SIDEWAYS_LR);
            let block_lr = wm.is_vertical_lr();
            let mut draw_text_context = self.context.draw_text_context.borrow_mut();
            for line in label.layout.lines() {
                let base = if sideways_lr {
                    Affine::new([0.0, -1.0, 1.0, 0.0, x0 + block_offset, y1])
                } else if block_lr {
                    let flip = (line.metrics().block_min_coord + line.metrics().block_max_coord) as f64;
                    Affine::new([0.0, 1.0, -1.0, 0.0, x0 + block_offset + flip, y0])
                } else {
                    Affine::new([0.0, 1.0, -1.0, 0.0, x1 - block_offset, y0])
                };
                crate::text::stroke_text(
                    scene,
                    std::iter::once(line.clone()),
                    self.context.dom,
                    self.transform * base,
                    options,
                    self.node.id,
                    Some(&label.text),
                    &mut draw_text_context,
                    None,
                    None,
                );
            }
            scene.pop_layer();
            return;
        }

        let rtl = !wm.is_bidi_ltr();
        let x0 = if has_arrow {
            content.x0.max(padding.x0 + if rtl { 17.0 * s } else { 4.0 * s })
        } else {
            content.x0
        };
        let x1 = if has_arrow {
            content.x1.min(padding.x1 - if rtl { 4.0 * s } else { 17.0 * s })
        } else {
            content.x1
        };
        let y0 = content.y0;
        let y1 = content.y1;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        use style::computed_values::text_align::T as TextAlign;
        let avail_w = x1 - x0;
        let text_w = label.layout.width() as f64;
        let tx = match self.style.clone_text_align() {
            TextAlign::Left | TextAlign::MozLeft => x0,
            TextAlign::Right | TextAlign::MozRight => x1 - text_w,
            TextAlign::Center | TextAlign::MozCenter => x0 + ((avail_w - text_w) / 2.0).max(0.0),
            TextAlign::End => {
                if rtl {
                    x0
                } else {
                    x1 - text_w
                }
            }
            _ => {
                if rtl {
                    x1 - text_w
                } else {
                    x0
                }
            }
        };
        let line_h = label
            .layout
            .lines()
            .next()
            .map_or(label.layout.height(), |l| l.metrics().line_height) as f64;
        let content_h = y1 - y0;
        let ty = if align_content.keyword() == taffy::AlignContentKeyword::Normal {
            if content_h >= line_h {
                y0 + ((content_h / s - line_h / s) / 2.0).floor() * s
            } else {
                y0 + (content_h - line_h) / 2.0
            }
        } else {
            let free = ((content_h - line_h) / s) as f32;
            y0 + taffy::compute_block_align_content_offset(align_content, free) as f64 * s
        };

        let clip = kurbo::Rect::new(x0, y0, x1, y1);
        scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
        let mut draw_text_context = self.context.draw_text_context.borrow_mut();
        crate::text::stroke_text(
            scene,
            label.layout.lines(),
            self.context.dom,
            self.transform * Affine::translate((tx, ty)),
            options,
            self.node.id,
            Some(&label.text),
            &mut draw_text_context,
            None,
            None,
        );
        scene.pop_layer();
    }

    /// pyro: the drop-down arrow of a native drop-down `<select>` (a menu list; a list box,
    /// `multiple` or `size` above 1, has none), a chevron in the room its intrinsic size keeps for it
    /// at the inline end (`layout/mod.rs`), centred in the block axis. `appearance: none` has none
    /// (CSS UI 4). In a vertical writing mode the inline end is the bottom where the inline axis runs
    /// downward, else the top.
    fn draw_select_arrow(&self, scene: &mut impl PaintScene) {
        if self.native_appearance_none()
            || *self.style.get_box().get_appearance() == style::computed_values::appearance::T::BaseSelect
        {
            return;
        }
        let listbox = self.node.attr(local_name!("multiple")).is_some()
            || self
                .node
                .attr(local_name!("size"))
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some_and(|s| s > 1);
        if listbox {
            return;
        }
        let wm = self.style.writing_mode;
        let vertical = wm.is_vertical();
        let padding = self.frame.padding_box;
        let s = self.scale;
        // The inline end: the right (left in right-to-left text) of a horizontal select; the bottom
        // of a vertical one whose inline axis runs downward, else the top (`sideways-lr`, or
        // right-to-left `vertical-*`).
        let end_is_start_side = if vertical { !wm.is_inline_tb() } else { !wm.is_bidi_ltr() };
        let inline_size = if vertical { padding.height() } else { padding.width() };
        // The arrow's centre, 9.5px in from the inline-end padding edge (in the middle of a
        // narrower box, which clips it).
        let inset = (9.5 * s).min(inline_size / 2.0);
        let center = if vertical {
            Point::new((padding.x0 + padding.x1) / 2.0, if end_is_start_side { padding.y0 + inset } else { padding.y1 - inset })
        } else {
            Point::new(if end_is_start_side { padding.x0 + inset } else { padding.x1 - inset }, (padding.y0 + padding.y1) / 2.0)
        };
        let (half, depth) = (3.5 * s, 2.0 * s);
        let mut path = BezPath::new();
        path.move_to((center.x - half, center.y - depth));
        path.line_to((center.x, center.y + depth));
        path.line_to((center.x + half, center.y - depth));
        let color = self.style.clone_color().as_srgb_color();
        let stroke = Stroke::new(1.5 * s).with_caps(Cap::Round).with_join(Join::Round);
        scene.stroke(&stroke, self.transform, color, None, &path);
    }

    /// pyro: whether the element's `appearance` suppresses native widget painting (`none`, `base`,
    /// or `base-select` on a `<select>`). `appearance: base-select` on non-select elements falls
    /// back to `auto` and must still paint natively.
    pub(super) fn native_appearance_none(&self) -> bool {
        use style::computed_values::appearance::T as Appearance;
        match *self.style.get_box().get_appearance() {
            Appearance::None | Appearance::Base => true,
            Appearance::BaseSelect => self.node.local_name() == "select",
            _ => false,
        }
    }

    /// pyro: draws the color swatch of an `<input type=color>` with `appearance: base`.
    fn draw_color_swatch(&self, scene: &mut impl PaintScene) {
        let raw = self.node.attr(local_name!("value")).unwrap_or("#000000").trim();
        let hex = raw.strip_prefix('#').unwrap_or("");
        let color = if hex.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                Color::from_rgba8(r, g, b, 255)
            } else {
                Color::BLACK
            }
        } else {
            Color::BLACK
        };
        let rect = self.frame.content_box;
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let b = self.style.get_box();
        if matches!(b.overflow_x, style::values::computed::Overflow::Clip)
            && matches!(b.overflow_y, style::values::computed::Overflow::Clip)
        {
            scene.fill(Fill::NonZero, self.transform, color, None, &rect);
            return;
        }
        let radii = self.frame.border_radii;
        let bw = self.frame.border_width;
        let inset = |v: Vec2, dx: f64, dy: f64| ((v.x - dx).max(0.0) + (v.y - dy).max(0.0)) * 0.5;
        let inner_r = kurbo::RoundedRectRadii::new(
            inset(radii.top_left, bw.x0, bw.y0),
            inset(radii.top_right, bw.x1, bw.y0),
            inset(radii.bottom_right, bw.x1, bw.y1),
            inset(radii.bottom_left, bw.x0, bw.y1),
        );
        let swatch = kurbo::RoundedRect::from_rect(rect, inner_r);
        scene.fill(Fill::NonZero, self.transform, color, None, &swatch);
    }

    /// pyro: the used `accent-color` when it is a colour, `None` for `auto`. A (partly)
    /// transparent one is precomposed over the canvas colour of the used colour scheme (CSS UI 4
    /// § 6.1), the `Canvas` system colour (stylo device/servo.rs).
    fn accent_color(&self) -> Option<Color> {
        match &self.style.get_inherited_ui().accent_color {
            style::values::generics::color::GenericColorOrAuto::Color(c) => {
                let [r, g, b, a] = c.resolve_to_absolute(&self.style.clone_color()).as_srgb_color().components;
                let canvas = if self.dark_color_scheme() { 30.0 / 255.0 } else { 1.0 };
                let over = |v: f32| v * a + canvas * (1.0 - a);
                Some(Color::new([over(r), over(g), over(b), 1.0]))
            }
            style::values::generics::color::GenericColorOrAuto::Auto => None,
        }
    }

    fn number_attr(&self, name: blitz_dom::LocalName) -> Option<f64> {
        self.node.attr(name).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite())
    }

    /// pyro: `<input type=range>`, `<progress>` and `<meter>` as Chromium's form controls draw
    /// them (`NativeThemeBase::PaintSliderTrack`/`PaintSliderThumb`/`PaintProgressBar`, measured
    /// on headless Chrome): an 8px pill track across the content box, filled from the start up
    /// to the value with the accent colour (a meter's region colour), a 1px border over it, and
    /// for a range a 16px thumb of the accent colour at the value. Horizontal only.
    fn draw_bar_widget(&self, scene: &mut impl PaintScene) {
        let dark = self.dark_color_scheme();
        let name: &str = self.node.local_name();
        let disabled = name == "input" && self.node.attr(local_name!("disabled")).is_some();
        let default_accent = if dark { Color::from_rgba8(0x99, 0xc8, 0xff, 255) } else { Color::from_rgba8(0, 0x75, 0xff, 255) };
        let (track, border) = match (dark, disabled) {
            (_, true) => (Color::from_rgba8(0xfa, 0xfa, 0xfa, 255), Color::from_rgba8(0x76, 0x76, 0x76, 77)),
            (true, false) => (Color::from_rgba8(0x3b, 0x3b, 0x3b, 255), Color::from_rgba8(0x85, 0x85, 0x85, 255)),
            (false, false) => (Color::from_rgba8(0xef, 0xef, 0xef, 255), Color::from_rgba8(0x76, 0x76, 0x76, 128)),
        };
        let content = self.frame.content_box;
        // An author or user border or background on a meter or progress bar turns its native
        // look off too (CSS UI 4's appearance-disabling properties; WPT css-ui
        // compute-kind-widget-generated).
        let none = self.native_appearance_none()
            || (name != "input"
                && self
                    .style
                    .flags
                    .contains(style::computed_value_flags::ComputedValueFlags::HAS_AUTHOR_OR_USER_SPECIFIED_BORDER_BACKGROUND));
        // The control is drawn in a frame along its main axis (x, `length` long) across its
        // thickness (y), mapped onto the content box: a vertical writing mode turns it, and the
        // value runs from the inline start (right to left in rtl, bottom to top when the inline
        // direction is).
        let wm = self.style.writing_mode;
        let vertical = wm.is_vertical();
        let reversed = if vertical { !wm.is_inline_tb() } else { !wm.is_bidi_ltr() };
        let (length, thickness) = if vertical { (content.height(), content.width()) } else { (content.width(), content.height()) };
        let mut frame = Affine::translate(content.origin().to_vec2());
        if vertical {
            frame *= Affine::new([0.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        }
        if reversed {
            frame *= Affine::new([-1.0, 0.0, 0.0, 1.0, length, 0.0]);
        }
        let transform = self.transform * frame;
        let (x0, x1) = (0.0, length);
        let mid = thickness / 2.0;
        // The fill's share of the track and its colour (`None`: an indeterminate progress bar).
        let (share, fill, border, track_inset) = match name {
            "progress" => {
                let max = self.number_attr(local_name!("max")).filter(|m| *m > 0.0).unwrap_or(1.0);
                let share = self.number_attr(local_name!("value")).map(|v| (v.max(0.0) / max).min(1.0));
                (share, self.accent_color().unwrap_or(default_accent), border, 0.0)
            }
            "meter" => {
                let min = self.number_attr(local_name!("min")).unwrap_or(0.0);
                let max = self.number_attr(local_name!("max")).unwrap_or(1.0).max(min);
                let value = self.number_attr(local_name!("value")).unwrap_or(0.0).clamp(min, max);
                let low = self.number_attr(local_name!("low")).unwrap_or(min).clamp(min, max);
                let high = self.number_attr(local_name!("high")).unwrap_or(max).clamp(low, max);
                let optimum = self.number_attr(local_name!("optimum")).unwrap_or((min + max) / 2.0).clamp(min, max);
                // HTML § 4.10.14: the optimum, suboptimal and even less good regions.
                let region = if optimum < low {
                    if value <= low { 0 } else if value <= high { 1 } else { 2 }
                } else if optimum > high {
                    if value >= high { 0 } else if value >= low { 1 } else { 2 }
                } else if value >= low && value <= high {
                    0
                } else {
                    1
                };
                let fill = match region {
                    0 => Color::from_rgba8(0x10, 0x7c, 0x10, 255),
                    1 => Color::from_rgba8(0xff, 0xb9, 0x00, 255),
                    _ => Color::from_rgba8(0xd8, 0x3b, 0x01, 255),
                };
                let share = if max > min { (value - min) / (max - min) } else { 0.0 };
                (Some(share), fill, Color::from_rgba8(0xcb, 0xcb, 0xcb, 255), 0.0)
            }
            _ => {
                let min = self.number_attr(local_name!("min")).unwrap_or(0.0);
                let max = self.number_attr(local_name!("max")).unwrap_or(100.0).max(min);
                let step = self.number_attr(local_name!("step")).filter(|s| *s > 0.0).unwrap_or(1.0);
                let value = self.number_attr(local_name!("value")).unwrap_or(min + (max - min) / 2.0).clamp(min, max);
                let value = (min + ((value - min) / step).round() * step).clamp(min, max);
                let share = if max > min { (value - min) / (max - min) } else { 0.0 };
                let accent = if disabled {
                    Color::from_rgba8(0xcb, 0xcb, 0xcb, 255)
                } else {
                    self.accent_color().unwrap_or(default_accent)
                };
                (Some(share), accent, border, 1.0)
            }
        };
        if x1 - x0 <= 2.0 * track_inset || thickness <= 0.0 {
            return;
        }
        let pseudo_bg = |pseudo: style::selector_parser::PseudoElement| -> Option<Color> {
            let style = self.context.dom.matched_pseudo_element_style(self.node.id, &pseudo)?;
            let bg = style
                .get_background()
                .background_color
                .resolve_to_absolute(&style.clone_color())
                .as_srgb_color();
            (bg.components[3] > 0.0).then_some(bg)
        };
        let track_override = pseudo_bg(style::selector_parser::PseudoElement::SliderTrack);
        let fill_override = pseudo_bg(style::selector_parser::PseudoElement::SliderFill);
        let thumb_override = (name == "input").then(|| pseudo_bg(style::selector_parser::PseudoElement::SliderThumb)).flatten();

        let thumb_x = |share: Option<f64>| {
            share.map(|share| if name == "input" { x0 + 8.0 + share * (x1 - x0 - 16.0).max(0.0) } else { x0 + share * (x1 - x0) })
        };
        if *self.style.get_box().get_appearance() == style::computed_values::appearance::T::Base {
            match name {
                "progress" => {
                    if let Some(c) = track_override {
                        let bar = kurbo::Rect::new(0.0, 0.0, length, thickness);
                        scene.fill(Fill::NonZero, transform, c, None, &bar);
                    }
                    if let Some(share) = share {
                        let value = kurbo::Rect::new(0.0, 0.0, (length * share).round(), thickness);
                        let color = fill_override.unwrap_or_else(|| self.style.clone_color().as_srgb_color());
                        scene.fill(Fill::NonZero, transform, color, None, &value);
                    }
                    return;
                }
                "meter" => {
                    if let Some(c) = track_override {
                        let bar = kurbo::Rect::new(0.0, 0.0, length, thickness);
                        scene.fill(Fill::NonZero, transform, c, None, &bar);
                    }
                    let color = fill_override.unwrap_or_else(|| {
                        let min = self.number_attr(local_name!("min")).unwrap_or(0.0);
                        let max = self.number_attr(local_name!("max")).unwrap_or(1.0).max(min);
                        let value = self.number_attr(local_name!("value")).unwrap_or(0.0).clamp(min, max);
                        let low = self.number_attr(local_name!("low")).unwrap_or(min).clamp(min, max);
                        let high = self.number_attr(local_name!("high")).unwrap_or(max).clamp(low, max);
                        let optimum = self.number_attr(local_name!("optimum")).unwrap_or((min + max) / 2.0).clamp(min, max);
                        let region = if optimum < low {
                            if value <= low { 0 } else if value <= high { 1 } else { 2 }
                        } else if optimum > high {
                            if value >= high { 0 } else if value >= low { 1 } else { 2 }
                        } else if value >= low && value <= high {
                            0
                        } else {
                            1
                        };
                        match region {
                            0 => Color::from_rgba8(0, 128, 0, 255),
                            1 => Color::from_rgba8(255, 165, 0, 255),
                            _ => Color::from_rgba8(255, 0, 0, 255),
                        }
                    });
                    let value = kurbo::Rect::new(0.0, 0.0, (length * share.unwrap_or(0.0)).round(), thickness);
                    scene.fill(Fill::NonZero, transform, color, None, &value);
                    return;
                }
                _ => {}
            }
        }
        if none {
            // Chromium's non-native controls (html.css): a progress bar is a grey rectangle filled
            // green up to the value, a meter a bar half as thick with Chromium's gradients, and a
            // range only its thumb.
            match name {
                "progress" => {
                    let bar = kurbo::Rect::new(0.0, 0.0, length, thickness);
                    scene.fill(Fill::NonZero, transform, track_override.unwrap_or(Color::from_rgba8(0x80, 0x80, 0x80, 255)), None, &bar);
                    if let Some(share) = share {
                        let value = kurbo::Rect::new(0.0, 0.0, length * share, thickness);
                        scene.fill(Fill::NonZero, transform, fill_override.unwrap_or(Color::from_rgba8(0, 0x80, 0, 255)), None, &value);
                    }
                }
                "meter" => {
                    let rgb = |v: u32| Color::from_rgba8((v >> 16) as u8, (v >> 8) as u8, v as u8, 255);
                    let (y0, y1) = (thickness / 4.0, thickness * 3.0 / 4.0);
                    // Top to bottom: the edge colour, a light band at 20%, a dark band from 45%
                    // to 55%, the edge colour again.
                    let gradient = |[edge, light, dark]: [u32; 3]| {
                        let [a, b, c] = [edge, light, dark].map(rgb);
                        peniko::Gradient::new_linear((0.0, y0), (0.0, y1))
                            .with_stops([(0.0, a), (0.2, b), (0.45, c), (0.55, c), (1.0, a)].as_slice())
                    };
                    let bar = kurbo::Rect::new(0.0, y0, length, y1);
                    if let Some(c) = track_override {
                        scene.fill(Fill::NonZero, transform, c, None, &bar);
                    } else {
                        scene.fill(Fill::NonZero, transform, &gradient([0xdddddd, 0xeeeeee, 0xcccccc]), None, &bar);
                    }
                    let value = kurbo::Rect::new(0.0, y0, length * share.unwrap_or(0.0), y1);
                    if let Some(c) = fill_override {
                        scene.fill(Fill::NonZero, transform, c, None, &value);
                    } else {
                        let stops = if fill == Color::from_rgba8(0x10, 0x7c, 0x10, 255) {
                            [0xaadd77, 0xcceeaa, 0x77aa33]
                        } else if fill == Color::from_rgba8(0xff, 0xb9, 0x00, 255) {
                            [0xffee77, 0xffffcc, 0xddbb33]
                        } else {
                            [0xff7777, 0xffcccc, 0xdd4444]
                        };
                        scene.fill(Fill::NonZero, transform, &gradient(stops), None, &value);
                    }
                }
                _ => {
                    let half = 4.0f64.min(thickness / 2.0);
                    let track_rect = kurbo::Rect::new(x0 + track_inset, mid - half, x1 - track_inset, mid + half);
                    if let Some(c) = track_override {
                        scene.fill(Fill::NonZero, transform, c, None, &track_rect);
                    }
                    if let Some(c) = fill_override
                        && let Some(end) = thumb_x(share)
                    {
                        let end = end.clamp(track_rect.x0, track_rect.x1);
                        if end > track_rect.x0 {
                            let value = kurbo::Rect::new(track_rect.x0, track_rect.y0, end, track_rect.y1);
                            scene.fill(Fill::NonZero, transform, c, None, &value);
                        }
                    }
                    if let Some(x) = thumb_x(share) {
                        let radius = 8.0f64.min(thickness / 2.0);
                        scene.fill(Fill::NonZero, transform, thumb_override.unwrap_or(fill), None, &Circle::new(Point::new(x, mid), radius));
                    }
                }
            }
            return;
        }
        let track = track_override.unwrap_or(track);
        let fill = fill_override.unwrap_or(fill);
        let half = 4.0f64.min(thickness / 2.0);
        let track_rect = kurbo::Rect::new(x0 + track_inset, mid - half, x1 - track_inset, mid + half);
        let pill = track_rect.to_rounded_rect(half);
        scene.fill(Fill::NonZero, transform, track, None, &pill);
        let thumb_x = thumb_x(share);
        if let Some(fill_end) = thumb_x {
            // The value bar within the pill: round at the start, and at the end where it reaches
            // into the end cap.
            let end = fill_end.clamp(track_rect.x0, track_rect.x1);
            if end > track_rect.x0 {
                let start_radius = half.min(end - track_rect.x0);
                let end_radius = (half - (track_rect.x1 - end)).max(0.0);
                let radii = kurbo::RoundedRectRadii::new(start_radius, end_radius, end_radius, start_radius);
                let value = kurbo::Rect::new(track_rect.x0, track_rect.y0, end, track_rect.y1).to_rounded_rect(radii);
                scene.fill(Fill::NonZero, transform, fill, None, &value);
            }
        }
        let ring = track_rect.inset(-0.5).to_rounded_rect(half - 0.5);
        scene.stroke(&Stroke::new(1.0), transform, border, None, &ring);
        if name == "input" {
            // HTML § 4.10.5.1.13: range inputs with a `list` attribute referencing a `<datalist>`
            // render tick marks along the slider track for each valid `<option>` value in [min, max].
            if let Some(list_id) = self.node.attr(local_name!("list")).filter(|s| !s.is_empty())
                && let Some(datalist_id) = self.context.dom.get_element_by_id(list_id)
                && let Some(datalist) = self.context.dom.get_node(datalist_id)
                && datalist.local_name() == "datalist"
            {
                let min = self.number_attr(local_name!("min")).unwrap_or(0.0);
                let max = self.number_attr(local_name!("max")).unwrap_or(100.0).max(min);
                let step = match self.node.attr(local_name!("step")) {
                    Some(s) if s.eq_ignore_ascii_case("any") => None,
                    Some(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0).or(Some(1.0)),
                    None => Some(1.0),
                };
                if max > min {
                    let tick_color = if dark {
                        Color::from_rgba8(0xb0, 0xb0, 0xb0, 255)
                    } else {
                        Color::from_rgba8(0x55, 0x55, 0x55, 255)
                    };
                    let mut stack: Vec<blitz_dom::NodeId> = datalist.children.iter().rev().copied().collect();
                    let tick_y0 = (mid + half + 1.0).min(thickness - 3.0).max(0.0);
                    let tick_y1 = (tick_y0 + 3.0).min(thickness);
                    while let Some(cid) = stack.pop() {
                        let Some(child) = self.context.dom.get_node(cid) else { continue };
                        let Some(child_el) = child.element_data() else { continue };
                        if child_el.name.local == local_name!("option") && child_el.attr(local_name!("disabled")).is_none() {
                            if let Some(v) = child_el
                                .attr(local_name!("value"))
                                .and_then(|s| s.trim().parse::<f64>().ok())
                                .filter(|v| v.is_finite() && *v >= min && *v <= max)
                                .filter(|&v| {
                                    let Some(step) = step else { return true };
                                    let d = v - min;
                                    let q = d / step;
                                    !q.is_finite()
                                        || !(step * q.round()).is_finite()
                                        || (d - step * q.round()).abs() <= step / 2f64.powi(46)
                                })
                            {
                                let t_share = (v - min) / (max - min);
                                let tx = x0 + 8.0 + t_share * (x1 - x0 - 16.0).max(0.0);
                                let tick = kurbo::Rect::new(tx - 0.5, tick_y0, tx + 0.5, tick_y1);
                                scene.fill(Fill::NonZero, transform, tick_color, None, &tick);
                            }
                        } else {
                            stack.extend(child.children.iter().rev().copied());
                        }
                    }
                }
            }
            if let Some(x) = thumb_x {
                let radius = 8.0f64.min(thickness / 2.0);
                scene.fill(Fill::NonZero, transform, thumb_override.unwrap_or(fill), None, &Circle::new(Point::new(x, mid), radius));
            }
        }
    }

    /// pyro: native `<audio controls>` bar (HTML § 15.4.3): a pill-shaped media bar with a play
    /// button and progress track inside the content box.
    fn draw_audio_controls(&self, scene: &mut impl PaintScene) {
        let content = self.frame.content_box;
        if content.width() <= 0.0 || content.height() <= 0.0 {
            return;
        }
        let dark = self.dark_color_scheme();
        let bg = if dark { Color::from_rgba8(0x3b, 0x3b, 0x3b, 255) } else { Color::from_rgba8(0xf1, 0xf3, 0xf4, 255) };
        let fg = if dark { Color::from_rgba8(0xe8, 0xea, 0xed, 255) } else { Color::from_rgba8(0x20, 0x21, 0x24, 255) };
        let track_bg = if dark { Color::from_rgba8(0x5f, 0x63, 0x68, 255) } else { Color::from_rgba8(0xbd, 0xc1, 0xc6, 255) };
        let radius = (content.height() / 2.0).min(27.0);
        let pill = content.to_rounded_rect(radius);
        scene.fill(Fill::NonZero, self.transform, bg, None, &pill);
        let cy = content.y0 + content.height() / 2.0;
        let play_x = content.x0 + 18.0;
        if play_x + 12.0 < content.x1 {
            let mut tri = BezPath::new();
            tri.move_to((play_x, cy - 6.0));
            tri.line_to((play_x + 10.0, cy));
            tri.line_to((play_x, cy + 6.0));
            tri.close_path();
            scene.fill(Fill::NonZero, self.transform, fg, None, &tri);
        }
        let track_x0 = content.x0 + 44.0;
        let track_x1 = content.x1 - 18.0;
        if track_x1 > track_x0 + 8.0 {
            let track = kurbo::Rect::new(track_x0, cy - 2.0, track_x1, cy + 2.0).to_rounded_rect(2.0);
            scene.fill(Fill::NonZero, self.transform, track_bg, None, &track);
        }
    }
}
