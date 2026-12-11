//! pyro: CSS counters and quotes in generated content (CSS Lists 3 4, CSS 2.1 12.3-12.4).
//!
//! Before construction, a walk over the document in tree order applies each box's
//! `counter-reset`, `counter-increment` and `counter-set` (in that order, as Gecko does; a list
//! item increments `list-item` too) and evaluates the `content` of every `::before` and `::after`
//! that generates a box: its strings, `counter()` and `counters()` in their counter styles, and
//! `open-quote`/`close-quote` at the document's quote depth. The texts land in
//! `BaseDocument::generated_text`, which pseudo-element construction reads
//! (`construct::flush_pseudo_elements`); an owner whose texts changed is damaged so that its box
//! is built again.
//!
//! A counter is visible to the element that instantiates it, its descendants and its following
//! siblings with theirs, so it ends with the parent of the element that made it. The walk runs
//! only once a style traversal kept a `::before`/`::after` whose content reads counters or quotes
//! (`BaseDocument::generated_counters`, sticky), and only for a resolve with damage somewhere.

use blitz_traits::node_id::NodeId;
use std::collections::HashMap;
use style::{
    counter_style::{CounterStyle, Symbol, SymbolsType},
    properties::{style_structs, ComputedValues},
    selector_parser::PseudoElement,
    servo_arc::Arc,
    url::ComputedUrl,
    values::computed::{Content, ContentItem, Display, Image},
    values::specified::list::Quotes,
    Atom,
};
use stylo_taffy::CopyStyleGetters;

use crate::{
    net::{ImageHandler, ResourceHandler},
    node::SpecialElementData,
    util::ImageType,
    BaseDocument, NodeData,
};

/// What counters and quotes read of an element's styles: its own and its `::before`/`::after`
/// styles' counter properties and `content`, `display` and `quotes`. An element whose inputs a
/// restyle left equal changes no counter or quote, so the next evaluation can be skipped
/// (`BaseDocument::counters_dirty`). And whether the element contains style (`contain`,
/// `content-visibility`, an anchored container: it scopes the counters and quotes of its subtree,
/// CSS Contain 2 § 3.3), which a change of `contain` alone toggles.
pub(crate) struct CounterInputs(
    [Option<(Arc<style_structs::Counters>, Display, Arc<style_structs::List>)>; 3],
    bool,
);

impl CounterInputs {
    pub(crate) fn of(styles: &style::data::ElementStyles) -> Self {
        let inputs = |style: Option<&Arc<ComputedValues>>| {
            style.map(|style| (style.clone_counters(), style.clone_display(), style.clone_list()))
        };
        let pseudo = |pseudo: PseudoElement| match styles.pseudos.is_empty() {
            true => None,
            false => inputs(styles.pseudos.get(&pseudo)),
        };
        let style_contained = styles.primary.as_ref().is_some_and(|style| {
            contains_style_of(style.get_box())
        });
        Self([inputs(styles.primary.as_ref()), pseudo(PseudoElement::Before), pseudo(PseudoElement::After)], style_contained)
    }
}

impl PartialEq for CounterInputs {
    fn eq(&self, other: &Self) -> bool {
        self.1 == other.1 && self.0.iter().zip(&other.0).all(|pair| match pair {
            (None, None) => true,
            (Some(a), Some(b)) => {
                (Arc::ptr_eq(&a.0, &b.0) || a.0 == b.0)
                    && a.1 == b.1
                    && (Arc::ptr_eq(&a.2, &b.2) || a.2.quotes == b.2.quotes)
            }
            _ => false,
        })
    }
}

/// A piece of generated content: text, or an image (its absolute URL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    Text(String),
    /// An image's URL and its pixels per CSS px (an `image-set()` option's resolution, as the
    /// bits of an `f32`: pieces are compared), and how it is requested: its `url()` modifiers and
    /// the style sheet it was written in as referrer (`net::url_fetch_options`).
    Image(String, u32, blitz_traits::net::FetchOptions),
}

/// The generated content of an element's `::after` (0) and `::before` (1), the pseudo-element
/// indices of `Node::pe_by_index`.
pub(crate) type GeneratedText = [Option<Vec<Piece>>; 2];

/// Whether `contain`, `content-visibility` or `container-type` give this box style containment, which
/// scopes the counters and quotes of its subtree (CSS Contain 2 § 3.3). A size or inline-size query
/// container has it too (CSS Conditional 5 § 3.1 `container-type`: layout, style and size containment;
/// WPT css-conditional `container-queries/container-type-containment`), as an anchored one does.
pub(crate) fn contains_style_of(b: &style_structs::Box) -> bool {
    use style::values::specified::{box_::Contain, ContainerType};
    b.used_containment().contains(Contain::STYLE)
        || b.container_type.intersects(ContainerType::SIZE | ContainerType::INLINE_SIZE | ContainerType::ANCHORED)
}

/// Whether `content` in this style reads a counter or a quote.
pub(crate) fn reads_counters(style: &ComputedValues) -> bool {
    match &style.get_counters().content {
        Content::Items(items) => items.items.iter().any(|item| {
            matches!(
                item,
                ContentItem::Counter(..)
                    | ContentItem::Counters(..)
                    | ContentItem::OpenQuote
                    | ContentItem::CloseQuote
                    | ContentItem::NoOpenQuote
                    | ContentItem::NoCloseQuote
            )
        }),
        _ => false,
    }
}

/// Whether a pseudo-element with this style generates a box.
fn generates(style: &ComputedValues) -> bool {
    !matches!(style.get_counters().content, Content::Normal | Content::None) && style.clone_display() != Display::None
}

/// The content a pseudo-element generates, evaluated on its own (counters are 0 and quotes at
/// depth 0): what it is when no counter or quote is in the document.
pub(crate) fn plain_content(doc: &BaseDocument, style: &ComputedValues, owner: NodeId) -> Option<Vec<Piece>> {
    Walk::default().content(doc, style, owner)
}

/// A counter instance: its value, and the element whose subtree it ends with (the parent of the
/// element that instantiated it).
struct Instance {
    value: i32,
    scope: NodeId,
    /// pyro: whether the following siblings of the box that made it see it (its scope is then
    /// that box's parent; otherwise the box itself).
    sibling: bool,
    /// pyro: the `list-item` counter of a reversed `ol` (`reversed` attribute): its list items
    /// count down (an implicit `list-item` increment of -1; HTML § 4.4.5, CSS Lists 3 § 4.5).
    reversed: bool,
    /// pyro: an implicit `list-item` counter created by an HTML list owner (`div`, etc.) for
    /// orphan `<li>` children; omitted from `counters()` when an explicit list is nested inside.
    implicit_owner: bool,
}

/// pyro: the scope of counters a `::before` or `::after` makes for itself alone (an id no node
/// has).
fn pseudo_scope() -> NodeId {
    NodeId::from_u64(u64::MAX)
}

#[derive(Default)]
struct Walk {
    counters: HashMap<Atom, Vec<Instance>>,
    /// Each instance made, in order, by name: popped as their scopes end.
    made: Vec<(NodeId, Atom)>,
    quote_depth: usize,
    texts: HashMap<NodeId, GeneratedText>,
    /// pyro: the generated content of each `[interestfor]::interest-button`, keyed by originating element.
    interest_texts: HashMap<NodeId, Vec<Piece>>,
    /// pyro: the language `quotes: auto` takes its quotes from: the language of the parent of
    /// the originating element (WPT `quotes-030`: a `<q lang>` quotes as its parent does).
    quote_lang: Option<String>,
    /// pyro: the `list-item` counter value of each list item box after its counter properties,
    /// its marker's number (`layout::list`): elements by id, `::before` (true) and `::after`
    /// boxes by their originating element.
    items: HashMap<NodeId, i32>,
    pseudo_items: HashMap<(NodeId, bool), i32>,
    /// pyro: the text of each list item's `::marker` content that reads counters
    /// (`BaseDocument::marker_texts`).
    marker_texts: HashMap<NodeId, String>,
    /// pyro: the alternative text (`content: ... / counter(x)`, CSS Content 3 § 2.1) of each
    /// `::before` (true) and `::after` (false) whose alternative text reads a counter, by
    /// originating element (`BaseDocument::generated_alt_text`).
    alts: HashMap<(NodeId, bool), String>,
    /// pyro: for each enclosing element of style containment (innermost last), how many
    /// instances of each counter there were when its subtree began: an increment or set in the
    /// subtree of a counter made outside it makes a new counter instead (CSS Contain 2 § 3.3).
    barriers: Vec<HashMap<Atom, usize>>,
    /// pyro: nesting depth of HTML list containers (`ol`, `ul`, `menu`, `dir`) for HTML § 4.4.8
    /// `list owner` scoping.
    html_list_depth: usize,
}

impl Walk {
    /// `counter-reset` on a box whose parent is `scope` (`own`: the box itself). CSS Lists 3
    /// §4.4.1 "inheriting counters", as Chromium and WebKit have it: the new counter replaces one
    /// a previous sibling made; when the parent already has a counter of that name (from an
    /// ancestor), the siblings after the box keep that one and the new counter is the box's and
    /// its descendants' alone (it ends with the box); otherwise the siblings after it inherit it
    /// (it ends with the parent).
    ///
    /// `legacy`: the `list-item` counter an HTML list (`ol`, `ul`, `menu`, `dir`) resets is scoped
    /// as CSS 2.1 had it, its following siblings inheriting it whatever the parent has (WPT
    /// `counter-list-item-2`: items after a list nested in a list continue the nested one).
    fn reset(&mut self, name: &Atom, value: i32, scope: NodeId, own: NodeId, legacy: bool) {
        let stack = self.counters.entry(name.clone()).or_default();
        match stack.last_mut() {
            Some(innermost) if innermost.scope == scope && innermost.sibling => {
                innermost.value = value;
                innermost.reversed = false;
            }
            Some(_) if !legacy => {
                stack.push(Instance { value, scope: own, sibling: false, reversed: false, implicit_owner: false });
                self.made.push((own, name.clone()));
            }
            _ => {
                stack.push(Instance { value, scope, sibling: true, reversed: false, implicit_owner: false });
                self.made.push((scope, name.clone()));
            }
        }
    }

    /// pyro: the innermost counter `name` for `counter()` and `counters()`, instantiated at 0 on the
    /// box when there is none. Unlike [`Self::innermost`], it reads a counter made outside an
    /// enclosing style containment as it is.
    fn read(&mut self, name: &Atom, scope: NodeId, own: NodeId) -> &mut Instance {
        if self.counters.get(name).is_none_or(|stack| stack.is_empty()) {
            self.reset(name, 0, scope, own, false);
        }
        self.counters.get_mut(name).unwrap().last_mut().unwrap()
    }

    /// The innermost counter `name`, instantiated at 0 on the box when there is none.
    fn innermost(&mut self, name: &Atom, scope: NodeId, own: NodeId) -> &mut Instance {
        let len = self.counters.get(name).map_or(0, |stack| stack.len());
        let outside = self.barriers.last().map(|base| base.get(name).copied().unwrap_or(0));
        if len == 0 {
            self.reset(name, 0, scope, own, false);
        } else if outside.is_some_and(|base| len <= base) {
            // pyro: style containment: the counter is the outer one; a new one starts at 0.
            self.counters.get_mut(name).unwrap().push(Instance { value: 0, scope, sibling: true, reversed: false, implicit_owner: false });
            self.made.push((scope, name.clone()));
        }
        self.counters.get_mut(name).unwrap().last_mut().unwrap()
    }

    /// The counter properties of a box (an element, `own`, or a pseudo-element) whose parent is
    /// `scope`; `list` for an HTML list element (see [`Walk::reset`]).
    fn apply(&mut self, style: &ComputedValues, scope: NodeId, own: NodeId, list_item: bool, list: bool) {
        let counters = style.get_counters();
        let list_item_name = Atom::from("list-item");
        for pair in counters.counter_reset.iter() {
            let _ = list;
            self.reset(&pair.name.0, pair.value, scope, own, false);
        }
        // pyro: an increment past the integer range leaves the counter as it was (Blink's
        // `CalculateCounterValue`).
        let add = |value: i32, by: i32| value.checked_add(by).unwrap_or(value);
        let mut increments_list_item = false;
        for pair in counters.counter_increment.iter() {
            increments_list_item |= pair.name.0 == list_item_name;
            let instance = self.innermost(&pair.name.0, scope, own);
            instance.value = add(instance.value, pair.value);
        }
        if list_item && !increments_list_item {
            let instance = self.innermost(&list_item_name, scope, own);
            let by = if instance.reversed { -1 } else { 1 };
            instance.value = add(instance.value, by);
        }
        for pair in counters.counter_set.iter() {
            self.innermost(&pair.name.0, scope, own).value = pair.value;
        }
    }

    /// pyro: the value of the innermost `list-item` counter.
    fn list_item(&mut self, scope: NodeId, own: NodeId) -> i32 {
        self.innermost(&Atom::from("list-item"), scope, own).value
    }

    /// The counters the children of `parent` made end with it.
    fn leave(&mut self, parent: NodeId) {
        while self.made.last().is_some_and(|(scope, _)| *scope == parent) {
            let (_, name) = self.made.pop().unwrap();
            if let Some(stack) = self.counters.get_mut(&name) {
                stack.pop();
            }
        }
    }

    /// pyro: the alternative text after the `/` of a pseudo-element's `content` when it reads a
    /// counter, evaluated at the counter state of the pseudo-element (CSS Content 3 § 2.1: the
    /// alternative text is what assistive technology gets in place of the content, accname's
    /// "name from content" step 2F.ii). `None` when there is none, when it reads no counter (the
    /// computed style's strings are then the whole text) or when it has a quote or image (not
    /// valid there).
    fn alt_content(&mut self, doc: &BaseDocument, style: &ComputedValues, owner: NodeId) -> Option<String> {
        let Content::Items(items) = &style.get_counters().content else {
            return None;
        };
        let alt = items.items.get(items.alt_start..)?;
        if !alt.iter().any(|item| matches!(item, ContentItem::Counter(..) | ContentItem::Counters(..))) {
            return None;
        }
        let lookup = Lookup::new(doc, owner);
        let mut text = String::new();
        for item in alt {
            match item {
                ContentItem::String(string) => text.push_str(string),
                ContentItem::Counter(name, counter_style) => {
                    let value = self.read(&name.0, owner, pseudo_scope()).value;
                    text.push_str(&format_in(Some(&lookup), value, counter_style));
                }
                ContentItem::Counters(name, separator, counter_style) => {
                    self.read(&name.0, owner, pseudo_scope());
                    for (index, instance) in self.counters[&name.0].iter().enumerate() {
                        if index > 0 {
                            text.push_str(separator);
                        }
                        text.push_str(&format_in(Some(&lookup), instance.value, counter_style));
                    }
                }
                _ => return None,
            }
        }
        Some(text)
    }

    /// The content of a pseudo-element whose originating element is `owner`: its text (strings,
    /// counters and quotes, joined) and images, in order.
    fn content(&mut self, doc: &BaseDocument, style: &ComputedValues, owner: NodeId) -> Option<Vec<Piece>> {
        let Content::Items(items) = &style.get_counters().content else {
            return None;
        };
        let mut pieces: Vec<Piece> = Vec::new();
        fn push(pieces: &mut Vec<Piece>, text: &str) {
            match pieces.last_mut() {
                Some(Piece::Text(last)) => last.push_str(text),
                _ => pieces.push(Piece::Text(text.to_string())),
            }
        }
        let lookup = Lookup::new(doc, owner);
        for item in &items.items[0..items.alt_start] {
            match item {
                ContentItem::String(string) => push(&mut pieces, string),
                ContentItem::Counter(name, counter_style) => {
                    let value = self.read(&name.0, owner, pseudo_scope()).value;
                    push(&mut pieces, &format_in(Some(&lookup), value, counter_style));
                }
                ContentItem::Counters(name, separator, counter_style) => {
                    self.read(&name.0, owner, pseudo_scope());
                    let stack = &self.counters[&name.0];
                    let has_explicit = stack.iter().any(|i| !i.implicit_owner);
                    let mut text = String::new();
                    for (index, instance) in stack.iter().filter(|i| !has_explicit || !i.implicit_owner).enumerate() {
                        if index > 0 {
                            text.push_str(separator);
                        }
                        text.push_str(&format_in(Some(&lookup), instance.value, counter_style));
                    }
                    push(&mut pieces, &text);
                }
                ContentItem::OpenQuote => {
                    let open = quote(style, self.quote_depth, self.quote_lang.as_deref()).map(|(open, _)| open).unwrap_or_default();
                    push(&mut pieces, &open);
                    self.quote_depth += 1;
                }
                ContentItem::CloseQuote => {
                    let mut close = String::new();
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        close = quote(style, self.quote_depth, self.quote_lang.as_deref()).map(|(_, close)| close).unwrap_or_default();
                    }
                    push(&mut pieces, &close);
                }
                ContentItem::NoOpenQuote => {
                    self.quote_depth += 1;
                    push(&mut pieces, "");
                }
                ContentItem::NoCloseQuote => {
                    self.quote_depth = self.quote_depth.saturating_sub(1);
                    push(&mut pieces, "");
                }
                ContentItem::Image(image) => {
                    // pyro: an `image-set()` is the option it selected.
                    if let Image::Url(ComputedUrl::Valid(url, modifiers)) = crate::util::unfiltered_image(image) {
                        // (An inline sheet's `url()` leaves the referrer to the document; one of an
                        // external or imported sheet is requested with that sheet as referrer and
                        // under its policy, as a background image is.)
                        let options = doc.request_options(crate::net::url_fetch_options(
                            modifiers.as_deref(),
                            Some(&doc.inline_urls),
                            Some(&doc.sheet_policies),
                        ));
                        pieces.push(Piece::Image(
                            url.as_str().to_string(),
                            crate::util::image_resolution(image).to_bits(),
                            options,
                        ));
                    }
                }
            }
        }
        (!pieces.is_empty()).then_some(pieces)
    }
}

/// The quotes at `depth` (the last pair beyond the list's end; none for `quotes: none`). `auto`
/// is those of language `lang` as Chromium finds them (`LayoutLocale::GetQuotesData`): the
/// CLDR quotes of the tag, else of the tag without its last subtag, and so on; English's when
/// none is known.
pub(super) fn quote(style: &ComputedValues, depth: usize, lang: Option<&str>) -> Option<(String, String)> {
    match &style.get_list().quotes {
        Quotes::QuoteList(list) => {
            let pairs = &list.0;
            let pair = pairs.get(depth).or(pairs.last())?;
            Some((pair.opening.to_string(), pair.closing.to_string()))
        }
        Quotes::Auto | Quotes::MatchParent => {
            let [open1, close1, open2, close2] = auto_quotes(lang.unwrap_or(""));
            Some(match depth {
                0 => (open1.into(), close1.into()),
                _ => (open2.into(), close2.into()),
            })
        }
    }
}

/// pyro: the `quotes: auto` of language tag `lang`: open, close, nested open, nested close.
fn auto_quotes(lang: &str) -> [char; 4] {
    let mut tag = lang.trim().to_ascii_lowercase().replace('_', "-");
    loop {
        if let Ok(index) = super::quotes_table::QUOTES.binary_search_by(|(key, _)| (*key).cmp(tag.as_str())) {
            return super::quotes_table::QUOTES[index].1;
        }
        match tag.rfind('-') {
            Some(end) => tag.truncate(end),
            None => return ['\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}'],
        }
    }
}

impl BaseDocument {
    /// pyro: the alternative text of `node`'s `::before` (`before`) or `::after` when it reads a
    /// counter, as of the last evaluation (`Walk::alt_content`).
    pub fn generated_alt_text(&self, node: NodeId, before: bool) -> Option<String> {
        self.generated_alt_text.get(&(node, before)).cloned()
    }

    /// pyro: the resolved text of `node`'s `::marker` as of the last evaluation.
    pub fn marker_text(&self, node: NodeId) -> Option<String> {
        self.marker_texts.get(&node).cloned().or_else(|| {
            let styles = self.nodes.get(node)?.primary_styles()?;
            super::list::default_marker_text(self, node, &styles)
        })
    }

    /// Brings generated content up to date after a style traversal, before damage propagates: a
    /// `::first-letter` style that changed restyles the letter's inline layout
    /// (`first_letter::style_changed`), and counters and quotes are evaluated (see the module).
    pub(crate) fn resolve_generated_content(&mut self) {
        for node_id in std::mem::take(&mut self.first_letter_changed) {
            super::first_letter::style_changed(self, node_id);
        }
        for node_id in std::mem::take(&mut self.marker_items_restyled) {
            super::list::item_restyled(self, node_id);
        }
        for node_id in std::mem::take(&mut self.first_line_changed) {
            super::first_line::style_changed(self, node_id);
        }
        if !self.generated_counters || !self.counters_dirty {
            return;
        }
        self.counters_dirty = false;
        let root_id = self.root_element().id;
        let document_id = self.root_node().id;
        let mut walk = Walk::default();
        walk_element(self, root_id, document_id, &mut walk);
        let texts = walk.texts;
        // pyro: alternative texts are read on demand by the accessible name; no box depends on them.
        self.generated_alt_text = walk.alts;
        // pyro: an item whose marker text changed has its marker built again (by its parent).
        let marker_texts = walk.marker_texts;
        let mut remarked: Vec<NodeId> = marker_texts
            .iter()
            .filter(|(id, text)| self.marker_texts.get(*id) != Some(*text))
            .map(|(id, _)| *id)
            .collect();
        remarked.extend(self.marker_texts.keys().filter(|id| !marker_texts.contains_key(*id)).copied());
        self.marker_texts = marker_texts;

        // pyro: an item whose number changed has its marker built again by its list
        // (`list::collect_list_item_children`, run by its parent's construction).
        let numbers = (walk.items, walk.pseudo_items);
        let mut renumbered: Vec<NodeId> = Vec::new();
        for (id, value) in &numbers.0 {
            if self.list_item_numbers.0.get(id) != Some(value) {
                renumbered.push(*id);
            }
        }
        for (key, value) in &numbers.1 {
            if self.list_item_numbers.1.get(key) != Some(value) {
                renumbered.push(key.0);
            }
        }
        self.list_item_numbers = numbers;
        renumbered.extend(remarked);
        for item in renumbered {
            let parent = self.nodes.get(item).and_then(|node| node.parent);
            for target in [Some(item), parent].into_iter().flatten() {
                if let Some(node) = self.nodes.get_mut(target) {
                    if node.flags.is_in_document() {
                        node.insert_damage(super::damage::ALL_DAMAGE);
                        node.mark_damaged();
                    }
                }
            }
        }

        // An owner whose texts changed builds its box again (`flush_pseudo_elements`).
        let old = std::mem::take(&mut self.generated_text);
        let changed: Vec<NodeId> = texts
            .iter()
            .filter(|(id, text)| old.get(*id) != Some(*text))
            .map(|(id, _)| *id)
            .chain(old.keys().filter(|id| !texts.contains_key(*id)).copied())
            .collect();
        self.generated_text = texts;
        for node_id in changed {
            if let Some(node) = self.nodes.get_mut(node_id) {
                if node.flags.is_in_document() {
                    node.insert_damage(super::damage::ALL_DAMAGE);
                    node.mark_damaged();
                }
            }
        }
        let old_ib = std::mem::take(&mut self.interest_button_texts);
        let changed_ib: Vec<NodeId> = walk
            .interest_texts
            .iter()
            .filter(|(id, text)| old_ib.get(*id) != Some(*text))
            .map(|(id, _)| *id)
            .chain(old_ib.keys().filter(|id| !walk.interest_texts.contains_key(*id)).copied())
            .collect();
        self.interest_button_texts = walk.interest_texts;
        for node_id in changed_ib {
            if let Some(node) = self.nodes.get_mut(node_id) {
                if node.flags.is_in_document() {
                    node.insert_damage(super::damage::ALL_DAMAGE);
                    node.mark_damaged();
                }
            }
        }
    }
}

impl BaseDocument {
    /// Fetches the image of a generated `img` box (`content: url()`), as an `<img src>` loads.
    /// pyro: `options`: how its `content: url()` asks for it (`net::url_fetch_options`: the sheet
    /// it was written in as referrer, with that sheet's policy), kept apart from the same URL
    /// requested otherwise (its cache key), as a background image is.
    pub(crate) fn load_generated_image(&mut self, node_id: NodeId, url: &str, options: &blitz_traits::net::FetchOptions) {
        let key = options.cache_key(url);
        if let Some(image) = self.image_cache.get(&key) {
            let image = Box::new(image.clone());
            if let Some(element) = self.nodes[node_id].element_data_mut() {
                element.special_data = SpecialElementData::Image(image);
            }
            return;
        }
        if let Some(waiting) = self.pending_images.get_mut(&key) {
            waiting.push((node_id, ImageType::Image));
            return;
        }
        let Ok(parsed) = url::Url::parse(url) else {
            return;
        };
        self.pending_images.insert(key, vec![(node_id, ImageType::Image)]);
        let doc_id = self.id();
        let mut request = self.build_request(parsed);
        request.options = options.clone().for_destination(blitz_traits::net::Destination::Image);
        self.net_provider.fetch(
            doc_id,
            request,
            ResourceHandler::boxed(
                self.tx.clone(),
                doc_id,
                None,
                self.shell_provider.clone(),
                ImageHandler::new(ImageType::Image, &self.raster_budget).options(options.clone()).document(&self.url),
            ),
        );
    }
}

fn walk_element(doc: &BaseDocument, node_id: NodeId, parent: NodeId, walk: &mut Walk) {
    let node = &doc.nodes[node_id];
    // Unstyled (inside `display: none`) or boxless: no counters here or below.
    let Some(style) = node.primary_styles() else { return };
    let display = style.clone_display();
    if display == Display::None {
        return;
    }
    let resets_list_item = !display.is_contents()
        && style
            .get_counters()
            .counter_reset
            .iter()
            .any(|pair| &*pair.name.0 == "list-item");
    // A `display: contents` element generates no box: its counter properties do nothing.
    let list = node.element_data().is_some_and(|element| {
        matches!(
            element.name.local,
            markup5ever::local_name!("ol")
                | markup5ever::local_name!("ul")
                | markup5ever::local_name!("menu")
                | markup5ever::local_name!("dir")
        )
    });
    if !display.is_contents() {
        walk.apply(&style, parent, node_id, display.is_list_item(), list);
        list_attributes(doc, node_id, &style, list, walk);
        // pyro: HTML § 4.4.8 ("list owner"): an HTML `<li>` with no ancestor `ol`/`ul`/`menu`
        // has its parent element as its list owner, so that parent scopes its own `list-item`
        // counter (WPT grouping-li-reftest-list-owner-parent).
        if !list
            && walk.html_list_depth == 0
            && !doc.style_declares(&style, &[style::properties::LonghandId::CounterReset])
            && node.children.iter().any(|&child_id| {
                doc.nodes[child_id].element_data().is_some_and(|el| {
                    el.name.ns == markup5ever::ns!(html)
                        && el.name.local == markup5ever::local_name!("li")
                })
            })
        {
            let list_item = Atom::from("list-item");
            walk.counters.entry(list_item.clone()).or_default().push(Instance {
                value: 0,
                scope: node_id,
                sibling: false,
                reversed: false,
                implicit_owner: true,
            });
            walk.made.push((node_id, list_item));
        }
        if display.is_list_item() {
            item_value(doc, node_id, &style, parent, walk);
            let value = walk.list_item(parent, node_id);
            walk.items.insert(node_id, value);
            // pyro: its `::marker`, before its `::before`, in its scope.
            if doc.marker_counters {
                if let Some(marker) = super::list::marker_pseudo_style(doc, node_id, &style)
                    .filter(|marker| super::list::marker_reads_counters(marker))
                {
                    // Its own `counter-reset`, `counter-increment` and `counter-set` first, a reset
                    // instantiating the counter on the item itself (WPT css-lists `marker-counter`).
                    walk.apply(&marker, parent, node_id, false, false);
                    let text = walk
                        .content(doc, &marker, node_id)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|piece| match piece {
                            Piece::Text(text) => Some(text),
                            Piece::Image(..) => None,
                        })
                        .collect::<String>();
                    walk.leave(pseudo_scope());
                    walk.marker_texts.insert(node_id, text);
                }
            }
        }
    }
    // pyro: style containment scopes counter changes and quote depth to the element's subtree,
    // its `::before` and `::after` included (CSS Contain 2 § 3.3); the element's own counter
    // properties (above) are outside it.
    let contains_style = !display.is_contents()
        && contains_style_of(style.get_box());
    let saved_quote_depth = walk.quote_depth;
    if contains_style {
        let base = walk.counters.iter().map(|(name, stack)| (name.clone(), stack.len())).collect();
        walk.barriers.push(base);
    }
    drop(style);
    // pyro: its children and its `::before` and `::after` are then its parent's in the box tree,
    // which counters follow (Blink counts layout objects; WPT `counter-order-display-contents`).
    let scope = if display.is_contents() { parent } else { node_id };
    let pseudos: [Option<Arc<ComputedValues>>; 2] = match node.try_stylo_element_data().and_then(|data| data.get()) {
        Some(data) if !data.styles.pseudos.is_empty() => [
            data.styles.pseudos.get(&PseudoElement::After).cloned(),
            data.styles.pseudos.get(&PseudoElement::Before).cloned(),
        ],
        _ => [None, None],
    };
    let mut texts: GeneratedText = [None, None];
    // pyro: the markers of its `::scroll-marker-group` (`scroll_markers`), as its first or last
    // children.
    let group = node.scroll_pseudos().and_then(|pseudos| pseudos.group.map(|group| (group, pseudos.group_before)));
    if let Some((group, true)) = group {
        walk_scroll_markers(doc, scope, group, walk);
    }
    if let Some(before) = pseudos[1].as_deref().filter(|style| generates(style)) {
        walk.apply(before, scope, pseudo_scope(), before.clone_display().is_list_item(), false);
        if before.clone_display().is_list_item() {
            let value = walk.list_item(scope, pseudo_scope());
            walk.pseudo_items.insert((node_id, true), value);
        }
        walk.quote_lang = quote_language(doc, node_id);
        texts[1] = walk.content(doc, before, scope);
        if let Some(alt) = walk.alt_content(doc, before, scope) {
            walk.alts.insert((node_id, true), alt);
        }
        walk.leave(pseudo_scope());
    }
    if list && resets_list_item {
        walk.html_list_depth += 1;
    }
    for &child_id in node.children.iter() {
        if matches!(doc.nodes[child_id].data, NodeData::Element(_)) {
            crate::util::ensure_stack(|| walk_element(doc, child_id, scope, walk));
        }
    }
    if list && resets_list_item {
        walk.html_list_depth -= 1;
    }
    if let Some(after) = pseudos[0].as_deref().filter(|style| generates(style)) {
        walk.apply(after, scope, pseudo_scope(), after.clone_display().is_list_item(), false);
        if after.clone_display().is_list_item() {
            let value = walk.list_item(scope, pseudo_scope());
            walk.pseudo_items.insert((node_id, false), value);
        }
        walk.quote_lang = quote_language(doc, node_id);
        texts[0] = walk.content(doc, after, scope);
        if let Some(alt) = walk.alt_content(doc, after, scope) {
            walk.alts.insert((node_id, false), alt);
        }
        walk.leave(pseudo_scope());
    }
    if let Some((group, false)) = group {
        walk_scroll_markers(doc, scope, group, walk);
    }
    // pyro: its `::scroll-button()`s, in the scope of the element.
    if let Some(buttons) = node.scroll_pseudos().map(|pseudos| pseudos.buttons) {
        for button in buttons.into_iter().flatten() {
            walk_generated_box(doc, scope, button, walk);
        }
    }
    // pyro: its `::interest-button`, in the scope of the element.
    if node
        .element_data()
        .is_some_and(|el| el.attrs().iter().any(|a| &*a.name.local == "interestfor"))
    {
        let ib_style = node
            .interest_button()
            .and_then(|ib| doc.nodes.get(ib).and_then(|n| n.primary_styles()))
            .map(|s| style::servo_arc::Arc::clone(&*s))
            .or_else(|| {
                let ps = node.primary_styles()?;
                let read_guard = doc.guard.read();
                let guards = style::shared_lock::StylesheetGuards::same(&read_guard);
                doc.stylist.lazily_compute_pseudo_element_style::<&crate::Node>(
                    &guards,
                    node,
                    &style::selector_parser::PseudoElement::InterestButton,
                    style::stylist::RuleInclusion::All,
                    &ps,
                    false,
                    None,
                )
            });
        if let Some(ib_style) = ib_style.as_deref().filter(|s| generates(s)) {
            walk.apply(ib_style, scope, pseudo_scope(), ib_style.clone_display().is_list_item(), false);
            walk.quote_lang = quote_language(doc, node_id);
            if let Some(pieces) = walk.content(doc, ib_style, scope) {
                walk.interest_texts.insert(node_id, pieces);
            }
            walk.leave(pseudo_scope());
        }
    }
    walk.leave(node_id);
    if contains_style {
        walk.barriers.pop();
        walk.quote_depth = saved_quote_depth;
    }
    if texts.iter().any(Option::is_some) {
        walk.texts.insert(node_id, texts);
    }
}

/// pyro: the `start` and `reversed` attributes of an `ol` (`node`, style `style`), presentational
/// hints on the `list-item` counter its UA style resets (HTML § 15.3.8: `start` is the first
/// item's number, `reversed` is `counter-reset: reversed(list-item)`), unless an author
/// `counter-reset` wins; and the reversed counters (`reversed(name)`) its style resets.
fn list_attributes(doc: &BaseDocument, node: NodeId, style: &ComputedValues, list: bool, walk: &mut Walk) {
    let ol_reversed_attr = doc.nodes[node]
        .element_data()
        .is_some_and(|e| {
            e.name.local == markup5ever::local_name!("ol")
                && e.attr(markup5ever::local_name!("reversed")).is_some()
        })
        && !doc.author_style_declares(style, &[style::properties::LonghandId::CounterReset]);
    for pair in style.get_counters().counter_reset.iter().filter(|pair| pair.is_reversed) {
        let siblings = reversed_scope_has_siblings(walk, &pair.name.0);
        let stops_if_nonempty = ol_reversed_attr && &*pair.name.0 == "list-item";
        let value = if pair.value == i32::MIN {
            reversed_initial(doc, node, &pair.name.0, siblings, stops_if_nonempty)
        } else {
            pair.value
        };
        // pyro: the element's own increment of the counter follows its reset (this runs after
        // the walk applied it to the instance it reset).
        let own: i32 = style
            .get_counters()
            .counter_increment
            .iter()
            .filter(|increment| increment.name.0 == pair.name.0)
            .fold(0i32, |sum, increment| sum.saturating_add(increment.value));
        // (A list item increments `list-item` without one, by -1 in a reversed counter.)
        let explicit = style.get_counters().counter_increment.iter().any(|increment| increment.name.0 == pair.name.0);
        let own = if !explicit && &*pair.name.0 == "list-item" && style.clone_display().is_list_item() { -1 } else { own };
        if let Some(instance) = walk.counters.get_mut(&pair.name.0).and_then(|stack| stack.last_mut()) {
            instance.value = value.saturating_add(own);
            instance.reversed = true;
        }
    }
    if !list {
        return;
    }
    let Some(element) = doc.nodes[node].element_data() else { return };
    if element.name.local != markup5ever::local_name!("ol")
        || doc.style_declares(style, &[style::properties::LonghandId::CounterReset])
    {
        return;
    }
    let start: Option<i32> = element.attr(markup5ever::local_name!("start")).and_then(parse_integer);
    let reversed = element.attr(markup5ever::local_name!("reversed")).is_some();
    if start.is_none() && !reversed {
        return;
    }
    let name = Atom::from("list-item");
    let value = match (reversed, start) {
        (true, Some(start)) => start.saturating_add(1),
        (true, None) => {
            // pyro: HTML § 4.4.5: an `<ol reversed>` with items of its own stops at `</ol>`,
            // while an empty `<ol reversed></ol>` in CSS legacy scope continues to following siblings
            // (WPT `grouping-ol-rev-reftest-001` & `li-value-reversed-006d`).
            reversed_initial(doc, node, &name, reversed_scope_has_siblings(walk, &name), true)
        }
        (false, Some(start)) => start.saturating_sub(1),
        (false, None) => return,
    };
    if let Some(instance) = walk.counters.get_mut(&name).and_then(|stack| stack.last_mut()) {
        instance.value = value;
        instance.reversed = reversed;
    }
}

/// pyro: the initial value of the reversed counter `name` that `node` instantiates without one
/// (CSS Lists 3 § 4.4.2): over the boxes in its scope (its descendants, not those of a box that
/// resets the counter again) that increment or set it, in tree order, the negated increments
/// (list items -1 each unless they increment it themselves) up to the first that sets it, plus
/// that value, plus the last non-zero negated increment.
/// pyro: whether the reversed instance of `name` just made is visible to its element's following
/// siblings: the walk scoped it so, and it is not a `list-item` nested in another (the items after
/// a nested list are its parent list's, WPT css-lists `li-value-reversed-007a`).
fn reversed_scope_has_siblings(walk: &Walk, name: &Atom) -> bool {
    walk.counters.get(name).is_some_and(|stack| {
        stack.last().is_some_and(|instance| instance.sibling) && (stack.len() == 1 || &**name != "list-item")
    })
}

fn reversed_initial(doc: &BaseDocument, node: NodeId, name: &Atom, siblings: bool, ol_stops_if_nonempty: bool) -> i32 {
    let (mut num, mut last) = (0i32, 0i32);
    // pyro: the counter's scope (CSS Lists 3 § 4.4): the element itself, its descendants, and
    // its following siblings with theirs when the walk made the instance visible to them
    // (`siblings`: `Walk::reset` scopes a reset inside another instance to its element).
    let own_done = scan_reversed_element(doc, node, name, &mut num, &mut last, true);
    let stop = own_done || (ol_stops_if_nonempty && (num != 0 || last != 0));
    let done = stop
        || (siblings && doc.nodes[node].parent.is_some_and(|parent| {
            let siblings = &doc.nodes[parent].children;
            let at = siblings.iter().position(|&id| id == node).map_or(siblings.len(), |at| at + 1);
            // pyro: a following sibling that resets the counter again replaces the instance
            // (`Walk::reset`): the scope ends there (WPT css-lists `foo-counter-reversed-006d`).
            siblings[at..]
                .iter()
                .take_while(|&&sibling| !resets_counter(doc, sibling, name))
                .any(|&sibling| scan_reversed_element(doc, sibling, name, &mut num, &mut last, false))
        }));
    let _ = done;
    num.saturating_add(last)
}

/// pyro: whether the element `node` generates a box that resets the counter `name`.
fn resets_counter(doc: &BaseDocument, node: NodeId, name: &Atom) -> bool {
    doc.nodes[node].primary_styles().is_some_and(|style| {
        style.clone_display() != Display::None
            && style.get_counters().counter_reset.iter().any(|pair| pair.name.0 == *name)
    })
}

/// `true` when a box that sets the counter ended the scan.
fn scan_reversed_scope(doc: &BaseDocument, node: NodeId, name: &Atom, num: &mut i32, last: &mut i32) -> bool {
    doc.nodes[node]
        .children
        .iter()
        .any(|&child| scan_reversed_element(doc, child, name, num, last, false))
}

/// One element of a reversed counter's scope and its descendants (`own`: the element that
/// resets the counter); `true` when a box that sets the counter ended the scan.
fn scan_reversed_element(
    doc: &BaseDocument,
    child: NodeId,
    name: &Atom,
    num: &mut i32,
    last: &mut i32,
    own: bool,
) -> bool {
    let list_item = &**name == "list-item";
    {
        let Some(style) = doc.nodes[child].primary_styles() else { return false };
        let display = style.clone_display();
        if display == Display::None {
            return false;
        }
        let counters = style.get_counters();
        if !own && counters.counter_reset.iter().any(|pair| pair.name.0 == *name) {
            return false;
        }
        if !display.is_contents() {
            let mut increments = counters.counter_increment.iter().filter(|pair| pair.name.0 == *name).peekable();
            let increment = match increments.peek() {
                Some(_) => increments.fold(0i32, |sum, pair| sum.saturating_add(pair.value)),
                None if list_item && display.is_list_item() => -1,
                None => 0,
            };
            let negated = increment.saturating_neg();
            if negated != 0 {
                *last = negated;
            }
            let mut set = counters.counter_set.iter().filter(|pair| pair.name.0 == *name).map(|pair| pair.value).last();
            if set.is_none() && list_item {
                set = doc.nodes[child]
                    .element_data()
                    .filter(|element| element.name.local == markup5ever::local_name!("li"))
                    .and_then(|element| element.attr(markup5ever::local_name!("value")))
                    .and_then(parse_integer)
                    .filter(|_| !doc.style_declares(&style, &[style::properties::LonghandId::CounterSet]));
            }
            if let Some(set) = set {
                *num = num.saturating_add(set);
                return true;
            }
            *num = num.saturating_add(negated);
        }
        // pyro: style containment keeps its descendants' counter changes in its subtree
        // (CSS Contain 2 § 3.3; WPT css-contain `contain-style-ol-ordinal-reversed`).
        let contains_style = !display.is_contents()
            && contains_style_of(style.get_box());
        if contains_style {
            return false;
        }
    }
    // pyro: its `::before` and `::after` boxes come before and after its children (as in
    // `walk_element`; WPT css-lists `counter-reset-reversed-pseudo-001`).
    let pseudos: [Option<Arc<ComputedValues>>; 2] =
        match doc.nodes[child].try_stylo_element_data().and_then(|data| data.get()) {
            Some(data) if !data.styles.pseudos.is_empty() => [
                data.styles.pseudos.get(&PseudoElement::Before).cloned(),
                data.styles.pseudos.get(&PseudoElement::After).cloned(),
            ],
            _ => [None, None],
        };
    let pseudo = |style: Option<&Arc<ComputedValues>>, num: &mut i32, last: &mut i32| -> bool {
        let Some(style) = style.filter(|style| generates(style)) else { return false };
        let counters = style.get_counters();
        if counters.counter_reset.iter().any(|pair| pair.name.0 == *name) {
            return false;
        }
        let increment = counters
            .counter_increment
            .iter()
            .filter(|pair| pair.name.0 == *name)
            .fold(0i32, |sum, pair| sum.saturating_add(pair.value));
        let negated = increment.saturating_neg();
        if negated != 0 {
            *last = negated;
        }
        if let Some(set) = counters.counter_set.iter().filter(|pair| pair.name.0 == *name).map(|pair| pair.value).last() {
            *num = num.saturating_add(set);
            return true;
        }
        *num = num.saturating_add(negated);
        false
    };
    pseudo(pseudos[0].as_ref(), num, last)
        || crate::util::ensure_stack(|| scan_reversed_scope(doc, child, name, num, last))
        || pseudo(pseudos[1].as_ref(), num, last)
}

/// pyro: the `value` attribute of an `li` (`node`, style `style`), a presentational hint
/// `counter-set: list-item <value>` (HTML § 15.3.8), unless an author `counter-set` wins.
fn item_value(doc: &BaseDocument, node: NodeId, style: &ComputedValues, parent: NodeId, walk: &mut Walk) {
    let Some(element) = doc.nodes[node].element_data() else { return };
    if element.name.local != markup5ever::local_name!("li") {
        return;
    }
    let Some(value) = element.attr(markup5ever::local_name!("value")).and_then(parse_integer) else { return };
    if doc.style_declares(style, &[style::properties::LonghandId::CounterSet]) {
        return;
    }
    walk.innermost(&Atom::from("list-item"), parent, node).value = value;
}

/// pyro: HTML's rules for parsing integers (leading white space, a sign, digits; trailing
/// garbage ignored).
pub(crate) fn parse_integer(text: &str) -> Option<i32> {
    let text = text.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let value: i64 = rest[..digits].parse().ok().unwrap_or(i64::MAX);
    let value = if negative { -value } else { value };
    i32::try_from(value).ok()
}

/// pyro: the counter properties and content of the markers in a `::scroll-marker-group` `group`,
/// in order, as pseudo-elements in `scope` (their originating element's). Their texts are keyed by
/// the marker.
fn walk_scroll_markers(doc: &BaseDocument, scope: NodeId, group: NodeId, walk: &mut Walk) {
    let Some(group_node) = doc.nodes.get(group) else { return };
    for &marker in group_node.children.iter() {
        walk_generated_box(doc, scope, marker, walk);
    }
}

/// pyro: the counter properties and content of a scroll marker's or button's box `node`, a
/// pseudo-element in `scope` (its originating element's), as a `::before` (its text keyed by `node`).
fn walk_generated_box(doc: &BaseDocument, scope: NodeId, node: NodeId, walk: &mut Walk) {
    let Some(style) = doc.nodes.get(node).and_then(|node| node.primary_styles()) else { return };
    if !generates(&style) {
        return;
    }
    walk.apply(&style, scope, pseudo_scope(), style.clone_display().is_list_item(), false);
    walk.quote_lang = parent_language(doc, scope);
    let content = walk.content(doc, &style, scope);
    walk.leave(pseudo_scope());
    if content.is_some() {
        walk.texts.insert(node, [None, content]);
    }
}

/// pyro: the language of the parent of element `node`, for its pseudo-elements' quotes.
/// pyro: the language `quotes: auto` chooses quote marks by for `node`'s quotes: its parent's
/// language, or under `quotes: match-parent` the one its parent's quotes used (WPT css-content
/// `quotes-match-parent-001`).
fn quote_language(doc: &BaseDocument, node: NodeId) -> Option<String> {
    let mut node = node;
    for _ in 0..1024 {
        let matches_parent = doc.nodes.get(node).and_then(|n| n.primary_styles()).is_some_and(|style| {
            matches!(style.get_list().quotes, Quotes::MatchParent)
        });
        match doc.nodes.get(node).and_then(|n| n.parent).filter(|_| matches_parent) {
            Some(parent) => node = parent,
            None => break,
        }
    }
    parent_language(doc, node)
}

fn parent_language(doc: &BaseDocument, node: NodeId) -> Option<String> {
    let parent = doc.nodes.get(node)?.parent?;
    crate::lang::language(&doc.nodes[parent]).map(str::to_string)
}

/// `value` in a counter style (CSS Counter Styles 3: the predefined styles; an unknown name is
/// `decimal`). `@counter-style` rules are not consulted: see [`format_in`].
pub(crate) fn format(value: i32, style: &CounterStyle) -> String {
    format_in(None, value, style)
}

/// pyro: `value` in a counter style as `counter()` and `counters()` print it, the `@counter-style`
/// rules `lookup` finds taking the names before the predefined styles (CSS Counter Styles 3 § 2:
/// the representation, without the style's prefix and suffix, which only list markers add).
pub(crate) fn format_in(lookup: Option<&Lookup>, value: i32, style: &CounterStyle) -> String {
    match style {
        CounterStyle::None => String::new(),
        CounterStyle::String(string) => string.as_ref().to_string(),
        CounterStyle::Name(name) => represent(lookup, &Def::named(lookup, &name.0), value, 0),
        CounterStyle::Symbols { ty, symbols } => {
            // `symbols()` is an anonymous style of that system whose other descriptors are
            // initial: decimal when its algorithm fails (§ 3.5).
            let symbols: Vec<String> = symbols.0.iter().map(symbol_text).collect();
            let algo = match ty {
                SymbolsType::Cyclic => Algo::Cyclic(symbols),
                SymbolsType::Numeric => Algo::Numeric(symbols),
                SymbolsType::Alphabetic => Algo::Alphabetic(symbols),
                SymbolsType::Symbolic => Algo::Symbolic(symbols),
                SymbolsType::Fixed => Algo::Fixed(1, symbols),
            };
            Def::with(algo).representation(value, None).unwrap_or_else(|| value.to_string())
        }
    }
}

fn symbol_text(symbol: &Symbol) -> String {
    match symbol {
        Symbol::String(string) => string.to_string(),
        Symbol::Ident(ident) => ident.0.to_string(),
        Symbol::Image(_) => "\u{fffc}".to_string(),
    }
}

/// The most symbols a representation repeats or adds up: a larger one (`symbolic` with one symbol
/// at a value of two billion) has no representation, so its style's fallback prints instead.
const MAX_REPEAT: i64 = 1 << 20;
/// The most bytes a representation may have, with its `negative` sign and `pad`, before a list
/// marker's prefix and suffix. The symbols are the page's own strings of any length, so a count
/// of repeats alone does not bound the text (`symbolic` of a 64 KiB symbol at a value of a million
/// is 64 GiB): a representation that would be longer has none, and its style's fallback prints
/// instead, as at `MAX_REPEAT`. Chrome stops far lower, at 120 symbols (`symbolic` repeats,
/// `additive` symbols in all, `pad` minimum length), so no result it gives has this many bytes
/// unless its symbols average more than 546 bytes. A list marker's prefix and suffix are one copy
/// of the page's string each, and not counted.
const MAX_TEXT: usize = 1 << 16;
/// The font size (px) the font-relative lengths in a descriptor's `calc()` are taken against: a
/// descriptor has no element, so the initial font (CSS Values 4 § 6.1.1; WPT `descriptor-calc`).
const MEDIUM: f32 = 16.0;
/// The longest `pad` minimum length honoured (a page cannot ask for gigabytes of padding).
const MAX_PAD: usize = 1 << 12;

/// Where `@counter-style` names are looked up: the tree-scoped rules of the shadow trees around
/// `node`, inside out (CSS Scoping 1 § 3.5; WPT css-shadow `scoped-reference-animation-002`), then
/// the document's origins, later layers first.
#[derive(Clone, Copy)]
pub(crate) struct Lookup<'a> {
    doc: &'a BaseDocument,
    /// The element the counter is read on (its writing mode and direction draw disclosure signs).
    node: NodeId,
    /// The shadow host whose tree the search starts in (`None`: the document's rules only).
    from: Option<NodeId>,
}

/// How a counter style makes its representation (CSS Counter Styles 3 § 3).
enum Algo {
    /// A predefined style (§ 6), by name. An unknown name is `decimal`.
    Pre(Atom),
    Cyclic(Vec<String>),
    Numeric(Vec<String>),
    Alphabetic(Vec<String>),
    Symbolic(Vec<String>),
    /// `fixed <first symbol value>`.
    Fixed(i64, Vec<String>),
    Additive(Vec<(u32, String)>),
}

/// A counter style as its rule (and the style it extends) defines it: the descriptors the rule
/// leaves out are the extended style's (§ 3.1.7), `None` for the system's initial value.
struct Def {
    algo: Algo,
    negative: Option<(String, String)>,
    pad: Option<(usize, String)>,
    /// `None` is `auto`.
    range: Option<Vec<(i64, i64)>>,
    /// The fallback's name, and where its rule was found: a name is read in the tree scope of the
    /// rule that names it (WPT `fallbacks-in-shadow-dom`).
    fallback: Option<(Atom, Option<NodeId>)>,
    prefix: Option<String>,
    suffix: Option<String>,
}

impl Def {
    fn with(algo: Algo) -> Def {
        Def { algo, negative: None, pad: None, range: None, fallback: None, prefix: None, suffix: None }
    }

    /// The style `name` is: a rule's, else the predefined one.
    fn named(lookup: Option<&Lookup>, name: &Atom) -> Def {
        lookup.map_or_else(|| Def::with(Algo::Pre(name.clone())), |lookup| lookup.def(name, 0))
    }

    /// Whether the representation is of the absolute value with the `negative` sign around it
    /// (§ 3.1: every system but `cyclic` and `fixed`; the bullets are cyclic).
    fn signed(&self) -> bool {
        match &self.algo {
            Algo::Cyclic(_) | Algo::Fixed(..) => false,
            Algo::Pre(name) => {
                !matches!(&**name, "none" | "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed")
            }
            _ => true,
        }
    }

    /// The range `auto` is (§ 3.1.5).
    fn auto_range(&self) -> (i64, i64) {
        match &self.algo {
            Algo::Cyclic(_) | Algo::Numeric(_) | Algo::Fixed(..) => (i64::MIN, i64::MAX),
            Algo::Alphabetic(_) | Algo::Symbolic(_) => (1, i64::MAX),
            Algo::Additive(_) => (0, i64::MAX),
            Algo::Pre(name) => predef_range(name),
        }
    }

    fn in_range(&self, value: i64) -> bool {
        match &self.range {
            Some(ranges) => ranges.iter().any(|&(start, end)| (start..=end).contains(&value)),
            None => {
                let (start, end) = self.auto_range();
                (start..=end).contains(&value)
            }
        }
    }

    /// The suffix a list marker has when the rule gives none: the extended predefined style's, else
    /// `. ` (§ 3.1.4).
    fn default_suffix(&self) -> &'static str {
        match &self.algo {
            Algo::Pre(name) => predef_suffix(name),
            _ => ". ",
        }
    }

    /// § 3.1 "constructing a representation", up to the fallback: `None` when `value` is out of
    /// the range or the algorithm cannot make it.
    ///
    /// `glyph`: the sign a disclosure style (`disclosure-open`, `disclosure-closed`) draws where its
    /// counter is, which depends on the writing mode and direction there (`Lookup::disclosure`).
    fn representation(&self, value: i32, glyph: Option<&'static str>) -> Option<String> {
        let value = i64::from(value);
        if !self.in_range(value) {
            return None;
        }
        let signed = self.signed();
        let magnitude = if signed { value.abs() } else { value };
        let mut text = match &self.algo {
            Algo::Pre(name) => match glyph {
                Some(glyph) => glyph.to_string(),
                None => predef_repr(name, magnitude)?,
            },
            Algo::Cyclic(symbols) => cyclic(magnitude, symbols)?,
            Algo::Numeric(symbols) => numeric(magnitude, symbols)?,
            Algo::Alphabetic(symbols) => alphabetic(magnitude, symbols)?,
            Algo::Symbolic(symbols) => symbolic(magnitude, symbols)?,
            Algo::Fixed(first, symbols) => fixed(magnitude, *first, symbols)?,
            Algo::Additive(tuples) => additive(magnitude, tuples)?,
        };
        let negative = signed && value < 0;
        let (before, after) = match (&self.negative, &self.algo) {
            (Some((before, after)), _) => (before.as_str(), after.as_str()),
            (None, Algo::Pre(name)) => predef_negative(name),
            (None, _) => ("-", ""),
        };
        // The padding counts the negative sign, and goes between it and the digits (WPT
        // `descriptor-pad`: `-*I` for -1 with `pad: 3 '*'`, Chrome the same).
        if let Some((minimum, pad)) = &self.pad {
            let sign = if negative { clusters(before) + clusters(after) } else { 0 };
            let length = clusters(&text) + sign;
            if length < *minimum {
                let count = (*minimum).min(MAX_PAD) - length.min(MAX_PAD);
                // The pad symbol is the page's string too: the bytes are counted before it is repeated.
                let bytes = count.checked_mul(pad.len()).and_then(|bytes| bytes.checked_add(text.len()));
                if bytes.is_none_or(|bytes| bytes > MAX_TEXT) {
                    return None;
                }
                text.insert_str(0, &pad.repeat(count));
            }
        }
        if !negative {
            return (text.len() <= MAX_TEXT).then_some(text);
        }
        let bytes = text.len().saturating_add(before.len()).saturating_add(after.len());
        (bytes <= MAX_TEXT).then(|| format!("{before}{text}{after}"))
    }
}

/// The grapheme clusters in `text` (a pad's length counts them).
fn clusters(text: &str) -> usize {
    icu_segmenter::GraphemeClusterSegmenter::new().segment_str(text).count().saturating_sub(1)
}

/// The representation of `value` in `def`, or in its fallback style (`decimal` by default; the
/// fallback's own fallback after that, up to 16 deep: a cycle ends in `decimal`).
fn represent(lookup: Option<&Lookup>, def: &Def, value: i32, depth: u8) -> String {
    let glyph = match (&def.algo, lookup) {
        (Algo::Pre(name), Some(lookup)) if matches!(&**name, "disclosure-open" | "disclosure-closed") => {
            Some(lookup.disclosure(name))
        }
        _ => None,
    };
    if let Some(text) = def.representation(value, glyph) {
        return text;
    }
    if depth >= 16 {
        return value.to_string();
    }
    let (fallback, from) = match (&def.fallback, &def.algo) {
        (Some((name, from)), _) => (name.clone(), Some(*from)),
        (None, Algo::Pre(name)) => (Atom::from(predef_fallback(name)), None),
        _ => (Atom::from("decimal"), None),
    };
    let next = lookup.map(|lookup| match from {
        Some(from) => lookup.in_scope(from),
        None => *lookup,
    });
    represent(next.as_ref(), &Def::named(next.as_ref(), &fallback), value, depth + 1)
}

impl<'a> Lookup<'a> {
    pub(crate) fn new(doc: &'a BaseDocument, node: NodeId) -> Self {
        let from = doc.nodes.get(node).and_then(|node| node.containing_shadow_host_id());
        Lookup { doc, node, from }
    }

    /// Lookup for a tree-scoped `@counter-style` name referenced by `list-style-type` on `node`
    /// (CSS Shadow Parts / CSS Scoping): if the winning declaration came from an outer tree (e.g.
    /// `::part()`), start lookup in that declaring tree rather than `node`'s shadow tree.
    pub(crate) fn for_list_style_type(doc: &'a BaseDocument, node: NodeId) -> Self {
        use style::properties::{LonghandId, PropertyDeclarationId};
        let guard = doc.guard.read();
        let mut cur = Some(node);
        while let Some(id) = cur {
            let n = &doc.nodes[id];
            if let Some(style) = n.primary_styles() {
                if let Some(rules) = style.rules.as_ref() {
                    for rule_node in rules.self_and_ancestors() {
                        if let Some(source) = rule_node.style_source() {
                            if source.read(&guard).get(PropertyDeclarationId::Longhand(LonghandId::ListStyleType)).is_some() {
                                let mut from = n.containing_shadow_host_id();
                                let order = rule_node.cascade_level().shadow_order();
                                if order.is_in_same_or_containing_tree() {
                                    let mut step = style::rule_tree::ShadowCascadeOrder::for_same_tree();
                                    while step < order {
                                        step.inc();
                                        from = from.and_then(|h| doc.nodes[h].containing_shadow_host_id());
                                    }
                                }
                                return Lookup { doc, node, from };
                            }
                        }
                    }
                }
            }
            cur = n.parent;
        }
        Self::new(doc, node)
    }

    /// The same lookup starting in the tree of shadow host `from` (`None`: the document).
    fn in_scope(&self, from: Option<NodeId>) -> Lookup<'a> {
        Lookup { from, ..*self }
    }

    /// pyro: the sign of the disclosure style `name` for the element the counter is read on: a
    /// closed one points the way the text flows (right in left-to-right text, left in
    /// right-to-left text, down or up in vertical text), an open one the way the blocks stack
    /// (down; right in `vertical-lr`, left in `vertical-rl`): CSS Counter Styles 3 § 6.7, and what
    /// Chrome draws.
    fn disclosure(&self, name: &str) -> &'static str {
        let (vertical, lr, inline_forward) = self
            .doc
            .nodes
            .get(self.node)
            .and_then(|node| node.primary_styles())
            .map_or((false, false, true), |style| {
                let mode = style.writing_mode;
                let forward = if mode.is_vertical() { mode.is_inline_tb() } else { mode.is_bidi_ltr() };
                (mode.is_vertical(), mode.is_vertical_lr(), forward)
            });
        match (name == "disclosure-open", vertical, inline_forward) {
            (true, false, _) => "\u{25BE}",
            (true, true, _) if lr => "\u{25B8}",
            (true, true, _) => "\u{25C2}",
            (false, false, true) => "\u{25B8}",
            (false, false, false) => "\u{25C2}",
            (false, true, true) => "\u{25BE}",
            (false, true, false) => "\u{25B4}",
        }
    }

    /// The style `name`: its rule's definition, else the predefined style.
    fn def(&self, name: &Atom, depth: u8) -> Def {
        self.rule_def(name, depth).unwrap_or_else(|| Def::with(Algo::Pre(name.clone())))
    }

    /// The text of the list marker of number `value` in the `@counter-style` rule `name`: its
    /// prefix, the representation and its suffix. `None` when no rule defines `name`.
    pub(crate) fn marker(&self, name: &Atom, value: i32) -> Option<String> {
        let def = self.rule_def(name, 0)?;
        let text = represent(Some(self), &def, value, 0);
        let prefix = def.prefix.as_deref().unwrap_or("");
        let suffix = def.suffix.as_deref().unwrap_or_else(|| def.default_suffix());
        Some(format!("{prefix}{text}{suffix}"))
    }

    /// The `@counter-style` rule `name` and the shadow host of the tree it is in (`None`: the
    /// document's). The item's shadow trees come first, inside out, then the document's origins.
    fn find_rule(
        &self,
        name: &Atom,
    ) -> Option<(style::servo_arc::Arc<style::shared_lock::Locked<style::counter_style::CounterStyleRule>>, Option<NodeId>)>
    {
        let doc = self.doc;
        let mut host = self.from;
        while let Some(id) = host {
            let node = &doc.nodes[id];
            if let Some(rule) = node.shadow_cascade_data().and_then(|data| data.counter_style(name)) {
                return Some((rule.clone(), Some(id)));
            }
            host = node.containing_shadow_host_id();
        }
        doc.stylist
            .iter_extra_data_origins_rev()
            .find_map(|(data, _)| data.counter_styles.get(name).cloned())
            .map(|rule| (rule, None))
    }

    /// The style the `@counter-style` rule `name` extends, if it does.
    fn extends_of(&self, name: &Atom) -> Option<Atom> {
        use style::counter_style::System;
        let (rule, _) = self.find_rule(name)?;
        let guard = self.doc.guard.read();
        match rule.read_with(&guard).resolved_system() {
            System::Extends(base) => Some(base.0.clone()),
            _ => None,
        }
    }

    /// The definition of the `@counter-style` rule `name` (`depth`: how many `extends` led here).
    fn rule_def(&self, name: &Atom, depth: u8) -> Option<Def> {
        use style::counter_style::{CounterBound, System};
        // The styles a rule cannot redefine.
        if matches!(&**name, "decimal" | "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed" | "none") {
            return None;
        }
        let doc = self.doc;
        let (rule, scope) = self.find_rule(name)?;
        // (Read out of the rule first: the guard is not held while the extended style is found.)
        let (extends, mut own) = {
            let guard = doc.guard.read();
            let rule = rule.read_with(&guard);
            let descriptors = rule.descriptors();
            let symbols = || -> Vec<String> {
                descriptors.symbols.as_ref().map_or(Vec::new(), |symbols| symbols.0.iter().map(symbol_text).collect())
            };
            let mut extends = None;
            let algo = match rule.resolved_system() {
                System::Extends(base) => {
                    extends = Some(base.0.clone());
                    Algo::Pre(Atom::from("decimal"))
                }
                System::Cyclic => Algo::Cyclic(symbols()),
                System::Numeric => Algo::Numeric(symbols()),
                System::Alphabetic => Algo::Alphabetic(symbols()),
                System::Symbolic => Algo::Symbolic(symbols()),
                System::Fixed { first_symbol_value } => {
                    let first = first_symbol_value.as_ref().and_then(|value| value.resolve_with_font_size(MEDIUM)).map_or(1, i64::from);
                    Algo::Fixed(first, symbols())
                }
                System::Additive => {
                    let tuples = descriptors.additive_symbols.as_ref().map_or(Vec::new(), |list| {
                        list.0
                            .iter()
                            .filter_map(|tuple| {
                                Some((u32::try_from(tuple.weight.resolve_with_font_size(MEDIUM)?.max(0)).ok()?, symbol_text(&tuple.symbol)))
                            })
                            .collect()
                    });
                    Algo::Additive(tuples)
                }
            };
            let mut own = Def::with(algo);
            if let Some(negative) = &descriptors.negative {
                own.negative = Some((symbol_text(&negative.0), negative.1.as_ref().map(symbol_text).unwrap_or_default()));
            }
            if let Some(pad) = &descriptors.pad {
                if let Some(minimum) = pad.0.resolve_with_font_size(MEDIUM).and_then(|minimum| usize::try_from(minimum.max(0)).ok()) {
                    own.pad = Some((minimum, symbol_text(&pad.1)));
                }
            }
            if let Some(ranges) = &descriptors.range {
                // (An empty list is `auto`.)
                let bound = |bound: &CounterBound, end: bool| match bound {
                    CounterBound::Integer(integer) => integer.resolve_with_font_size(MEDIUM).map_or(0, i64::from),
                    CounterBound::Infinite if end => i64::MAX,
                    CounterBound::Infinite => i64::MIN,
                };
                own.range = (!ranges.0.is_empty()).then(|| {
                    ranges.0.iter().map(|range| (bound(&range.start, false), bound(&range.end, true))).collect()
                });
            }
            own.fallback = descriptors.fallback.as_ref().map(|fallback| (fallback.0.0.clone(), scope));
            own.prefix = descriptors.prefix.as_ref().map(symbol_text);
            own.suffix = descriptors.suffix.as_ref().map(symbol_text);
            (extends, own)
        };
        let Some(base) = extends else {
            return Some(own);
        };
        // The rule's own descriptors replace the extended style's. A chain of `extends` that is
        // too long, or loops, ends in `decimal`.
        // A style in a cycle of `extends` extends `decimal` (each member on its own: it keeps its
        // descriptors and the others' are not inherited; WPT `system-extends-invalid`).
        let mut cycle = base == *name;
        let mut walk = base.clone();
        for _ in 0..16 {
            if cycle {
                break;
            }
            match self.extends_of(&walk) {
                Some(next) if next == *name => cycle = true,
                Some(next) => walk = next,
                None => break,
            }
        }
        let mut def = if depth >= 16 || cycle {
            Def::with(Algo::Pre(Atom::from("decimal")))
        } else {
            self.in_scope(scope).def(&base, depth + 1)
        };
        def.negative = own.negative.take().or(def.negative);
        def.pad = own.pad.take().or(def.pad);
        def.range = own.range.take().or(def.range);
        def.fallback = own.fallback.take().or(def.fallback);
        def.prefix = own.prefix.take().or(def.prefix);
        def.suffix = own.suffix.take().or(def.suffix);
        Some(def)
    }
}

const LOWER_LATIN: [&str; 26] = [
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w",
    "x", "y", "z",
];
const UPPER_LATIN: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W",
    "X", "Y", "Z",
];
const LOWER_GREEK: [&str; 24] = [
    "\u{3B1}", "\u{3B2}", "\u{3B3}", "\u{3B4}", "\u{3B5}", "\u{3B6}", "\u{3B7}", "\u{3B8}", "\u{3B9}", "\u{3BA}",
    "\u{3BB}", "\u{3BC}", "\u{3BD}", "\u{3BE}", "\u{3BF}", "\u{3C0}", "\u{3C1}", "\u{3C3}", "\u{3C4}", "\u{3C5}",
    "\u{3C6}", "\u{3C7}", "\u{3C8}", "\u{3C9}",
];
const ROMAN: [(u32, &str); 13] = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];
/// Upper-case Armenian by weight, 9000 down to 1 (U+0531..U+0554).
const ARMENIAN: [(u32, u32); 36] = [
    (9000, 0x554),
    (8000, 0x553),
    (7000, 0x552),
    (6000, 0x551),
    (5000, 0x550),
    (4000, 0x54F),
    (3000, 0x54E),
    (2000, 0x54D),
    (1000, 0x54C),
    (900, 0x54B),
    (800, 0x54A),
    (700, 0x549),
    (600, 0x548),
    (500, 0x547),
    (400, 0x546),
    (300, 0x545),
    (200, 0x544),
    (100, 0x543),
    (90, 0x542),
    (80, 0x541),
    (70, 0x540),
    (60, 0x53F),
    (50, 0x53E),
    (40, 0x53D),
    (30, 0x53C),
    (20, 0x53B),
    (10, 0x53A),
    (9, 0x539),
    (8, 0x538),
    (7, 0x537),
    (6, 0x536),
    (5, 0x535),
    (4, 0x534),
    (3, 0x533),
    (2, 0x532),
    (1, 0x531),
];
/// Georgian by weight, 10000 down to 1.
const GEORGIAN: [(u32, u32); 37] = [
    (10000, 0x10F5),
    (9000, 0x10F0),
    (8000, 0x10EF),
    (7000, 0x10F4),
    (6000, 0x10EE),
    (5000, 0x10ED),
    (4000, 0x10EC),
    (3000, 0x10EB),
    (2000, 0x10EA),
    (1000, 0x10E9),
    (900, 0x10E8),
    (800, 0x10E7),
    (700, 0x10E6),
    (600, 0x10E5),
    (500, 0x10E4),
    (400, 0x10F3),
    (300, 0x10E2),
    (200, 0x10E1),
    (100, 0x10E0),
    (90, 0x10DF),
    (80, 0x10DE),
    (70, 0x10DD),
    (60, 0x10F2),
    (50, 0x10DC),
    (40, 0x10DB),
    (30, 0x10DA),
    (20, 0x10D9),
    (10, 0x10D8),
    (9, 0x10D7),
    (8, 0x10F1),
    (7, 0x10D6),
    (6, 0x10D5),
    (5, 0x10D4),
    (4, 0x10D3),
    (3, 0x10D2),
    (2, 0x10D1),
    (1, 0x10D0),
];

/// Chinese, Japanese and Korean numerals (CSS Counter Styles 3 § 7, with the extended range:
/// the groups of four digits take the markers of 10^4 and 10^8, which is all a counter's `i32`
/// reaches).
struct Cjk {
    /// Zero first.
    digits: [char; 10],
    /// 10, 100 and 1000.
    marks: [char; 3],
    /// 10^4 and 10^8.
    groups: [char; 2],
    drop_ones: DropOnes,
    /// Whether the zeros between written digits are written as one zero digit (Chinese).
    zeros: bool,
    /// Between the groups (Korean).
    separator: &'static str,
}

enum DropOnes {
    /// Every 1 before 10, 100 and 1000 (informal Japanese and Korean).
    Always,
    /// And the 1 of a lone 10^4 (`萬`, `萬 一`, but `一億`): informal Korean hanja.
    AlwaysAndMan,
    /// A 1 before the 10 that starts a group (informal Chinese: `十一`, `一百一十`).
    LeadingTen,
    Never,
}

fn cjk_style(name: &str) -> Option<Cjk> {
    use DropOnes::*;
    let style = |digits: &str, marks: &str, groups: &str, drop_ones, zeros, separator| {
        let mut digits = digits.chars();
        let mut marks = marks.chars();
        let mut groups = groups.chars();
        Cjk {
            digits: std::array::from_fn(|_| digits.next().unwrap_or('0')),
            marks: std::array::from_fn(|_| marks.next().unwrap_or('0')),
            groups: std::array::from_fn(|_| groups.next().unwrap_or('0')),
            drop_ones,
            zeros,
            separator,
        }
    };
    Some(match name {
        "simp-chinese-informal" => style("零一二三四五六七八九", "十百千", "万亿", LeadingTen, true, ""),
        "simp-chinese-formal" => style("零壹贰叁肆伍陆柒捌玖", "拾佰仟", "万亿", Never, true, ""),
        // `cjk-ideographic` is `trad-chinese-informal`.
        "trad-chinese-informal" | "cjk-ideographic" => style("零一二三四五六七八九", "十百千", "萬億", LeadingTen, true, ""),
        "trad-chinese-formal" => style("零壹貳參肆伍陸柒捌玖", "拾佰仟", "萬億", Never, true, ""),
        "japanese-informal" => style("〇一二三四五六七八九", "十百千", "万億", Always, false, ""),
        "japanese-formal" => style("零壱弐参四伍六七八九", "拾百阡", "萬億", Never, false, ""),
        "korean-hangul-formal" => style("영일이삼사오육칠팔구", "십백천", "만억", Never, false, " "),
        "korean-hanja-formal" => style("零壹貳參四五六七八九", "拾百仟", "萬億", Never, false, " "),
        "korean-hanja-informal" => style("零一二三四五六七八九", "十百千", "萬億", AlwaysAndMan, false, " "),
        _ => return None,
    })
}

/// `value` (not negative) in a CJK numeral style: its groups of four digits, most significant
/// first, each with its digit markers and its group marker; a group of zeros is skipped, and
/// where the style writes zeros, one stands for any run of them between two written digits.
fn cjk_numeral(style: &Cjk, value: i64) -> Option<String> {
    if value == 0 {
        return Some(style.digits[0].to_string());
    }
    let mut blocks = Vec::new();
    let mut rest = value;
    while rest > 0 {
        blocks.push(rest % 10000);
        rest /= 10000;
    }
    if blocks.len() > 1 + style.groups.len() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut written = false;
    let mut zero_pending = false;
    for (k, &block) in blocks.iter().enumerate().rev() {
        if block == 0 {
            zero_pending = written;
            continue;
        }
        let digits = [block / 1000, block / 100 % 10, block / 10 % 10, block % 10];
        let mut text = String::new();
        for (i, &digit) in digits.iter().enumerate() {
            let position = 3 - i;
            if digit == 0 {
                zero_pending |= written;
                continue;
            }
            if zero_pending && style.zeros {
                text.push(style.digits[0]);
            }
            zero_pending = false;
            let leading = digits[..i].iter().all(|&earlier| earlier == 0);
            let drop = digit == 1
                && match style.drop_ones {
                    DropOnes::Always => position >= 1,
                    DropOnes::AlwaysAndMan => position >= 1 || (k == 1 && block == 1),
                    DropOnes::LeadingTen => position == 1 && leading,
                    DropOnes::Never => false,
                };
            if !drop {
                text.push(style.digits[digit as usize]);
            }
            if position >= 1 {
                text.push(style.marks[position - 1]);
            }
            written = true;
        }
        // Zeros at the end of a group are part of its marker.
        zero_pending = false;
        if k >= 1 {
            text.push(style.groups[k - 1]);
        }
        parts.push(text);
    }
    Some(parts.join(style.separator))
}

/// `ethiopic-numeric` (§ 6.4.2): the groups of four digits take ፼ once per group of 10^4 below
/// them, each is its hundreds and its tens and ones, a group of exactly one is only the marker,
/// and a hundred is ፻ with no one before it (`፻፩`, `፲፻`, `፻፼፩`).
fn ethiopic(value: i64) -> Option<String> {
    const ONES: [char; 9] = ['፩', '፪', '፫', '፬', '፭', '፮', '፯', '፰', '፱'];
    const TENS: [char; 9] = ['፲', '፳', '፴', '፵', '፶', '፷', '፸', '፹', '፺'];
    let pair = |text: &mut String, n: i64| {
        if n >= 10 {
            text.push(TENS[(n / 10 - 1) as usize]);
        }
        if n % 10 != 0 {
            text.push(ONES[(n % 10 - 1) as usize]);
        }
    };
    if value < 1 {
        return None;
    }
    let mut blocks = Vec::new();
    let mut rest = value;
    while rest > 0 {
        blocks.push(rest % 10000);
        rest /= 10000;
    }
    let mut text = String::new();
    for (k, &block) in blocks.iter().enumerate().rev() {
        if block == 0 {
            continue;
        }
        if k == 0 || block != 1 {
            let (hundreds, below) = (block / 100, block % 100);
            if hundreds > 1 {
                pair(&mut text, hundreds);
            }
            if hundreds > 0 {
                text.push('፻');
            }
            pair(&mut text, below);
        }
        text.extend(std::iter::repeat_n('፼', k));
    }
    Some(text)
}

const HIRAGANA: &str = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわゐゑをん";
const HIRAGANA_IROHA: &str = "いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす";
const KATAKANA: &str = "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヰヱヲン";
const KATAKANA_IROHA: &str = "イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメミシヱヒモセス";
const CJK_DECIMAL: &str = "〇一二三四五六七八九";
const EARTHLY_BRANCH: &str = "子丑寅卯辰巳午未申酉戌亥";
const HEAVENLY_STEM: &str = "甲乙丙丁戊己庚辛壬癸";
/// Hebrew by weight (§ 6.1.2): the thousands are the letter and a geresh (U+05F3).
const HEBREW: [(u32, &str); 37] = [
    (10000, "י׳"),
    (9000, "ט׳"),
    (8000, "ח׳"),
    (7000, "ז׳"),
    (6000, "ו׳"),
    (5000, "ה׳"),
    (4000, "ד׳"),
    (3000, "ג׳"),
    (2000, "ב׳"),
    (1000, "א׳"),
    (400, "ת"),
    (300, "ש"),
    (200, "ר"),
    (100, "ק"),
    (90, "צ"),
    (80, "פ"),
    (70, "ע"),
    (60, "ס"),
    (50, "נ"),
    (40, "מ"),
    (30, "ל"),
    (20, "כ"),
    (19, "יט"),
    (18, "יח"),
    (17, "יז"),
    (16, "טז"),
    (15, "טו"),
    (10, "י"),
    (9, "ט"),
    (8, "ח"),
    (7, "ז"),
    (6, "ו"),
    (5, "ה"),
    (4, "ד"),
    (3, "ג"),
    (2, "ב"),
    (1, "א"),
];

/// The symbols of a table of characters, one each.
fn chars_of(table: &str) -> Vec<String> {
    table.chars().map(String::from).collect()
}

/// The range a predefined style's `auto` is (CSS Counter Styles 3 § 6); a value outside it takes
/// the fallback.
fn predef_range(name: &str) -> (i64, i64) {
    match name {
        "lower-roman" | "upper-roman" => (1, 3999),
        "lower-alpha" | "lower-latin" | "upper-alpha" | "upper-latin" | "lower-greek" | "hiragana"
        | "hiragana-iroha" | "katakana" | "katakana-iroha" | "ethiopic-numeric" => (1, i64::MAX),
        "armenian" | "upper-armenian" | "lower-armenian" => (1, 9999),
        "georgian" => (1, 19999),
        "cjk-decimal" => (0, i64::MAX),
        "cjk-earthly-branch" => (1, 12),
        "cjk-heavenly-stem" => (1, 10),
        "hebrew" => (1, 10999),
        _ => (i64::MIN, i64::MAX),
    }
}

/// The `negative` of a predefined style.
fn predef_negative(name: &str) -> (&'static str, &'static str) {
    match name {
        "japanese-informal" | "japanese-formal" => ("マイナス", ""),
        "korean-hangul-formal" | "korean-hanja-informal" | "korean-hanja-formal" => ("마이너스 ", ""),
        "simp-chinese-informal" | "simp-chinese-formal" => ("负", ""),
        "trad-chinese-informal" | "trad-chinese-formal" | "cjk-ideographic" => ("負", ""),
        _ => ("-", ""),
    }
}

/// The `fallback` of a predefined style: `decimal`, but the earthly branches and heavenly stems
/// and the numerals count past their range in `cjk-decimal` (WPT `dependent-builtin`).
fn predef_fallback(name: &str) -> &'static str {
    match name {
        "cjk-earthly-branch" | "cjk-heavenly-stem" => "cjk-decimal",
        other if cjk_style(other).is_some() => "cjk-decimal",
        _ => "decimal",
    }
}

/// The `suffix` of a predefined style, which its list markers end with (CSS Counter Styles 3 § 6:
/// `. ` unless the style says otherwise; the bullets and disclosure signs are followed by a space;
/// WPT `counter-suffix`).
pub(super) fn predef_suffix(name: &str) -> &'static str {
    match name {
        "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed" => " ",
        "cjk-decimal" | "cjk-earthly-branch" | "cjk-heavenly-stem" | "hiragana" | "hiragana-iroha" | "katakana"
        | "katakana-iroha" | "japanese-informal" | "japanese-formal" | "simp-chinese-informal"
        | "simp-chinese-formal" | "trad-chinese-informal" | "trad-chinese-formal" | "cjk-ideographic" => "、",
        "korean-hangul-formal" | "korean-hanja-informal" | "korean-hanja-formal" => ", ",
        "ethiopic-numeric" => "/ ",
        _ => ". ",
    }
}

/// The representation of `value` in a predefined style, whatever its `auto` range (a rule that
/// extends the style may widen it: Chrome writes `MMMM` for 4000 in `extends upper-roman` with
/// `range: 1 infinite`); `value` is a magnitude for the styles that write a sign. None when the
/// algorithm cannot write it.
fn predef_repr(name: &str, value: i64) -> Option<String> {
    let by_weight = |table: &[(u32, u32)], lower: bool| {
        let symbols: Vec<(u32, String)> = table
            .iter()
            .filter_map(|&(weight, code)| {
                // Lower-case Armenian is 0x30 above upper-case.
                let code = if lower { code + 0x30 } else { code };
                Some((weight, char::from_u32(code)?.to_string()))
            })
            .collect();
        additive(value, &symbols)
    };
    match name {
        "decimal" => Some(value.to_string()),
        "none" => Some(String::new()),
        "decimal-leading-zero" => Some(if (0..=9).contains(&value) { format!("0{value}") } else { value.to_string() }),
        "lower-roman" => additive(value, &ROMAN).map(|text| text.to_ascii_lowercase()),
        "upper-roman" => additive(value, &ROMAN),
        "lower-alpha" | "lower-latin" => alphabetic(value, &LOWER_LATIN),
        "upper-alpha" | "upper-latin" => alphabetic(value, &UPPER_LATIN),
        "lower-greek" => alphabetic(value, &LOWER_GREEK),
        "armenian" | "upper-armenian" => by_weight(&ARMENIAN, false),
        "lower-armenian" => by_weight(&ARMENIAN, true),
        "georgian" => by_weight(&GEORGIAN, false),
        "disc" => Some("\u{2022}".into()),
        "circle" => Some("\u{25E6}".into()),
        "square" => Some("\u{25AA}".into()),
        // pyro: the direction-dependent glyphs of the disclosure styles are `disclosure_glyph`'s.
        "disclosure-open" => Some("\u{25BE}".into()),
        "disclosure-closed" => Some("\u{25B8}".into()),
        "cjk-decimal" => numeric(value, &chars_of(CJK_DECIMAL)),
        "cjk-earthly-branch" => fixed(value, 1, &chars_of(EARTHLY_BRANCH)),
        "cjk-heavenly-stem" => fixed(value, 1, &chars_of(HEAVENLY_STEM)),
        "hiragana" => alphabetic(value, &chars_of(HIRAGANA)),
        "hiragana-iroha" => alphabetic(value, &chars_of(HIRAGANA_IROHA)),
        "katakana" => alphabetic(value, &chars_of(KATAKANA)),
        "katakana-iroha" => alphabetic(value, &chars_of(KATAKANA_IROHA)),
        "hebrew" => additive(value, &HEBREW),
        "ethiopic-numeric" => ethiopic(value),
        other => match digits_from(other) {
            Some(zero) => {
                let digits: Vec<String> = (0..10).filter_map(|d| char::from_u32(zero + d)).map(String::from).collect();
                numeric(value, &digits)
            }
            None => cjk_numeral(&cjk_style(other)?, value),
        },
    }
}

/// The zero digit of a predefined numeric style with ten consecutive digits.
fn digits_from(name: &str) -> Option<u32> {
    Some(match name {
        "arabic-indic" => 0x0660,
        "persian" => 0x06F0,
        "devanagari" => 0x0966,
        "bengali" => 0x09E6,
        "gurmukhi" => 0x0A66,
        "gujarati" => 0x0AE6,
        "oriya" => 0x0B66,
        "tamil" => 0x0BE6,
        "telugu" => 0x0C66,
        "kannada" => 0x0CE6,
        "malayalam" => 0x0D66,
        "thai" => 0x0E50,
        "lao" => 0x0ED0,
        "tibetan" => 0x0F20,
        "myanmar" => 0x1040,
        "khmer" | "cambodian" => 0x17E0,
        "mongolian" => 0x1810,
        _ => return None,
    })
}

/// `symbol` as a representation: none when it alone is longer than `MAX_TEXT`.
fn single(symbol: &str) -> Option<String> {
    (symbol.len() <= MAX_TEXT).then(|| symbol.to_string())
}

fn cyclic<S: AsRef<str>>(value: i64, symbols: &[S]) -> Option<String> {
    let n = symbols.len() as i64;
    if n == 0 {
        return None;
    }
    single(symbols[(value - 1).rem_euclid(n) as usize].as_ref())
}

fn fixed<S: AsRef<str>>(value: i64, first: i64, symbols: &[S]) -> Option<String> {
    let index = usize::try_from(value.checked_sub(first)?).ok()?;
    single(symbols.get(index)?.as_ref())
}

fn symbolic<S: AsRef<str>>(value: i64, symbols: &[S]) -> Option<String> {
    let n = symbols.len() as i64;
    if value < 1 || n == 0 {
        return None;
    }
    let times = (value - 1) / n + 1;
    if times > MAX_REPEAT {
        return None;
    }
    let symbol: &str = symbols[((value - 1) % n) as usize].as_ref();
    // The bytes are counted before the symbol is repeated (the count alone bounds nothing).
    if (times as usize).checked_mul(symbol.len())? > MAX_TEXT {
        return None;
    }
    Some(symbol.repeat(times as usize))
}

fn alphabetic<S: AsRef<str>>(value: i64, symbols: &[S]) -> Option<String> {
    let n = symbols.len() as i64;
    if value < 1 || n < 2 {
        return None;
    }
    let mut value = value;
    let mut parts = Vec::new();
    while value > 0 {
        value -= 1;
        parts.push(symbols[(value % n) as usize].as_ref());
        value /= n;
    }
    // (At most 63 digits: the parts are references, the sum is taken before the string is made.)
    (parts.iter().map(|part| part.len()).sum::<usize>() <= MAX_TEXT).then(|| parts.into_iter().rev().collect())
}

/// `value` (not negative: the caller writes the sign) in the positional system of `symbols`.
fn numeric<S: AsRef<str>>(value: i64, symbols: &[S]) -> Option<String> {
    let n = symbols.len() as u64;
    if n < 2 {
        return None;
    }
    let mut magnitude = value.unsigned_abs();
    let mut parts = Vec::new();
    loop {
        parts.push(symbols[(magnitude % n) as usize].as_ref());
        magnitude /= n;
        if magnitude == 0 {
            break;
        }
    }
    (parts.iter().map(|part| part.len()).sum::<usize>() <= MAX_TEXT).then(|| parts.into_iter().rev().collect())
}

/// `value` as a sum of the weights of `tuples` (heaviest first), each as often as it fits; a
/// weight of 0 is for 0 alone (§ 3.5).
fn additive<S: AsRef<str>>(value: i64, tuples: &[(u32, S)]) -> Option<String> {
    if value < 0 {
        return None;
    }
    if value == 0 {
        return tuples.iter().find(|(weight, _)| *weight == 0).and_then(|(_, symbol)| single(symbol.as_ref()));
    }
    let mut value = value;
    let mut text = String::new();
    let mut count = 0i64;
    for (weight, symbol) in tuples {
        let weight = i64::from(*weight);
        if weight == 0 {
            continue;
        }
        let symbol: &str = symbol.as_ref();
        let times = value / weight;
        count += times;
        if count > MAX_REPEAT {
            return None;
        }
        // The bytes of the symbols so far, counted before they are added.
        if (times as usize).checked_mul(symbol.len()).and_then(|bytes| bytes.checked_add(text.len()))? > MAX_TEXT {
            return None;
        }
        for _ in 0..times {
            text.push_str(symbol);
        }
        value %= weight;
    }
    (value == 0).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::format;
    use style::{counter_style::CounterStyle, values::CustomIdent, Atom};

    fn named(value: i32, name: &str) -> String {
        format(value, &CounterStyle::Name(CustomIdent(Atom::from(name))))
    }

    #[test]
    fn predefined_styles() {
        assert_eq!(named(-3, "decimal"), "-3");
        assert_eq!(named(7, "decimal-leading-zero"), "07");
        assert_eq!(named(1994, "upper-roman"), "MCMXCIV");
        assert_eq!(named(4, "lower-roman"), "iv");
        assert_eq!(named(0, "upper-roman"), "0");
        assert_eq!(named(4000, "lower-roman"), "4000");
        assert_eq!(named(28, "lower-alpha"), "ab");
        assert_eq!(named(0, "upper-latin"), "0");
        assert_eq!(named(25, "lower-greek"), "\u{3B1}\u{3B1}");
        assert_eq!(named(1, "armenian"), "\u{531}");
        assert_eq!(named(1, "lower-armenian"), "\u{561}");
        assert_eq!(named(19, "georgian"), "\u{10D8}\u{10D7}");
        assert_eq!(named(5, "disc"), "\u{2022}");
        assert_eq!(named(3, "none-such"), "3");
        assert_eq!(format(3, &CounterStyle::None), "");
        assert_eq!(named(3, "none"), "");
    }

    /// The East Asian, Hebrew and Ethiopic styles at the values the references of WPT
    /// css-counter-styles (`cjk-decimal` ... `trad-chinese-informal`, extended ranges included)
    /// list; a value out of a style's range is its fallback's.
    #[test]
    fn east_asian_hebrew_ethiopic_styles() {
    /// (style, value, what the references of WPT css-counter-styles expect, without the suffix).
    const CASES: &[(&str, i32, &str)] = &[
        ("simp-chinese-informal", -1, "负一"),
        ("simp-chinese-informal", 0, "零"),
        ("simp-chinese-informal", 1, "一"),
        ("simp-chinese-informal", 101, "一百零一"),
        ("simp-chinese-informal", 1010, "一千零一十"),
        ("simp-chinese-informal", 1065, "一千零六十五"),
        ("simp-chinese-informal", 10001, "一万零一"),
        ("simp-chinese-informal", 11000, "一万一千"),
        ("simp-chinese-informal", 12345, "一万二千三百四十五"),
        ("simp-chinese-informal", 100100000, "一亿零十万"),
        ("simp-chinese-informal", 2147483647, "二十一亿四千七百四十八万三千六百四十七"),
        ("simp-chinese-formal", -1, "负壹"),
        ("simp-chinese-formal", 0, "零"),
        ("simp-chinese-formal", 1, "壹"),
        ("simp-chinese-formal", 101, "壹佰零壹"),
        ("simp-chinese-formal", 10001, "壹万零壹"),
        ("simp-chinese-formal", 12345, "壹万贰仟叁佰肆拾伍"),
        ("simp-chinese-formal", 2147483647, "贰拾壹亿肆仟柒佰肆拾捌万叁仟陆佰肆拾柒"),
        ("trad-chinese-informal", -1, "負一"),
        ("trad-chinese-informal", 0, "零"),
        ("trad-chinese-informal", 1, "一"),
        ("trad-chinese-informal", 101, "一百零一"),
        ("trad-chinese-informal", 10001, "一萬零一"),
        ("trad-chinese-informal", 12345, "一萬二千三百四十五"),
        ("trad-chinese-informal", 2147483647, "二十一億四千七百四十八萬三千六百四十七"),
        ("trad-chinese-formal", -1, "負壹"),
        ("trad-chinese-formal", 0, "零"),
        ("trad-chinese-formal", 1, "壹"),
        ("trad-chinese-formal", 101, "壹佰零壹"),
        ("trad-chinese-formal", 1010, "壹仟零壹拾"),
        ("trad-chinese-formal", 1065, "壹仟零陸拾伍"),
        ("trad-chinese-formal", 10001, "壹萬零壹"),
        ("trad-chinese-formal", 11000, "壹萬壹仟"),
        ("trad-chinese-formal", 12345, "壹萬貳仟參佰肆拾伍"),
        ("trad-chinese-formal", 100100000, "壹億零壹拾萬"),
        ("trad-chinese-formal", 2147483647, "貳拾壹億肆仟柒佰肆拾捌萬參仟陸佰肆拾柒"),
        ("japanese-informal", -1, "マイナス一"),
        ("japanese-informal", 0, "〇"),
        ("japanese-informal", 1, "一"),
        ("japanese-informal", 101, "百一"),
        ("japanese-formal", -1, "マイナス壱"),
        ("japanese-formal", 0, "零"),
        ("japanese-formal", 1, "壱"),
        ("japanese-formal", 101, "壱百壱"),
        ("japanese-formal", 1065, "壱阡六拾伍"),
        ("korean-hangul-formal", -1, "마이너스 일"),
        ("korean-hangul-formal", 0, "영"),
        ("korean-hangul-formal", 1, "일"),
        ("korean-hangul-formal", 101, "일백일"),
        ("korean-hangul-formal", 1010, "일천일십"),
        ("korean-hangul-formal", 1065, "일천육십오"),
        ("korean-hangul-formal", 10001, "일만 일"),
        ("korean-hangul-formal", 11000, "일만 일천"),
        ("korean-hangul-formal", 12345, "일만 이천삼백사십오"),
        ("korean-hangul-formal", 100100000, "일억 일십만"),
        ("korean-hangul-formal", 2147483647, "이십일억 사천칠백사십팔만 삼천육백사십칠"),
        ("korean-hanja-formal", -1, "마이너스 壹"),
        ("korean-hanja-formal", 0, "零"),
        ("korean-hanja-formal", 1, "壹"),
        ("korean-hanja-formal", 101, "壹百壹"),
        ("korean-hanja-formal", 10001, "壹萬 壹"),
        ("korean-hanja-formal", 12345, "壹萬 貳仟參百四拾五"),
        ("korean-hanja-formal", 2147483647, "貳拾壹億 四仟七百四拾八萬 參仟六百四拾七"),
        ("korean-hanja-informal", -1, "마이너스 一"),
        ("korean-hanja-informal", 0, "零"),
        ("korean-hanja-informal", 1, "一"),
        ("korean-hanja-informal", 101, "百一"),
        ("korean-hanja-informal", 1065, "千六十五"),
        ("cjk-ideographic", -1, "負一"),
        ("cjk-ideographic", 0, "零"),
        ("cjk-ideographic", 1, "一"),
        ("cjk-ideographic", 101, "一百零一"),
        ("cjk-ideographic", 1010, "一千零一十"),
        ("cjk-ideographic", 10001, "一萬零一"),
        ("cjk-ideographic", 11000, "一萬一千"),
        ("cjk-ideographic", 12345, "一萬二千三百四十五"),
        ("cjk-ideographic", 100100000, "一億零十萬"),
        ("cjk-ideographic", 2147483647, "二十一億四千七百四十八萬三千六百四十七"),
        ("cjk-decimal", -1, "-1"),
        ("cjk-decimal", 0, "〇"),
        ("cjk-decimal", 1, "一"),
        ("cjk-decimal", 101, "一〇一"),
        ("cjk-decimal", 1065, "一〇六五"),
        ("cjk-decimal", 12345, "一二三四五"),
        ("cjk-earthly-branch", 1, "子"),
        ("cjk-earthly-branch", 13, "一三"),
        ("cjk-earthly-branch", 101, "一〇一"),
        ("cjk-earthly-branch", 1065, "一〇六五"),
        ("cjk-heavenly-stem", 1, "甲"),
        ("cjk-heavenly-stem", 101, "一〇一"),
        ("cjk-heavenly-stem", 1065, "一〇六五"),
        ("hiragana", 1, "あ"),
        ("hiragana", 13, "す"),
        ("hiragana", 49, "ああ"),
        ("hiragana", 101, "いお"),
        ("hiragana", 1065, "にけ"),
        ("hiragana-iroha", 1, "い"),
        ("hiragana-iroha", 13, "わ"),
        ("hiragana-iroha", 101, "ろと"),
        ("hiragana-iroha", 1065, "らけ"),
        ("katakana", 1, "ア"),
        ("katakana", 13, "ス"),
        ("katakana", 49, "アア"),
        ("katakana", 101, "イオ"),
        ("katakana", 1065, "ニケ"),
        ("katakana-iroha", 1, "イ"),
        ("katakana-iroha", 13, "ワ"),
        ("katakana-iroha", 101, "ロト"),
        ("katakana-iroha", 1065, "ラケ"),
        ("hebrew", 1, "א"),
        ("hebrew", 13, "יג"),
        ("hebrew", 101, "קא"),
        ("hebrew", 555, "תקנה"),
        ("hebrew", 3256, "ג׳רנו"),
        ("ethiopic-numeric", -1, "-1"),
        ("ethiopic-numeric", 0, "0"),
        ("ethiopic-numeric", 1, "፩"),
        ("ethiopic-numeric", 101, "፻፩"),
        ("ethiopic-numeric", 1065, "፲፻፷፭"),
        ("ethiopic-numeric", 1000001, "፻፼፩"),
        ("ethiopic-numeric", 78010092, "፸፰፻፩፼፺፪"),
    ];
        for &(style, value, expected) in CASES {
            assert_eq!(named(value, style), expected, "{style} {value}");
        }
        // Out of the range: `decimal`, or `cjk-decimal` past the earthly branches.
        assert_eq!(named(-1, "cjk-decimal"), "-1");
        assert_eq!(named(13, "cjk-earthly-branch"), "\u{4E00}\u{4E09}");
        assert_eq!(named(11000, "hebrew"), "11000");
        assert_eq!(named(0, "hiragana"), "0");
    }

    #[test]
    fn suffixes() {
        use super::predef_suffix;
        assert_eq!(predef_suffix("decimal"), ". ");
        assert_eq!(predef_suffix("cjk-decimal"), "\u{3001}");
        assert_eq!(predef_suffix("korean-hangul-formal"), ", ");
        assert_eq!(predef_suffix("ethiopic-numeric"), "/ ");
        assert_eq!(predef_suffix("hebrew"), ". ");
        assert_eq!(predef_suffix("disc"), " ");
    }
}

/// The output cap (`MAX_TEXT`): every case below was a page-sized allocation before it (a
/// 64 KiB symbol at a value of half a million asked for 32 GiB). Each is checked by the text it
/// makes, which is the style's fallback (`decimal`) where the representation would be too long;
/// nothing here allocates what the cap refuses.
#[cfg(test)]
mod output_cap_tests {
    use super::{
        Algo, Def, LOWER_LATIN, MAX_PAD, MAX_REPEAT, MAX_TEXT, ROMAN, additive, alphabetic, cyclic, fixed, numeric,
        represent, symbolic,
    };

    fn text(def: &Def, value: i32) -> String {
        represent(None, def, value, 0)
    }

    fn symbols(list: &[&str]) -> Vec<String> {
        list.iter().map(|symbol| symbol.to_string()).collect()
    }

    fn long(bytes: usize) -> String {
        "a".repeat(bytes)
    }

    #[test]
    fn ordinary_representations_are_unchanged() {
        assert_eq!(symbolic(1, &["x", "y"]).as_deref(), Some("x"));
        assert_eq!(symbolic(2, &["x", "y"]).as_deref(), Some("y"));
        assert_eq!(symbolic(5, &["x", "y"]).as_deref(), Some("xxx"));
        assert_eq!(additive(1994, &ROMAN).as_deref(), Some("MCMXCIV"));
        assert_eq!(additive(7, &[(5, "V"), (1, "I")]).as_deref(), Some("VII"));
        assert_eq!(additive(0, &[(1, "I"), (0, "nil")]).as_deref(), Some("nil"));
        assert_eq!(numeric(5, &["0", "1"]).as_deref(), Some("101"));
        assert_eq!(alphabetic(28, &LOWER_LATIN).as_deref(), Some("ab"));
        assert_eq!(cyclic(4, &["a", "b", "c"]).as_deref(), Some("a"));
        assert_eq!(fixed(2, 1, &["a", "b", "c"]).as_deref(), Some("b"));
        let def = Def { pad: Some((3, "*".into())), ..Def::with(Algo::Symbolic(symbols(&["x"]))) };
        assert_eq!(text(&def, 1), "**x");
        let def = Def { negative: Some(("(".into(), ")".into())), ..Def::with(Algo::Numeric(symbols(&["0", "1"]))) };
        assert_eq!(text(&def, -5), "(101)");
        // The count cap is what it was: an empty symbol has no bytes, so only the count stops it.
        assert_eq!(symbolic(MAX_REPEAT, &[""]).as_deref(), Some(""));
        assert_eq!(symbolic(MAX_REPEAT + 1, &[""]), None);
    }

    #[test]
    fn symbolic_stops_at_the_byte_cap_not_the_repeat_count() {
        // As many bytes as the cap allows, and one more.
        assert_eq!(symbolic(MAX_TEXT as i64, &["a"]).map(|text| text.len()), Some(MAX_TEXT));
        assert_eq!(symbolic(MAX_TEXT as i64 + 1, &["a"]), None);
        // The repeat count is far under MAX_REPEAT in each of these.
        let symbol = long(1000);
        assert_eq!(symbolic(2000, &[symbol.as_str()]), None);
        let def = Def::with(Algo::Symbolic(vec![symbol]));
        assert_eq!(text(&def, 2000), "2000", "the fallback is decimal");
        let def = Def::with(Algo::Symbolic(vec![long(MAX_TEXT)]));
        assert_eq!(symbolic(1 << 19, &[long(MAX_TEXT).as_str()]), None);
        assert_eq!(text(&def, 1 << 19), (1 << 19).to_string());
        assert_eq!(text(&def, 1).len(), MAX_TEXT, "one copy of a symbol of the cap's size is still its representation");
        assert_eq!(text(&def, 2), "2");
        assert_eq!(text(&def, i32::MAX), i32::MAX.to_string());
    }

    #[test]
    fn additive_stops_at_the_byte_cap_not_the_repeat_count() {
        assert_eq!(additive(MAX_TEXT as i64, &[(1, "a")]).map(|text| text.len()), Some(MAX_TEXT));
        assert_eq!(additive(MAX_TEXT as i64 + 1, &[(1, "a")]), None);
        let symbol = long(1000);
        assert_eq!(additive(100_000, &[(1, symbol.as_str())]), None);
        let def = Def::with(Algo::Additive(vec![(1, symbol)]));
        assert_eq!(text(&def, 100_000), "100000");
        // Over several weights, the bytes of all of them count: 200 copies of 400 bytes.
        let heavy = long(400);
        let tuples = [(100, heavy.as_str()), (1, "b")];
        assert_eq!(additive(250, &tuples).map(|text| text.len()), Some(2 * 400 + 50));
        assert_eq!(additive(20_000, &tuples), None);
        // A symbol for 0 is one copy, bounded the same way.
        let zero = long(MAX_TEXT + 1);
        assert_eq!(additive(0, &[(1, "I"), (0, zero.as_str())]), None);
    }

    #[test]
    fn a_pad_symbol_is_counted_in_bytes() {
        // 4095 copies of a 64 KiB symbol would be 256 MiB.
        let def = Def { pad: Some((MAX_PAD, long(MAX_TEXT))), ..Def::with(Algo::Cyclic(symbols(&["x"]))) };
        assert_eq!(text(&def, 1), "1");
        // A minimum length over MAX_PAD pads to MAX_PAD, as before.
        let def = Def { pad: Some((usize::MAX, "*".into())), ..Def::with(Algo::Cyclic(symbols(&["x"]))) };
        let padded = text(&def, 1);
        assert_eq!((padded.len(), padded.ends_with('x')), (MAX_PAD, true));
        // The text and the pad together are counted: 100 copies of a 600-byte pad symbol.
        let def = Def { pad: Some((101, long(600))), ..Def::with(Algo::Cyclic(symbols(&["x"]))) };
        assert_eq!(text(&def, 1).len(), 100 * 600 + 1);
        let def = Def { pad: Some((200, long(600))), ..Def::with(Algo::Cyclic(symbols(&["x"]))) };
        assert_eq!(text(&def, 1), "1");
    }

    #[test]
    fn digits_of_long_symbols_are_counted_in_bytes() {
        // 31 digits of 20,000 bytes would be 620,000 bytes.
        let digits = [long(20_000), "b".repeat(20_000)];
        assert_eq!(numeric(i64::from(i32::MAX), &digits), None);
        assert_eq!(alphabetic(i64::from(i32::MAX), &digits), None);
        let def = Def::with(Algo::Numeric(digits.to_vec()));
        assert_eq!(text(&def, i32::MAX), i32::MAX.to_string());
        let def = Def::with(Algo::Alphabetic(digits.to_vec()));
        assert_eq!(text(&def, i32::MAX), i32::MAX.to_string());
        // Three digits are 60,000 bytes: under the cap.
        assert_eq!(numeric(5, &digits).map(|text| text.len()), Some(3 * 20_000));
        assert_eq!(text(&Def::with(Algo::Numeric(digits.to_vec())), 5).len(), 3 * 20_000);
    }

    #[test]
    fn one_symbol_longer_than_the_cap_has_no_representation() {
        let big = long(MAX_TEXT + 1);
        let fits = long(MAX_TEXT);
        assert_eq!(cyclic(3, &[big.as_str()]), None);
        assert_eq!(fixed(1, 1, &[big.as_str()]), None);
        assert_eq!(text(&Def::with(Algo::Cyclic(vec![big.clone()])), 3), "3");
        assert_eq!(text(&Def::with(Algo::Fixed(1, vec![big])), 1), "1");
        assert_eq!(text(&Def::with(Algo::Cyclic(vec![fits.clone()])), 3), fits);
        assert_eq!(text(&Def::with(Algo::Fixed(1, vec![fits.clone()])), 1), fits);
    }

    #[test]
    fn a_long_negative_sign_is_counted() {
        let digits = symbols(&["0", "1"]);
        let def = Def { negative: Some((long(MAX_TEXT), String::new())), ..Def::with(Algo::Numeric(digits.clone())) };
        assert_eq!(text(&def, -5), "-5", "the sign and the digits together are over the cap: decimal");
        assert_eq!(text(&def, 5), "101", "a positive value has no sign");
        let def = Def { negative: Some((long(MAX_TEXT - 3), String::new())), ..Def::with(Algo::Numeric(digits)) };
        assert_eq!(text(&def, -5).len(), MAX_TEXT, "exactly the cap is allowed");
    }

    #[test]
    fn a_style_that_cannot_make_the_value_ends_in_decimal() {
        // No symbols: no representation; the fallback is decimal, and past the 16th fallback of a
        // chain (`represent` is handed the depth it is at) it stops and writes the number. (A cycle
        // of rules needs a document: see style_scoping_round4.rs in pyro-render.)
        let empty = Def::with(Algo::Symbolic(Vec::new()));
        assert_eq!(text(&empty, 7), "7");
        assert_eq!(represent(None, &empty, 7, 15), "7");
        assert_eq!(represent(None, &empty, 7, 16), "7");
        assert_eq!(represent(None, &empty, -7, 255), "-7");
    }
}
