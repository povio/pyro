use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use stylo_taffy::CopyStyleGetters;
use std::ops::Deref;
use std::{cell::UnsafeCell, ops::DerefMut};
use style::data::{ElementDataMut, ElementDataRef, ElementDataWrapper};
use style::servo_arc::Arc;

/// pyro: count of live `UnvisitedPaint` guards across all threads. When zero
/// (all normal layout/style passes), `primary_styles()` skips the TLS read.
static UNVISITED_PAINT_ACTIVE: AtomicUsize = AtomicUsize::new(0);

use crate::layout::damage::ALL_DAMAGE;

/// Interior-mutable wrapper around `Option<ElementDataWrapper>`.
///
/// Encapsulates the `UnsafeCell` so that access sites don't need raw `unsafe` blocks.
///
/// Safety relies on:
///   - Regular static-borrow checking for regular access, and on:
///   - Stylo having exclusive access to nodes during style traversals
///   - Stylo's thread-safe traversal model: `init`/`clear` only happen during exclusive-access phases
pub struct StyloData {
    inner: UnsafeCell<Option<ElementDataWrapper>>,
    /// pyro: the primary style in the forms layout reads it in, rewritten whenever the
    /// primary style is replaced (see [`LayoutStyles`]).
    layout: UnsafeCell<LayoutStyles>,
}

impl Default for StyloData {
    fn default() -> Self {
        Self {
            inner: UnsafeCell::new(None),
            layout: UnsafeCell::new(LayoutStyles::default()),
        }
    }
}

/// pyro: what layout reads of a node's primary style, derived from it when it is
/// written instead of on every layout pass. The style traversal (`RecalcStyle::process_preorder`,
/// `sync_pseudo_element_styles`) rewrites it when a primary style is replaced with restyle damage
/// that reaches layout ([`LayoutStyles::affected_by`]); `Node::update_layout_styles` wherever a
/// primary style is set outside the traversal; and `Node::set_collapsed_border` a cell's
/// [`LayoutStyles::cell`] when table construction changes its collapsed borders.
#[derive(Clone, Default)]
pub(crate) struct LayoutStyles {
    /// The physical Taffy style of a table, table row, column or cell
    /// ([`stylo_taffy::to_taffy_style`]), which table construction places cells and sizes tracks
    /// from. Stored in an `Arc` so elements sharing a `ComputedValues` during style traversal
    /// reuse one converted `taffy::Style`.
    pub(crate) table_part: Option<std::sync::Arc<taffy::Style<style::Atom>>>,
    /// A table cell's style as its own layout reads it, where that differs from the primary
    /// style (see [`cell_layout_style`]). Stored in an `Arc` so table cells with identical
    /// primary styles and collapsed borders can share one derived `ComputedValues`.
    pub(crate) cell: Option<Arc<style::properties::ComputedValues>>,
}

// SAFETY: `table_part` holds a `taffy::Style<Atom>` whose only non-Send/Sync field is
// `CompactLength`'s opaque calc pointer into the immutable `ComputedValues` (which is
// itself `Send + Sync`), identical to `Node`'s `Send + Sync` impl.
unsafe impl Send for LayoutStyles {}
unsafe impl Sync for LayoutStyles {}

impl LayoutStyles {
    /// The layout styles of a node whose primary style is `style` and whose half collapsed
    /// borders (a cell of a table without uniform ones) are `collapsed_border`. pyro: a
    /// `<fieldset>` (`fieldset`) is no table part whatever its `display` (it lays out as a block:
    /// `stylo_taffy::convert::fieldset_display`).
    pub(crate) fn derive(
        style: &style::properties::ComputedValues,
        collapsed_border: Option<[f32; 4]>,
        fieldset: bool,
    ) -> Self {
        if fieldset {
            return Self::default();
        }
        Self {
            table_part: table_part_style(style),
            cell: cell_layout_style(style, collapsed_border),
        }
    }

    /// Whether a restyle with `damage` can change the layout styles derived from the primary
    /// style. Every property they read (the ones `stylo_taffy` converts, `border-collapse`,
    /// `height`, the border widths and styles) gives Stylo's `RELAYOUT` damage when it changes;
    /// paint-only changes (colour, background, outline, opacity, transforms) do not, and leave
    /// the stored layout styles equal to what the new style gives.
    #[inline]
    pub(crate) fn affected_by(damage: style::selector_parser::RestyleDamage) -> bool {
        damage.intersects(crate::layout::damage::ONLY_RELAYOUT)
    }

    /// Debug builds: these are the layout styles `style` and `collapsed_border` give.
    #[cfg(debug_assertions)]
    pub(crate) fn assert_current(
        &self,
        style: &style::properties::ComputedValues,
        collapsed_border: Option<[f32; 4]>,
        fieldset: bool,
        node_id: blitz_traits::node_id::NodeId,
    ) {
        let fresh = Self::derive(style, collapsed_border, fieldset);
        assert_eq!(
            self.table_part, fresh.table_part,
            "stale table-part Taffy style on node {node_id:?}"
        );
        let as_taffy = |cell: &Option<Arc<style::properties::ComputedValues>>| {
            cell.as_deref().map(stylo_taffy::to_taffy_style)
        };
        assert_eq!(
            as_taffy(&self.cell),
            as_taffy(&fresh.cell),
            "stale table-cell layout style on node {node_id:?}"
        );
    }
}

/// The physical Taffy style of a table part (table, row, column or cell) whose primary style is
/// `style`, or `None` for any other box. Stored as [`LayoutStyles::table_part`].
fn table_part_style(style: &style::properties::ComputedValues) -> Option<std::sync::Arc<taffy::Style<style::Atom>>> {
    use style::values::specified::box_::DisplayInside;
    matches!(
        style.clone_display().inside(),
        DisplayInside::Table
            | DisplayInside::TableRow
            | DisplayInside::TableColumn
            | DisplayInside::TableCell
    )
    .then(|| std::sync::Arc::new(stylo_taffy::to_taffy_style(style)))
}

impl fmt::Debug for StyloData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StyloData").finish_non_exhaustive()
    }
}

impl Deref for StyloData {
    type Target = Option<ElementDataWrapper>;
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.inner.get() }
    }
}

impl DerefMut for StyloData {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.get_mut()
    }
}

impl StyloData {
    /// Whether element data has been initialized.
    pub fn has_data(&self) -> bool {
        unsafe { &*self.inner.get() }.is_some()
    }

    /// Borrow the element data immutably, if present.
    pub fn get(&self) -> Option<ElementDataRef<'_>> {
        self.as_ref().map(|w| w.borrow())
    }

    /// Borrow the element data mutably, if present.
    pub fn get_mut(&mut self) -> Option<ElementDataMut<'_>> {
        self.as_mut().map(|w| w.borrow_mut())
    }

    /// Initialize the element data ready for use (if it is not already initialized)
    pub fn ensure_init_mut(&mut self) -> ElementDataMut<'_> {
        // SAFETY:
        // If we have exclusive access to self (implied by &mut self) then it safe to mutate self.
        unsafe { self.ensure_init() }
    }

    #[inline]
    pub fn primary_styles(&self) -> Option<StyleDataRef<'_>> {
        let data = self.get()?;
        let unvisited = {
            let primary = data.styles.get_primary()?;
            if UNVISITED_PAINT_ACTIVE.load(Ordering::Relaxed) != 0 && UNVISITED_PAINT.get() {
                primary.pyro_unvisited_view().map(Arc::new)
            } else {
                None
            }
        };
        Some(StyleDataRef(data, unvisited))
    }

    /// Borrow the primary computed style directly (rather than the `Arc` containing it).
    pub fn computed_styles(&self) -> Option<ComputedStyleRef<'_>> {
        self.primary_styles().map(|primary| ComputedStyleRef { primary, layout: None })
    }

    /// The primary computed style as the node's own layout reads it: a table cell's
    /// [`LayoutStyles::cell`] when it has one.
    pub(crate) fn layout_computed_styles(&self) -> Option<ComputedStyleRef<'_>> {
        let layout = self.layout_styles().cell.as_deref();
        self.primary_styles().map(|primary| ComputedStyleRef { primary, layout })
    }

    /// The layout styles derived from the primary style.
    #[inline]
    pub(crate) fn layout_styles(&self) -> &LayoutStyles {
        // SAFETY: written only through `&mut self`, or by the style traversal while it has
        // exclusive access to the node (see `set_layout_styles`).
        unsafe { &*self.layout.get() }
    }

    /// Mutable access to the layout styles derived from the primary style.
    pub(crate) fn layout_styles_mut(&mut self) -> &mut LayoutStyles {
        self.layout.get_mut()
    }

    /// Replace the layout styles derived from the primary style, from the style traversal.
    ///
    /// SAFETY:
    /// There must be no outstanding borrows of the layout styles. The style traversal, which has
    /// exclusive access to the node it restyles and never reads them, upholds this.
    pub(crate) unsafe fn set_layout_styles(&self, styles: LayoutStyles) {
        unsafe { *self.layout.get() = styles };
    }

    /// Get a mutable reference to the data
    pub unsafe fn unsafe_stylo_only_mut(&self) -> Option<ElementDataMut<'_>> {
        let opt = unsafe { &mut *self.inner.get() };
        opt.as_mut().map(|w| w.borrow_mut())
    }

    /// Initialize the element data ready for use (if it is not already initialized)
    ///
    /// SAFETY:
    /// There must be no outstanding borrows to this container or anything contained within it
    /// when this method is called
    pub unsafe fn ensure_init(&self) -> ElementDataMut<'_> {
        if !self.has_data() {
            unsafe { *self.inner.get() = Some(ElementDataWrapper::default()) };
            let mut data_mut = unsafe { self.unsafe_stylo_only_mut() }.unwrap();
            data_mut.damage = ALL_DAMAGE;
            data_mut
        } else {
            unsafe { self.unsafe_stylo_only_mut() }.unwrap()
        }
    }

    /// Clear the element data, returning to the uninitialized state.
    ///
    /// SAFETY:
    /// There must be no outstanding borrows to this container or anything contained within it
    /// when this method is called
    pub unsafe fn clear(&self) {
        unsafe { *self.inner.get() = None };
        unsafe { *self.layout.get() = LayoutStyles::default() };
    }
}

pub struct StyleDataRef<'a>(ElementDataRef<'a>, Option<Arc<style::properties::ComputedValues>>);

impl Deref for StyleDataRef<'_> {
    type Target = Arc<style::properties::ComputedValues>;

    fn deref(&self) -> &Self::Target {
        match &self.1 {
            Some(unvisited) => unvisited,
            None => self.0.styles.get_primary().unwrap(),
        }
    }
}

std::thread_local! {
    static UNVISITED_PAINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// pyro: HTML-in-Canvas privacy: while this guard lives, `Node::primary_styles` gives a visited
/// link and its contents their visited-dependent properties (colours) as unvisited, so that what
/// is painted for a canvas a page can read back does not show whether a link was visited. Layout
/// reads styles another way (`ComputedStyleRef`) and is not affected.
pub struct UnvisitedPaint(bool);

impl UnvisitedPaint {
    pub fn enter() -> Self {
        UNVISITED_PAINT_ACTIVE.fetch_add(1, Ordering::Relaxed);
        Self(UNVISITED_PAINT.replace(true))
    }

    /// Whether a guard lives on this thread: what is being painted is for a canvas a page can read
    /// back (HTML-in-Canvas privacy), so it must leave out what shows another origin's content
    /// or whether a link was visited.
    #[inline]
    pub fn active() -> bool {
        UNVISITED_PAINT_ACTIVE.load(Ordering::Relaxed) != 0 && UNVISITED_PAINT.get()
    }

    /// `style` as the privacy paint reads it: while a guard lives, a style that took visited
    /// values (a visited link's, its contents', and the eager pseudo-element styles of either:
    /// `::first-line`, `::selection`, highlights) with its visited-dependent properties unvisited,
    /// as `primary_styles` gives them; any other style, and every style when no guard lives,
    /// unchanged. Styles cascaded again at paint (`first_line_style`, the highlight and selection
    /// probes) go through it, as they take the visited rules of their parent's style again.
    pub fn view(style: Arc<style::properties::ComputedValues>) -> Arc<style::properties::ComputedValues> {
        if !UNVISITED_PAINT.get() {
            return style;
        }
        match style.pyro_unvisited_view() {
            Some(view) => Arc::new(view),
            None => style,
        }
    }

    /// [`Self::view`] of the style a probe (`lazily_compute_pseudo_element_style` with
    /// `is_probe`) gave: the probe also gives one when only `:visited` rules matched the pseudo
    /// (`a:visited::selection`); a paint that takes every link as unvisited has none then, as it
    /// has for a page whose link was not visited.
    pub fn probe(style: Option<Arc<style::properties::ComputedValues>>) -> Option<Arc<style::properties::ComputedValues>> {
        let style = style?;
        if UNVISITED_PAINT.get() && style.rules().parent().is_none() {
            return None;
        }
        Some(Self::view(style))
    }
}

impl Drop for UnvisitedPaint {
    fn drop(&mut self) {
        UNVISITED_PAINT.set(self.0);
        UNVISITED_PAINT_ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Borrow of a node's stylo element data that `Deref`s directly to the primary
/// [`ComputedValues`](style::properties::ComputedValues), suitable for wrapping
/// in [`stylo_taffy::TaffyStyloStyle`].
pub struct ComputedStyleRef<'a> {
    primary: StyleDataRef<'a>,
    // Layout-derived table internals never replace the authored primary style.
    layout: Option<&'a style::properties::ComputedValues>,
}

impl<'a> ComputedStyleRef<'a> {
    pub(crate) fn use_fallback(&mut self, style: &'a style::properties::ComputedValues) {
        self.layout = Some(style);
    }
}

/// A table cell's style as its own layout reads it, when that differs from its primary style
/// `style`. `collapsed_border` is the cell's half of the collapsed borders around it in a table
/// without uniform ones. Stored as [`LayoutStyles::cell`].
pub(crate) fn cell_layout_style(
    style: &style::properties::ComputedValues,
    collapsed_border: Option<[f32; 4]>,
) -> Option<Arc<style::properties::ComputedValues>> {
    use style::computed_values::border_collapse::T as BorderCollapse;
    use style::values::specified::box_::DisplayInside;
    let inside = style.clone_display().inside();
    // pyro: a table in the collapsing border model has no padding (CSS 2.1 §17.6.2): its box is
    // sized and its background positioned without it, by its container too.
    if inside == DisplayInside::Table {
        let padding = style.get_padding();
        let zero = |p: &style::values::computed::NonNegativeLengthPercentage| {
            p.0.to_length().is_some_and(|length| length.px() == 0.0)
        };
        if style.clone_border_collapse() != BorderCollapse::Collapse
            || [&padding.padding_top, &padding.padding_right, &padding.padding_bottom, &padding.padding_left]
                .into_iter()
                .all(zero)
        {
            return None;
        }
        let mut derived = style.clone();
        let padding = derived.mutate_padding();
        let none: style::values::computed::NonNegativeLengthPercentage = style::values::generics::NonNegative(
            style::values::computed::LengthPercentage::new_length(style::values::computed::Length::new(0.0)),
        );
        padding.padding_top = none.clone();
        padding.padding_right = none.clone();
        padding.padding_bottom = none.clone();
        padding.padding_left = none;
        return Some(Arc::new(derived));
    }
    if inside != DisplayInside::TableCell {
        return None;
    }
    // pyro: its block size, which is its `width` in a vertical writing mode (WPT css-sizing
    // `block-size-with-min-or-max-content-table-1a/1b`, whose references size vertical cells so).
    let vertical = style.writing_mode.is_vertical();
    let position = style.get_position();
    let (block_size, max_block_size) =
        if vertical { (&position.width, &position.max_width) } else { (&position.height, &position.max_height) };
    let numeric_height = stylo_taffy::convert::dimension(block_size).into_option().is_some();
    let collapsed = style.clone_border_collapse() == BorderCollapse::Collapse;
    // pyro: `max-height` does not apply to a table cell (Chromium ignores it).
    let max_height = !matches!(max_block_size, style::values::computed::MaxSize::None);
    if !numeric_height && !collapsed && !max_height {
        return None;
    }
    {
        let mut derived = style.clone();
        // TableCell retains this length as an intrinsic border-box minimum.
        // A definite height here would prevent the cell from growing to fit.
        if numeric_height {
            let position = derived.mutate_position();
            *(if vertical { &mut position.width } else { &mut position.height }) = style::values::computed::Size::auto();
        }
        if max_height {
            let position = derived.mutate_position();
            *(if vertical { &mut position.max_width } else { &mut position.max_height }) =
                style::values::computed::MaxSize::None;
        }
        // Collapsed borders live in the table's grid gutters. They must not
        // also consume space inside the cell's own formatting context.
        if collapsed {
            let border = derived.mutate_border();
            // In a table without uniform borders a cell keeps half of the ones around it.
            let [top, right, bottom, left] = collapsed_border.unwrap_or_default();
            let au = app_units::Au::from_f32_px;
            border.border_top_width.0 = au(top);
            border.border_right_width.0 = au(right);
            border.border_bottom_width.0 = au(bottom);
            border.border_left_width.0 = au(left);
            // Stylo's widths mean nothing without a style.
            if collapsed_border.is_some() {
                use style::values::computed::BorderStyle;
                border.border_top_style = BorderStyle::Solid;
                border.border_right_style = BorderStyle::Solid;
                border.border_bottom_style = BorderStyle::Solid;
                border.border_left_style = BorderStyle::Solid;
            }
        }
        Some(Arc::new(derived))
    }
}

impl Deref for ComputedStyleRef<'_> {
    type Target = style::properties::ComputedValues;

    fn deref(&self) -> &Self::Target {
        self.layout.unwrap_or_else(|| self.primary.0.styles.get_primary().unwrap())
    }
}
