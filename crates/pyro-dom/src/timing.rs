//! Author declarations of the CSS animation and transition properties, for
//! the events they fire (`animationstart`, `transitionend`, ...) and the
//! values the page samples into the layout engine's cascade.
//!
//! The layout engine's own animation engine stays off (its UA sheet declares
//! `animation` and `transition` `none !important`; the page samples animated
//! values in instead), so its computed values cannot say what the author
//! asked for. This module
//! reads it from the same sheets: the `animation*` and `transition*`
//! declarations of style rules (inside `@media` that matches, and inside
//! `@layer`/`@container`/`@scope` as if they applied, `@supports` when its condition holds) and of
//! `style` attributes, shorthands expanded, in cascade order (`!important`
//! first, then inline, specificity, source order), plus the names of the
//! `@keyframes` rules. None of these properties inherit.
//!
//! Values are parsed as the cascade parses them (Stylo: an invalid one is
//! dropped, CSS-wide keywords apply) and kept as their computed values
//! serialize (`0.15s`, `cubic-bezier(0.4, 0, 0.2, 1)`). A declaration with
//! `var()` is resolved per element, with the element's custom properties,
//! as at computed-value time ([`TimingRules::lists`]). `getComputedStyle`
//! reports these properties from here too ([`TimingRules::computed_value`]),
//! so what it says and what runs agree.

use crate::style::PseudoElement;
use std::rc::Rc;

use cssparser::{ParseError, Parser, Token};
use rustc_hash::FxHashSet;

use crate::dom::Dom;
use crate::media::Viewport;
use crate::node::NodeId;
use crate::stylo::select::List;

/// The longhands this module cascades.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Longhand {
    AnimationName,
    AnimationDuration,
    AnimationDelay,
    AnimationIterationCount,
    AnimationTimingFunction,
    AnimationDirection,
    AnimationFillMode,
    AnimationPlayState,
    AnimationComposition,
    TransitionProperty,
    TransitionDuration,
    TransitionDelay,
    TransitionTimingFunction,
    TransitionBehavior,
    /// pyro: the trigger properties (CSS Animations 2 triggers): `animation-trigger`, the
    /// longhands of `timeline-trigger` and `trigger-scope`. Their lists are the computed values
    /// of the element's style (Stylo parses and cascades them: `needs_element` below).
    AnimationTrigger,
    TimelineTriggerName,
    TimelineTriggerSource,
    TimelineTriggerActivationRangeStart,
    TimelineTriggerActivationRangeEnd,
    TimelineTriggerActiveRangeStart,
    TimelineTriggerActiveRangeEnd,
    TriggerScope,
}

impl Longhand {
    const ALL: [Longhand; 22] = [
        Longhand::AnimationName,
        Longhand::AnimationDuration,
        Longhand::AnimationDelay,
        Longhand::AnimationIterationCount,
        Longhand::AnimationTimingFunction,
        Longhand::AnimationDirection,
        Longhand::AnimationFillMode,
        Longhand::AnimationPlayState,
        Longhand::AnimationComposition,
        Longhand::TransitionProperty,
        Longhand::TransitionDuration,
        Longhand::TransitionDelay,
        Longhand::TransitionTimingFunction,
        Longhand::TransitionBehavior,
        Longhand::AnimationTrigger,
        Longhand::TimelineTriggerName,
        Longhand::TimelineTriggerSource,
        Longhand::TimelineTriggerActivationRangeStart,
        Longhand::TimelineTriggerActivationRangeEnd,
        Longhand::TimelineTriggerActiveRangeStart,
        Longhand::TimelineTriggerActiveRangeEnd,
        Longhand::TriggerScope,
    ];

    fn name(self) -> &'static str {
        match self {
            Longhand::AnimationName => "animation-name",
            Longhand::AnimationDuration => "animation-duration",
            Longhand::AnimationDelay => "animation-delay",
            Longhand::AnimationIterationCount => "animation-iteration-count",
            Longhand::AnimationTimingFunction => "animation-timing-function",
            Longhand::AnimationDirection => "animation-direction",
            Longhand::AnimationFillMode => "animation-fill-mode",
            Longhand::AnimationPlayState => "animation-play-state",
            Longhand::AnimationComposition => "animation-composition",
            Longhand::TransitionProperty => "transition-property",
            Longhand::TransitionDuration => "transition-duration",
            Longhand::TransitionDelay => "transition-delay",
            Longhand::TransitionTimingFunction => "transition-timing-function",
            Longhand::TransitionBehavior => "transition-behavior",
            Longhand::AnimationTrigger => "animation-trigger",
            Longhand::TimelineTriggerName => "timeline-trigger-name",
            Longhand::TimelineTriggerSource => "timeline-trigger-source",
            Longhand::TimelineTriggerActivationRangeStart => "timeline-trigger-activation-range-start",
            Longhand::TimelineTriggerActivationRangeEnd => "timeline-trigger-activation-range-end",
            Longhand::TimelineTriggerActiveRangeStart => "timeline-trigger-active-range-start",
            Longhand::TimelineTriggerActiveRangeEnd => "timeline-trigger-active-range-end",
            Longhand::TriggerScope => "trigger-scope",
        }
    }

    /// Whether it is one of the trigger properties.
    fn is_trigger(self) -> bool {
        (self as usize) >= (Longhand::AnimationTrigger as usize)
    }

    fn by_name(name: &str) -> Option<Longhand> {
        Longhand::ALL.into_iter().find(|l| l.name() == name)
    }

    /// The computed value of its initial value, as one item.
    fn initial(self) -> &'static str {
        match self {
            Longhand::AnimationName => "none",
            Longhand::AnimationDuration
            | Longhand::AnimationDelay
            | Longhand::TransitionDuration
            | Longhand::TransitionDelay => "0s",
            Longhand::AnimationIterationCount => "1",
            Longhand::AnimationTimingFunction | Longhand::TransitionTimingFunction => "ease",
            Longhand::AnimationDirection | Longhand::TransitionBehavior => "normal",
            Longhand::AnimationFillMode => "none",
            Longhand::AnimationPlayState => "running",
            Longhand::AnimationComposition => "replace",
            Longhand::TransitionProperty => "all",
            Longhand::AnimationTrigger | Longhand::TimelineTriggerName | Longhand::TriggerScope => "none",
            Longhand::TimelineTriggerSource => "auto",
            Longhand::TimelineTriggerActivationRangeStart | Longhand::TimelineTriggerActivationRangeEnd => "normal",
            Longhand::TimelineTriggerActiveRangeStart | Longhand::TimelineTriggerActiveRangeEnd => "auto",
        }
    }
}

/// The longhands a property this module reads sets (`-webkit-` names
/// stripped first). The `animation` shorthand also resets the timeline and
/// range longhands, which nothing here reads.
fn longhands_of(property: &str) -> Option<&'static [Longhand]> {
    use Longhand::*;
    const ANIMATION: [Longhand; 8] = [
        AnimationName,
        AnimationDuration,
        AnimationTimingFunction,
        AnimationDelay,
        AnimationIterationCount,
        AnimationDirection,
        AnimationFillMode,
        AnimationPlayState,
    ];
    const TRANSITION: [Longhand; 5] =
        [TransitionProperty, TransitionDuration, TransitionTimingFunction, TransitionDelay, TransitionBehavior];
    const TIMELINE_TRIGGER: [Longhand; 6] = [
        TimelineTriggerName,
        TimelineTriggerSource,
        TimelineTriggerActivationRangeStart,
        TimelineTriggerActivationRangeEnd,
        TimelineTriggerActiveRangeStart,
        TimelineTriggerActiveRangeEnd,
    ];
    const ACTIVATION_RANGE: [Longhand; 2] = [TimelineTriggerActivationRangeStart, TimelineTriggerActivationRangeEnd];
    const ACTIVE_RANGE: [Longhand; 2] = [TimelineTriggerActiveRangeStart, TimelineTriggerActiveRangeEnd];
    Some(match property {
        "animation" => &ANIMATION,
        "transition" => &TRANSITION,
        "timeline-trigger" => &TIMELINE_TRIGGER,
        "timeline-trigger-activation-range" => &ACTIVATION_RANGE,
        "timeline-trigger-active-range" => &ACTIVE_RANGE,
        name => {
            let i = Longhand::ALL.iter().position(|l| l.name() == name)?;
            std::slice::from_ref(&Longhand::ALL[i])
        }
    })
}

/// A declared value of one longhand.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    /// Its list, each item as its computed value serializes (`0.15s`,
    /// `cubic-bezier(0.4, 0, 0.2, 1)`, `opacity`;
    /// times in full precision).
    List(Vec<String>),
    /// Resolves at computed-value time against the element's fonts, attributes and variables.
    ElementStyle,
    /// `initial`, `unset`, `revert`, `revert-layer`: the initial value (none
    /// of these properties inherit).
    Initial,
    /// `inherit`: the parent's value.
    Inherit,
    /// A declaration with `var()` (of `property`, the longhand or a
    /// shorthand setting it): its text, substituted and parsed per element.
    Pending { property: &'static str, text: Rc<str> },
}

/// One declaration: the longhand, its value, `!important`.
type Declared = (Longhand, Value, bool);

#[derive(Clone)]
struct Rule {
    selectors: List,
    declarations: Vec<Declared>,
    /// The root of the tree whose sheet holds the rule (a document or a shadow root): its
    /// selectors match that tree's elements only (CSS Scoping). `None`: every element.
    scope: Option<NodeId>,
    /// `::part()` names the selectors end with (CSS Shadow Parts): the selectors match the host,
    /// and the rule applies to the elements of the host's shadow tree whose `part` attribute
    /// holds every name. Empty: an ordinary rule.
    part: Vec<String>,
    /// The `::before`/`::after` the selectors ended with (stripped): the rule applies to that
    /// pseudo-element of the elements they match. `None`: to the elements.
    pseudo: Option<PseudoElement>,
    /// Which elements of the shadow tree `scope` the selectors stand for ([`Shadow`]).
    shadow: Shadow,
    /// Enclosing `@container` condition preludes, outermost first.
    containers: Vec<String>,
    /// Bitmask of `1u32 << (longhand as u8)` declared by this rule.
    longhand_mask: u32,
}

fn compute_longhand_mask(declarations: &[Declared]) -> u32 {
    let mut mask = 0u32;
    for &(lh, _, _) in declarations {
        mask |= 1u32 << (lh as u8);
    }
    mask
}

impl Rule {
    /// The specificity with which this `:host` / `::slotted()` rule ([`Shadow`]) matches element
    /// `idx` (`None`: it does not).
    fn shadow_specificity(&self, dom: &Dom, idx: u32) -> Option<u32> {
        let scope = self.scope?;
        let host = dom.check(dom.fragment_host(scope).ok()??).ok()?;
        match &self.shadow {
            Shadow::Own => None,
            Shadow::Host => {
                if idx != host {
                    return None;
                }
                crate::stylo::select::max_matching_specificity_in_host(dom, idx, &self.selectors, host)
            }
            Shadow::Slotted(slot) => {
                // A child of the host that one of the tree's slots takes (the slot compound
                // matches that slot, if there is one).
                if dom.n(idx).parent != host || !dom.n(idx).is_element() {
                    return None;
                }
                let taken_by = dom.find_slot(idx, false)?;
                if let Some(slot) = slot {
                    if !crate::stylo::select::matches_in_host(dom, taken_by, slot, host) {
                        return None;
                    }
                }
                crate::stylo::select::max_matching_specificity(dom, idx, &self.selectors)
            }
        }
    }

    /// The elements this `:host` / `::slotted()` rule matches ([`Rule::shadow_specificity`]).
    fn shadow_targets(&self, dom: &Dom) -> Vec<u32> {
        let Some(scope) = self.scope else { return Vec::new() };
        let Some(host) = dom.fragment_host(scope).ok().flatten().and_then(|host| dom.check(host).ok()) else {
            return Vec::new();
        };
        match self.shadow {
            Shadow::Own => Vec::new(),
            Shadow::Host => self.shadow_specificity(dom, host).map(|_| host).into_iter().collect(),
            Shadow::Slotted(_) => dom.child_idx_iter(host).filter(|&child| self.shadow_specificity(dom, child).is_some()).collect(),
        }
    }
}

/// What the selectors of a [`Rule`] of a shadow tree's sheet are matched against.
#[derive(Clone)]
enum Shadow {
    /// The elements of the rule's own tree (`selectors` as written).
    Own,
    /// `:host`, `:host(<compound>)`, `:host-context(<compound>)` alone: the shadow host, which
    /// lives in the tree outside (CSS Scoping § 3.1).
    Host,
    /// `[<slot compound>]::slotted(<compound>)`: `selectors` is the `::slotted()` argument, matched
    /// against the host's light children assigned to a slot of the tree (that match the slot
    /// compound, when there is one) (CSS Scoping § 3.2).
    Slotted(Option<List>),
}

/// The shadow-tree meaning of a selector (`None`: an ordinary one) and the text of its selectors
/// to parse: the selector itself for a lone `:host…` compound, the `::slotted()` argument for
/// `[<compound>]::slotted(<compound>)`.
fn shadow_selector(selector: &str) -> Option<(Shadow, String)> {
    let selector = selector.trim();
    let lower = selector.to_ascii_lowercase();
    if lower.starts_with(":host") {
        // (A combinator after the compound makes it a rule for other elements of the tree.)
        let mut depth = 0i32;
        for c in selector.chars() {
            match c {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                c if depth == 0 && (c.is_whitespace() || matches!(c, '>' | '+' | '~')) => return None,
                _ => {}
            }
        }
        return Some((Shadow::Host, selector.to_owned()));
    }
    let start = lower.rfind("::slotted(")?;
    let argument = selector[start + "::slotted(".len()..].strip_suffix(')')?;
    let (mut depth, prefix) = (0i32, selector[..start].trim());
    for c in argument.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ => {}
        }
        // (The closing parenthesis ended the argument early: `::slotted(a) b::slotted(c)`.)
        if depth < 0 {
            return None;
        }
    }
    if depth != 0 || argument.trim().is_empty() || prefix.contains("::") {
        return None;
    }
    let slot = match prefix {
        "" => None,
        prefix => Some(crate::stylo::select::parse(prefix)?),
    };
    Some((Shadow::Slotted(slot), argument.trim().to_owned()))
}

/// Pushes the rules `selectors` (one rule's selector list, split) stand for: the `:host` and
/// `::slotted()` ones each as a rule of their own ([`Shadow`]), the others together.
fn push_selector_rules(
    out: &mut TimingRules,
    selectors: &[&str],
    declarations: &[Declared],
    pseudo: Option<PseudoElement>,
    containers: &[String],
) {
    let longhand_mask = compute_longhand_mask(declarations);
    let mut own: Vec<&str> = Vec::new();
    for &selector in selectors {
        match shadow_selector(selector) {
            Some((shadow, text)) => {
                if let Some(list) = crate::stylo::select::parse(&text) {
                    out.rules.push(Rule {
                        selectors: list,
                        declarations: declarations.to_vec(),
                        scope: None,
                        part: Vec::new(),
                        pseudo,
                        shadow,
                        containers: containers.to_vec(),
                        longhand_mask,
                    });
                }
            }
            None => own.push(selector),
        }
    }
    if !own.is_empty() {
        if let Some(list) = crate::stylo::select::parse(&own.join(",")) {
            out.rules.push(Rule {
                selectors: list,
                declarations: declarations.to_vec(),
                scope: None,
                part: Vec::new(),
                pseudo,
                shadow: Shadow::Own,
                containers: containers.to_vec(),
                longhand_mask,
            });
        }
    }
}

/// `selector` split at a trailing `::before`/`::after` (or the legacy one-colon forms): the
/// originating element's selector (`*` when there is none) and the pseudo-element.
fn pseudo_selector(selector: &str) -> Option<(String, PseudoElement)> {
    let selector = selector.trim();
    let lower = selector.to_ascii_lowercase();
    if lower.ends_with(')') {
        if let Some(open) = lower.rfind("::picker(") {
            let inner = lower[open + "::picker(".len()..lower.len() - 1].trim();
            if inner == "select" {
                let host = selector[..open].trim_end();
                if host.ends_with(':') || host.contains("::") {
                    return None;
                }
                return Some((if host.is_empty() { "*".to_owned() } else { host.to_owned() }, PseudoElement::PickerSelect));
            }
        }
    }
    for (suffix, pseudo) in [
        ("::before", PseudoElement::Before),
        ("::after", PseudoElement::After),
        ("::marker", PseudoElement::Marker),
        ("::backdrop", PseudoElement::Backdrop),
        (":before", PseudoElement::Before),
        (":after", PseudoElement::After),
    ] {
        if lower.ends_with(suffix) {
            let host = selector[..selector.len() - suffix.len()].trim_end();
            // (Not `::part(x)::before`, nor a pseudo-element before it.)
            if host.ends_with(':') || host.contains("::") {
                return None;
            }
            return Some((if host.is_empty() { "*".to_owned() } else { host.to_owned() }, pseudo));
        }
    }
    None
}

/// `selector` split at a trailing `::part(<names>)`: the host's selector (`*` when there is
/// none) and the names; `None` without one.
fn part_selector(selector: &str) -> Option<(String, Vec<String>)> {
    let selector = selector.trim();
    let start = selector.rfind("::part(")?;
    let inner = selector[start + "::part(".len()..].strip_suffix(')')?;
    let names: Vec<String> = inner.split_whitespace().map(str::to_owned).collect();
    if names.is_empty() || inner.contains(['(', ')', ':']) {
        return None;
    }
    let host = selector[..start].trim();
    Some((if host.is_empty() { "*".to_owned() } else { host.to_owned() }, names))
}

/// Whether element `el`'s `part` attribute holds every one of `names`.
fn has_parts(dom: &Dom, el: NodeId, names: &[String]) -> bool {
    let Some(parts) = dom.element(el).ok().and_then(|e| e.attr_local(&markup5ever::local_name!("part"))) else {
        return false;
    };
    names.iter().all(|name| parts.split_ascii_whitespace().any(|part| part == name))
}

/// One CSS animation an element's style asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationTiming {
    pub name: String,
    /// `animation-duration: auto` (which `duration_ms` shows as 0).
    pub duration_auto: bool,
    /// Its index in the element's `animation-name` list (the other `animation-*` lists repeat to it).
    pub index: usize,
    pub duration_ms: f64,
    pub delay_ms: f64,
    /// `f64::INFINITY` for `infinite`.
    pub iterations: f64,
    /// How it plays: changing these does not start it again
    /// ([`AnimationTiming::same_run`]).
    pub style: AnimationStyle,
    /// pyro: its `animation-trigger` item (`<trigger name> <action> [<action>]`), when not `none`.
    pub trigger: Option<String>,
}

impl AnimationTiming {
    pub fn from_transition_box(style: &style::properties::ComputedValues) -> impl Iterator<Item = Self> + '_ {
        use style_traits::ToCss;
        use style::values::generics::animation::AnimationDuration;
        let ui = style.get_ui();
        ui.animation_name_iter().enumerate().filter_map(move |(index, name)| {
            let name = name.as_atom()?.to_string();
            let duration = ui.animation_duration_mod(index);
            Some(Self { name, index, duration_auto: duration.is_auto(), duration_ms: match duration { AnimationDuration::Time(t) => t.seconds() as f64 * 1000.0, _ => 0.0 }, delay_ms: ui.animation_delay_mod(index).seconds() as f64 * 1000.0, iterations: ui.animation_iteration_count_mod(index).0 as f64, style: AnimationStyle {
                direction: ui.animation_direction_mod(index).to_css_string(), fill: ui.animation_fill_mode_mod(index).to_css_string(), paused: ui.animation_play_state_mod(index).to_css_string() == "paused", composition: ui.animation_composition_mod(index).to_css_string(), easing: Some(easing_sample_text(&ui.animation_timing_function_mod(index))),
            }, trigger: None })
        })
    }
    /// Whether `other` is the same run: only a change of its name starts the animation again;
    /// its other `animation-*` values change the running animation (CSS Animations 1 § 3:
    /// "changes to the values of animation properties while the animation is running apply as if
    /// the animation had those values from when it began"; Chromium).
    pub fn same_run(&self, other: &AnimationTiming) -> bool {
        self.name == other.name
    }

    /// Whether `other` gives the run other times (duration, delay, iteration count).
    pub fn same_times(&self, other: &AnimationTiming) -> bool {
        self.duration_ms == other.duration_ms
            && self.duration_auto == other.duration_auto
            && self.delay_ms == other.delay_ms
            && self.iterations == other.iterations
    }
}

/// The parts of an animation's style that change how it plays, not when.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationStyle {
    /// `animation-timing-function` as written (lowercased; `None`: `ease`).
    pub easing: Option<String>,
    /// `normal`, `reverse`, `alternate` or `alternate-reverse`.
    pub direction: String,
    /// `none`, `forwards`, `backwards` or `both`.
    pub fill: String,
    /// `animation-play-state: paused`.
    pub paused: bool,
    /// `replace`, `add` or `accumulate`.
    pub composition: String,
}

/// One entry of an element's transition list.
#[derive(Clone, Debug, PartialEq)]
pub struct TransitionTiming {
    /// A property name, or `all`.
    pub property: String,
    pub duration_ms: f64,
    pub delay_ms: f64,
    /// `transition-timing-function` as written (lowercased; `None`: `ease`).
    pub easing: Option<String>,
    /// `transition-behavior: allow-discrete`: values that do not interpolate
    /// transition too (flipping halfway).
    pub allow_discrete: bool,
    /// Its position in `transition-property` (see [`ElementTiming::transition_claims`]).
    pub index: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementTiming {
    /// Animations whose `@keyframes` rule exists.
    pub animations: Vec<AnimationTiming>,
    /// Transitions whose combined duration is positive.
    pub transitions: Vec<TransitionTiming>,
    pub transition_properties: Option<Vec<String>>,
    /// Every item of `transition-property` in order (`None` for `none`), whatever its combined
    /// duration: a later item naming a property decides its transition, so one that cannot start
    /// (a zero combined duration, or `normal` behavior for a discrete value) keeps an earlier
    /// `all` or shorthand item from starting one (css-transitions-1 §2.1, WPT
    /// `zero-duration-multiple-transition`, `transition-behavior`).
    pub transition_claims: Vec<Option<String>>,
}

#[derive(Copy, Clone)]
struct IndexedSel {
    order: usize,
    sheet_idx: u32,
    rule_idx: u32,
    sel_idx: u16,
    specificity: u32,
    longhand_mask: u32,
}

/// Subject-selector inverted index for O(matching) rule lookup in [`TimingRules::lists_for_in`]
/// and [`TimingRules::candidates_with`].
#[derive(Default)]
struct RuleIndex {
    by_id: rustc_hash::FxHashMap<Box<str>, Vec<IndexedSel>>,
    by_class: rustc_hash::FxHashMap<Box<str>, Vec<IndexedSel>>,
    by_tag: rustc_hash::FxHashMap<Box<str>, Vec<IndexedSel>>,
    universal: Vec<IndexedSel>,
    /// Rules with `shadow != Shadow::Own` or `!part.is_empty()`: `(order, sheet_idx, rule_idx)`.
    special: Vec<(usize, u32, u32)>,
    /// Distinct non-None scopes present among `Shadow::Own && part.is_empty()` rules.
    scopes: Vec<NodeId>,
    /// Bitmasks of `longhand_mask` present in each bucket category.
    longhand_id: u32,
    longhand_class: u32,
    longhand_tag: u32,
    longhand_universal: u32,
    /// Bloom masks for `AnimationName` normal rules in `by_class` and `by_tag`.
    anim_class_bits: u32,
    anim_tag_bloom: u64,
    /// True if any rule selector uses dynamic/functional pseudo-classes (`:hover`, `:has`, etc.).
    has_dynamic_pseudo: bool,
}

#[inline]
fn lookup_lower<'a, V>(map: &'a rustc_hash::FxHashMap<Box<str>, V>, s: &str) -> Option<&'a V> {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        map.get(s)
    } else {
        let lower = s.to_ascii_lowercase();
        map.get(lower.as_str())
    }
}

impl RuleIndex {
    fn build(rules: &TimingRules) -> Self {
        use selectors::parser::Component;
        let mut idx = RuleIndex::default();
        let mut index_rule = |order: usize, sheet_idx: u32, rule_idx: u32, rule: &Rule| {
            if !matches!(rule.shadow, Shadow::Own) || !rule.part.is_empty() {
                idx.special.push((order, sheet_idx, rule_idx));
                return;
            }
            if let Some(scope) = rule.scope {
                if !idx.scopes.contains(&scope) {
                    idx.scopes.push(scope);
                }
            }
            for (sel_idx, sel) in rule.selectors.slice().iter().enumerate() {
                let mut id_key: Option<Box<str>> = None;
                let mut class_key: Option<Box<str>> = None;
                let mut tag_key: Option<Box<str>> = None;
                let mut in_rightmost = true;
                for c in sel.iter_raw_match_order() {
                    match c {
                        Component::Combinator(_) => in_rightmost = false,
                        Component::NonTSPseudoClass(_)
                        | Component::Negation(_)
                        | Component::Is(_)
                        | Component::Where(_)
                        | Component::Has(_) => idx.has_dynamic_pseudo = true,
                        Component::ID(id) if in_rightmost && id_key.is_none() => {
                            let s: &str = id.as_ref();
                            id_key = Some(s.to_ascii_lowercase().into_boxed_str());
                        }
                        Component::Class(class) if in_rightmost && class_key.is_none() => {
                            let s: &str = class.as_ref();
                            class_key = Some(s.to_ascii_lowercase().into_boxed_str());
                        }
                        Component::LocalName(n) if in_rightmost && tag_key.is_none() => {
                            let s: &str = n.lower_name.as_ref();
                            tag_key = Some(s.into());
                        }
                        _ => {}
                    }
                }
                let entry = IndexedSel {
                    order,
                    sheet_idx,
                    rule_idx,
                    sel_idx: sel_idx as u16,
                    specificity: sel.specificity(),
                    longhand_mask: rule.longhand_mask,
                };
                let anim_bit = 1u32 << (Longhand::AnimationName as u8);
                if let Some(k) = id_key {
                    idx.longhand_id |= rule.longhand_mask;
                    idx.by_id.entry(k).or_default().push(entry);
                } else if let Some(k) = class_key {
                    idx.longhand_class |= rule.longhand_mask;
                    if (rule.longhand_mask & anim_bit) != 0 {
                        idx.anim_class_bits |= crate::dom::class_bit(&crate::node::Atom::from(&*k));
                    }
                    idx.by_class.entry(k).or_default().push(entry);
                } else if let Some(k) = tag_key {
                    idx.longhand_tag |= rule.longhand_mask;
                    if (rule.longhand_mask & anim_bit) != 0 {
                        let h = crate::dom::name_hash(&markup5ever::LocalName::from(&*k));
                        idx.anim_tag_bloom |= 1u64 << ((h >> 1) & 63);
                    }
                    idx.by_tag.entry(k).or_default().push(entry);
                } else {
                    idx.longhand_universal |= rule.longhand_mask;
                    idx.universal.push(entry);
                }
            }
        };
        let mut order = 0usize;
        for (ri, rule) in rules.rules.iter().enumerate() {
            index_rule(order, u32::MAX, ri as u32, rule);
            order += 1;
        }
        for (si, sheet) in rules.sheets.iter().enumerate() {
            for (ri, rule) in sheet.rules.iter().enumerate() {
                index_rule(order, si as u32, ri as u32, rule);
                order += 1;
            }
        }
        idx
    }
}

/// The animation and transition rules of a document's sheets.
#[derive(Default)]
pub struct TimingRules {
    rules: Vec<Rule>,
    sheets: Vec<Rc<ParsedSheetRules>>,
    rule_index: std::cell::OnceCell<RuleIndex>,
    pub(crate) geometry: Option<std::rc::Weak<dyn crate::geometry::GeometrySource>>,
    keyframes: FxHashSet<String>,
    /// The longhands each `@keyframes` rule declares, by name.
    keyframe_longhands: rustc_hash::FxHashMap<String, FxHashSet<&'static str>>,
    merged_keyframe_longhands: std::cell::OnceCell<rustc_hash::FxHashMap<String, FxHashSet<&'static str>>>,
    /// The trees (the document, or a shadow root) whose sheets define each `@keyframes` name
    /// (`parse_scoped`): a name is tree-scoped (css-scoping-1 § 3.3), seen by the rules of its
    /// own tree and of the trees inside it. A name of an unscoped parse has no entry.
    keyframe_scopes: rustc_hash::FxHashMap<String, Vec<NodeId>>,
    /// The `@keyframes` names the sheet being parsed defines (moved into `keyframe_scopes`).
    sheet_keyframes: Vec<String>,
    /// `var()` declarations as substituted, parsed: by property and text
    /// (`None`: invalid at computed-value time).
    substituted: std::cell::RefCell<rustc_hash::FxHashMap<(&'static str, String), Option<Rc<Vec<(Longhand, Value)>>>>>,
    /// [`TimingRules::animation_candidates`] as last computed, kept up to date
    /// from the DOM's change journal.
    candidates: std::cell::RefCell<CandidateCache>,
    /// Whether an animation rule's selectors could change their matches on
    /// a text change or a `style` attribute change (`:empty`, `:has()`,
    /// `[style]`): computed once.
    journal_unsafe: std::cell::OnceCell<bool>,
    /// Per-`(dom_uid, dom_version, el, pseudo)` memoized [`TimingLists`] when
    /// selector matching and resolution didn't depend on dynamic state/style.
    lists_cache: std::cell::RefCell<ListsCache>,
}

#[derive(Default)]
struct ListsCache {
    at: Option<(u64, u64)>,
    entries: rustc_hash::FxHashMap<(NodeId, Option<PseudoElement>), Rc<TimingLists>>,
}

/// The animation candidates of one document at one DOM version.
#[derive(Default)]
struct CandidateCache {
    /// DOM identity, version and document they were computed at.
    at: Option<(u64, u64, NodeId)>,
    elements: Vec<NodeId>,
    /// The elements whose `style` attribute declares an animation.
    inline: FxHashSet<NodeId>,
}

/// The cascaded value of each longhand for one element ([`TimingRules::lists`]):
/// `None` is the initial value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimingLists(
    [Option<Vec<String>>; 22],
    /// The tree whose `@keyframes` the `animation-name` list looks its names up in, when it is
    /// not the element's own: the shadow tree of the `:host` / `::slotted()` rule that set it
    /// (css-scoping-1 § 3.3: a name is looked up in the tree context of the declaration).
    Option<NodeId>,
);

impl TimingLists {
    fn get(&self, longhand: Longhand) -> Option<&Vec<String>> {
        self.0[longhand as usize].as_ref().filter(|l| !l.is_empty())
    }

    /// The `i`th item of a longhand's list, repeated as lists repeat
    /// (css-animations-1 §4.2), else its initial value.
    fn item(&self, longhand: Longhand, i: usize) -> &str {
        match self.get(longhand) {
            Some(list) => list[i % list.len()].as_str(),
            None => longhand.initial(),
        }
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }
}

/// An element's computed style, for `var()` and `inherit` (`None`: unstyled).
pub type StyleOf<'a> = &'a dyn Fn(NodeId) -> Option<StyleSnapshot>;

/// Parsed animation/transition rules and keyframes for one scoped stylesheet.
#[derive(Default)]
pub struct ParsedSheetRules {
    rules: Vec<Rule>,
    keyframes: FxHashSet<String>,
    keyframe_longhands: rustc_hash::FxHashMap<String, FxHashSet<&'static str>>,
    keyframe_scopes: rustc_hash::FxHashMap<String, Vec<NodeId>>,
}

impl TimingRules {
    /// Parses one stylesheet in `scope` into a cacheable [`ParsedSheetRules`].
    pub fn parse_sheet_scoped(scope: NodeId, text: &str, viewport: &Viewport) -> ParsedSheetRules {
        if !(mentions(text) || contains_ignore_case(text, "keyframes")) {
            return ParsedSheetRules::default();
        }
        let mut out = TimingRules::default();
        rule_list(&mut Parser::new(text), text, viewport, &[], &mut out);
        for rule in &mut out.rules {
            rule.scope = Some(scope);
        }
        for name in out.sheet_keyframes {
            let scopes = out.keyframe_scopes.entry(name).or_default();
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        ParsedSheetRules {
            rules: out.rules,
            keyframes: out.keyframes,
            keyframe_longhands: out.keyframe_longhands,
            keyframe_scopes: out.keyframe_scopes,
        }
    }

    /// Merges pre-parsed per-sheet rules in cascade order into [`TimingRules`] without cloning
    /// unchanged sheets.
    pub fn from_rc_sheets(sheets: Vec<Rc<ParsedSheetRules>>) -> TimingRules {
        let mut out = TimingRules::default();
        out.sheets = sheets
            .into_iter()
            .filter(|s| !s.rules.is_empty() || !s.keyframes.is_empty())
            .collect();
        out
    }

    fn all_rules(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().chain(self.sheets.iter().flat_map(|s| s.rules.iter()))
    }

    #[inline]
    fn rule_at(&self, sheet_idx: u32, rule_idx: u32) -> &Rule {
        if sheet_idx == u32::MAX {
            &self.rules[rule_idx as usize]
        } else {
            &self.sheets[sheet_idx as usize].rules[rule_idx as usize]
        }
    }

    /// Merges pre-parsed per-sheet rules in cascade order into [`TimingRules`].
    pub fn from_parsed_sheets<'a>(sheets: impl Iterator<Item = &'a ParsedSheetRules>) -> TimingRules {
        let mut out = TimingRules::default();
        for sheet in sheets {
            if sheet.rules.is_empty() && sheet.keyframes.is_empty() {
                continue;
            }
            out.rules.extend(sheet.rules.iter().cloned());
            out.keyframes.extend(sheet.keyframes.iter().cloned());
            for (name, longhands) in &sheet.keyframe_longhands {
                out.keyframe_longhands
                    .entry(name.clone())
                    .or_default()
                    .extend(longhands.iter().copied());
            }
            for (name, scopes) in &sheet.keyframe_scopes {
                let dst = out.keyframe_scopes.entry(name.clone()).or_default();
                for &scope in scopes {
                    if !dst.contains(&scope) {
                        dst.push(scope);
                    }
                }
            }
        }
        out
    }

    /// Reads `sheets` (texts in cascade order).
    pub fn parse<'a>(sheets: impl Iterator<Item = &'a str>, viewport: &Viewport) -> TimingRules {
        let mut out = TimingRules::default();
        for text in sheets {
            if mentions(text) || contains_ignore_case(text, "keyframes") {
                rule_list(&mut Parser::new(text), text, viewport, &[], &mut out);
            }
        }
        out
    }

    /// [`TimingRules::parse`] of sheets with the root of the tree each belongs to (a document or a
    /// shadow root): a rule matches the elements of its own tree only, as the cascade's do (a
    /// shadow tree's `div` rule does not animate its host or the document's divs).
    pub fn parse_scoped<'a>(sheets: impl Iterator<Item = (NodeId, &'a str)>, viewport: &Viewport) -> TimingRules {
        let mut out = TimingRules::default();
        for (scope, text) in sheets {
            if mentions(text) || contains_ignore_case(text, "keyframes") {
                let first = out.rules.len();
                out.sheet_keyframes.clear();
                rule_list(&mut Parser::new(text), text, viewport, &[], &mut out);
                for rule in &mut out.rules[first..] {
                    rule.scope = Some(scope);
                }
                for name in std::mem::take(&mut out.sheet_keyframes) {
                    let scopes = out.keyframe_scopes.entry(name).or_default();
                    if !scopes.contains(&scope) {
                        scopes.push(scope);
                    }
                }
            }
        }
        out
    }

    /// Whether a rule declares animation or transition properties for a `::before`/`::after`.
    pub fn has_pseudo_rules(&self) -> bool {
        self.all_rules().any(|rule| rule.pseudo.is_some())
    }

    pub fn has_marker_rules(&self) -> bool {
        self.all_rules().any(|rule| rule.pseudo == Some(PseudoElement::Marker))
    }

    pub fn has_picker_rules(&self) -> bool {
        self.all_rules().any(|rule| rule.pseudo == Some(PseudoElement::PickerSelect))
    }

    pub fn has_backdrop_rules(&self) -> bool {
        self.all_rules().any(|rule| rule.pseudo == Some(PseudoElement::Backdrop))
    }

    pub fn marker_candidates(&self, dom: &Dom, doc: NodeId) -> Vec<NodeId> {
        self.pseudo_candidates(dom, doc, PseudoElement::Marker)
    }

    pub fn picker_candidates(&self, dom: &Dom, doc: NodeId) -> Vec<NodeId> {
        self.pseudo_candidates(dom, doc, PseudoElement::PickerSelect)
    }

    fn pseudo_candidates(&self, dom: &Dom, doc: NodeId, pseudo: PseudoElement) -> Vec<NodeId> {
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        let Ok(document) = dom.check(doc) else { return out };
        for rule in self.all_rules() {
            if rule.pseudo != Some(pseudo) {
                continue;
            }
            let root = match rule.scope.map(|scope| dom.check(scope)) {
                Some(Ok(scope)) => scope,
                Some(Err(_)) => continue,
                None => document,
            };
            let matched = if matches!(rule.shadow, Shadow::Own) {
                crate::stylo::select::query(dom, root, &rule.selectors, false)
            } else {
                rule.shadow_targets(dom)
            };
            for idx in matched {
                if seen.insert(idx) {
                    out.push(dom.id_of(idx));
                }
            }
        }
        out
    }

    fn is_ua_keyframes(name: &str) -> bool {
        // CSS View Transitions 1 § UA Stylesheet: UA keyframes are accessible to author sheets.
        matches!(name, "-ua-view-transition-fade-in" | "-ua-view-transition-fade-out")
    }

    pub fn has_keyframes(&self, name: &str) -> bool {
        Self::is_ua_keyframes(name)
            || self.keyframes.contains(name)
            || self.sheets.iter().any(|s| s.keyframes.contains(name))
    }

    pub fn has_containers(&self) -> bool {
        self.all_rules().any(|r| !r.containers.is_empty())
    }

    /// Whether `@keyframes` `name` is visible to `el`: defined in the tree `el` is in or in a tree
    /// that tree is inside (a shadow tree's own names do not reach the document, the document's
    /// reach its shadow trees).
    fn keyframes_visible(&self, dom: &Dom, el: NodeId, name: &str, name_tree: Option<NodeId>) -> bool {
        if Self::is_ua_keyframes(name) {
            return true;
        }
        let in_own = self.keyframes.contains(name);
        let in_sheets = self.sheets.iter().any(|s| s.keyframes.contains(name));
        if !in_own && !in_sheets {
            return false;
        }
        let own_scopes = self.keyframe_scopes.get(name);
        let any_sheet_scopes = self.sheets.iter().any(|s| s.keyframe_scopes.contains_key(name));
        if own_scopes.is_none() && !any_sheet_scopes {
            return true;
        }
        let Ok(idx) = dom.check(el) else { return true };
        // (`name_tree`: the name came from a `:host` / `::slotted()` rule, so it is looked up from
        // the shadow tree of that rule, not from the tree `el` itself is in.)
        let mut tree = name_tree.unwrap_or_else(|| dom.id_of(dom.root_idx(idx)));
        loop {
            if own_scopes.is_some_and(|s| s.contains(&tree))
                || self.sheets.iter().any(|sh| sh.keyframe_scopes.get(name).is_some_and(|s| s.contains(&tree)))
            {
                return true;
            }
            let Some(host) = dom.fragment_host(tree).ok().flatten() else { return false };
            let Ok(host) = dom.check(host) else { return false };
            tree = dom.id_of(dom.root_idx(host));
        }
    }

    /// Whether any rule declares an animation or transition property: the
    /// page's style changes may start animations or transitions.
    pub fn animates(&self) -> bool {
        !self.rules.is_empty() || self.sheets.iter().any(|s| !s.rules.is_empty())
    }

    /// Whether the `@keyframes` rule `name` declares `longhand` (directly or
    /// through a shorthand).
    pub fn keyframes_declare(&self, name: &str, longhand: &str) -> bool {
        self.keyframe_longhands.get(name).is_some_and(|l| l.contains(longhand))
            || self.sheets.iter().any(|s| s.keyframe_longhands.get(name).is_some_and(|l| l.contains(longhand)))
    }

    /// The longhands the `@keyframes` rule `name` declares (`--*` for custom
    /// properties); `None` for a name no rule has.
    pub fn keyframes_longhands(&self, name: &str) -> Option<&FxHashSet<&'static str>> {
        if self.sheets.is_empty() {
            return self.keyframe_longhands.get(name);
        }
        let mut found: Option<&FxHashSet<&'static str>> = self.keyframe_longhands.get(name);
        let mut count = usize::from(found.is_some());
        for s in &self.sheets {
            if let Some(set) = s.keyframe_longhands.get(name) {
                found = Some(set);
                count += 1;
            }
        }
        if count <= 1 {
            return found;
        }
        let merged = self.merged_keyframe_longhands.get_or_init(|| {
            let mut map: rustc_hash::FxHashMap<String, FxHashSet<&'static str>> = self.keyframe_longhands.clone();
            for s in &self.sheets {
                for (k, v) in &s.keyframe_longhands {
                    map.entry(k.clone()).or_default().extend(v.iter().copied());
                }
            }
            map
        });
        merged.get(name)
    }

    pub fn may_sample_display(&self, effect: &crate::animation::Effect) -> bool {
        match &effect.keyframes {
            crate::animation::Keyframes::Css { name, .. } => {
                self.keyframes_declare(name, "display") || self.keyframes_declare(name, "--*")
            }
            crate::animation::Keyframes::Text(frames) => frames.frames.iter().any(|frame| {
                crate::style::parse_declarations(&frame.declarations).iter().any(|decl| {
                    decl.name.eq_ignore_ascii_case("display") || decl.name.starts_with("--") || decl.name.eq_ignore_ascii_case("all")
                })
            }),
        }
    }

    /// The elements of `doc` that may run an animation: those a rule
    /// declaring an animation name matches, and those whose `style`
    /// attribute declares one.
    ///
    /// Cached per DOM version: after changes the journal shows to be text or
    /// `style` attributes only (a measuring probe written and read in a loop),
    /// the rules' matches stand and only those elements' inline declarations
    /// are checked again, instead of querying every rule over the document
    /// on each style flush.
    pub fn animation_candidates(&self, dom: &Dom, doc: NodeId) -> Vec<NodeId> {
        let has_ua_rule = self.all_rules().any(|rule| {
            rule.declarations.iter().any(|(l, v, _)| {
                *l == Longhand::AnimationName
                    && match v {
                        Value::List(items) => items.iter().any(|s| Self::is_ua_keyframes(s.trim_matches('"'))),
                        _ => false,
                    }
            })
        });
        let has_keyframes = !self.keyframes.is_empty() || self.sheets.iter().any(|s| !s.keyframes.is_empty());
        if !has_keyframes && !has_ua_rule {
            return Vec::new();
        }
        let now = (dom.uid(), dom.version(), doc);
        let mut cache = self.candidates.borrow_mut();
        if cache.at == Some(now) {
            return cache.elements.clone();
        }
        if let Some((uid, since, at_doc)) = cache.at {
            if uid == now.0 && at_doc == doc && !self.journal_unsafe() && self.only_text_or_style_since(dom, since, &cache.inline) {
                cache.at = Some(now);
                return cache.elements.clone();
            }
        }
        let elements = self.candidates(dom, doc, Longhand::AnimationName, "animation");
        let inline = elements.iter().copied().filter(|&id| inline_declares(dom, id, "animation")).collect();
        *cache = CandidateCache { at: Some(now), elements: elements.clone(), inline };
        elements
    }

    /// Whether every change after `since` is a text change or a `style`
    /// attribute change that leaves the element's inline animation
    /// declaration as it was (in `inline` or not).
    fn only_text_or_style_since(&self, dom: &Dom, since: u64, inline: &FxHashSet<NodeId>) -> bool {
        let Some(changes) = dom.changes_since(since) else { return false };
        let style = crate::dom::attr_name_hash("style");
        // Nodes outside the document are never candidates (they are looked up under `doc`):
        // their changes, such as a screenshot library copying `animation-*` onto clones, count
        // for nothing. A removal from or an insertion into a connected parent still counts.
        let outside = |i: u32| dom.slot_live(i) && !dom.n(i).is_connected();
        for change in changes {
            let skip = match change {
                crate::dom::Change::Attr(i, _, _) | crate::dom::Change::Text(i) | crate::dom::Change::State(i) => outside(i),
                crate::dom::Change::Inserted(p, _) | crate::dom::Change::Removed(p, _, _) => outside(p),
                _ => false,
            };
            if skip {
                continue;
            }
            match change {
                crate::dom::Change::Text(_) => {}
                // A text or comment node inserted or removed (`textContent = …`): no selector sees
                // it but `:empty` and `:has()` (journal_unsafe).
                crate::dom::Change::Inserted(_, node) | crate::dom::Change::Removed(_, node, _) => {
                    let id = dom.id_of(node);
                    if dom.check(id).is_err() || dom.n(node).is_element() {
                        return false;
                    }
                }
                crate::dom::Change::Attr(idx, name, false) if name == style => {
                    // A slot freed or reused later shows as a removal or insertion further on.
                    let id = dom.id_of(idx);
                    if inline_declares(dom, id, "animation") != inline.contains(&id) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    fn journal_unsafe(&self) -> bool {
        *self.journal_unsafe.get_or_init(|| {
            use cssparser::ToCss;
            self.all_rules().any(|rule| {
                let text = rule.selectors.to_css_string().to_ascii_lowercase();
                text.contains(":empty") || text.contains(":has") || text.contains("[style")
            })
        })
    }

    /// pyro: the timeline trigger `name` as `el`'s `animation-trigger` sees it (css-animations-2
    /// § Trigger Scope): the element declaring it and its item (the name, `timeline-trigger-source`,
    /// the activation range's start and end, the active range's start and end: computed values).
    /// Only the triggers in `el`'s scope are visible: those declared under the same nearest
    /// ancestor-or-self whose `trigger-scope` is `all` or names `name` (none: the unscoped ones).
    /// `el` itself or its nearest ancestor in scope declaring it wins, else the last element in
    /// tree order that does.
    pub fn timeline_trigger(&self, dom: &Dom, doc: NodeId, el: NodeId, name: &str, style_of: StyleOf<'_>) -> Option<(NodeId, Vec<String>)> {
        use Longhand::*;
        let scoping: FxHashSet<NodeId> = self.candidates(dom, doc, TriggerScope, "trigger-scope").into_iter().collect();
        let scope_of = |id: NodeId| -> Option<NodeId> {
            let mut at = Some(id);
            while let Some(a) = at {
                if scoping.contains(&a) {
                    let lists = self.lists(dom, a, style_of);
                    if lists.get(TriggerScope).is_some_and(|names| names.iter().any(|n| n == "all" || n == name)) {
                        return Some(a);
                    }
                }
                at = dom.parent_element(a).ok().flatten();
            }
            None
        };
        let declares = |id: NodeId| -> Option<Vec<String>> {
            let lists = self.lists(dom, id, style_of);
            let names = lists.get(TimelineTriggerName)?;
            let i = names.iter().rposition(|n| n == name)?;
            let mut item = vec![name.to_owned()];
            for longhand in [
                TimelineTriggerSource,
                TimelineTriggerActivationRangeStart,
                TimelineTriggerActivationRangeEnd,
                TimelineTriggerActiveRangeStart,
                TimelineTriggerActiveRangeEnd,
            ] {
                item.push(lists.item(longhand, i).to_owned());
            }
            Some(item)
        };
        let scope = scope_of(el);
        let mut at = Some(el);
        while let Some(id) = at {
            if let Some(item) = declares(id) {
                return Some((id, item));
            }
            if Some(id) == scope {
                break;
            }
            at = dom.parent_element(id).ok().flatten();
        }
        let declaring: Vec<(NodeId, Vec<String>)> = self
            .candidates(dom, doc, TimelineTriggerName, "timeline-trigger")
            .into_iter()
            .filter(|id| scope_of(*id) == scope)
            .filter_map(|id| declares(id).map(|item| (id, item)))
            .collect();
        if declaring.len() < 2 {
            return declaring.into_iter().next();
        }
        // (The candidates come rule by rule: tree order is the document's.)
        let order: rustc_hash::FxHashMap<NodeId, usize> =
            dom.descendants(doc).map(|all| all.into_iter().enumerate().map(|(i, id)| (id, i)).collect()).unwrap_or_default();
        declaring.into_iter().max_by_key(|(id, _)| order.get(id).copied())
    }

    fn candidates(&self, dom: &Dom, doc: NodeId, longhand: Longhand, inline_word: &str) -> Vec<NodeId> {
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        let Ok(document) = dom.check(doc) else { return out };
        // Collect `<svg:use>` shadow roots so document/host-scope rules and inline
        // animations inside `<use>` shadow trees are also discovered (SVG 2 § 5.6).
        let use_shadows: Vec<(u32, NodeId)> = if dom.shadow_root_count() != 0 {
            let mut roots = Vec::new();
            let mut stack = vec![doc];
            while let Some(tree) = stack.pop() {
                let Ok(desc) = dom.descendants(tree) else { continue };
                for id in desc {
                    if let Ok(e) = dom.element(id) {
                        if e.name.ns == markup5ever::ns!(svg) && &*e.name.local == "use" {
                            if let Ok(Some(sr)) = dom.shadow_root(id) {
                                if let Ok(sr_idx) = dom.check(sr) {
                                    roots.push((sr_idx, sr));
                                    stack.push(sr);
                                }
                            }
                        }
                    }
                }
            }
            roots
        } else {
            Vec::new()
        };
        let longhand_bit = 1u32 << (longhand as u8);
        let index = self.rule_index.get_or_init(|| RuleIndex::build(self));
        let mut use_shadow_set: FxHashSet<u32> = FxHashSet::default();
        let mut walk_roots: Vec<u32> = Vec::with_capacity(1 + use_shadows.len() + index.scopes.len());
        walk_roots.push(document);
        for &(sr_idx, _) in &use_shadows {
            use_shadow_set.insert(sr_idx);
            if !walk_roots.contains(&sr_idx) {
                walk_roots.push(sr_idx);
            }
        }
        for &scope in &index.scopes {
            if let Ok(root_idx) = dom.check(scope) {
                if !walk_roots.contains(&root_idx) {
                    walk_roots.push(root_idx);
                }
            }
        }
        // Special rules (`:host`, `::slotted()`, `::part()`) match outside their own tree.
        for &(_, sheet_idx, rule_idx) in &index.special {
            let rule = self.rule_at(sheet_idx, rule_idx);
            if (rule.longhand_mask & longhand_bit) == 0 {
                continue;
            }
            let root = match rule.scope.map(|scope| dom.check(scope)) {
                Some(Ok(scope)) => scope,
                Some(Err(_)) => continue,
                None => document,
            };
            let mut matched = if matches!(rule.shadow, Shadow::Own) {
                crate::stylo::select::query(dom, root, &rule.selectors, false)
            } else {
                rule.shadow_targets(dom)
            };
            if matches!(rule.shadow, Shadow::Own)
                && (rule.scope.is_none() || rule.scope == Some(doc))
                && !use_shadows.is_empty()
            {
                for &(sr_idx, _) in &use_shadows {
                    matched.extend(crate::stylo::select::query(dom, sr_idx, &rule.selectors, false));
                }
            }
            for idx in matched {
                if !rule.part.is_empty() {
                    let Ok(Some(shadow)) = dom.shadow_root(dom.id_of(idx)) else { continue };
                    for id in dom.descendants(shadow).into_iter().flatten() {
                        if has_parts(dom, id, &rule.part) && seen.insert(id.index()) {
                            out.push(id);
                        }
                    }
                    continue;
                }
                if seen.insert(idx) {
                    out.push(dom.id_of(idx));
                }
            }
        }
        // Single walk per root using the rightmost-compound RuleIndex with one shared Cx/MatchingContext.
        let has_id_rules = (index.longhand_id & longhand_bit) != 0;
        let has_class_rules = (index.longhand_class & longhand_bit) != 0;
        let has_tag_rules = (index.longhand_tag & longhand_bit) != 0;
        let has_univ_rules = (index.longhand_universal & longhand_bit) != 0;
        let has_any_normal_rule = has_id_rules || has_class_rules || has_tag_rules || has_univ_rules;
        let is_anim_name = longhand == Longhand::AnimationName;
        let style_bit = crate::dom::attr_bit(&markup5ever::local_name!("style"));
        let id_bit = crate::dom::attr_bit(&markup5ever::local_name!("id"));
        for root in walk_roots {
            let root_id = dom.id_of(root);
            let is_use_shadow = use_shadow_set.contains(&root);
            let check_inline = root == document || is_use_shadow;
            let scope_matches = |rule_scope: Option<NodeId>| -> bool {
                match rule_scope {
                    None => root == document || is_use_shadow,
                    Some(s) => s == root_id || (is_use_shadow && s == doc),
                }
            };
            crate::stylo::select::with_tree_matcher(dom, root, |matches_sel| {
                let walk = dom.walk_slice();
                let mut cur = walk[root as usize].first_child;
                while cur != crate::node::NIL {
                    let w = walk[cur as usize];
                    if w.sum != 0 {
                        let maybe_inline = check_inline && (w.sum & style_bit) == style_bit;
                        if maybe_inline && inline_declares_idx(dom, cur, inline_word) {
                            if seen.insert(cur) {
                                out.push(dom.id_of(cur));
                            }
                        } else if has_any_normal_rule {
                            let may_id = has_id_rules && (w.sum & id_bit) == id_bit;
                            let may_class = has_class_rules
                                && (!is_anim_name || (w.sum & index.anim_class_bits) != 0);
                            let may_tag = has_tag_rules
                                && (!is_anim_name || (index.anim_tag_bloom & (1u64 << ((w.sum >> 1) & 63))) != 0);
                            if has_univ_rules || may_id || may_class || may_tag {
                                if let Some(el_data) = dom.n(cur).element() {
                                    let mut matched = false;
                                    let mut try_bucket = |bucket: &[IndexedSel]| -> bool {
                                        for &cand in bucket {
                                            if (cand.longhand_mask & longhand_bit) == 0 {
                                                continue;
                                            }
                                            let rule = self.rule_at(cand.sheet_idx, cand.rule_idx);
                                            if !scope_matches(rule.scope) {
                                                continue;
                                            }
                                            let sel = &rule.selectors.slice()[cand.sel_idx as usize];
                                            if matches_sel(cur, sel) {
                                                return true;
                                            }
                                        }
                                        false
                                    };
                                    if may_id {
                                        if let Some(id) = el_data.id() {
                                            if let Some(b) = lookup_lower(&index.by_id, id) {
                                                matched = try_bucket(b);
                                            }
                                        }
                                    }
                                    if !matched && may_class {
                                        for cls in el_data.classes() {
                                            if let Some(b) = lookup_lower(&index.by_class, cls) {
                                                if try_bucket(b) {
                                                    matched = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    if !matched && may_tag {
                                        if let Some(b) = lookup_lower(&index.by_tag, &el_data.name.local) {
                                            matched = try_bucket(b);
                                        }
                                    }
                                    if !matched && has_univ_rules {
                                        matched = try_bucket(&index.universal);
                                    }
                                    if matched && seen.insert(cur) {
                                        out.push(dom.id_of(cur));
                                    }
                                }
                            }
                        }
                    }
                    cur = crate::select_query::next_in_walk(walk, cur, w, root);
                }
            });
        }
        out
    }

    /// The cascaded value of each longhand for `el`: its winning
    /// declaration (inline or rule), `var()` substituted with the custom
    /// properties of `style_of(el)`, `inherit` taken from the parent element.
    pub fn lists(&self, dom: &Dom, el: NodeId, style_of: StyleOf<'_>) -> TimingLists {
        self.lists_for(dom, el, None, style_of)
    }

    /// [`Self::lists`] of `el`'s `pseudo` (`None`: of `el`): the rules for that pseudo-element
    /// apply, its inline style is none, and it inherits from `el`.
    pub fn lists_for(&self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>, style_of: StyleOf<'_>) -> TimingLists {
        self.lists_for_in(dom, el, pseudo, style_of, None)
    }

    pub fn lists_for_in(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        style_of: StyleOf<'_>,
        container_check: Option<&dyn Fn(NodeId, &str) -> bool>,
    ) -> TimingLists {
        (*self.lists_for_in_rc(dom, el, pseudo, style_of, container_check)).clone()
    }

    fn lists_for_in_rc(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        style_of: StyleOf<'_>,
        container_check: Option<&dyn Fn(NodeId, &str) -> bool>,
    ) -> Rc<TimingLists> {
        let index = self.rule_index.get_or_init(|| RuleIndex::build(self));
        let can_cache = container_check.is_none() && !index.has_dynamic_pseudo;
        let cache_key = (dom.uid(), dom.version());
        if can_cache {
            let mut cache = self.lists_cache.borrow_mut();
            if cache.at != Some(cache_key) {
                cache.entries.clear();
                cache.at = Some(cache_key);
            } else if let Some(hit) = cache.entries.get(&(el, pseudo)) {
                return hit.clone();
            }
        }
        let Ok(idx) = dom.check(el) else { return Rc::new(TimingLists::default()) };
        let Some(el_data) = dom.n(idx).element() else {
            return Rc::new(TimingLists::default());
        };
        let inline: Vec<Declared> =
            match el_data.semantic_inline_style().or_else(|| el_data.attr_local(&markup5ever::local_name!("style"))) {
                Some(style) if pseudo.is_none() && mentions(style) => declarations(style),
                _ => Vec::new(),
            };
        if !self.animates() && inline.is_empty() {
            return Rc::new(TimingLists::default());
        }
        let mut out = TimingLists::default();
        // The rules that match, with their specificity, once for all longhands: those of the
        // element's own tree (or its host's tree for `<svg:use>` shadow trees, SVG 2 § 5.6).
        let mut tree_root = dom.root_idx(idx);
        let mut tree = dom.id_of(tree_root);
        if dom.shadow_root_count() != 0 {
            for _ in 0..16 {
                let Ok(Some(h)) = dom.fragment_host(tree) else { break };
                let Ok(he) = dom.element(h) else { break };
                if he.name.ns != markup5ever::ns!(svg) || &*he.name.local != "use" {
                    break;
                }
                let Ok(h_idx) = dom.check(h) else { break };
                tree_root = dom.root_idx(h_idx);
                tree = dom.id_of(tree_root);
            }
        }
        // A part's host: the host of the shadow tree it is in.
        let host = if index.special.is_empty() {
            None
        } else {
            dom.fragment_host(tree).ok().flatten().and_then(|host| dom.check(host).ok())
        };
        let mut matching: Vec<(u32, usize, &Rule)> = Vec::new();
        if self.animates() {
            // Collect candidate slices once from id, class, tag, and universal buckets.
            let id_bucket = if !index.by_id.is_empty() {
                el_data.id().and_then(|id| lookup_lower(&index.by_id, id))
            } else {
                None
            };
            let tag_bucket = if !index.by_tag.is_empty() {
                lookup_lower(&index.by_tag, &el_data.name.local)
            } else {
                None
            };
            let mut class_buckets: Vec<&[IndexedSel]> = Vec::new();
            if !index.by_class.is_empty() {
                for cls in el_data.classes() {
                    if let Some(b) = lookup_lower(&index.by_class, cls) {
                        class_buckets.push(b);
                    }
                }
            }
            if id_bucket.is_some() || tag_bucket.is_some() || !class_buckets.is_empty() || !index.universal.is_empty() {
                crate::stylo::select::with_element_matcher(dom, idx, |matches_sel| {
                    let mut check_bucket = |bucket: &[IndexedSel]| {
                        for &cand in bucket {
                            let rule = self.rule_at(cand.sheet_idx, cand.rule_idx);
                            if rule.pseudo != pseudo {
                                continue;
                            }
                            if !rule.scope.is_none_or(|scope| scope == tree) {
                                continue;
                            }
                            if !rule.containers.is_empty()
                                && !container_check.is_some_and(|check| rule.containers.iter().all(|c| check(el, c)))
                            {
                                continue;
                            }
                            let sel = &rule.selectors.slice()[cand.sel_idx as usize];
                            if matches_sel(sel) {
                                matching.push((cand.specificity, cand.order, rule));
                            }
                        }
                    };
                    if let Some(b) = id_bucket {
                        check_bucket(b);
                    }
                    for b in class_buckets {
                        check_bucket(b);
                    }
                    if let Some(b) = tag_bucket {
                        check_bucket(b);
                    }
                    if !index.universal.is_empty() {
                        check_bucket(&index.universal);
                    }
                });
            }
            // Special rules (`:host`, `::slotted()`, `::part()`).
            for &(order, sheet_idx, rule_idx) in &index.special {
                let rule = self.rule_at(sheet_idx, rule_idx);
                if rule.pseudo != pseudo {
                    continue;
                }
                if !matches!(rule.shadow, Shadow::Own) {
                    if let Some(specificity) = rule.shadow_specificity(dom, idx) {
                        matching.push((specificity, order, rule));
                    }
                    continue;
                }
                let Some(host_idx) = host.filter(|_| has_parts(dom, el, &rule.part)) else {
                    continue;
                };
                let target_tree = dom.id_of(dom.root_idx(host_idx));
                if !rule.scope.is_none_or(|scope| scope == target_tree) {
                    continue;
                }
                if !rule.containers.is_empty()
                    && !container_check.is_some_and(|check| rule.containers.iter().all(|c| check(el, c)))
                {
                    continue;
                }
                if let Some(specificity) = crate::stylo::select::max_matching_specificity(dom, host_idx, &rule.selectors) {
                    matching.push((specificity, order, rule));
                }
            }
        }
        if inline.is_empty() && matching.is_empty() {
            let empty = Rc::new(out);
            if can_cache {
                let mut cache = self.lists_cache.borrow_mut();
                if cache.entries.len() < 4096 {
                    cache.entries.insert((el, pseudo), empty.clone());
                }
            }
            return empty;
        }
        // A layered, scoped or conditional rule can defeat the simple ordering below.
        // Once a matching candidate needs the element context, ask the native cascade
        // for this longhand even if the manual ordering would choose a literal.
        let mut needs_element = [false; Longhand::ALL.len()];
        for (longhand, value, _) in inline.iter().chain(matching.iter().flat_map(|(_, _, rule)| &rule.declarations)) {
            // (A trigger property's list is always the computed one: scope, `none`/`auto`
            // sources and the script-set inline values all need the element's cascade.)
            if longhand.is_trigger() || matches!(value, Value::ElementStyle | Value::Pending { .. }) {
                needs_element[*longhand as usize] = true;
            }
        }
        let cascaded = |longhand: Longhand| -> Option<&Value> {
            let own = inline.iter().rev().find(|d| d.0 == longhand);
            if let Some((_, value, true)) = own {
                return Some(value);
            }
            // (important, specificity, order) of the best rule declaration so far.
            let mut best: Option<((bool, u32, usize), &Value)> = None;
            for (specificity, order, rule) in &matching {
                let Some((_, value, important)) = rule.declarations.iter().rev().find(|d| d.0 == longhand) else {
                    continue;
                };
                let key = (*important, *specificity, *order);
                if best.is_none_or(|(k, _)| key >= k) {
                    best = Some((key, value));
                }
            }
            match (best, own) {
                (Some(((true, ..), value)), _) => Some(value),
                (_, Some((_, value, _))) => Some(value),
                (Some((_, value)), None) => Some(value),
                (None, None) => None,
            }
        };
        // The tree an `animation-name` set by a `:host` / `::slotted()` rule is looked up in:
        // the cascade's winner among the rules, as `cascaded` decides it.
        if inline.iter().rev().find(|d| d.0 == Longhand::AnimationName).is_none_or(|d| !d.2) {
            let winner = matching
                .iter()
                .filter_map(|(specificity, order, rule)| {
                    let important = rule.declarations.iter().rev().find(|d| d.0 == Longhand::AnimationName)?.2;
                    Some(((important, *specificity, *order), *rule))
                })
                .max_by_key(|(key, _)| *key);
            let inline_wins = inline.iter().any(|d| d.0 == Longhand::AnimationName) && winner.is_none_or(|((important, ..), _)| !important);
            if let Some((_, rule)) = winner.filter(|_| !inline_wins) {
                if !matches!(rule.shadow, Shadow::Own) {
                    out.1 = rule.scope;
                }
            }
        }
        let mut style = None;
        let authored = std::cell::OnceCell::new();
        let used_style = std::cell::Cell::new(false);
        let element_list = |longhand: Longhand| -> Option<Vec<String>> {
            used_style.set(true);
            let authored: &StyleSnapshot = authored.get_or_init(|| {
                let geometry = self.geometry.as_ref()?.upgrade()?;
                // Bring the mirror up to date before the read-only cascade.
                style_of(el)?;
                geometry.element_timing_style(crate::snapshot::render_key(el), pseudo.map(stylo_pseudo).as_ref())
            }).as_ref()?;
            // Keep 'auto' distinct for progress-based animation timelines.
            if longhand == Longhand::AnimationDuration {
                use style::values::generics::animation::AnimationDuration;
                return Some(authored.get_ui().animation_duration_iter().map(|v| match v {
                    AnimationDuration::Time(t) => format!("{}s", t.seconds()),
                    AnimationDuration::Auto => "auto".to_owned(),
                }).collect());
            }
            // Easings at full precision, as the samplers parse them (`easing_sample_text`).
            if longhand == Longhand::AnimationTimingFunction {
                return Some(authored.get_ui().animation_timing_function_iter().map(|f| easing_sample_text(&f)).collect());
            }
            if longhand == Longhand::TransitionTimingFunction {
                return Some(authored.get_ui().transition_timing_function_iter().map(|f| easing_sample_text(&f)).collect());
            }
            let css = crate::stylo::serialize(authored, longhand.name())?;
            Some(split_commas(&css).into_iter().map(|s| s.trim().to_owned()).collect())
        };
        for longhand in Longhand::ALL {
            if needs_element[longhand as usize] {
                if let Some(list) = element_list(longhand) {
                    out.0[longhand as usize] = Some(list);
                    continue;
                }
            }
            out.0[longhand as usize] = match cascaded(longhand) {
                None | Some(Value::Initial) => None,
                Some(Value::List(list)) => Some(list.clone()),
                Some(Value::ElementStyle) => element_list(longhand),
                Some(Value::Inherit) if pseudo.is_some() => self.lists(dom, el, style_of).0[longhand as usize].clone(),
                Some(Value::Inherit) => dom
                    .parent_element(el)
                    .ok()
                    .flatten()
                    .and_then(|parent| self.lists(dom, parent, style_of).0[longhand as usize].clone()),
                Some(Value::Pending { property, text }) => {
                    used_style.set(true);
                    let style = style.get_or_insert_with(|| style_of(el));
                    match self.substitute(property, text, style.as_ref()) {
                        Some(values) => match values.iter().find(|(l, _)| *l == longhand) {
                            Some((_, Value::List(list))) => Some(list.clone()),
                            Some((_, Value::ElementStyle)) => element_list(longhand),
                            Some((_, Value::Inherit)) if pseudo.is_some() => {
                                self.lists(dom, el, style_of).0[longhand as usize].clone()
                            }
                            Some((_, Value::Inherit)) => dom
                                .parent_element(el)
                                .ok()
                                .flatten()
                                .and_then(|parent| self.lists(dom, parent, style_of).0[longhand as usize].clone()),
                            _ => None,
                        },
                        // An unresolved var() can be in an unused attr()/if() fallback.
                        // Let Stylo select the branch and apply its invalid-at-computed-value rules.
                        None => element_list(longhand),
                    }
                }
            };
        }
        let out = Rc::new(out);
        if can_cache && !used_style.get() {
            let mut cache = self.lists_cache.borrow_mut();
            if cache.entries.len() < 4096 {
                cache.entries.insert((el, pseudo), out.clone());
            }
        }
        out
    }

    /// A `var()` declaration of `property` substituted with the custom
    /// properties of `style` and parsed (cached by its substituted text);
    /// `None`: invalid at computed-value time (the longhands take their
    /// initial values).
    fn substitute(
        &self,
        property: &'static str,
        text: &str,
        style: Option<&StyleSnapshot>,
    ) -> Option<Rc<Vec<(Longhand, Value)>>> {
        let mut lookup = |name: &str| {
            let style = style?;
            crate::stylo::serialize(style, name).filter(|v| !v.trim().is_empty())
        };
        let text = crate::computed::substitute_vars(text, &mut lookup, 0)?;
        let key = (property, text);
        if let Some(parsed) = self.substituted.borrow().get(&key) {
            return parsed.clone();
        }
        let parsed = parse_property(property, &key.1).map(Rc::new);
        let mut cache = self.substituted.borrow_mut();
        if cache.len() >= 4096 {
            cache.clear();
        }
        cache.insert(key, parsed.clone());
        parsed
    }

    /// What `el`'s style asks for (`style_of` as for [`Self::lists`]).
    pub fn element(&self, dom: &Dom, el: NodeId, style_of: StyleOf<'_>) -> ElementTiming {
        self.element_for(dom, el, None, style_of)
    }

    pub fn element_in(
        &self,
        dom: &Dom,
        el: NodeId,
        style_of: StyleOf<'_>,
        container_check: Option<&dyn Fn(NodeId, &str) -> bool>,
    ) -> ElementTiming {
        self.element_for_in(dom, el, None, style_of, container_check)
    }

    /// [`Self::element`] for `el`'s `pseudo` (`None`: `el`).
    pub fn element_for(&self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>, style_of: StyleOf<'_>) -> ElementTiming {
        self.element_for_in(dom, el, pseudo, style_of, None)
    }

    pub fn element_for_in(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        style_of: StyleOf<'_>,
        container_check: Option<&dyn Fn(NodeId, &str) -> bool>,
    ) -> ElementTiming {
        let mut out = ElementTiming::default();
        let lists = self.lists_for_in_rc(dom, el, pseudo, style_of, container_check);
        if lists.is_empty() {
            return out;
        }
        out.transition_properties = lists.get(Longhand::TransitionProperty).cloned();
        let keyword = |longhand: Longhand, i: usize, allowed: &[&str]| {
            let v = lists.item(longhand, i);
            if allowed.contains(&v) { v } else { longhand.initial() }.to_owned()
        };
        if let Some(names) = lists.get(Longhand::AnimationName) {
            for (i, name) in names.iter().enumerate() {
                if name == "none" {
                    continue;
                }
                let mut parser = Parser::new(name);
                let Ok(name) = parser.expect_ident_or_string() else { continue };
                if !self.keyframes_visible(dom, el, name, lists.1) {
                    continue;
                }
                let easing = lists.item(Longhand::AnimationTimingFunction, i);
                out.animations.push(AnimationTiming {
                    name: name.to_string(),
                    // (Not declared: `auto`, css-animations-2's initial value; shown as `0s`.)
                    duration_auto: lists.get(Longhand::AnimationDuration).is_none()
                        || lists.item(Longhand::AnimationDuration, i) == "auto",
                    index: i,
                    duration_ms: time_ms(lists.item(Longhand::AnimationDuration, i)).unwrap_or(0.0).max(0.0),
                    delay_ms: time_ms(lists.item(Longhand::AnimationDelay, i)).unwrap_or(0.0),
                    iterations: match lists.item(Longhand::AnimationIterationCount, i) {
                        "infinite" => f64::INFINITY,
                        n => n.parse::<f64>().ok().filter(|n| *n >= 0.0).unwrap_or(1.0),
                    },
                    style: AnimationStyle {
                        easing: (easing != "ease").then(|| easing.to_owned()),
                        direction: keyword(Longhand::AnimationDirection, i, &DIRECTIONS),
                        fill: keyword(Longhand::AnimationFillMode, i, &FILLS),
                        paused: lists.item(Longhand::AnimationPlayState, i) == "paused",
                        composition: keyword(Longhand::AnimationComposition, i, &COMPOSITIONS),
                    },
                    trigger: Some(lists.item(Longhand::AnimationTrigger, i))
                        .filter(|t| !t.is_empty() && *t != "none")
                        .map(str::to_owned),
                });
            }
        }
        if lists.get(Longhand::TransitionDuration).is_some() {
            let single_all;
            let properties: &[String] = match lists.get(Longhand::TransitionProperty) {
                Some(props) => props.as_slice(),
                None => {
                    single_all = [String::from("all")];
                    &single_all
                }
            };
            for (i, property) in properties.iter().enumerate() {
                let duration_ms = time_ms(lists.item(Longhand::TransitionDuration, i)).unwrap_or(0.0).max(0.0);
                let delay_ms = time_ms(lists.item(Longhand::TransitionDelay, i)).unwrap_or(0.0);
                out.transition_claims.push((property != "none").then(|| property.clone()));
                if property == "none" || duration_ms + delay_ms <= 0.0 {
                    continue;
                }
                let easing = lists.item(Longhand::TransitionTimingFunction, i);
                out.transitions.push(TransitionTiming {
                    property: property.clone(),
                    duration_ms,
                    delay_ms,
                    easing: (easing != "ease").then(|| easing.to_owned()),
                    allow_discrete: lists.item(Longhand::TransitionBehavior, i) == "allow-discrete",
                    index: i,
                });
            }
        }
        out
    }

    /// `getComputedStyle(el)`'s value of `name` (lowercase; `-webkit-`
    /// aliases too) for the transition and animation longhands this module
    /// cascades and the `transition` and `animation` shorthands, as Chromium
    /// serializes them; `None` for other properties.
    pub fn computed_value(&self, dom: &Dom, el: NodeId, name: &str, style_of: StyleOf<'_>) -> Option<String> {
        self.computed_value_for(dom, el, None, name, style_of)
    }

    /// [`Self::computed_value`] of `el`'s `pseudo` (`getComputedStyle(el, '::before')`).
    pub fn computed_value_for(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        name: &str,
        style_of: StyleOf<'_>,
    ) -> Option<String> {
        self.computed_value_for_in(dom, el, pseudo, name, style_of, None)
    }

    pub fn computed_value_for_in(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        name: &str,
        style_of: StyleOf<'_>,
        container_check: Option<&dyn Fn(NodeId, &str) -> bool>,
    ) -> Option<String> {
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        if name != "transition" && name != "animation" && Longhand::by_name(name).is_none() {
            return None;
        }
        // (The trigger properties' computed values are Stylo's.)
        if Longhand::by_name(name).is_some_and(Longhand::is_trigger) {
            return None;
        }
        let lists = self.lists_for_in_rc(dom, el, pseudo, style_of, container_check);
        Some(match name {
            "transition" => transition_shorthand(&lists),
            // (A timeline or range the shorthand resets but cannot write: no shorthand value.)
            "animation" if !self.shorthand_represents(el, pseudo, style_of) => String::new(),
            "animation" => animation_shorthand(&lists),
            longhand => {
                let longhand = Longhand::by_name(longhand)?;
                // `animation-duration: auto` resolves to `0s` only while `animation-timeline` is
                // its initial single `auto` (css-animations-2, csswg-drafts#6530; as Chromium):
                // with any other timeline list `auto` stays.
                let keep_auto = longhand == Longhand::AnimationDuration && !self.timeline_initial(el, pseudo, style_of);
                let show = |v: &str| if keep_auto && v == "auto" { v.to_owned() } else { shown(longhand, v) };
                match lists.get(longhand) {
                    Some(list) => list.iter().map(|v| show(v.as_str())).collect::<Vec<_>>().join(", "),
                    // (`animation-duration`'s initial value is `auto`.)
                    None if keep_auto => "auto".to_owned(),
                    None => longhand.initial().to_owned(),
                }
            }
        })
    }

    /// Whether `el`'s (`pseudo`'s) computed `animation-timeline` is its initial value, one
    /// `auto` (`true` when its style is unknown).
    fn timeline_initial(&self, el: NodeId, pseudo: Option<PseudoElement>, style_of: StyleOf<'_>) -> bool {
        let Some(style) = self.timing_style(el, pseudo, style_of) else { return true };
        timeline_is_initial(&style)
    }

    /// `el`'s (`pseudo`'s) computed style as the animation properties read it.
    fn timing_style(&self, el: NodeId, pseudo: Option<PseudoElement>, style_of: StyleOf<'_>) -> Option<StyleSnapshot> {
        match pseudo {
            None => style_of(el),
            Some(p) => self.geometry.as_ref().and_then(|g| g.upgrade()).and_then(|geometry| {
                style_of(el)?;
                geometry.element_timing_style(crate::snapshot::render_key(el), Some(&stylo_pseudo(p)))
            }),
        }
    }

    /// Whether the `animation` shorthand can represent the computed style: its `animation-timeline`,
    /// `animation-range-start` and `animation-range-end` (which it resets) are their initial values
    /// (css-animations-2 § `animation`; a list of several `normal`s is not the initial value; as
    /// Chromium: WPT scroll-animations `css/animation-shorthand`).
    fn shorthand_represents(&self, el: NodeId, pseudo: Option<PseudoElement>, style_of: StyleOf<'_>) -> bool {
        use style_traits::ToCss;
        let Some(style) = self.timing_style(el, pseudo, style_of) else { return true };
        let ui = style.get_ui();
        let normal = |count: usize, text: &dyn Fn() -> String| count == 0 || (count == 1 && text() == "normal");
        timeline_is_initial(&style)
            && normal(ui.animation_range_start_count(), &|| ui.animation_range_start_at(0).to_css_string())
            && normal(ui.animation_range_end_count(), &|| ui.animation_range_end_at(0).to_css_string())
    }
}

/// Whether `style`'s `animation-timeline` is its initial value, a single `auto`.
fn timeline_is_initial(style: &StyleSnapshot) -> bool {
    let ui = style.get_ui();
    match ui.animation_timeline_count() {
        0 => true,
        1 => ui.animation_timeline_at(0).is_auto(),
        _ => false,
    }
}

fn stylo_pseudo(pseudo: PseudoElement) -> style::selector_parser::PseudoElement {
    match pseudo {
        PseudoElement::Before => style::selector_parser::PseudoElement::Before,
        PseudoElement::After => style::selector_parser::PseudoElement::After,
        PseudoElement::Marker => style::selector_parser::PseudoElement::Marker,
        PseudoElement::PickerSelect => style::selector_parser::PseudoElement::PickerSelect,
        PseudoElement::Backdrop | PseudoElement::FirstLetter | PseudoElement::FirstLine => {
            style::selector_parser::PseudoElement::Backdrop
        }
    }
}

/// A longhand's item as `getComputedStyle` shows it: times in seconds with
/// six significant digits, animation names as identifiers (quoted when they
/// are not one).
fn shown(longhand: Longhand, item: &str) -> String {
    match longhand {
        Longhand::AnimationDuration if item == "auto" => "0s".to_owned(),
        Longhand::AnimationTimingFunction | Longhand::TransitionTimingFunction => shown_easing(item),
        Longhand::AnimationDuration
        | Longhand::AnimationDelay
        | Longhand::TransitionDuration
        | Longhand::TransitionDelay => match time_ms(item) {
            Some(ms) => serialize_seconds(ms / 1000.0),
            None => item.to_owned(),
        },
        _ => item.to_owned(),
    }
}

fn serialize_seconds(seconds: f64) -> String {
    format!("{}s", crate::computed::serialize_css_number(seconds))
}

/// Chromium's computed `transition`: an item per `transition-property`
/// entry, other lists repeated to match, each giving only what is not its
/// initial value (the duration also when a delay follows), `all` when nothing is.
fn transition_shorthand(lists: &TimingLists) -> String {
    use Longhand::*;
    let count = lists.get(TransitionProperty).map_or(1, Vec::len);
    let items: Vec<String> = (0..count)
        .map(|i| {
            let mut parts = Vec::new();
            let property = lists.item(TransitionProperty, i);
            if property != "all" {
                parts.push(property.to_owned());
            }
            let duration = shown(TransitionDuration, lists.item(TransitionDuration, i));
            let delay = shown(TransitionDelay, lists.item(TransitionDelay, i));
            if duration != "0s" || delay != "0s" {
                parts.push(duration);
            }
            let easing = lists.item(TransitionTimingFunction, i);
            if easing != "ease" {
                parts.push(shown_easing(easing));
            }
            if delay != "0s" {
                parts.push(delay);
            }
            let behavior = lists.item(TransitionBehavior, i);
            if behavior != "normal" {
                parts.push(behavior.to_owned());
            }
            if parts.is_empty() {
                parts.push("all".to_owned());
            }
            parts.join(" ")
        })
        .collect();
    items.join(", ")
}

/// Chromium's computed `animation`: an item per `animation-name` entry,
/// each giving what is not its initial value (duration, easing, delay,
/// iteration count, direction, fill mode, play state, then the name), `none`
/// when nothing is.
fn animation_shorthand(lists: &TimingLists) -> String {
    use Longhand::*;
    let count = lists.get(AnimationName).map_or(1, Vec::len);
    let items: Vec<String> = (0..count)
        .map(|i| {
            let mut parts = Vec::new();
            let duration = shown(AnimationDuration, lists.item(AnimationDuration, i));
            let delay = shown(AnimationDelay, lists.item(AnimationDelay, i));
            if duration != "0s" || delay != "0s" {
                parts.push(duration);
            }
            let name = lists.item(AnimationName, i);
            // A name that is also a keyword of another longhand reads back as that longhand's
            // value, so the longhand's own value is written before it (`ease ease`, `none
            // forwards`, `normal normal`, `1 infinite`, `running running`): the first keyword
            // fills the first longhand it fits (WPT css-animations `computed-style-animation-parsing`).
            let same = |keywords: &[&str]| name != "none" && keywords.iter().any(|k| k.eq_ignore_ascii_case(name));
            const TIMING_KEYWORDS: [&str; 7] = ["ease", "ease-in", "ease-out", "ease-in-out", "linear", "step-start", "step-end"];
            for (longhand, value) in [(AnimationTimingFunction, "ease")] {
                let v = lists.item(longhand, i);
                if v != value || same(&TIMING_KEYWORDS) {
                    parts.push(shown_easing(v));
                }
            }
            if delay != "0s" {
                parts.push(delay);
            }
            for longhand in [AnimationIterationCount, AnimationDirection, AnimationFillMode, AnimationPlayState] {
                let v = lists.item(longhand, i);
                let keywords: &[&str] = match longhand {
                    AnimationIterationCount => &["infinite"],
                    AnimationDirection => &DIRECTIONS,
                    AnimationFillMode => &FILLS,
                    _ => &["running", "paused"],
                };
                if v != longhand.initial() || same(keywords) {
                    parts.push(v.to_owned());
                }
            }
            if name != "none" {
                parts.push(shown(AnimationName, name));
            }
            if parts.is_empty() {
                parts.push("none".to_owned());
            }
            parts.join(" ")
        })
        .collect();
    items.join(", ")
}

/// An element's computed style at a style change, kept to tell which
/// properties a later one changed.
pub type StyleSnapshot = style::servo_arc::Arc<style::properties::ComputedValues>;

/// Whether `style` is `display: none` (the element is not rendered).
/// Whether a `::before`/`::after` style generates a box: not `display: none`, and `content` not
/// `normal` or `none`.
pub fn generates_pseudo_box(style: &StyleSnapshot) -> bool {
    use style::values::computed::counters::Content;
    !displays_none(style) && !matches!(style.get_counters().content, Content::Normal | Content::None)
}

pub fn generates_pseudo_box_for(pseudo: crate::style::PseudoElement, style: &StyleSnapshot) -> bool {
    use style::values::computed::counters::Content;
    if displays_none(style) {
        return false;
    }
    match pseudo {
        crate::style::PseudoElement::Marker => !matches!(style.get_counters().content, Content::None),
        crate::style::PseudoElement::PickerSelect => {
            matches!(*style.get_box().get_appearance(), style::computed_values::appearance::T::BaseSelect)
        }
        crate::style::PseudoElement::Backdrop => true,
        _ => !matches!(style.get_counters().content, Content::Normal | Content::None),
    }
}

/// Whether the animation at `index` of `style` is driven by a scroll or view progress timeline
/// (`animation-timeline` other than `auto`): its progress follows a scroll position.
pub fn timeline_driven(style: &StyleSnapshot, index: usize) -> bool {
    let ui = style.get_ui();
    let count = ui.animation_timeline_count();
    count > 0 && !ui.animation_timeline_at(index % count).is_auto()
}

/// The `animation-timeline` of the animation at `index` of `style`, serialized (`scroll()`,
/// `view(inline)`, `--name`).
pub fn timeline_text(style: &StyleSnapshot, index: usize) -> String {
    use style_traits::ToCss;
    let ui = style.get_ui();
    let count = ui.animation_timeline_count();
    if count == 0 {
        return "auto".to_owned();
    }
    ui.animation_timeline_at(index % count).to_css_string()
}

/// The `animation-range-start` and `animation-range-end` of the animation at `index` of `style`,
/// serialized (`normal`, `contain 0%`, `cover 100%`, `20%`).
pub fn range_text(style: &StyleSnapshot, index: usize) -> (String, String) {
    use style_traits::ToCss;
    let ui = style.get_ui();
    let s = ui.animation_range_start_count().max(1);
    let e = ui.animation_range_end_count().max(1);
    (ui.animation_range_start_at(index % s).to_css_string(), ui.animation_range_end_at(index % e).to_css_string())
}

pub fn displays_none(style: &StyleSnapshot) -> bool {
    style.get_box().display.is_none()
}

/// The longhands `property` (a longhand, a shorthand or `all`) covers whose
/// computed value differs between `before` and `after`: the ones a
/// transition of `property` starts for.
pub fn changed_longhands<'a>(before: &StyleSnapshot, after: &StyleSnapshot, property: &'a str) -> Vec<&'a str> {
    changed_longhands_with(before, after, property, false)
}

pub fn changed_custom_properties(before: &StyleSnapshot, after: &StyleSnapshot, allow_discrete: bool) -> Vec<String> {
    let old = before.custom_properties();
    let new = after.custom_properties();
    let has_tainted = |props: &style::custom_properties::ComputedCustomProperties| {
        props
            .inherited
            .iter()
            .chain(props.non_inherited.iter())
            .any(|(_, v)| v.as_ref().is_some_and(|v| v.attr_tainted))
    };
    if old == new && !has_tainted(&old) && !has_tainted(&new) { return Vec::new(); }
    let mut names = FxHashSet::default();
    for (name, _) in old.inherited.iter().chain(old.non_inherited.iter()).chain(new.inherited.iter()).chain(new.non_inherited.iter()) {
        names.insert(name);
    }
    let mut changed: Vec<_> = names.into_iter().map(|name| format!("--{name}"))
        .filter(|name| !changed_longhands_with(before, after, name, allow_discrete).is_empty()).collect();
    changed.sort_unstable();
    changed
}

pub fn lists_transition(style: &StyleSnapshot, properties: &[String], name: &str) -> bool {
    use style::properties::PropertyDeclarationId;
    let Some(id) = crate::stylo::property_id(name) else { return false };
    let Err(property) = id.as_shorthand() else { return false };
    properties.iter().any(|item| {
        if item == "all" || item == name { return true; }
        let Some(listed) = crate::stylo::property_id(item) else { return false };
        match property {
            PropertyDeclarationId::Longhand(target) => {
                let target = target.to_physical(style.writing_mode);
                match listed.as_shorthand() {
                    Err(PropertyDeclarationId::Longhand(longhand)) => longhand.to_physical(style.writing_mode) == target,
                    Ok(shorthand) => shorthand.longhands().any(|longhand| longhand.to_physical(style.writing_mode) == target),
                    _ => false,
                }
            }
            _ => false,
        }
    })
}

/// [`changed_longhands`]; with `allow_discrete` (`transition-behavior:
/// allow-discrete`), values Stylo does not interpolate between count too.
pub fn changed_longhands_with<'a>(
    before: &StyleSnapshot,
    after: &StyleSnapshot,
    property: &'a str,
    allow_discrete: bool,
) -> Vec<&'a str> {
    use style::properties::animated_properties::AnimationValue;
    use style::properties::{PropertyDeclarationId, ShorthandId};
    use style::values::animated::Procedure;
    // Different, and values Stylo can animate between (`width: auto` to a
    // length starts none; properties Stylo animates discretely, `float` or
    // `display`, only with `allow_discrete`). Animated values exist for physical longhands
    // only: a logical one (`inline-size`) is mapped through the after-change
    // style's writing mode.
    let differs = |longhand: style::properties::LonghandId| {
        let physical = PropertyDeclarationId::Longhand(longhand.to_physical(after.writing_mode));
        let css_differs = crate::animation::transition_endpoint_css(physical, before)
            != crate::animation::transition_endpoint_css(physical, after);
        match (
            crate::animation::transition_endpoint_value(physical, before),
            crate::animation::transition_endpoint_value(physical, after),
        ) {
            // (A property Stylo animates discretely transitions only with `allow-discrete`,
            // as in Chromium, css-transitions-2 §2.1, even where its `Animate` succeeds; WPT
            // `*-no-interpolation`, `display-interpolation`.)
            // (One computed value at both ends whose serialization differs only by what it
            // resolves against: `currentcolor` (or `caret-color: auto`) when only `color`
            // changes. No transition of the longhands that follow `color`, as in Chrome; WPT
            // css-transitions `properties-value-001` 'color … / events'.)
            (Some(a), Some(b)) if a == b => false,
            (Some(a), Some(b))
                if css_differs || longhand == style::properties::LonghandId::ListStyleType =>
            {
                allow_discrete
                    || matches!(
                        longhand,
                        style::properties::LonghandId::BackgroundImage
                            | style::properties::LonghandId::ListStyleImage
                    )
                    || (longhand == style::properties::LonghandId::Overlay && property == "overlay")
                    || (!longhand.is_discrete_animatable()
                        && a.animate_with_size_policy(&b, Procedure::Interpolate { progress: 0.5 }, after.slow_clone_interpolate_size() == style::values::computed::InterpolateSize::AllowKeywords)
                            .is_ok_and(|v| !crate::animation::defers_matrix(&v)))
            }
            _ => false,
        }
    };
    let shorthand = if property == "all" {
        Some(ShorthandId::All)
    } else {
        match crate::stylo::property_id(property) {
            Some(id) => match id.as_shorthand() {
                Ok(shorthand) => Some(shorthand),
                Err(PropertyDeclarationId::Longhand(longhand)) => {
                    return if differs(longhand) { vec![longhand.name()] } else { Vec::new() };
                }
                Err(id @ PropertyDeclarationId::Custom(custom_name)) => {
                    let taint_differs = before.custom_properties().get_for_cssom(custom_name).map(|v| v.attr_tainted)
                        != after.custom_properties().get_for_cssom(custom_name).map(|v| v.attr_tainted);
                    if (taint_differs || AnimationValue::is_different_for(id, before, after))
                        && (allow_discrete || AnimationValue::from_computed_values(id, before)
                            .zip(AnimationValue::from_computed_values(id, after))
                            .is_some_and(|(from, to)| from.animate_with_size_policy(&to, Procedure::Interpolate { progress: 0.5 }, false).is_ok()))
                    {
                        return vec![property];
                    }
                    return Vec::new();
                }
            },
            None => return Vec::new(),
        }
    };
    let Some(shorthand) = shorthand else { return Vec::new() };
    shorthand.longhands()
        .filter(|id| shorthand != ShorthandId::All || !id.is_logical())
        .filter(|id| differs(*id))
        .map(|id| id.name())
        .collect()
}

/// Whether `longhand` (a longhand or custom property a transition runs) has another computed
/// value in `now` than in `end` (a running transition's after-change style): css-transitions-1 §3
/// cancels a running transition whose end value is no longer the after-change value when no new
/// transition replaces it. A logical longhand maps through `now`'s writing mode.
pub fn end_value_differs(end: &StyleSnapshot, now: &StyleSnapshot, longhand: &str) -> bool {
    use style::properties::PropertyDeclarationId;
    let Some(id) = crate::stylo::property_id(longhand) else { return false };
    let physical = match id.as_shorthand() {
        Err(PropertyDeclarationId::Longhand(id)) => PropertyDeclarationId::Longhand(id.to_physical(now.writing_mode)),
        Err(custom) => custom,
        Ok(_) => return false,
    };
    if let PropertyDeclarationId::Custom(custom_name) = physical {
        if end.custom_properties().get_for_cssom(custom_name).map(|v| v.attr_tainted)
            != now.custom_properties().get_for_cssom(custom_name).map(|v| v.attr_tainted)
        {
            return true;
        }
        if style::properties::animated_properties::AnimationValue::from_computed_values(physical, end)
            != style::properties::animated_properties::AnimationValue::from_computed_values(physical, now)
        {
            return true;
        }
    }
    crate::animation::transition_endpoint_css(physical, end) != crate::animation::transition_endpoint_css(physical, now)
}

/// The keyframes a transition of `longhand` runs between: its computed value
/// in `before` and in `after`, as declarations of the physical longhand
/// (`None` for a name Stylo does not know).
pub fn transition_keyframes(
    before: &StyleSnapshot,
    after: &StyleSnapshot,
    longhand: &str,
) -> Option<crate::animation::TextKeyframes> {
    use style::properties::PropertyDeclarationId;
    let id = crate::stylo::property_id(longhand)?;
    let physical = match id.as_shorthand().err()? {
        PropertyDeclarationId::Longhand(id) => PropertyDeclarationId::Longhand(id.to_physical(after.writing_mode)),
        custom => custom,
    };
    let value = |style: &StyleSnapshot| crate::animation::transition_endpoint_css(physical, style);
    let mut name = String::new();
    cssparser::serialize_identifier(match physical { PropertyDeclarationId::Longhand(id) => id.name(), _ => longhand }, &mut name).ok()?;
    let frame = |offset: f64, style: &StyleSnapshot| {
        let attr_tainted = matches!(
            physical,
            PropertyDeclarationId::Custom(custom_name)
                if style.custom_properties().get_for_cssom(custom_name).is_some_and(|v| v.attr_tainted)
        );
        crate::animation::TextKeyframe {
            offset,
            easing: None,
            composite: None,
            declarations: format!("{name}: {}", value(style)),
            attr_tainted,
        }
    };
    Some(crate::animation::TextKeyframes { frames: vec![frame(0.0, before), frame(1.0, after)] })
}

/// Whether `text` can declare one of the properties.
fn mentions(text: &str) -> bool {
    // (`timeline-trigger` too: a rule may declare only that, for another element's
    // `animation-trigger`.)
    // Property names and at-keywords are ASCII case-insensitive (`TIMELINE-TRIGGER: --t`).
    ["animation", "transition", "timeline-trigger", "trigger-scope"].iter().any(|word| contains_ignore_case(text, word))
}

/// Whether `text` contains `word` (lowercase ASCII), ignoring ASCII case.
/// pyro: by the positions of its first letter in either case (memchr), not every window: the
/// prefilter reads whole sheets (megabytes) each time the document's sheets change, and a window
/// compare per byte held a page with large sheets busy for seconds.
fn contains_ignore_case(text: &str, word: &str) -> bool {
    let (bytes, word) = (text.as_bytes(), word.as_bytes());
    let Some(&first) = word.first() else { return true };
    memchr::memchr2_iter(first, first.to_ascii_uppercase(), bytes)
        .any(|at| bytes.get(at..at + word.len()).is_some_and(|w| w.eq_ignore_ascii_case(word)))
}

fn next_tok<'i>(p: &mut Parser<'i>) -> Option<Token<'i>> {
    p.next_including_whitespace_and_comments().ok().cloned()
}

/// Consumes the contents of the block `t` opened, if it opened one.
fn skip_block(p: &mut Parser<'_>, t: &Token<'_>) {
    if matches!(t, Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock)
    {
        let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
            while n.next_including_whitespace_and_comments().is_ok() {}
            Ok(())
        });
    }
}

/// The rules of a rule list (`src` is the whole sheet: positions index it).
fn rule_list(p: &mut Parser<'_>, src: &str, viewport: &Viewport, containers: &[String], out: &mut TimingRules) {
    loop {
        let start = p.position().byte_index();
        let Some(first) = next_tok(p) else { return };
        let at = match &first {
            Token::WhiteSpace(_) | Token::Comment(_) | Token::CDO | Token::CDC => continue,
            Token::AtKeyword(name) => Some(name.to_ascii_lowercase()),
            _ => None,
        };
        // The prelude, up to the rule's block (an at-rule may end at `;`).
        let prelude_start = if at.is_some() { p.position().byte_index() } else { start };
        let mut prelude_end = prelude_start;
        let mut block = matches!(first, Token::CurlyBracketBlock);
        if !block {
            if at.is_none() {
                skip_block(p, &first);
            }
            loop {
                let before = p.position().byte_index();
                match next_tok(p) {
                    None => return,
                    Some(Token::CurlyBracketBlock) => {
                        prelude_end = before;
                        block = true;
                        break;
                    }
                    Some(Token::Semicolon) if at.is_some() => break,
                    Some(t) => skip_block(p, &t),
                }
            }
        }
        if !block {
            continue;
        }
        let prelude = src.get(prelude_start..prelude_end).unwrap_or("").trim();
        let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
            match at.as_deref() {
                Some("media") if crate::media::matches(prelude, viewport) => rule_list(n, src, viewport, containers, out),
                // (`@supports` only when its condition holds: a `not (animation-timeline: --x)` block
                // is not a rule of the page; the other conditional rules still count as applying.)
                Some("supports") if crate::stylo::supports_condition(prelude) => rule_list(n, src, viewport, containers, out),
                Some("container") => {
                    let mut next_containers = containers.to_vec();
                    next_containers.push(prelude.to_owned());
                    rule_list(n, src, viewport, &next_containers, out);
                }
                Some("layer" | "scope") => rule_list(n, src, viewport, containers, out),
                // pyro: only the names `@starting-style` defines count here (`@keyframes` inside it are
                // the document's, css-transitions-2 § 3.2); its style rules are the starting style's
                // alone, not the element's own rules.
                Some("starting-style") => {
                    let mut inner = TimingRules::default();
                    rule_list(n, src, viewport, containers, &mut inner);
                    out.keyframes.extend(inner.keyframes);
                    out.sheet_keyframes.extend(inner.sheet_keyframes);
                    for (name, longhands) in inner.keyframe_longhands {
                        out.keyframe_longhands.entry(name).or_default().extend(longhands);
                    }
                }
                Some("keyframes" | "-webkit-keyframes") => {
                    let name = prelude.trim_matches(|c| c == '"' || c == '\'');
                    if !name.is_empty() {
                        out.keyframes.insert(name.to_owned());
                        out.sheet_keyframes.push(name.to_owned());
                        let longhands = keyframe_longhands(n, src);
                        out.keyframe_longhands.entry(name.to_owned()).or_default().extend(longhands);
                    }
                }
                Some(_) => {}
                None => {
                    let body_start = n.position().byte_index();
                    while n.next_including_whitespace_and_comments().is_ok() {}
                    let body_end = n.position().byte_index();
                    let body = src.get(body_start..body_end).unwrap_or("");
                    if mentions(body) {
                        push_style_rule(prelude, body, viewport, containers, out);
                    }
                }
            }
            while n.next_including_whitespace_and_comments().is_ok() {}
            Ok(())
        });
    }
}

fn push_style_rule(prelude: &str, body: &str, viewport: &Viewport, containers: &[String], out: &mut TimingRules) {
    let declarations = declarations(body);
    if !declarations.is_empty() {
        // `::part()` selectors become rules of their own on the host.
        let mut plain = Vec::new();
        // `::before`/`::after` selectors too, by pseudo-element.
        let mut pseudos: [Vec<String>; 5] = Default::default();
        for selector in split_selectors(prelude) {
            if let Some((host, pseudo)) = pseudo_selector(selector) {
                pseudos[pseudo as usize].push(host);
                continue;
            }
            match part_selector(selector) {
                Some((host, part)) => {
                    if let Some(selectors) = crate::stylo::select::parse(&host) {
                        out.rules.push(Rule {
                            selectors,
                            declarations: declarations.clone(),
                            scope: None,
                            part,
                            pseudo: None,
                            shadow: Shadow::Own,
                            containers: containers.to_vec(),
                            longhand_mask: compute_longhand_mask(&declarations),
                        });
                    }
                }
                None => plain.push(selector),
            }
        }
        for (pseudo, hosts) in [
            PseudoElement::Before,
            PseudoElement::After,
            PseudoElement::Marker,
            PseudoElement::PickerSelect,
            PseudoElement::Backdrop,
        ]
        .into_iter()
        .zip(&pseudos)
        {
            let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
            push_selector_rules(out, &hosts, &declarations, Some(pseudo), containers);
        }
        push_selector_rules(out, &plain, &declarations, None, containers);
    }
    if !body.contains('{') {
        return;
    }
    // CSS Nesting: scan `body` for nested style rules (`&.foo { ... }`) and nested
    // conditional at-rules (`@media`, `@supports`, `@layer`, `@container`, `@scope`).
    let mut p = Parser::new(body);
    loop {
        let start = p.position().byte_index();
        let Some(first) = next_tok(&mut p) else { break };
        if matches!(first, Token::Semicolon) {
            continue;
        }
        let at = match &first {
            Token::AtKeyword(name) => Some(name.to_ascii_lowercase()),
            _ => None,
        };
        let prelude_start = if at.is_some() { p.position().byte_index() } else { start };
        let mut prelude_end = prelude_start;
        let mut block = matches!(first, Token::CurlyBracketBlock);
        if !block {
            if at.is_none() {
                skip_block(&mut p, &first);
            }
            loop {
                let before = p.position().byte_index();
                match next_tok(&mut p) {
                    None => return,
                    Some(Token::CurlyBracketBlock) => {
                        prelude_end = before;
                        block = true;
                        break;
                    }
                    Some(Token::Semicolon) => break,
                    Some(t) => skip_block(&mut p, &t),
                }
            }
        }
        if !block {
            continue;
        }
        let sub_prelude = body.get(prelude_start..prelude_end).unwrap_or("").trim();
        let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
            let inner_start = n.position().byte_index();
            while n.next_including_whitespace_and_comments().is_ok() {}
            let inner_end = n.position().byte_index();
            let inner_body = body.get(inner_start..inner_end).unwrap_or("");
            if mentions(inner_body) {
                match at.as_deref() {
                    Some("media") if crate::media::matches(sub_prelude, viewport) => {
                        push_style_rule(prelude, inner_body, viewport, containers, out);
                    }
                    Some("supports") if crate::stylo::supports_condition(sub_prelude) => {
                        push_style_rule(prelude, inner_body, viewport, containers, out);
                    }
                    Some("container") => {
                        let mut next_containers = containers.to_vec();
                        next_containers.push(sub_prelude.to_owned());
                        push_style_rule(prelude, inner_body, viewport, &next_containers, out);
                    }
                    Some("layer" | "scope") => {
                        push_style_rule(prelude, inner_body, viewport, containers, out);
                    }
                    Some(_) => {}
                    None => {
                        let parent_sel = if prelude.contains(',') {
                            format!(":is({prelude})")
                        } else {
                            prelude.to_owned()
                        };
                        let combined: Vec<String> = split_selectors(sub_prelude)
                            .into_iter()
                            .map(|s| {
                                let s = s.trim();
                                if s.contains('&') {
                                    s.replace('&', &parent_sel)
                                } else {
                                    format!("{parent_sel} {s}")
                                }
                            })
                            .collect();
                        push_style_rule(&combined.join(", "), inner_body, viewport, containers, out);
                    }
                }
            }
            Ok(())
        });
    }
}

/// The selectors of a selector list's text, split at its top-level commas.
fn split_selectors(prelude: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, c) in prelude.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&prelude[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&prelude[start..]);
    out
}

/// The longhands the keyframes of a `@keyframes` block declare (`p` is in
/// the block; `src` is the whole sheet).
fn keyframe_longhands(p: &mut Parser<'_>, src: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    loop {
        let Some(t) = next_tok(p) else { return out };
        if !matches!(t, Token::CurlyBracketBlock) {
            skip_block(p, &t);
            continue;
        }
        let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
            let start = n.position().byte_index();
            while n.next_including_whitespace_and_comments().is_ok() {}
            let body = src.get(start..n.position().byte_index()).unwrap_or("");
            for d in crate::style::parse_declarations(body) {
                if d.name.starts_with("--") {
                    out.push("--*");
                    continue;
                }
                let Some(id) = crate::stylo::property_id(&d.name.to_ascii_lowercase()) else { continue };
                match id.as_shorthand() {
                    Ok(shorthand) => out.extend(shorthand.longhands().map(|l| l.name())),
                    Err(style::properties::PropertyDeclarationId::Longhand(l)) => out.push(l.name()),
                    Err(_) => {}
                }
            }
            Ok(())
        });
    }
}

/// The animation and transition declarations of a declaration block, as
/// longhands in source order. Invalid ones are dropped; one with `var()`
/// waits for an element to be resolved for ([`Value::Pending`]).
fn declarations(body: &str) -> Vec<Declared> {
    let mut out = Vec::new();
    for d in crate::style::parse_declarations(body) {
        let name = d.name.to_ascii_lowercase();
        let name = name.strip_prefix("-webkit-").unwrap_or(&name);
        let Some(longhands) = longhands_of(name) else { continue };
        let value = d.value.trim();
        if has_var(value) {
            let property = longhands[0].name();
            let property = if longhands.len() > 1 { shorthand_name(longhands) } else { property };
            let text: Rc<str> = Rc::from(value);
            out.extend(longhands.iter().map(|l| (*l, Value::Pending { property, text: text.clone() }, d.important)));
            continue;
        }
        if let Some(values) = parse_property(name, value) {
            out.extend(values.into_iter().map(|(l, v)| (l, v, d.important)));
        }
    }
    out
}

fn shorthand_name(longhands: &[Longhand]) -> &'static str {
    match longhands[0] {
        Longhand::AnimationName => "animation",
        Longhand::TimelineTriggerName => "timeline-trigger",
        Longhand::TimelineTriggerActivationRangeStart => "timeline-trigger-activation-range",
        Longhand::TimelineTriggerActiveRangeStart => "timeline-trigger-active-range",
        _ => "transition",
    }
}

/// Whether a value needs substituting first (`var()`, ASCII case-insensitive).
fn has_var(value: &str) -> bool {
    value.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"var("))
}

/// `property: value` parsed as the cascade parses it: each longhand it sets
/// with its value; `None` when Stylo rejects it.
fn parse_property(property: &str, value: &str) -> Option<Vec<(Longhand, Value)>> {
    use style::properties::{CSSWideKeyword, PropertyDeclaration};
    let longhands = longhands_of(property)?;
    let block = crate::stylo::declarations::parse_single_declaration(property, value)?;
    let mut out = Vec::with_capacity(longhands.len());
    for longhand in longhands {
        let decl = block.declarations().iter().find(|d| d.id().name() == longhand.name())?;
        let value = match decl {
            PropertyDeclaration::CSSWideKeyword(w) => match w.keyword {
                CSSWideKeyword::Inherit => Value::Inherit,
                _ => Value::Initial,
            },
            PropertyDeclaration::WithVariables(_) => Value::ElementStyle,
            PropertyDeclaration::AnimationDuration(list) => time_list(list.0.iter().map(|duration| {
                use style::values::generics::animation::AnimationDuration;
                match duration {
                    AnimationDuration::Time(time) => computed_time_item(*longhand, time),
                    AnimationDuration::Auto => Some("auto".to_owned()),
                }
            })),
            PropertyDeclaration::AnimationDelay(list) => time_list(list.0.iter().map(|t| computed_time_item(*longhand, t))),
            PropertyDeclaration::TransitionDelay(list) => time_list(list.0.iter().map(|t| computed_time_item(*longhand, t))),
            PropertyDeclaration::TransitionDuration(list) => time_list(list.0.iter().map(|t| computed_time_item(*longhand, t))),
            PropertyDeclaration::AnimationName(list) => Value::List(list.0.iter().map(style_traits::ToCss::to_css_string).collect()),
            PropertyDeclaration::AnimationIterationCount(list) => time_list(list.0.iter().map(|count| {
                use style::values::specified::AnimationIterationCount;
                use style_traits::ToCss;
                match count {
                    AnimationIterationCount::Infinite => Some("infinite".to_owned()),
                    AnimationIterationCount::Number(n) => {
                        n.0.resolve().map(|v| style::values::computed::AnimationIterationCount(v).to_css_string())
                    }
                }
            })),
            PropertyDeclaration::AnimationTimingFunction(list) => time_list(list.0.iter().map(easing_text)),
            PropertyDeclaration::TransitionTimingFunction(list) => time_list(list.0.iter().map(easing_text)),
            other => {
                let mut css = String::new();
                other.to_css(&mut css).ok()?;
                Value::List(split_commas(&css).into_iter().map(|item| computed_item(*longhand, item.trim())).collect())
            }
        };
        out.push((*longhand, value));
    }
    Some(out)
}

/// A specified easing as its computed value serializes (`step-start` is
/// `steps(1, start)`, `steps(4, end)` is `steps(4)`), at full precision
/// ([`easing_sample_text`]).
fn easing_text(easing: &style::values::specified::TimingFunction) -> Option<String> {
    use style::values::generics::easing::TimingFunction as F;
    if let F::Steps(steps, _) = easing {
        if steps.resolve().is_none() {
            return None;
        }
    }
    Some(easing_sample_text(&easing.to_computed_value_without_context()))
}

/// pyro: a computed easing as the text the timing lists carry and the samplers parse back: a
/// `cubic-bezier()`'s numbers at full `f32` precision. Its CSS serialization keeps six significant
/// digits, and the curve read back from that text misses its point: the interpolation tests' easing
/// for 0.3 (`cubic-bezier(0, 0.23333333333333334, 1, 0.23333333333333334)` at the halfway time) gave
/// 0.29999975 through `0.233333`, so `black` to `orange` sampled `rgb(76.49994, 49.49996, 0)` and its
/// legacy channels rounded down to `rgb(76, 49, 0)`; Chromium samples the curve it parsed (0.3:
/// `rgb(77, 50, 0)`). [`shown_easing`] gives the serialized text back for `getComputedStyle` and script.
pub fn easing_sample_text(easing: &style::values::computed::TimingFunction) -> String {
    use style::values::generics::easing::TimingFunction as F;
    use style_traits::ToCss;
    match easing {
        F::CubicBezier { x1, y1, x2, y2 } => format!("cubic-bezier({x1}, {y1}, {x2}, {y2})"),
        other => other.to_css_string(),
    }
}

/// An easing of the timing lists ([`easing_sample_text`]) as it serializes (`getComputedStyle`,
/// `getTiming().easing`): a `cubic-bezier()`'s numbers to six significant digits.
pub fn shown_easing(easing: &str) -> String {
    use style_traits::ToCss;
    if !easing.starts_with("cubic-bezier(") {
        return easing.to_owned();
    }
    crate::animation::easing_function(easing).map_or_else(|| easing.to_owned(), |f| f.to_css_string())
}

fn time_list(items: impl Iterator<Item = Option<String>>) -> Value {
    items.collect::<Option<Vec<_>>>().map_or(Value::ElementStyle, Value::List)
}

fn computed_time_item(longhand: Longhand, time: &style::values::specified::Time) -> Option<String> {
    use style_traits::ToCss;
    if time.is_calc() {
        return time.calc_seconds_without_context().map(|seconds| format!("{seconds}s"));
    }
    Some(computed_item(longhand, &time.to_css_string()))
}

/// One specified item (Stylo's serialization) as its computed value: times
/// in seconds (full precision), `calc()` of one value unwrapped, an
/// `auto` animation duration `0s`.
fn computed_item(longhand: Longhand, item: &str) -> String {
    let lower = item.to_ascii_lowercase();
    let inner = lower.strip_prefix("calc(").and_then(|v| v.strip_suffix(')')).map(str::trim).unwrap_or(&lower);
    match longhand {
        // (`auto` is kept: a scroll-driven animation's duration fills its range; `shown` and the
        // time-based timing read it as 0s.)
        Longhand::AnimationDuration if inner == "auto" => "auto".to_owned(),
        Longhand::AnimationDuration
        | Longhand::AnimationDelay
        | Longhand::TransitionDuration
        | Longhand::TransitionDelay => match time_ms(inner) {
            Some(ms) => format!("{}s", ms / 1000.0),
            None => inner.to_owned(),
        },
        Longhand::AnimationIterationCount => inner.to_owned(),
        // Custom property names and unknown properties keep their case.
        Longhand::TransitionProperty => item.to_owned(),
        // (Trigger names are case-sensitive identifiers.)
        l if l.is_trigger() => item.to_owned(),
        _ => lower,
    }
}

/// Splits a value at its top-level commas.
fn split_commas(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut p = Parser::new(value);
    let mut start = 0;
    loop {
        let before = p.position().byte_index();
        match next_tok(&mut p) {
            None => break,
            Some(Token::Comma) => {
                out.push(&value[start..before]);
                start = p.position().byte_index();
            }
            Some(t) => skip_block(&mut p, &t),
        }
    }
    out.push(&value[start..]);
    out
}

const DIRECTIONS: [&str; 4] = ["normal", "reverse", "alternate", "alternate-reverse"];
const FILLS: [&str; 4] = ["none", "forwards", "backwards", "both"];
const COMPOSITIONS: [&str; 3] = ["replace", "add", "accumulate"];

/// A `<time>` in milliseconds.
fn time_ms(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Some(ms) = text.strip_suffix("ms") {
        return ms.trim().parse().ok();
    }
    text.strip_suffix('s').and_then(|s| s.trim().parse::<f64>().ok()).map(|s| s * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lists `property: value` declares, by longhand name.
    fn declared(property: &str, value: &str) -> Vec<(&'static str, Vec<String>)> {
        parse_property(property, value)
            .unwrap()
            .into_iter()
            .map(|(l, v)| match v {
                Value::List(list) => (l.name(), list),
                other => panic!("{} is {other:?}", l.name()),
            })
            .collect()
    }

    fn one<'a>(lists: &'a [(&'static str, Vec<String>)], name: &str) -> &'a str {
        let (_, list) = lists.iter().find(|(n, _)| *n == name).unwrap();
        assert_eq!(list.len(), 1, "{name}");
        &list[0]
    }

    #[test]
    fn time_serialization_uses_six_significant_digits() {
        for (value, expected) in [
            (0.00001, "1e-05s"),
            (999999.0, "999999s"),
            (999999.9, "1e+06s"),
            (1.2345678e19, "1.23457e+19s"),
            (-1.2345678e21, "-1.23457e+21s"),
        ] {
            assert_eq!(serialize_seconds(value), expected);
        }
    }

    #[test]
    fn part_selectors_split_into_host_and_names() {
        assert_eq!(split_selectors("#a::part(x), :is(b, c) d"), vec!["#a::part(x)", " :is(b, c) d"]);
        assert_eq!(part_selector("#shadow::part(target)"), Some(("#shadow".to_owned(), vec!["target".to_owned()])));
        assert_eq!(part_selector("::part(a b)"), Some(("*".to_owned(), vec!["a".to_owned(), "b".to_owned()])));
        assert_eq!(part_selector("x::part(a):hover"), None);
        assert_eq!(part_selector("div > p"), None);
    }

    #[test]
    fn declarations_parse_as_the_cascade_parses_them() {
        let a = declared("animation", "anim 100s -99.9s 2");
        assert_eq!(
            [
                one(&a, "animation-name"),
                one(&a, "animation-duration"),
                one(&a, "animation-delay"),
                one(&a, "animation-iteration-count")
            ],
            ["anim", "100s", "-99.9s", "2"]
        );
        let a = declared("animation", "1ms ease-in infinite alternate both spin");
        assert_eq!(
            [one(&a, "animation-name"), one(&a, "animation-duration"), one(&a, "animation-iteration-count")],
            ["spin", "0.001s", "infinite"]
        );
        // A keyword given already names the animation.
        assert_eq!(one(&declared("animation", "ease ease 1s"), "animation-name"), "ease");
        let a = declared("animation", "spin 1s steps(2, jump-end) -0.5s 3 reverse both paused");
        assert_eq!(
            [
                one(&a, "animation-timing-function"),
                one(&a, "animation-direction"),
                one(&a, "animation-fill-mode"),
                one(&a, "animation-play-state")
            ],
            ["steps(2)", "reverse", "both", "paused"]
        );
        let t = declared("transition", "width 1ms cubic-bezier(0, 0, 1, 1) 2s");
        assert_eq!(
            [
                one(&t, "transition-property"),
                one(&t, "transition-duration"),
                one(&t, "transition-timing-function"),
                one(&t, "transition-delay")
            ],
            ["width", "0.001s", "cubic-bezier(0, 0, 1, 1)", "2s"]
        );
        assert_eq!(
            one(&declared("transition", "clip-path 20s allow-discrete"), "transition-behavior"),
            "allow-discrete"
        );
        assert_eq!(one(&declared("transition", ".3s"), "transition-property"), "all");
        // Computed easings and times; names keep their case.
        let e = declared("transition-timing-function", "step-start, step-end, cubic-bezier(.4,0,.2,1), EASE-IN");
        assert_eq!(e[0].1, ["steps(1, start)", "steps(1)", "cubic-bezier(0.4, 0, 0.2, 1)", "ease-in"]);
        // A bezier's numbers at full precision for the samplers, six digits where shown.
        let b = declared("animation-timing-function", "cubic-bezier(0, 0.23333333333333334, 1, 0.23333333333333334)");
        assert_eq!(b[0].1, ["cubic-bezier(0, 0.23333333, 1, 0.23333333)"]);
        assert_eq!(shown(Longhand::AnimationTimingFunction, &b[0].1[0]), "cubic-bezier(0, 0.233333, 1, 0.233333)");
        assert_eq!(shown_easing("steps(1, start)"), "steps(1, start)");
        assert_eq!(declared("transition-duration", "calc(1s + 100ms), 150ms")[0].1, ["1.1s", "0.15s"]);
        assert_eq!(declared("animation-name", "Spin, \"a b\", none")[0].1, ["Spin", r"a\ b", "none"]);
        assert_eq!(declared("transition-property", "OPACITY, --Foo")[0].1, ["opacity", "--Foo"]);
        // Invalid declarations are dropped; CSS-wide keywords apply.
        assert!(parse_property("transition-duration", "-1s").is_none());
        assert!(parse_property("animation-iteration-count", "-1").is_none());
        let inherit = parse_property("transition", "inherit").unwrap();
        assert_eq!(inherit.len(), 5);
        assert!(inherit.iter().all(|(_, v)| *v == Value::Inherit));
        assert!(parse_property("transition-delay", "unset").unwrap().iter().all(|(_, v)| *v == Value::Initial));
        assert_eq!(split_commas("a 1s, b steps(2, end) 2s"), ["a 1s", " b steps(2, end) 2s"]);
        assert_eq!(time_ms("-99.9s"), Some(-99900.0));
        assert_eq!(time_ms("30ms"), Some(30.0));
        assert_eq!(time_ms("auto"), None);
    }

    #[test]
    fn var_declarations_wait_for_an_element() {
        let d = declarations("transition: opacity var(--d); transition-timing-function: var(--e, ease-in); color: red");
        assert_eq!(d.len(), 6);
        assert!(matches!(&d[0].1, Value::Pending { property: "transition", .. }));
        assert!(matches!(&d[5].1, Value::Pending { property: "transition-timing-function", .. }));
        let rules = TimingRules::default();
        let resolved = rules.substitute("transition-timing-function", "var(--e, ease-in)", None).unwrap();
        assert_eq!(resolved[0].1, Value::List(vec!["ease-in".into()]));
        // Invalid at computed-value time: no value, no fallback.
        assert!(rules.substitute("transition-duration", "var(--d)", None).is_none());
    }

    #[test]
    fn shorthands_serialize_as_chromium_computes_them() {
        let mut lists = TimingLists::default();
        assert_eq!(transition_shorthand(&lists), "all");
        assert_eq!(animation_shorthand(&lists), "none");
        let set = |lists: &mut TimingLists, l: Longhand, v: &[&str]| {
            lists.0[l as usize] = Some(v.iter().map(|s| s.to_string()).collect());
        };
        set(&mut lists, Longhand::TransitionProperty, &["opacity", "transform", "color"]);
        set(&mut lists, Longhand::TransitionDuration, &["1s", "2s"]);
        assert_eq!(transition_shorthand(&lists), "opacity 1s, transform 2s, color 1s");
        let mut lists = TimingLists::default();
        set(&mut lists, Longhand::TransitionDelay, &["-0.5s"]);
        assert_eq!(transition_shorthand(&lists), "0s -0.5s");
        set(&mut lists, Longhand::TransitionTimingFunction, &["cubic-bezier(0.4, 0, 0.2, 1)"]);
        set(&mut lists, Longhand::TransitionBehavior, &["allow-discrete"]);
        assert_eq!(transition_shorthand(&lists), "0s cubic-bezier(0.4, 0, 0.2, 1) -0.5s allow-discrete");
        let mut lists = TimingLists::default();
        set(&mut lists, Longhand::AnimationName, &["a", "b"]);
        set(&mut lists, Longhand::AnimationDuration, &["1s", "2s"]);
        set(&mut lists, Longhand::AnimationDelay, &["0s", "0.5s"]);
        set(&mut lists, Longhand::AnimationIterationCount, &["infinite"]);
        assert_eq!(animation_shorthand(&lists), "1s infinite a, 2s 0.5s infinite b");
        assert_eq!(shown(Longhand::TransitionDuration, "0.150000001s"), "0.15s");
        assert_eq!(declared("animation-name", r#""INITIAL", "none", none"#)[0].1, [r#""INITIAL""#, r#""none""#, "none"]);
    }
}

/// Whether `id`'s `style` attribute mentions `word` (`animation`, `transition`).
fn inline_declares(dom: &Dom, id: NodeId, word: &str) -> bool {
    dom.element(id)
        .ok()
        .and_then(|e| e.attr_local(&markup5ever::local_name!("style")))
        .is_some_and(|s| contains_ignore_case(s, word))
}

/// Whether `idx`'s `style` attribute mentions `word` (`animation`, `transition`).
fn inline_declares_idx(dom: &Dom, idx: u32, word: &str) -> bool {
    dom.n(idx)
        .element()
        .and_then(|e| e.attr_local(&markup5ever::local_name!("style")))
        .is_some_and(|s| contains_ignore_case(s, word))
}

#[cfg(test)]
mod prefilter_tests {
    /// The prefilter finds a word in any ASCII case, at either end, and nothing past the end.
    #[test]
    fn contains_ignore_case_finds_every_spelling() {
        use super::contains_ignore_case as has;
        assert!(has("a { ANIMATION: x }", "animation"));
        assert!(has("Transition", "transition"));
        assert!(has("x timeline-TRIGGER", "timeline-trigger"));
        assert!(!has("a { anima", "animation"));
        assert!(!has("", "keyframes"));
        assert!(has(&format!("{}@KeyFrames", " ".repeat(1 << 20)), "keyframes"));
    }
}
