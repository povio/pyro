//! Document-scoped iframe lifecycle notifications, independent of loader events.
use crate::node::NIL;
use crate::{Dom, DomResult, NodeId};
use markup5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IframeAttribute {
    Src,
    Srcdoc,
    Name,
    Sandbox,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IframeChange {
    Connected,
    Disconnected,
    /// An `<object>`/`<embed>` still connected in the DOM changed `data`/`src` or `type` so it
    /// no longer represents a document: its child navigable must be destroyed in a queued DOM
    /// manipulation task rather than synchronously during attribute mutation.
    ObjectDisconnected,
    /// Disconnected while preparing a `<template for>` content patch: its `pagehide` runs with
    /// the document's throw-on-dynamic-markup-insertion counter incremented.
    DisconnectedInPatch,
    AttributeChanged(IframeAttribute),
    /// HTML "prepare the script element" is due for a `<script>` the parser
    /// did not insert: it became connected, had a child inserted, or got a
    /// `src` attribute it lacked. Queued with the iframe events because both
    /// are post-connection steps and run in one (tree) order.
    Script,
    /// A permission element (`<geolocation>`, `<install>`, `<usermedia>`, `<camera>`,
    /// `<microphone>`: WICG PEPC, tentative) became connected: it registers and checks its
    /// validity (`validationstatuschange`). A post-connection step like the others.
    PermissionElement,
    /// A `<meta http-equiv="Content-Security-Policy">` joined the document's policies: what
    /// the realm derives from them (the compile-strings level of eval and Function) is read
    /// again before the inserting call returns, as a script that runs next would see it.
    Policy,
    /// The first `<base href>` of a document with a `base-uri` policy came, moved or changed
    /// ([`Dom::take_pending_base_checks`]): its CSP check runs before the inserting call returns,
    /// so no URL a script resolves next uses a `<base>` the policies refuse (or ignores one they allow).
    BaseUri,
    /// A `<meta name=referrer>` or `<meta http-equiv=default-style>` became connected:
    /// its post-insertion steps run in tree order with sibling `<script>` elements.
    Meta,
    /// A declarative WebMCP `<form toolname=...>` or one of its controls was added, removed, or mutated.
    WebMcpDirty,
    /// An active declarative WebMCP `<form>` (awaiting manual submission) was removed or lost required tool attrs.
    WebMcpFormRemoved,
    /// A `<selectedcontent>` became connected: its post-connection steps run in tree order with `<script>`.
    SelectedContent,
    /// An `<option>` became connected: its post-connection steps update its `<select>`'s `<selectedcontent>` if pending.
    Option,
    /// A buffered `<template for>` finished closing in a live document parse: remove it after its
    /// inserted `<script>` elements have run (`IframeChange::Script`).
    RemoveTemplate,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IframeEvent {
    pub node: NodeId,
    pub change: IframeChange,
}

#[derive(Default)]
pub(crate) struct IframeQueue {
    documents: FxHashSet<NodeId>,
    events: FxHashMap<NodeId, Vec<IframeEvent>>,
    /// `<object>`/`<embed>` elements whose fetched resource turned out to be a document (its
    /// Content-Type; [`Dom::set_object_document`]), until their `data`/`src` or `type` changes.
    document_objects: FxHashSet<NodeId>,
    /// `<object>`/`<embed>` elements with a child navigable (their `Connected` queued, not yet
    /// their `Disconnected`): what an attribute change compares against.
    object_frames: FxHashSet<NodeId>,
    /// True while `template_patch::Patches::prepare` is removing patched-over nodes.
    in_template_patch: bool,
}
impl Dom {
    pub(crate) fn set_in_template_patch(&mut self, active: bool) {
        self.iframes.in_template_patch = active;
    }
    /// Registers a browsing-context document and queues its existing iframes.
    /// Inert/parser-only documents are not watched unless explicitly registered.
    pub fn watch_iframes(&mut self, document: NodeId) -> DomResult<()> {
        let idx = self.check(document)?;
        if self.iframes.documents.insert(document) {
            self.iframes_after_insert(idx);
        }
        Ok(())
    }
    /// Releases queued nodes for a replaced/disposed browsing context.
    pub fn unwatch_iframes(&mut self, document: NodeId) {
        self.iframes.documents.remove(&document);
        self.drop_media_events(document);
        for event in self.take_iframe_events(document) {
            self.release(event.node);
        }
    }
    /// Whether `document` is a watched browsing-context document.
    pub(crate) fn is_watched_document(&self, document: NodeId) -> bool {
        self.iframes.documents.contains(&document)
    }
    /// Transfers pinned events to the caller. Call `release(event.node)` once
    /// per event after callbacks, including skipped events. Other documents'
    /// queues are untouched; loader resource draining does not consume these.
    /// Whether any document has queued iframe events.
    pub fn has_iframe_events(&self) -> bool {
        self.iframes.events.values().any(|v| !v.is_empty())
    }
    pub fn take_iframe_events(&mut self, document: NodeId) -> Vec<IframeEvent> {
        self.iframes.events.remove(&document).unwrap_or_default()
    }
    fn iframe_document(&self, idx: u32) -> Option<NodeId> {
        let doc = self.id_of(self.n(idx).owner_doc);
        (self.iframes.documents.contains(&doc) && self.is_connected_idx(idx)).then_some(doc)
    }
    fn iframe_element(&self, idx: u32) -> bool {
        // `<frame>` creates a child navigable like `<iframe>` does, and so does an `<object>` or
        // `<embed>` whose resource is a document.
        self.n(idx).element().is_some_and(|e| {
            e.is_html()
                && (matches!(e.name.local, local_name!("iframe") | local_name!("frame"))
                    || (is_object_or_embed(e)
                        && self.iframes.document_objects.contains(&self.id_of(idx))
                        && !self.nested_in_content(idx)))
        })
    }
    /// Whether `idx` has an ancestor media element, or an ancestor `<object>` that shows a document
    /// rather than its fallback content: an `<object>` or `<embed>` there represents nothing (HTML
    /// "the embed element", "the object element").
    fn nested_in_content(&self, idx: u32) -> bool {
        let mut i = self.n(idx).parent;
        while i != NIL {
            if let Some(e) = self.n(i).element().filter(|e| e.is_html()) {
                if matches!(e.name.local, local_name!("video") | local_name!("audio")) {
                    return true;
                }
                if e.name.local == local_name!("object") && self.iframe_element(i) {
                    return true;
                }
            }
            i = self.n(i).parent;
        }
        false
    }
    /// The `<object>`/`<embed>` elements under the object `idx`, whose showing a document or not
    /// changed: each one's child navigable comes or goes with it.
    fn refresh_nested_objects(&mut self, idx: u32) {
        let mut nested = Vec::new();
        let mut i = self.next_shadow_including(idx, idx);
        while i != NIL {
            if self.n(i).element().is_some_and(is_object_or_embed) {
                nested.push(i);
            }
            i = self.next_shadow_including(i, idx);
        }
        let Some(document) = self.iframe_document(idx) else { return };
        for i in nested {
            let node = self.id_of(i);
            match (self.iframes.object_frames.contains(&node), self.iframe_element(i)) {
                (false, true) => self.iframe_event(document, i, IframeChange::Connected),
                (true, false) => self.iframe_event(document, i, IframeChange::Disconnected),
                _ => {}
            }
        }
    }
    fn iframe_event(&mut self, document: NodeId, idx: u32, change: IframeChange) {
        // A `<use>` instance's frames load nothing and its scripts never run.
        if self.in_ua_shadow_tree(idx) {
            return;
        }
        let node = self.id_of(idx);
        if self.n(idx).element().is_some_and(is_object_or_embed) {
            match change {
                IframeChange::Connected => {
                    self.iframes.object_frames.insert(node);
                }
                IframeChange::Disconnected | IframeChange::ObjectDisconnected => {
                    self.iframes.object_frames.remove(&node);
                }
                _ => {}
            }
        }
        let change = if change == IframeChange::Disconnected && self.iframes.in_template_patch {
            IframeChange::DisconnectedInPatch
        } else {
            change
        };
        self.add_ref(node).expect("live iframe");
        self.iframes.events.entry(document).or_default().push(IframeEvent { node, change });
        self.touch_hook();
    }
    fn iframe_subtree(&self, root: u32) -> Vec<u32> {
        let mut frames = Vec::new();
        // Children before shadow trees, in tree order.
        let mut idx = root;
        while idx != NIL {
            if self.iframe_element(idx) {
                frames.push(idx);
            }
            idx = self.next_shadow_including_light_first(idx, root);
        }
        frames
    }
    /// Whether `idx` is a script element "prepare the script element" can
    /// still run: not started, and not one the parser drives itself.
    fn preparable_script(&self, idx: u32) -> bool {
        use crate::node::element_flags::{PARSER_INSERTED, SCRIPT_ALREADY_STARTED};
        self.n(idx).element().is_some_and(|e| {
            e.name.local == local_name!("script")
                && (e.is_html() || e.name.ns == markup5ever::ns!(svg))
                && e.flags & (PARSER_INSERTED | SCRIPT_ALREADY_STARTED) == 0
        })
    }
    /// Whether `idx` is an HTML permission element ([`IframeChange::PermissionElement`]).
    fn permission_element(&self, idx: u32) -> bool {
        self.n(idx).element().is_some_and(|e| {
            e.is_html() && matches!(&*e.name.local, "geolocation" | "install" | "usermedia" | "camera" | "microphone")
        })
    }
    fn post_insertion_meta(&self, idx: u32) -> bool {
        let n = self.n(idx);
        if !n.in_document_tree() {
            return false;
        }
        let Some(e) = n.element() else { return false };
        if !e.is_html() || e.name.local != local_name!("meta") {
            return false;
        }
        if e.flags & crate::node::element_flags::PARSER_INSERTED != 0 {
            return false;
        }
        e.attr_local(&local_name!("name")).is_some_and(|v| v.eq_ignore_ascii_case("referrer"))
            || e.attr_local(&local_name!("http-equiv")).is_some_and(|v| v.eq_ignore_ascii_case("default-style"))
    }
    pub(crate) fn is_webmcp_form_idx(&self, idx: u32) -> bool {
        self.n(idx).element().is_some_and(|e| {
            e.is_html()
                && e.name.local == local_name!("form")
                && e.attr_local(&markup5ever::LocalName::from("toolname")).is_some()
        })
    }
    fn is_webmcp_control_or_option(&self, idx: u32) -> bool {
        self.n(idx).element().is_some_and(|e| {
            e.is_html()
                && matches!(
                    &*e.name.local,
                    "form" | "input" | "select" | "textarea" | "option" | "optgroup"
                )
        })
    }
    fn inside_html_form_idx(&self, mut idx: u32) -> bool {
        while idx != NIL {
            if self.n(idx).element().is_some_and(|e| e.is_html() && e.name.local == local_name!("form")) {
                return true;
            }
            idx = self.n(idx).parent;
        }
        false
    }
    /// The iframes and preparable scripts of `root`'s subtree in
    /// shadow-including tree order: the order of their post-connection steps.
    fn post_connection_subtree(&mut self, root: u32) -> Vec<(u32, IframeChange)> {
        let mut found = Vec::new();
        let mut dirty_webmcp = false;
        let mut idx = root;
        while idx != NIL {
            if self.iframe_element(idx) {
                found.push((idx, IframeChange::Connected));
            } else if self.preparable_script(idx) {
                found.push((idx, IframeChange::Script));
            } else if self.permission_element(idx) {
                found.push((idx, IframeChange::PermissionElement));
            } else if self.post_insertion_meta(idx) {
                found.push((idx, IframeChange::Meta));
            } else if self.selectedcontent_seen {
                if self.html_local(idx) == Some(&local_name!("selectedcontent")) {
                    found.push((idx, IframeChange::SelectedContent));
                } else if self.html_local(idx) == Some(&local_name!("option")) {
                    found.push((idx, IframeChange::Option));
                }
            }
            if self.is_webmcp_form_idx(idx) {
                self.tool_forms_seen = true;
                dirty_webmcp = true;
            } else if self.tool_forms_seen && (self.is_webmcp_control_or_option(idx) || self.inside_html_form_idx(idx)) {
                dirty_webmcp = true;
            }
            idx = self.next_shadow_including(idx, root);
        }
        if dirty_webmcp {
            found.push((root, IframeChange::WebMcpDirty));
        }
        found
    }
    pub(crate) fn iframes_after_insert(&mut self, idx: u32) {
        // Nearly every inserted subtree holds neither an iframe nor a
        // script: its nodes are looked at before the document is looked up.
        if !self.is_connected_idx(idx) {
            return;
        }
        let found = self.post_connection_subtree(idx);
        if found.is_empty() {
            return;
        }
        let Some(document) = self.iframe_document(idx) else { return };
        for (node, change) in found {
            self.iframe_event(document, node, change);
        }
    }
    /// `iframes_after_insert` for a node without children or shadow root
    /// (`resources_after_parser_insert`): the node's own kind decides first.
    pub(crate) fn iframe_after_parser_insert(&mut self, idx: u32) {
        if self.is_webmcp_form_idx(idx) {
            self.tool_forms_seen = true;
            if let Some(document) = self.iframe_document(idx) {
                self.iframe_event(document, idx, IframeChange::WebMcpDirty);
            }
        } else if self.tool_forms_seen && (self.is_webmcp_control_or_option(idx) || self.inside_html_form_idx(idx)) {
            if let Some(document) = self.iframe_document(idx) {
                self.iframe_event(document, idx, IframeChange::WebMcpDirty);
            }
        }
        let change = if self.iframe_element(idx) {
            IframeChange::Connected
        } else if self.preparable_script(idx) {
            IframeChange::Script
        } else if self.permission_element(idx) {
            IframeChange::PermissionElement
        } else if self.post_insertion_meta(idx) {
            IframeChange::Meta
        } else {
            return;
        };
        if let Some(document) = self.iframe_document(idx) {
            self.iframe_event(document, idx, change);
        }
    }
    /// Queues "prepare the script element" for the connected script `idx`
    /// (HTML's script "children changed steps" and `src` attribute steps).
    /// Returns whether it was queued.
    pub(crate) fn script_steps_due(&mut self, idx: u32) -> bool {
        if !self.preparable_script(idx) {
            return false;
        }
        match self.iframe_document(idx) {
            Some(document) => {
                self.iframe_event(document, idx, IframeChange::Script);
                true
            }
            None => false,
        }
    }
    pub(crate) fn queue_remove_template(&mut self, node: NodeId) {
        let Ok(idx) = self.check(node) else { return };
        if let Some(document) = self.iframe_document(idx) {
            self.iframe_event(document, idx, IframeChange::RemoveTemplate);
        }
    }
    /// Queues [`IframeChange::Policy`] for the CSP `<meta>` `idx` that just joined its document's
    /// policies.
    pub(crate) fn policy_meta_added(&mut self, idx: u32) {
        if let Some(document) = self.iframe_document(idx) {
            self.iframe_event(document, idx, IframeChange::Policy);
        }
    }
    /// Queues [`IframeChange::BaseUri`] at the `<base>` `el` that is its document's candidate.
    pub(crate) fn base_uri_check_due(&mut self, el: NodeId) {
        let Ok(idx) = self.check(el) else { return };
        if let Some(document) = self.iframe_document(idx) {
            self.iframe_event(document, idx, IframeChange::BaseUri);
        }
    }
    pub(crate) fn iframes_before_remove(&mut self, idx: u32) {
        if !self.is_connected_idx(idx) {
            return;
        }
        if !self.top_layer.tool_forms.is_empty() {
            if let Some(document) = self.iframe_document(idx) {
                let mut removed_forms = Vec::new();
                let mut cur = idx;
                while cur != NIL {
                    if self.is_tool_form_active_idx(cur) {
                        removed_forms.push(cur);
                    }
                    cur = self.next_shadow_including(cur, idx);
                }
                for f in removed_forms {
                    self.iframe_event(document, f, IframeChange::WebMcpFormRemoved);
                }
            }
        }
        if self.tool_forms_seen {
            let mut cur = idx;
            let mut touched = self.inside_html_form_idx(idx);
            if !touched {
                while cur != NIL {
                    if self.is_webmcp_control_or_option(cur) {
                        touched = true;
                        break;
                    }
                    cur = self.next_shadow_including(cur, idx);
                }
            }
            if touched {
                if let Some(document) = self.iframe_document(idx) {
                    self.iframe_event(document, idx, IframeChange::WebMcpDirty);
                }
            }
        }
        if !self.iframe_seen {
            return;
        }
        if !self.tracked_iframes_overflow && !self.has_tracked_in_subtree(&self.tracked_iframes, idx) {
            return;
        }
        let frames = self.iframe_subtree(idx);
        if frames.is_empty() {
            return;
        }
        let Some(document) = self.iframe_document(idx) else { return };
        for node in frames.into_iter().rev() {
            self.iframe_event(document, node, IframeChange::Disconnected);
        }
    }
    pub(crate) fn iframes_after_attr(&mut self, idx: u32, local: &str) {
        if local == "toolname" && self.n(idx).element().is_some_and(|e| e.is_html() && e.name.local == local_name!("form")) {
            self.tool_forms_seen = true;
        }
        if self.is_tool_form_active_idx(idx) && matches!(local, "toolname" | "tooldescription") {
            let missing = self.n(idx).element().is_some_and(|e| {
                e.attr_local(&markup5ever::LocalName::from("toolname")).is_none_or(str::is_empty)
                    || e.attr_local(&markup5ever::LocalName::from("tooldescription")).is_none_or(str::is_empty)
            });
            if missing {
                if let Some(document) = self.iframe_document(idx) {
                    self.iframe_event(document, idx, IframeChange::WebMcpFormRemoved);
                }
            }
        }
        if self.tool_forms_seen
            && self.is_connected_idx(idx)
            && self.is_webmcp_control_or_option(idx)
            && matches!(
                local,
                "toolname"
                    | "tooldescription"
                    | "tooltitle"
                    | "toolautosubmit"
                    | "name"
                    | "type"
                    | "required"
                    | "multiple"
                    | "toolparamdescription"
                    | "value"
                    | "form"
                    | "disabled"
            )
        {
            if let Some(document) = self.iframe_document(idx) {
                self.iframe_event(document, idx, IframeChange::WebMcpDirty);
            }
        }
        if let Some(url_attribute) = self.n(idx).element().filter(|e| is_object_or_embed(e)).map(resource_attribute) {
            // HTML "the object element" / "the embed element": a change of the resource's URL or
            // type runs the steps again, so a child navigable may come or go.
            if local == url_attribute || local == "type" {
                self.object_steps_again(idx, local == url_attribute);
            }
            return;
        }
        if !self.iframe_element(idx) {
            return;
        }
        let attribute = match local {
            "src" => IframeAttribute::Src,
            "srcdoc" => IframeAttribute::Srcdoc,
            "name" => IframeAttribute::Name,
            "sandbox" => IframeAttribute::Sandbox,
            _ => return,
        };
        if let Some(document) = self.iframe_document(idx) {
            self.iframe_event(document, idx, IframeChange::AttributeChanged(attribute));
        }
    }
}

/// Whether an HTML `<object>` (by its `data`) or `<embed>` (by its `src`) names a document when its
/// response has no Content-Type: its `type` is an HTML or XHTML document type, or without a `type`
/// its URL's file extension names one (HTML "the object element": the Content-Type decides first).
pub fn object_hosts_document(e: &crate::node::ElementData) -> bool {
    let url = e.attr(resource_attribute(e));
    // Without `data` an object shows its fallback content (an embed without `src`, nothing).
    if url.is_none_or(|url| url.trim().is_empty()) {
        return false;
    }
    match e.attr("type").map(str::trim) {
        Some(mime) if !mime.is_empty() => {
            let essence = mime.split(';').next().unwrap_or_default().trim();
            essence.eq_ignore_ascii_case("text/html") || crate::parse::is_xml_mime(essence)
        }
        _ => url.is_some_and(|data| {
            let trimmed = data.trim();
            if trimmed.eq_ignore_ascii_case("about:blank") {
                return true;
            }
            if let Some(rest) = trimmed.strip_prefix("data:") {
                let essence = rest.split([',', ';']).next().unwrap_or_default().trim();
                if essence.eq_ignore_ascii_case("text/html") || crate::parse::is_xml_mime(essence) {
                    return true;
                }
            }
            let path = trimmed.split(['?', '#']).next().unwrap_or_default();
            let extension = path.rsplit_once('.').map_or("", |(_, ext)| ext);
            ["html", "htm", "xhtml", "xht", "svg", "xml"].iter().any(|known| extension.eq_ignore_ascii_case(known))
        }),
    }
}

fn is_object_or_embed(e: &crate::node::ElementData) -> bool {
    e.is_html() && matches!(e.name.local, local_name!("object") | local_name!("embed"))
}

/// The attribute naming an `<object>`'s (`data`) or `<embed>`'s (`src`) resource.
fn resource_attribute(e: &crate::node::ElementData) -> &'static str {
    if e.name.local == local_name!("embed") {
        "src"
    } else {
        "data"
    }
}

impl Dom {
    /// Whether `node` is an HTML `<object>` or `<embed>` showing a nested document: its fetched
    /// resource was one ([`Dom::set_object_document`]).
    pub fn is_document_object(&self, node: NodeId) -> bool {
        self.check(node).is_ok_and(|idx| self.n(idx).element().is_some_and(is_object_or_embed) && self.iframe_element(idx))
    }

    /// The fetched resource of the `<object>`/`<embed>` `node` is a document (its response's
    /// Content-Type): it gets a child navigable, as an iframe does, which loads it.
    pub fn set_object_document(&mut self, node: NodeId) {
        let Ok(idx) = self.check(node) else { return };
        if !self.n(idx).element().is_some_and(is_object_or_embed) {
            return;
        }
        self.iframes.document_objects.insert(node);
        if !self.iframes.object_frames.contains(&node) && self.iframe_element(idx) {
            if let Some(document) = self.iframe_document(idx) {
                self.iframe_event(document, idx, IframeChange::Connected);
                self.refresh_nested_objects(idx);
            }
        }
    }

    /// The `<object>`/`<embed>` `idx` changed its resource URL (`url_changed`) or `type`: the
    /// Content-Type of the old resource no longer decides, and a child navigable comes (a
    /// document now), goes (no longer), or navigates to the new URL.
    fn object_steps_again(&mut self, idx: u32, url_changed: bool) {
        let node = self.id_of(idx);
        self.iframes.document_objects.remove(&node);
        let was = self.iframes.object_frames.contains(&node);
        let now = self.iframe_element(idx);
        let Some(document) = self.iframe_document(idx) else { return };
        match (was, now) {
            (false, true) => self.iframe_event(document, idx, IframeChange::Connected),
            (true, false) => self.iframe_event(document, idx, IframeChange::ObjectDisconnected),
            (true, true) if url_changed => {
                self.iframe_event(document, idx, IframeChange::AttributeChanged(IframeAttribute::Src))
            }
            _ => {}
        }
        if was != now {
            self.refresh_nested_objects(idx);
        }
    }
}
