use crate::{BaseDocument, ElementData, NodeData, NodeId};
use markup5ever::{QualName, local_name, ns};
use style::context::CascadeInputs;
use style::properties::{ComputedValues, PropertyDeclarationBlock};
use style::rule_tree::{CascadeLevel, CascadeOrigin};
use style::selector_parser::PseudoElement;
use style::servo_arc::Arc;
use style::shared_lock::{Locked, StylesheetGuards};
use style::stylesheets::layer_rule::LayerOrder;

pub struct Participant {
    pub name: String,
    pub target: Option<NodeId>,
    /// pyro: whether this participant represents `target`'s `::backdrop` pseudo-element.
    pub target_is_backdrop: bool,
    pub old: Option<Geometry>,
    pub new: Option<Geometry>,
    /// pyro: CSS View Transitions 2 nested group parent name (`view-transition-group`).
    pub containing_group: Option<String>,
    /// pyro: border declarations copied onto `::view-transition-group-children(...)` when this
    /// participant has nested child groups, and `[border_left, border_top]` in CSS px.
    pub children_border: String,
    pub old_children_border: String,
    pub children_border_insets: [f64; 2],
}

#[derive(Default)]
pub struct PaintState {
    pub roots: style::FxHashMap<NodeId, NodeId>,
    pub suppressed: style::FxHashSet<NodeId>,
    pub suppressed_backdrops: style::FxHashSet<NodeId>,
    pub images: style::FxHashMap<NodeId, Raster>,
}

pub struct Raster {
    pub pixels: std::sync::Arc<Vec<u8>>,
    pub size: (f64, f64),
    pub ink: [f64; 4],
    /// pyro: actual pixel dimensions `(width, height)` of `pixels`, which may be scaled up
    /// for transformed participants so scaled-up snapshots stay crisp.
    pub raster_size: (u32, u32),
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub size: (f64, f64),
    pub transform: [f64; 6],
    pub transform_3d: Option<[f64; 16]>,
}

impl Geometry {
    fn to_3d(self) -> euclid::default::Transform3D<f64> {
        if let Some(m) = self.transform_3d {
            euclid::default::Transform3D::from_array(m)
        } else {
            let [a, b, c, d, e, f] = self.transform;
            euclid::default::Transform3D::new(a, b, 0.0, 0.0, c, d, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, e, f, 0.0, 1.0)
        }
    }

    fn declarations(self, scale: f64) -> String {
        if let Some(m) = self.transform_3d {
            let w = self.size.0 / scale;
            let h = self.size.1 / scale;
            let (cx, cy) = (w * 0.5, h * 0.5);
            let m_dev = euclid::default::Transform3D::from_array(m);
            let m_css = euclid::default::Transform3D::scale(scale, scale, scale)
                .then(&m_dev)
                .then(&euclid::default::Transform3D::scale(1.0 / scale, 1.0 / scale, 1.0 / scale));
            let decl = euclid::default::Transform3D::translation(cx, cy, 0.0)
                .then(&m_css)
                .then(&euclid::default::Transform3D::translation(-cx, -cy, 0.0));
            let a = decl.to_array();
            if a.iter().all(|v| v.is_finite()) {
                return format!(
                    "width:{w}px;height:{h}px;transform:matrix3d({},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{});",
                    a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7],
                    a[8], a[9], a[10], a[11], a[12], a[13], a[14], a[15]
                );
            }
        }
        let [a, b, c, d, x, y] = self.transform;
        format!(
            "width:{}px;height:{}px;transform:matrix({a},{b},{c},{d},{},{});",
            self.size.0 / scale,
            self.size.1 / scale,
            (x + ((a-1.)*self.size.0 + c*self.size.1)*0.5) / scale,
            (y + (b*self.size.0 + (d-1.)*self.size.1)*0.5) / scale
        )
    }
}

struct BoxNode {
    samples: Vec<(usize,f64)>,
    scripted: String,
    public_pseudo: String,
    id: NodeId,
    pseudo: PseudoElement,
    declarations: Option<Arc<Locked<PropertyDeclarationBlock>>>,
    /// Whether it is its parent pseudo-element's only child (what `:only-child` matches).
    only_child: bool,
    /// pyro: index into `activate_transition_paint`'s `images` vector (for `Old`/`New` boxes),
    /// decoupling raster matching from topological descriptor ordering for nested groups.
    image_slot: Option<usize>,
    /// pyro: live DOM node represented by this pseudo-element, if any.
    target: Option<NodeId>,
}

fn relative_geometry(
    participants: &[Participant],
    child: Geometry,
    parent_idx: Option<usize>,
    use_old: bool,
    scale: f64,
) -> Geometry {
    let Some(p) = parent_idx else { return child };
    let p_part = &participants[p];
    let p_geom = if use_old { p_part.old.or(p_part.new) } else { p_part.new.or(p_part.old) };
    let Some(p_geom) = p_geom else { return child };
    let insets = p_part.children_border_insets;
    if child.transform_3d.is_some() || p_geom.transform_3d.is_some() {
        if let Some(p_inv) = p_geom.to_3d().inverse() {
            let inset = euclid::default::Transform3D::translation(-insets[0] * scale, -insets[1] * scale, 0.0);
            let local = child.to_3d().then(&p_inv).then(&inset);
            let arr = local.to_array();
            if arr.iter().all(|v| v.is_finite()) {
                return Geometry { size: child.size, transform: child.transform, transform_3d: Some(arr) };
            }
        }
    }
    let p_aff = kurbo::Affine::new(p_geom.transform);
    let c_aff = kurbo::Affine::new(child.transform);
    let inset = kurbo::Affine::translate((-insets[0] * scale, -insets[1] * scale));
    let local = inset * p_aff.inverse() * c_aff;
    Geometry {
        size: child.size,
        transform: if local.is_finite() { local.as_coeffs() } else { child.transform },
        transform_3d: None,
    }
}

pub(crate) struct Tree {
    nodes: Vec<BoxNode>,
    live_participants: Vec<NodeId>,
    live_backdrops: Vec<NodeId>,
    group_frames: style::FxHashMap<NodeId, (style::Atom, String)>,
    ua_only: bool,
}

impl BaseDocument {
    /// pyro: resolves the CSS px rectangle `(x, y, width, height)` of a top-layer element's
    /// `::backdrop` pseudo-element against the viewport (CSS Position 4 § 3.2).
    pub fn backdrop_css_rect(&self, id: NodeId) -> Option<(f64, f64, f64, f64)> {
        let style = self.backdrop_style(id)?;
        if style.get_box().display.is_none() {
            return None;
        }
        let pos = style.get_position();
        let vp = self.viewport();
        let scale = vp.scale_f64();
        let vp_w = vp.window_size.0 as f64 / scale;
        let vp_h = vp.window_size.1 as f64 / scale;
        let resolve_inset = |inset: &style::values::computed::Inset, basis: f64| -> Option<f64> {
            match inset {
                style::values::generics::position::Inset::LengthPercentage(lp) => {
                    Some(lp.resolve(style::values::computed::CSSPixelLength::new(basis as f32)).px() as f64)
                }
                _ => None,
            }
        };
        let resolve_size = |size: &style::values::computed::Size, basis: f64| -> Option<f64> {
            match size {
                style::values::generics::length::GenericSize::LengthPercentage(lp) => {
                    Some(lp.0.resolve(style::values::computed::CSSPixelLength::new(basis as f32)).px() as f64)
                }
                _ => None,
            }
        };
        let resolve_axis = |start: Option<f64>, end: Option<f64>, size: Option<f64>, vp: f64| -> (f64, f64) {
            match size {
                Some(s) => {
                    let origin = if let Some(l) = start { l } else if let Some(r) = end { vp - r - s } else { 0.0 };
                    (origin, s.max(0.0))
                }
                None => {
                    let l = start.unwrap_or(0.0);
                    let r = end.unwrap_or(0.0);
                    (l, (vp - l - r).max(0.0))
                }
            }
        };
        let (x, w) = resolve_axis(
            resolve_inset(&pos.left, vp_w),
            resolve_inset(&pos.right, vp_w),
            resolve_size(&pos.width, vp_w),
            vp_w,
        );
        let (y, h) = resolve_axis(
            resolve_inset(&pos.top, vp_h),
            resolve_inset(&pos.bottom, vp_h),
            resolve_size(&pos.height, vp_h),
            vp_h,
        );
        Some((x, y, w, h))
    }
    /// pyro: the document's resolved `@view-transition` rule as `(navigation is auto, types)`
    /// (css-view-transitions-2 "resolve the view transition rule": the last effective rule, after
    /// layers and media; the rule's own descriptors only, so its types do not cascade from an
    /// earlier rule).
    pub fn view_transition_rule(&self) -> Option<(bool, Vec<String>)> {
        let rule = self.stylist.last_view_transition_rule()?;
        let auto = rule.descriptors.navigation == Some(style::stylesheets::NavigationType::Auto);
        let types = rule.descriptors.types.iter().flat_map(|types| types.iter()).map(|ident| ident.0.to_string()).collect();
        Some((auto, types))
    }

    /// pyro: whether element `id` can take layout containment (css-contain-2 § 3.2), as the scope
    /// of an element-scoped view transition must (css-view-transitions-2; else its transition is
    /// skipped with an InvalidStateError, as in Chrome): it has a box (not `display: none` or
    /// `contents`) that is no non-atomic inline box and no internal table box but a cell.
    pub fn layout_containment_eligible(&self, id: NodeId) -> bool {
        use style::values::specified::box_::{DisplayInside, DisplayOutside};
        let Some(node) = self.get_node(id) else { return false };
        let Some(styles) = node.primary_styles() else { return false };
        let display = stylo_taffy::CopyStyleGetters::clone_display(&**styles);
        if display.is_none() || display.is_contents() {
            return false;
        }
        match display.outside() {
            DisplayOutside::Inline => {
                display.inside() != DisplayInside::Flow
                    || node.data.downcast_element().is_some_and(|el| {
                        crate::layout::replaced::is_replaced(el) || crate::layout::replaced::is_inline_box(el)
                    })
            }
            DisplayOutside::InternalTable => display.inside() == DisplayInside::TableCell,
            DisplayOutside::None => false,
            _ => true,
        }
    }

    pub fn activate_transition_paint(&mut self, origin: NodeId, mut images: Vec<Option<Raster>>) -> bool {
        use PseudoElement::*;
        let Some(tree) = self.transition_trees.as_ref().and_then(|trees| trees.get(&origin)) else { return false };
        let mut bindings = Vec::new();
        for item in &tree.nodes {
            if !matches!(item.pseudo, ViewTransitionOld(_) | ViewTransitionNew(_)) { continue; }
            let Some(slot) = item.image_slot else { return false; };
            let Some(slot_opt) = images.get_mut(slot) else { return false; };
            if let Some(image) = slot_opt.take() { bindings.push((item.id, image)); }
            else if matches!(item.pseudo, ViewTransitionNew(_)) {
                let mut ancestor = Some(item.id);
                let mut visible = true;
                while let Some(id) = ancestor.filter(|id| *id != origin) {
                    let node = &self.nodes[id];
                    if node.taffy_display() == taffy::Display::None { visible = false; break; }
                    ancestor = node.parent;
                }
                if visible { return false; }
            }
        }
        let root = tree.nodes[0].id;
        let paint = self.transition_paint.get_or_insert_with(Default::default);
        paint.suppressed.extend(tree.live_participants.iter().copied());
        paint.suppressed_backdrops.extend(tree.live_backdrops.iter().copied());
        paint.roots.insert(origin, root);
        paint.images.extend(bindings);
        self.resolve_transition_transforms(root);
        self.build_transition_paint_tree(root);
        true
    }

    /// pyro: returns all view-transition pseudo-element nodes whose participant or ancestor
    /// holds a node for which `is_unreadable` is true (so SVG `url()` filters do not apply to
    /// transition pseudo-elements painting cross-origin frames).
    pub fn unreadable_transition_nodes(&self, is_unreadable: impl Fn(NodeId) -> bool) -> Vec<NodeId> {
        let Some(trees) = self.transition_trees.as_ref() else { return Vec::new() };
        let mut marked = Vec::new();
        for (origin, tree) in trees.iter() {
            for item in &tree.nodes {
                if item.target.is_some_and(&is_unreadable) {
                    let mut cur = Some(item.id);
                    while let Some(id) = cur.filter(|id| *id != *origin) {
                        marked.push(id);
                        cur = self.nodes.get(id).and_then(|n| n.parent);
                    }
                }
            }
        }
        marked
    }

    /// pyro: CSS View Transitions 2: installs an internal frozen scope snapshot for rendering
    /// pause during an element-scoped transition's update callback (before `new` is captured).
    pub fn install_paused_transition_scope(
        &mut self,
        origin: NodeId,
        size: (f64, f64),
        transform: [f64; 6],
        raster: Raster,
    ) -> bool {
        use PseudoElement::*;
        if self.transition_trees.as_ref().is_some_and(|trees| trees.len() >= 16 || trees.contains_key(&origin)) {
            return false;
        }
        let Some(origin_style) = self.nodes.get(origin).and_then(|n| n.primary_styles().map(|s| s.clone())) else {
            return false;
        };
        let scale = self.viewport().scale_f64();
        let img_css = format!(
            "display:block;position:absolute;left:{}px;top:{}px;width:{}px;height:{}px;",
            transform[4] / scale,
            transform[5] / scale,
            size.0 / scale,
            size.1 / scale,
        );
        let compute_ua_style = |css: &str, parent_style: &Arc<ComputedValues>| -> Arc<ComputedValues> {
            let block = Arc::new(self.guard.wrap(style::properties::declaration_block::parse_style_attribute(
                css,
                &self.url.url_extra_data(),
                None,
                self.stylist.quirks_mode(),
                style::stylesheets::CssRuleType::Style,
            )));
            let _thread = crate::stylo::LayoutThreadScope::enter();
            let guard = self.guard.read();
            let guards = StylesheetGuards::same(&guard);
            let rules = self.stylist.rule_tree().update_rule_at_level(
                CascadeLevel::new(CascadeOrigin::UA),
                LayerOrder::style_attribute(),
                Some(block.borrow_arc()),
                self.stylist.rule_tree().root(),
                &guards,
                &mut false,
            );
            self.stylist.compute_pseudo_element_style_with_inputs(
                CascadeInputs { rules, ..Default::default() },
                &ViewTransition,
                &guards,
                Some(parent_style),
                Some(&self.nodes[origin]),
            )
        };
        let root_style = compute_ua_style("position:absolute;inset:0;", &origin_style);
        let img_style = compute_ua_style(&img_css, &root_style);

        let root_el = ElementData::new(QualName::new(None, ns!(html), local_name!("div")), Vec::new());
        let root_id = self.create_node(NodeData::AnonymousBlock(Box::new(root_el)));
        self.nodes[root_id].parent = Some(origin);
        self.note_tracked_style(root_id, &root_style);
        self.nodes[root_id].stylo_element_data_mut().ensure_init_mut().styles.primary = Some(root_style);
        self.nodes[root_id].update_layout_styles();

        let img_el = ElementData::new(QualName::new(None, ns!(html), local_name!("div")), Vec::new());
        let img_id = self.create_node(NodeData::AnonymousBlock(Box::new(img_el)));
        self.nodes[img_id].parent = Some(root_id);
        self.nodes[root_id].children.push(img_id);
        self.nodes[root_id].layout_children.borrow_mut().get_or_insert_with(Default::default).push(img_id);
        self.nodes[img_id].layout_parent.set(Some(root_id));
        self.nodes[img_id].layout_child_of.set(Some(root_id));
        self.note_tracked_style(img_id, &img_style);
        self.nodes[img_id].stylo_element_data_mut().ensure_init_mut().styles.primary = Some(img_style);
        self.nodes[img_id].update_layout_styles();

        self.layout_transition_tree(origin, root_id);
        let nodes = vec![
            BoxNode { id: root_id, pseudo: ViewTransition, declarations: None, samples: Vec::new(), scripted: String::new(), public_pseudo: String::new(), only_child: false, image_slot: None, target: Some(origin) },
            BoxNode { id: img_id, pseudo: ViewTransition, declarations: None, samples: Vec::new(), scripted: String::new(), public_pseudo: String::new(), only_child: false, image_slot: None, target: Some(origin) },
        ];
        self.transition_trees
            .get_or_insert_with(Default::default)
            .insert(origin, Tree { nodes, live_participants: vec![origin], live_backdrops: Vec::new(), group_frames: Default::default(), ua_only: true });
        let paint = self.transition_paint.get_or_insert_with(Default::default);
        paint.suppressed.insert(origin);
        paint.roots.insert(origin, root_id);
        paint.images.insert(img_id, raster);
        self.resolve_transition_transforms(root_id);
        self.build_transition_paint_tree(root_id);
        true
    }

    /// pyro: updates live participant geometry and group styles in an active transition tree
    /// (CSS View Transitions 1 "update pseudo-element styles").
    pub fn update_transition_participants(&mut self, origin: NodeId, participants: &[Participant]) -> bool {
        let scale = self.viewport().scale_f64();
        let mut name_to_idx: style::FxHashMap<&str, usize> = style::FxHashMap::default();
        for (i, part) in participants.iter().enumerate() {
            name_to_idx.entry(part.name.as_str()).or_insert(i);
        }
        let mut parent_part: Vec<Option<usize>> = vec![None; participants.len()];
        for (i, part) in participants.iter().enumerate() {
            if let Some(ref parent_name) = part.containing_group {
                if let Some(&p) = name_to_idx.get(parent_name.as_str()) && p != i {
                    parent_part[i] = Some(p);
                }
            }
        }
        let mut updates: Vec<(String, String)> = Vec::with_capacity(participants.len() * 2);
        for (idx, part) in participants.iter().enumerate() {
            let Some(raw_geometry) = part.new.or(part.old) else { continue };
            let geom = relative_geometry(participants, raw_geometry, parent_part[idx], part.new.is_none(), scale);
            let mut css = geom.declarations(scale);
            if let Some(target) = part.target {
                css.push_str(&self.group_style_declarations(target));
            } else if let Some(saved) = self.transition_group_styles.as_ref().and_then(|saved| saved.get(&(origin, part.name.clone()))) {
                css.push_str(saved);
            }
            let mut ident = String::new();
            if cssparser::serialize_identifier(&part.name, &mut ident).is_err() { continue; }
            if part.old.is_some() && part.new.is_some() {
                css.push_str("animation-name:-ua-view-transition-group-anim-");
                let _ = cssparser::serialize_identifier(&part.name, &mut css);
                css.push(';');
            }
            updates.push((format!("::view-transition-group({ident})"), css));
            let mut children_css = if !part.children_border.is_empty() {
                Some(part.children_border.clone())
            } else {
                part.target.map(|t| self.children_border_declarations(t).0)
            };
            if let Some(ref mut children_css) = children_css {
                if part.old.is_some() && part.new.is_some() && !part.old_children_border.is_empty() && part.old_children_border != *children_css {
                    children_css.push_str("animation-name:-ua-view-transition-group-children-anim-");
                    let _ = cssparser::serialize_identifier(&part.name, children_css);
                    children_css.push(';');
                }
            }
            if let Some(children_css) = children_css {
                updates.push((format!("::view-transition-group-children({ident})"), children_css));
            }
        }
        let Some(tree) = self.transition_trees.as_mut().and_then(|trees| trees.get_mut(&origin)) else {
            return false;
        };
        if tree.ua_only {
            return true;
        }
        let mut changed = false;
        for (public_pseudo, css) in updates {
            if let Some(node) = tree.nodes.iter_mut().find(|n| n.public_pseudo == public_pseudo) {
                node.declarations = (!css.is_empty()).then(|| {
                    Arc::new(self.guard.wrap(style::properties::declaration_block::parse_style_attribute(
                        &css,
                        &self.url.url_extra_data(),
                        None,
                        self.stylist.quirks_mode(),
                        style::stylesheets::CssRuleType::Style,
                    )))
                });
                changed = true;
            }
        }
        if changed {
            if !self.refresh_transition_scope(Some(origin)) {
                return false;
            }
            if let Some(root) = self.transition_trees.as_ref().and_then(|t| t.get(&origin)).and_then(|t| t.nodes.first()).map(|n| n.id) {
                self.resolve_transition_transforms(root);
                self.build_transition_paint_tree(root);
            }
        }
        true
    }
    /// The declarations a transition group takes from its element (css-view-transitions-1 § 3.4.2 "setup
    /// transition pseudo-elements": its `backdrop-filter`, `mix-blend-mode`, `text-orientation` and
    /// `color-scheme`), the ones that are not their initial value.
    pub fn group_style_declarations(&self, target: NodeId) -> String {
        let mut css = String::new();
        let filter = self.resolved_style_value(target, "backdrop-filter");
        if !filter.is_empty() && filter != "none" { css.push_str("backdrop-filter:"); css.push_str(&filter); css.push(';'); }
        for (property, initial) in [
            ("mix-blend-mode", "normal"),
            ("writing-mode", "horizontal-tb"),
            ("direction", "ltr"),
            ("text-orientation", "mixed"),
            ("color-scheme", "normal"),
        ] {
            let value = self.resolved_style_value(target, property);
            if !value.is_empty() && value != initial { css.push_str(property); css.push(':'); css.push_str(&value); css.push(';'); }
        }
        css
    }

    /// pyro: CSS View Transitions 2: border properties copied from a parent participant onto its
    /// `::view-transition-group-children(...)` pseudo-element, plus `[border_left, border_top]`
    /// in CSS px (used to position nested child groups in the parent's padding box).
    pub fn children_border_declarations(&self, target: NodeId) -> (String, [f64; 2]) {
        let Some(node) = self.nodes.get(target) else { return (String::new(), [0.0, 0.0]) };
        let layout = node.final_layout();
        let insets = [f64::from(layout.border.left), f64::from(layout.border.top)];
        let mut css = String::from("box-sizing:border-box;border-color:transparent;");
        for (property, initial) in [
            ("border-top-width", "0px"),
            ("border-right-width", "0px"),
            ("border-bottom-width", "0px"),
            ("border-left-width", "0px"),
            ("border-top-style", "none"),
            ("border-right-style", "none"),
            ("border-bottom-style", "none"),
            ("border-left-style", "none"),
            ("border-top-left-radius", "0px"),
            ("border-top-right-radius", "0px"),
            ("border-bottom-right-radius", "0px"),
            ("border-bottom-left-radius", "0px"),
            ("corner-top-left-shape", "round"),
            ("corner-top-right-shape", "round"),
            ("corner-bottom-right-shape", "round"),
            ("corner-bottom-left-shape", "round"),
        ] {
            let value = self.resolved_style_value(target, property);
            if !value.is_empty() && value != initial {
                css.push_str(property);
                css.push(':');
                css.push_str(&value);
                css.push(';');
            }
        }
        (css, insets)
    }

    /// Remembers the group styles of the elements captured in the old state of the transition rooted at
    /// `origin` (`(participant name, declarations)`, [`Self::group_style_declarations`]), for a group whose
    /// element is gone from the new state.
    pub fn set_transition_old_styles(&mut self, origin: NodeId, entries: Vec<(String, String)>) {
        let saved = self.transition_group_styles.get_or_insert_with(Default::default);
        saved.retain(|(root, _), _| *root != origin);
        // (Bounded as the participants are: `create_transition_tree` takes 512 at most.)
        for (name, css) in entries.into_iter().filter(|(_, css)| !css.is_empty()).take(512) {
            saved.insert((origin, name), css);
        }
        if saved.is_empty() { self.transition_group_styles = None; }
    }

    /// pyro: remembers the `view-transition-class` atoms of the elements captured in the old state
    /// of the transition rooted at `origin`, for an exit group whose element is gone from the new state.
    pub fn set_transition_old_classes(&mut self, origin: NodeId, entries: Vec<(String, Vec<style::Atom>)>) {
        let saved = self.transition_group_classes.get_or_insert_with(Default::default);
        saved.retain(|(root, _), _| *root != origin);
        for (name, classes) in entries.into_iter().filter(|(_, classes)| !classes.is_empty()).take(512) {
            saved.insert((origin, name), classes);
        }
        if saved.is_empty() { self.transition_group_classes = None; }
    }

    pub fn transition_animation_styles(&self, origin: NodeId) -> Option<Vec<(usize, String, Arc<ComputedValues>)>> {
        let tree = self.transition_trees.as_ref()?.get(&origin)?;
        let mut result = Vec::new();
        let mut remaining = 1024usize;
        let mut ancestry = 16384usize;
        for &target in &tree.live_participants {
            let mut node = self.nodes.get(target)?;
            let mut top = 0.0;
            let height = node.final_layout().size.height;
            while let Some(parent) = node.layout_parent.get() {
                ancestry = ancestry.checked_sub(1)?;
                top += node.final_layout().location.y;
                node = self.nodes.get(parent)?;
                if let Some(columns) = self.column_fragments(parent) {
                    let first = columns.fragments.partition_point(|fragment| fragment.end <= top);
                    let last = columns.fragments.partition_point(|fragment| fragment.start < top + height);
                    if last > first + 1 { return None; }
                }
            }
        }
        for (index,item) in tree.nodes.iter().enumerate() {
            let mut hidden = false;
            let mut cur = Some(item.id);
            while let Some(nid) = cur {
                let Some(node) = self.nodes.get(nid) else { break };
                if node.primary_styles().is_some_and(|s| s.get_box().display.is_none())
                    && !(nid == item.id && !item.samples.is_empty())
                {
                    hidden = true;
                    break;
                }
                cur = node.parent;
            }
            if hidden {
                continue;
            }
            let style = self.nodes.get(item.id)?.primary_styles()?;
            let mut animated = false;
            for name in style.get_ui().animation_name_iter() {
                remaining = remaining.checked_sub(1)?;
                animated |= name.as_atom().is_some();
            }
            if animated { result.push((index,item.public_pseudo.clone(), style.clone())); }
        }
        Some(result)
    }
    pub fn set_transition_samples(&mut self, origin: NodeId, values: &[(usize,usize,f64)]) -> bool {
        let Some(tree) = self.transition_trees.as_mut().and_then(|trees|trees.get_mut(&origin)) else { return false; };
        if values.len()>1024 { return false; }
        for item in &mut tree.nodes { item.samples.clear(); }
        for &(index,animation,progress) in values {
            let Some(node) = tree.nodes.get_mut(index) else { return false; };
            if !progress.is_finite() || animation >=1024 { return false; }
            node.samples.push((animation,progress));
        }
        self.refresh_transition_scope(Some(origin))
    }

    /// pyro: applies scripted Web Animations (`element.animate(..., { pseudoElement: '::view-transition-*' })`)
    /// to the matching transition pseudo-element boxes of `origin`.
    pub fn set_transition_scripted(&mut self, origin: NodeId, values: &[(String, String)]) -> bool {
        let Some(tree) = self.transition_trees.as_mut().and_then(|trees| trees.get_mut(&origin)) else { return false; };
        if values.len() > 1024 { return false; }
        let mut changed = false;
        for item in &mut tree.nodes {
            if !item.scripted.is_empty() {
                item.scripted.clear();
                changed = true;
            }
        }
        for (pseudo, css) in values {
            if let Some(node) = tree.nodes.iter_mut().find(|n| &n.public_pseudo == pseudo) {
                node.scripted.push_str(css);
                changed = true;
            }
        }
        if changed {
            self.refresh_transition_scope(Some(origin))
        } else {
            true
        }
    }
    /// Marks live view-transition participants as grouping (`NodeFlags::IN_VIEW_TRANSITION`)
    /// during live-image recording so elements whose `view-transition-name` was cleared during the
    /// animation still flatten `transform-style: preserve-3d` (CSS View Transitions 1 § 3.1).
    pub fn set_transition_participants_grouping(&mut self, ids: &[NodeId], active: bool) -> bool {
        let mut needs_refresh = false;
        for &id in ids {
            let Some(node) = self.nodes.get_mut(id) else { continue };
            let had = node.flags.contains(crate::node::NodeFlags::IN_VIEW_TRANSITION);
            if active {
                node.flags.insert(crate::node::NodeFlags::IN_VIEW_TRANSITION);
            } else {
                node.flags.remove(crate::node::NodeFlags::IN_VIEW_TRANSITION);
            }
            if had != active
                && node.primary_styles().is_some_and(|s| {
                    s.get_box().transform_style == style::computed_values::transform_style::T::Preserve3d
                        && &**s.get_view_transition_name().value.as_atom() == "none"
                })
            {
                needs_refresh = true;
            }
        }
        if needs_refresh && let Some(root_id) = self.try_root_element().map(|n| n.id) {
            self.resolve_transition_transforms(root_id);
            self.build_transition_paint_tree(root_id);
        }
        needs_refresh
    }

    pub fn clear_transition_tree(&mut self, origin: NodeId) {
        let Some(trees) = self.transition_trees.as_mut() else {
            return;
        };
        let removed = trees.remove(&origin);
        if trees.is_empty() {
            self.transition_trees = None;
        }
        if let Some(saved) = self.transition_group_styles.as_mut() {
            saved.retain(|(root, _), _| *root != origin);
            if saved.is_empty() { self.transition_group_styles = None; }
        }
        if let Some(saved) = self.transition_group_classes.as_mut() {
            saved.retain(|(root, _), _| *root != origin);
            if saved.is_empty() { self.transition_group_classes = None; }
        }
        if let Some(tree) = removed {
            for target in tree.live_participants {
                if let Some(node) = self.nodes.get_mut(target) {
                    node.flags.remove(crate::node::NodeFlags::IN_VIEW_TRANSITION);
                }
            }
            for node in tree.nodes.into_iter().rev() {
                self.remove_node_from_tree(node.id);
            }
        }
    }

    pub fn create_transition_tree(&mut self, origin: NodeId, participants: &[Participant]) -> Option<usize> {
        use PseudoElement::*;
        if participants.len() > 512
            || self.transition_trees.as_ref().is_some_and(|trees| trees.len() >= 16 || trees.contains_key(&origin))
        {
            return None;
        }
        let scale = self.viewport().scale_f64();
        // Pre-compute each participant's image slots (in `participants` order, matching
        // `activate_transition_paint`'s `images` vector) and nested group parent links.
        let mut image_slots: Vec<(Option<usize>, Option<usize>)> = Vec::with_capacity(participants.len());
        let mut next_slot = 0usize;
        let mut name_to_idx: style::FxHashMap<&str, usize> = style::FxHashMap::default();
        for (i, part) in participants.iter().enumerate() {
            let old_slot = part.old.map(|_| { let s = next_slot; next_slot += 1; s });
            let new_slot = part.new.map(|_| { let s = next_slot; next_slot += 1; s });
            image_slots.push((old_slot, new_slot));
            name_to_idx.entry(part.name.as_str()).or_insert(i);
        }
        let mut parent_part: Vec<Option<usize>> = vec![None; participants.len()];
        let mut has_children: Vec<bool> = vec![false; participants.len()];
        for (i, part) in participants.iter().enumerate() {
            if let Some(ref parent_name) = part.containing_group {
                if let Some(&p) = name_to_idx.get(parent_name.as_str()) {
                    if p != i {
                        parent_part[i] = Some(p);
                    }
                }
            }
        }
        // Break any cycles in `parent_part` defensively.
        for i in 0..participants.len() {
            let mut cur = parent_part[i];
            let mut steps = 0usize;
            while let Some(p) = cur {
                if p == i || steps > participants.len() {
                    parent_part[i] = None;
                    break;
                }
                cur = parent_part[p];
                steps += 1;
            }
        }
        for &p in parent_part.iter().flatten() {
            has_children[p] = true;
        }
        // Topological order (parents before children) preserving original order among siblings.
        let mut order: Vec<usize> = Vec::with_capacity(participants.len());
        let mut emitted: Vec<bool> = vec![false; participants.len()];
        fn emit_order(idx: usize, parent_part: &[Option<usize>], emitted: &mut [bool], order: &mut Vec<usize>) {
            if emitted[idx] { return; }
            if let Some(p) = parent_part[idx] {
                emit_order(p, parent_part, emitted, order);
            }
            emitted[idx] = true;
            order.push(idx);
        }
        for i in 0..participants.len() {
            emit_order(i, &parent_part, &mut emitted, &mut order);
        }

        let mut descriptors: Vec<(PseudoElement, usize, String, String, Option<usize>, Option<NodeId>)> =
            vec![(ViewTransition, 0, String::new(), String::from("::view-transition"), None, None)];
        let mut group_children_desc: Vec<Option<usize>> = vec![None; participants.len()];
        let mut generated = Vec::new();
        let origin_scope = self.nodes.get(origin).and_then(|n| style::dom::TElement::containing_shadow(&n).map(|s| s.id));
        for &part_idx in &order {
            let part = &participants[part_idx];
            let classes = part
                .target
                .and_then(|id| self.nodes.get(id))
                .and_then(|node| {
                    node.primary_styles().and_then(|style| {
                        let vtc = style.get_view_transition_class();
                        (vtc.scope.get_shadow_root_for_scoped(node).map(|sr| sr.id) == origin_scope).then(|| {
                            vtc.value
                                .iter()
                                .take(33)
                                .map(|item| item.0.clone())
                                .collect::<Vec<_>>()
                        })
                    })
                })
                .or_else(|| {
                    self.transition_group_classes
                        .as_ref()
                        .and_then(|saved| saved.get(&(origin, part.name.clone())))
                        .cloned()
                })
                .unwrap_or_default();
            let arg = PseudoElement::transition_box_argument(&part.name, &classes)?;
            let parent_desc = parent_part[part_idx]
                .and_then(|p| group_children_desc[p])
                .unwrap_or(0);
            let use_old_primary = part.new.is_none();
            let raw_geometry = part.new.or(part.old)?;
            let geometry = relative_geometry(participants, raw_geometry, parent_part[part_idx], use_old_primary, scale);
            let mut css = geometry.declarations(scale);
            if let Some(target) = part.target {
                css.push_str(&self.group_style_declarations(target));
            } else if let Some(saved) = self.transition_group_styles.as_ref().and_then(|saved| saved.get(&(origin, part.name.clone()))) {
                // No element of the new state has this name: the group keeps the styles its old element
                // had when it was captured (css-view-transitions-1 "capture the old state" records them
                // in the captured element's group styles rule, "update pseudo-element styles" does not
                // replace them without a new element).
                css.push_str(saved);
            }
            let both = part.old.is_some() && part.new.is_some();
            if both {
                css.push_str("animation-name:-ua-view-transition-group-anim-");
                cssparser::serialize_identifier(&part.name, &mut css).ok()?;
                let old_rel = relative_geometry(participants, part.old?, parent_part[part_idx], true, scale);
                let mut from_css = old_rel.declarations(scale);
                let old_filter = self
                    .transition_group_styles
                    .as_ref()
                    .and_then(|saved| saved.get(&(origin, part.name.clone())))
                    .and_then(|s| s.strip_prefix("backdrop-filter:"))
                    .and_then(|rest| rest.split(';').next());
                if let Some(filter) = old_filter {
                    from_css.push_str("backdrop-filter:");
                    from_css.push_str(filter);
                    from_css.push(';');
                } else if css.contains("backdrop-filter:") {
                    from_css.push_str("backdrop-filter:none;");
                }
                generated.push((
                    descriptors.len(),
                    style::Atom::from(format!("-ua-view-transition-group-anim-{}", part.name)),
                    from_css,
                ));
            }
            let group = descriptors.len();
            let mut ident = String::new();
            cssparser::serialize_identifier(&part.name, &mut ident).ok()?;
            descriptors.push((ViewTransitionGroup(arg.clone()), parent_desc, css, format!("::view-transition-group({ident})"), None, part.target));
            let pair = descriptors.len();
            descriptors.push((
                ViewTransitionPair(arg.clone()),
                group,
                if both { "isolation:isolate".into() } else { String::new() },
                format!("::view-transition-image-pair({ident})"),
                None,
                part.target,
            ));
            let (old_slot, new_slot) = image_slots[part_idx];
            for (exists, pseudo, fade, slot) in [
                (part.old.is_some(), ViewTransitionOld(arg.clone()), "out", old_slot),
                (part.new.is_some(), ViewTransitionNew(arg.clone()), "in", new_slot),
            ] {
                if exists {
                    let intrinsic = if fade == "out" { part.old? } else { part.new? };
                    descriptors.push((
                        pseudo,
                        pair,
                        format!(
                            "aspect-ratio:{} / {};animation-name:-ua-view-transition-fade-{fade}{}",
                            intrinsic.size.0, intrinsic.size.1,
                            if both { ",-ua-mix-blend-mode-plus-lighter" } else { "" }
                        ),
                        format!("::view-transition-{}({ident})", if fade == "out" {"old"} else {"new"}),
                        slot,
                        part.target,
                    ));
                }
            }
            if has_children[part_idx] {
                let children_idx = descriptors.len();
                let mut children_css = if !part.children_border.is_empty() {
                    part.children_border.clone()
                } else if let Some(target) = part.target {
                    self.children_border_declarations(target).0
                } else {
                    String::new()
                };
                if both && !part.old_children_border.is_empty() && part.old_children_border != children_css {
                    children_css.push_str("animation-name:-ua-view-transition-group-children-anim-");
                    cssparser::serialize_identifier(&part.name, &mut children_css).ok()?;
                    children_css.push(';');
                    generated.push((
                        children_idx,
                        style::Atom::from(format!("-ua-view-transition-group-children-anim-{}", part.name)),
                        part.old_children_border.clone(),
                    ));
                }
                descriptors.push((
                    ViewTransitionGroupChildren(arg.clone()),
                    group,
                    children_css,
                    format!("::view-transition-group-children({ident})"),
                    None,
                    part.target,
                ));
                group_children_desc[part_idx] = Some(children_idx);
            }
        }
        let mut nodes = Vec::<BoxNode>::with_capacity(descriptors.len());
        let group_count = participants.len();
        let only_children: Vec<bool> = descriptors
            .iter()
            .map(|(pseudo, parent, ..)| match pseudo {
                PseudoElement::ViewTransition | PseudoElement::ViewTransitionGroupChildren(_) => false,
                PseudoElement::ViewTransitionGroup(_) => group_count == 1,
                PseudoElement::ViewTransitionPair(_) => true,
                PseudoElement::ViewTransitionOld(_) | PseudoElement::ViewTransitionNew(_) => {
                    descriptors.iter().skip(1).filter(|other| other.1 == *parent).count() == 1
                }
                _ => false,
            })
            .collect();
        for (index, (pseudo, parent, css, public_pseudo, image_slot, target)) in descriptors.into_iter().enumerate() {
            let only_child = only_children[index];
            let parent = nodes.get(parent).map_or(origin, |node| node.id);
            let declarations = (!css.is_empty()).then(|| {
                Arc::new(self.guard.wrap(style::properties::declaration_block::parse_style_attribute(
                    &css,
                    &self.url.url_extra_data(),
                    None,
                    self.stylist.quirks_mode(),
                    style::stylesheets::CssRuleType::Style,
                )))
            });
            let Some(style) = self.transition_cascade(origin, parent, pseudo.clone(), declarations.as_ref(), only_child) else {
                for node in nodes.into_iter().rev() {
                    self.remove_node_from_tree(node.id);
                }
                return None;
            };
            let element = ElementData::new(QualName::new(None, ns!(html), local_name!("div")), Vec::new());
            let id = self.create_node(NodeData::AnonymousBlock(Box::new(element)));
            self.nodes[id].parent = Some(parent);
            if parent != origin {
                self.nodes[parent].children.push(id);
                self.nodes[parent].layout_children.borrow_mut().get_or_insert_with(Default::default).push(id);
                self.nodes[id].layout_parent.set(Some(parent));
                self.nodes[id].layout_child_of.set(Some(parent));
            }
            self.note_tracked_style(id, &style);
            self.nodes[id].stylo_element_data_mut().ensure_init_mut().styles.primary = Some(style);
            self.nodes[id].update_layout_styles();
            nodes.push(BoxNode { id, pseudo, declarations, samples: Vec::new(), scripted: String::new(), public_pseudo, only_child, image_slot, target });
        }
        let count = nodes.len();
        let group_frames = generated.into_iter().map(|(index, name, css)| (nodes[index].id, (name, css))).collect();
        self.layout_transition_tree(origin, nodes[0].id);
        let live_participants: Vec<NodeId> = participants
            .iter()
            .filter(|part| part.new.is_some() && !part.target_is_backdrop)
            .filter_map(|part| part.target)
            .collect();
        let live_backdrops: Vec<NodeId> = participants
            .iter()
            .filter(|part| part.new.is_some() && part.target_is_backdrop)
            .filter_map(|part| part.target)
            .collect();
        for &target in &live_participants {
            if let Some(node) = self.nodes.get_mut(target) {
                node.flags.insert(crate::node::NodeFlags::IN_VIEW_TRANSITION);
            }
        }
        self.transition_trees
            .get_or_insert_with(Default::default)
            .insert(origin, Tree { nodes, group_frames, live_participants, live_backdrops, ua_only: false });
        Some(count)
    }

    fn layout_transition_tree(&mut self, origin: NodeId, root: NodeId) {
        let size = if self.try_root_element().is_some_and(|node| node.id == origin) {
            let viewport = self.viewport();
            let scale = viewport.scale_f64() as f32;
            taffy::Size { width: viewport.window_size.0 as f32 / scale, height: viewport.window_size.1 as f32 / scale }
        } else {
            // pyro: CSS View Transitions 2: a scoped `::view-transition` is positioned in its
            // scope element's padding box (its containing block for `position: absolute; inset: 0`).
            let layout = self.nodes[origin].final_layout();
            taffy::Size {
                width: (layout.size.width - layout.border.left - layout.border.right).max(0.0),
                height: (layout.size.height - layout.border.top - layout.border.bottom).max(0.0),
            }
        };
        let space = size.map(taffy::AvailableSpace::Definite);
        let mut state = crate::layout::LayoutPassState::new(self);
        #[cfg(feature = "writing-mode")]
        let space = {
            state.layout_wm = state.layout_wm_of(root);
            if state.layout_wm.is_vertical() { space.transpose() } else { space }
        };
        let root = crate::taffy_node_id(root);
        taffy::compute_root_layout_in(&mut state, root, space, space);
        #[cfg(feature = "writing-mode")]
        state.physicalise_and_round_layout(root);
        #[cfg(not(feature = "writing-mode"))]
        taffy::round_layout(&mut state, root);
    }

    /// pyro: the keyframes of `name` on a view-transition pseudo-element of the transition rooted at
    /// `origin` (`pseudo` as script spells it: `::view-transition-group(x)`): the author's
    /// `@keyframes` or, for a group's UA `-ua-view-transition-group-anim-*`, the old state's
    /// declarations (the `to` keyframe is the group's own style, implicit).
    pub fn transition_animation_frames(&self, origin: NodeId, pseudo: &str, name: &str) -> Option<Vec<crate::animation::KeyframeStep>> {
        let tree = self.transition_trees.as_ref()?.get(&origin)?;
        let item = tree.nodes.iter().find(|item| item.public_pseudo == pseudo)?;
        let node = self.nodes.get(origin)?;
        let style = self.nodes.get(item.id)?.primary_styles()?.clone();
        let parent = self.nodes.get(self.nodes.get(item.id)?.parent?)?.primary_styles()?.clone();
        let generated = tree.group_frames.get(&item.id).filter(|(expected, _)| &**expected == name).map(|(_, css)| css.as_str());
        self.animation_frames_in(node, style, name, Some((&item.pseudo, &parent)), generated)
    }

    pub(crate) fn transition_group_from(&self, group: NodeId, name: &style::Atom) -> Option<&str> {
        let trees = self.transition_trees.as_ref()?;
        let (expected, css) = trees.values().find_map(|tree| tree.group_frames.get(&group))?;
        (expected == name).then_some(css)
    }

    fn transition_cascade(
        &self,
        origin: NodeId,
        parent: NodeId,
        pseudo: PseudoElement,
        block: Option<&Arc<Locked<PropertyDeclarationBlock>>>,
        only_child: bool,
    ) -> Option<Arc<ComputedValues>> {
        let base = self.pseudo_element_style_in_tree(origin, &pseudo, false, only_child)?;
        let _thread = crate::stylo::LayoutThreadScope::enter();
        let parent = self.nodes.get(parent)?.primary_styles()?;
        let guard = self.guard.read();
        let guards = StylesheetGuards::same(&guard);
        let rules = block
            .and_then(|block| {
                self.stylist.rule_tree().update_rule_at_level(
                    CascadeLevel::new(CascadeOrigin::UA),
                    LayerOrder::style_attribute(),
                    Some(block.borrow_arc()),
                    base.rules(),
                    &guards,
                    &mut false,
                )
            })
            .unwrap_or_else(|| base.rules().clone());
        Some(self.stylist.compute_pseudo_element_style_with_inputs(
            CascadeInputs { rules: Some(rules), ..Default::default() },
            &pseudo,
            &guards,
            Some(&parent),
            Some(&self.nodes[origin]),
        ))
    }

    pub fn transition_box_style(&self, origin: NodeId, pseudo: &PseudoElement) -> Option<Arc<ComputedValues>> {
        let tree = self.transition_trees.as_ref()?.get(&origin)?;
        let node = tree.nodes.iter().find(|node| node.pseudo.matches_transition_selector(pseudo))?;
        self.nodes.get(node.id)?.primary_styles().map(|style| style.clone())
    }

    /// pyro: the originating element of the view-transition pseudo-element box that a hit test finds at
    /// document point (`x`, `y`): the pseudo-elements paint over the page, and a hit on one is a hit on the
    /// element they belong to (css-view-transitions-1 § 3.1 "hit testing": the originating element is
    /// the target; a `pointer-events: none` pseudo-element, as `::view-transition` often is, lets the
    /// point through to the ones below it and then the page). `None`: no transition tree is up, or the
    /// point is over none of its boxes.
    pub fn transition_pseudo_hit(&mut self, x: f32, y: f32) -> Option<NodeId> {
        self.transition_hit_node(x, y).map(|(origin, _)| origin)
    }

    /// pyro: the CSS selector of the view-transition pseudo-element of `origin` hit at (`x`, `y`).
    pub fn transition_pseudo_hit_selector(&mut self, origin: NodeId, x: f32, y: f32) -> Option<String> {
        use cssparser::ToCss;
        let (hit_origin, hit_id) = self.transition_hit_node(x, y)?;
        if hit_origin != origin {
            return None;
        }
        let tree = self.transition_trees.as_ref()?.get(&origin)?;
        let item = tree.nodes.iter().find(|node| node.id == hit_id)?;
        Some(item.pseudo.to_css_string())
    }

    /// pyro: the node ID of a view-transition pseudo-element of `origin` and whether `origin` is
    /// the document root (positioned against the viewport).
    pub fn transition_pseudo_node(&self, origin: NodeId, pseudo: &PseudoElement) -> Option<(NodeId, bool)> {
        let tree = self.transition_trees.as_ref()?.get(&origin)?;
        let item = tree.nodes.iter().find(|node| node.pseudo.matches_transition_selector(pseudo))?;
        let styles = self.nodes.get(item.id)?.primary_styles()?;
        if stylo_taffy::CopyStyleGetters::clone_display(&**styles).is_none() {
            return None;
        }
        let is_root = Some(origin) == self.try_root_element().map(|n| n.id);
        Some((item.id, is_root))
    }

    /// pyro: whether a `@container` condition prelude matches for `id` in this document.
    pub fn container_matches(&self, id: NodeId, condition: &str) -> bool {
        use style::computed_value_flags::ComputedValueFlags;
        use style::stylesheets::container_rule::ContainerCondition;
        use style::stylesheets::{CssRuleType, Origin};
        let Some(node) = self.nodes.get(id) else { return false };
        let url = self.url.url_extra_data();
        let parser_context = style::parser::ParserContext::new(
            Origin::Author,
            &url,
            Some(CssRuleType::Container),
            style_traits::ParsingMode::DEFAULT,
            self.stylist.quirks_mode(),
            Default::default(),
            None,
            None,
            Default::default(),
        );
        let mut parser = cssparser::Parser::new(condition);
        let Ok(cond) = ContainerCondition::parse(&parser_context, &mut parser) else {
            return false;
        };
        let mut flags = ComputedValueFlags::empty();
        cond.matches(&self.stylist, node, None, &mut flags).to_bool(false)
    }

    fn transition_hit_node(&mut self, x: f32, y: f32) -> Option<(NodeId, NodeId)> {
        let roots: Vec<(NodeId, NodeId)> = self.transition_trees.as_ref()?.iter().filter_map(|(origin, tree)| Some((*origin, tree.nodes.first()?.id))).collect();
        let scale = self.viewport().scale_f64();
        let document_root = self.try_root_element().map(|node| node.id);
        for (origin, root) in roots {
            if Some(origin) != document_root && Self::clipped_by_ancestor(self, origin, x, y) {
                continue;
            }
            // (Transforms and the paint order of the boxes, as painting has them.)
            self.resolve_transition_transforms(root);
            self.build_transition_paint_tree(root);
            // The box is placed in its originating element: against the viewport for the document's
            // (`position: fixed`), else against the element's own box.
            let (x, y) = if Some(origin) == document_root {
                let scroll = self.viewport_scroll();
                (x - scroll.x as f32, y - scroll.y as f32)
            } else {
                let at = self.nodes[origin].absolute_position(0.0, 0.0);
                (x - at.x, y - at.y)
            };
            if let Some(hit) = self.nodes[root].hit(x, y, scale) {
                return Some((origin, hit.node_id));
            }
        }
        None
    }

fn clipped_by_ancestor(doc: &BaseDocument, origin: NodeId, doc_x: f32, doc_y: f32) -> bool {
    use style::values::specified::box_::Overflow;
    let mut cur = doc.nodes[origin].containing_block().or(doc.nodes[origin].parent);
    while let Some(id) = cur {
        let Some(node) = doc.get_node(id) else { break };
        if let Some(style) = node.primary_styles() {
            let b = style.get_box();
            let clip_x = !matches!(b.overflow_x, Overflow::Visible);
            let clip_y = !matches!(b.overflow_y, Overflow::Visible);
            if clip_x || clip_y {
                let pos = node.absolute_position(0.0, 0.0);
                let l = node.final_layout();
                let left = pos.x + l.border.left;
                let top = pos.y + l.border.top;
                let right = pos.x + l.size.width - l.border.right;
                let bottom = pos.y + l.size.height - l.border.bottom;
                if (clip_x && (doc_x < left || doc_x >= right))
                    || (clip_y && (doc_y < top || doc_y >= bottom))
                {
                    return true;
                }
            }
        }
        cur = node.containing_block().or(node.parent);
    }
    false
}

    /// pyro: the elements whose boxes a running transition paints as its pseudo-elements instead of
    /// themselves (the captured elements that are still there): they, and what they contain, are not
    /// painted and so not hit (css-view-transitions-1 "rendering": a captured element is not rendered
    /// itself while its transition runs; WPT `hit-test-unpainted-element-from-point`).
    pub fn transition_hidden_elements(&self) -> Vec<NodeId> {
        let Some(trees) = self.transition_trees.as_ref() else { return Vec::new() };
        // (Not the root element, nor a scope's own: the pseudo-elements cover them, and a point they
        // do not cover still has the element itself to hit.)
        let document_root = self.try_root_element().map(|node| node.id);
        trees
            .iter()
            .flat_map(|(_origin, tree)| tree.live_participants.iter().copied())
            .filter(|id| Some(*id) != document_root)
            .collect()
    }

    /// pyro: the used `width` / `height` of a transition pseudo-element's box (as `getComputedStyle`
    /// resolves them: the content size, or the border-box size under `box-sizing: border-box`), `None`
    /// for another property, a box that is not generated or `display: none`. Its own nodes are not in
    /// the document (`resolved_style_value` reads none): `::view-transition` is `width: auto` in the
    /// UA sheet, and CSSOM reads the size layout gave it (WPT css-view-transitions
    /// `finished-promise-defers-cleanup`).
    pub fn transition_box_used_size(&self, origin: NodeId, pseudo: &PseudoElement, property: &str) -> Option<String> {
        use style::computed_values::box_sizing::T as BoxSizing;
        let horizontal = match property { "width" => true, "height" => false, _ => return None };
        let tree = self.transition_trees.as_ref()?.get(&origin)?;
        let item = tree.nodes.iter().find(|node| node.pseudo.matches_transition_selector(pseudo))?;
        let styles = self.nodes.get(item.id)?.primary_styles()?;
        if stylo_taffy::CopyStyleGetters::clone_display(&**styles).is_none() { return None; }
        let layout = self.physical_unrounded_layout(item.id);
        let (size, inset) = if horizontal {
            (layout.size.width, layout.border.left + layout.border.right + layout.padding.left + layout.padding.right)
        } else {
            (layout.size.height, layout.border.top + layout.border.bottom + layout.padding.top + layout.padding.bottom)
        };
        let used = if styles.get_position().box_sizing == BoxSizing::BorderBox { size } else { size - inset };
        Some(crate::resolved_style::format_px(used.max(0.0) / styles.effective_zoom.value()))
    }

    pub(crate) fn refresh_transition_trees(&mut self) {
        self.refresh_transition_scope(None);
    }

    fn refresh_transition_scope(&mut self, selected: Option<NodeId>) -> bool {
        let Some(trees) = self.transition_trees.take() else {
            return false;
        };
        let mut complete = true;
        for (origin, tree) in trees.iter() {
            if selected.is_some_and(|scope| scope != *origin) || tree.ua_only { continue; }
            let mut budget = 4096;
            for item in &tree.nodes {
                if let Some(parent) = self.nodes.get(item.id).and_then(|node| node.parent)
                    && let Some(style) =
                        self.transition_cascade(*origin, parent, item.pseudo.clone(), item.declarations.as_ref(), item.only_child)
                {
                    let Some(mut style) = self.sample_transition_style(*origin,parent,item.pseudo.clone(),style,&item.samples,tree.group_frames.get(&item.id),&mut budget) else { complete = false; break; };
                    if !item.scripted.is_empty() {
                        let parsed = style::properties::declaration_block::parse_style_attribute(
                            &item.scripted,
                            &self.url.url_extra_data(),
                            None,
                            self.stylist.quirks_mode(),
                            style::stylesheets::CssRuleType::Style,
                        );
                        let _thread = crate::stylo::LayoutThreadScope::enter();
                        if let Some(parent_style) = self.nodes.get(parent).and_then(|n| n.primary_styles()) {
                            let guard = self.guard.read();
                            let guards = StylesheetGuards::same(&guard);
                            let level = CascadeLevel::new(CascadeOrigin::Animations);
                            let block = if let Some(source) = style
                                .rules()
                                .self_and_ancestors()
                                .find(|n| n.cascade_level() == level)
                                .and_then(|n| n.style_source())
                            {
                                let mut combined = style::properties::PropertyDeclarationBlock::new();
                                for d in source.read(level.guard(&guards)).declarations().iter() {
                                    combined.push(d.clone(), style::properties::Importance::Normal);
                                }
                                for d in parsed.normal_declaration_iter() {
                                    combined.push(d.clone(), style::properties::Importance::Normal);
                                }
                                Arc::new(self.guard.wrap(combined))
                            } else {
                                Arc::new(self.guard.wrap(parsed))
                            };
                            if let Some(rules) = self.stylist.rule_tree().update_rule_at_level(
                                level,
                                LayerOrder::root(),
                                Some(block.borrow_arc()),
                                style.rules(),
                                &guards,
                                &mut false,
                            ) {
                                style = self.stylist.compute_pseudo_element_style_with_inputs(
                                    CascadeInputs { rules: Some(rules), ..Default::default() },
                                    &item.pseudo,
                                    &guards,
                                    Some(&parent_style),
                                    Some(&self.nodes[*origin]),
                                );
                            }
                        }
                    }
                    self.note_tracked_style(item.id, &style);
                    self.nodes[item.id].stylo_element_data_mut().ensure_init_mut().styles.primary = Some(style);
                    self.nodes[item.id].update_layout_styles();
                    self.nodes[item.id].clear_layout_cache();
                }
            }
            self.layout_transition_tree(*origin, tree.nodes[0].id);
        }
        self.transition_trees = Some(trees);
        complete
    }
}
