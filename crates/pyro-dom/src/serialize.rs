//! HTML fragment serialization (HTML §13.3) for innerHTML/outerHTML, and XML
//! serialization (DOM Parsing §2.3, not requiring well-formedness) for
//! XMLSerializer.

use markup5ever::{local_name, ns};

use crate::dom::Dom;
use crate::error::{DomError, DomErrorKind, DomResult};
use crate::node::{shadow_flags, ElementData, NodeId, NodeKind, ShadowRootMode, NIL};

/// Which shadow trees `getHTML` includes.
struct ShadowRoots<'a> {
    serializable: bool,
    roots: &'a [u32],
}

// Iterative pre/post-order walk so deep trees cannot overflow the stack.
enum Step {
    Enter(u32),
    Close(u32),
    Shadow(u32),
    ShadowClose,
}

/// Whether an HTML element with this local name omits its end tag and contents.
pub fn is_void(local: &str) -> bool {
    matches!(
        local,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(crate) fn escape(out: &mut String, s: &str, attr: bool) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut last = 0;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        let (rep, skip) = match b {
            b'&' => ("&amp;", 1),
            b'<' => ("&lt;", 1),
            b'>' => ("&gt;", 1),
            b'"' if attr => ("&quot;", 1),
            0xC2 if i + 1 < len && bytes[i + 1] == 0xA0 => ("&nbsp;", 2),
            _ => {
                i += 1;
                continue;
            }
        };
        if last < i {
            out.push_str(&s[last..i]);
        }
        out.push_str(rep);
        i += skip;
        last = i;
    }
    if last < len {
        out.push_str(&s[last..]);
    }
}

/// XML character escaping; attributes also escape quotes and the whitespace
/// an XML parser would normalize away.
fn xml_escape(out: &mut String, s: &str, attr: bool) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut last = 0;
    let mut i = 0;
    while i < len {
        let rep = match bytes[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' if attr => "&quot;",
            b'\t' if attr => "&#9;",
            b'\n' if attr => "&#10;",
            b'\r' if attr => "&#13;",
            _ => {
                i += 1;
                continue;
            }
        };
        if last < i {
            out.push_str(&s[last..i]);
        }
        out.push_str(rep);
        i += 1;
        last = i;
    }
    if last < len {
        out.push_str(&s[last..]);
    }
}

/// Whether a namespace declaration attribute is the default one (`xmlns`), not `xmlns:prefix`.
/// The HTML parser gives an `xmlns` attribute of foreign content the empty prefix (html5ever's
/// `adjust_foreign_attributes`), the XML parser and `setAttributeNS` none.
fn unprefixed(name: &markup5ever::QualName) -> bool {
    name.prefix.as_ref().is_none_or(|p| p.is_empty())
}

/// Namespace bindings in declaration order, shared by the iterative tree walk.
/// Each element restores the parent's bindings on exit. The generated prefix
/// counter belongs to the serialization as a whole, including sibling subtrees.
struct XmlNamespaces {
    bindings: Vec<(String, String)>,
    next_prefix: usize,
}

impl XmlNamespaces {
    fn new() -> Self {
        Self { bindings: vec![("xml".into(), ns!(xml).to_string())], next_prefix: 1 }
    }

    fn bound(&self, prefix: &str) -> Option<&str> {
        self.bindings.iter().rev().find(|(p, _)| p == prefix).map(|(_, uri)| uri.as_str())
    }

    fn preferred(&self, uri: &str, prefix: &str, allow_rebound: bool) -> Option<String> {
        if uri.is_empty() {
            return None;
        }
        if !prefix.is_empty() && self.bound(prefix) == Some(uri) {
            return Some(prefix.to_owned());
        }
        self.bindings
            .iter()
            .rev()
            .find(|(p, ns)| ns == uri && !p.is_empty() && (allow_rebound || self.bound(p) == Some(uri)))
            .map(|(p, _)| p.clone())
    }

    fn generate(&mut self) -> String {
        let prefix = format!("ns{}", self.next_prefix);
        self.next_prefix += 1;
        prefix
    }

    fn bind(&mut self, prefix: &str, uri: &str) {
        self.bindings.push((prefix.to_owned(), uri.to_owned()));
    }

    fn declare(&mut self, out: &mut String, prefix: &str, uri: &str) {
        out.push_str(" xmlns");
        if !prefix.is_empty() {
            out.push(':');
            out.push_str(prefix);
        }
        out.push_str("=\"");
        xml_escape(out, uri, true);
        out.push('"');
        self.bind(prefix, uri);
    }

    fn start_tag(&mut self, out: &mut String, element: &ElementData) -> String {
        let uri = &*element.name.ns;
        let inherited_default = self.bound("").map(str::to_owned);
        let inherits_namespace = inherited_default.as_deref().unwrap_or("") == uri;
        let scope_start = self.bindings.len();
        let mut local_default = None;
        for attr in &element.attrs {
            let is_xmlns = attr.name.ns == ns!(xmlns) || (attr.name.ns == ns!() && attr.name.local == local_name!("xmlns"));
            if !is_xmlns || &*attr.value == &*ns!(xml) {
                continue;
            }
            if unprefixed(&attr.name) {
                local_default = Some(attr.value.as_ref());
            } else if attr.name.ns == ns!(xmlns) {
                self.bind(&attr.name.local, &attr.value);
            }
        }

        let original = element.name.prefix.as_ref().map_or("", |p| &**p);
        let mut declare_prefix = false;
        let prefix = if inherits_namespace {
            String::new()
        } else if let Some(prefix) = self.preferred(uri, original, false) {
            prefix
        } else if original.is_empty() && local_default == Some(uri) {
            String::new()
        } else if original.is_empty() {
            String::new()
        } else {
            declare_prefix = true;
            if self.bindings[scope_start..].iter().any(|(p, _)| p == original) {
                self.generate()
            } else {
                original.to_owned()
            }
        };

        let tag =
            if prefix.is_empty() { element.name.local.to_string() } else { format!("{prefix}:{}", element.name.local) };
        out.push('<');
        out.push_str(&tag);
        // An unprefixed element determines its own default namespace. Emit a
        // correction only when the inherited default does not already match,
        // and drop redundant or inconsistent explicit `xmlns="..."` attributes.
        let skip_default = prefix.is_empty()
            && (inherited_default.as_deref() == Some(uri) || local_default.is_some_and(|local| local != uri));
        if prefix.is_empty() && !inherits_namespace && local_default != Some(uri) {
            self.declare(out, "", uri);
        } else if let Some(local) = local_default.filter(|_| !skip_default) {
            self.bind("", local);
        } else if prefix.is_empty() && inherited_default.is_none() && uri.is_empty() {
            self.bind("", "");
        }
        if declare_prefix {
            self.declare(out, &prefix, uri);
        }

        for attr in &element.attrs {
            let name = &attr.name;
            let prefix = if name.ns == ns!() {
                if unprefixed(name) && name.local == local_name!("xmlns") && skip_default {
                    continue;
                }
                String::new()
            } else if name.ns == ns!(xmlns) {
                if &*attr.value == &*ns!(xml) || (unprefixed(name) && skip_default) {
                    continue;
                }
                name.prefix.as_ref().map_or_else(String::new, ToString::to_string)
            } else {
                let original = name.prefix.as_ref().map_or("", |p| &**p);
                if let Some(prefix) = self.preferred(&name.ns, original, original.is_empty()) {
                    prefix
                } else {
                    let prefix = if !original.is_empty() && self.bound(original).is_none() && name.ns == ns!(xlink) {
                        original.to_owned()
                    } else {
                        self.generate()
                    };
                    self.declare(out, &prefix, &name.ns);
                    prefix
                }
            };
            out.push(' ');
            if !prefix.is_empty() {
                out.push_str(&prefix);
                out.push(':');
            }
            out.push_str(&name.local);
            out.push_str("=\"");
            xml_escape(out, &attr.value, true);
            out.push('"');
        }
        tag
    }
}

impl Dom {
    /// `innerHTML` getter: serializes the children (template: contents).
    pub fn inner_html(&self, id: NodeId) -> DomResult<String> {
        let i = self.check(id)?;
        // HTML fragment serialization: a node that serializes as void has no contents, whatever
        // children script gave it.
        if self.n(i).element().is_some_and(|e| e.is_html() && is_void(&e.name.local)) {
            return Ok(String::new());
        }
        let src = match self.n(i).element() {
            Some(e) if e.template_contents() != NIL => e.template_contents(),
            _ => i,
        };
        if self.n(src).first_child == NIL {
            return Ok(String::new());
        }
        let mut out = String::with_capacity(256);
        self.serialize_children(src, &mut out);
        Ok(out)
    }

    /// `outerHTML` getter.
    pub fn outer_html(&self, id: NodeId) -> DomResult<String> {
        let i = self.check(id)?;
        let mut out = String::with_capacity(256);
        self.serialize_node(i, &mut out);
        Ok(out)
    }

    /// `XMLSerializer.serializeToString` with scoped namespace fixup.
    pub fn xml_serialize(&self, id: NodeId) -> DomResult<String> {
        let root = self.check(id)?;
        self.xml_serialize_idx(root, false)
    }

    /// `innerHTML` of an element of an XML document (DOM Parsing "fragment serializing" with the
    /// XML serialization): its children (a template's contents). The algorithm starts with a null
    /// context namespace and an empty prefix map (it does not use the context element's own
    /// namespace as an inherited default), so a child in the XHTML namespace carries its own
    /// `xmlns` even under an XHTML parent: `<div>`'s `<br>` is `<br xmlns="..." />` (Chrome,
    /// Firefox and Safari agree; WPT domparsing/innerhtml-03.xhtml).
    pub fn xml_inner(&self, id: NodeId) -> DomResult<String> {
        let i = self.check(id)?;
        let src = match self.n(i).element() {
            Some(e) if e.template_contents() != NIL => e.template_contents(),
            _ => i,
        };
        let mut out = String::new();
        for k in self.child_idx_iter(src).collect::<Vec<_>>() {
            out.push_str(&self.xml_serialize_idx(k, true)?);
        }
        Ok(out)
    }

    /// [`Dom::xml_serialize`] of node index `root`.
    fn xml_serialize_idx(&self, root: u32, require_well_formed: bool) -> DomResult<String> {
        let is_xml_char = |c: char| -> bool {
            matches!(c as u32, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
        };
        enum Step {
            Enter(u32),
            Close(String),
            PopScope(usize),
        }
        let mut out = String::with_capacity(256);
        let xhtml = ns!(html);
        let mut namespaces = XmlNamespaces::new();
        let mut stack = Vec::with_capacity(32);
        stack.push(Step::Enter(root));
        while let Some(step) = stack.pop() {
            match step {
                Step::Close(tag) => {
                    out.push_str("</");
                    out.push_str(&tag);
                    out.push('>');
                }
                Step::PopScope(len) => namespaces.bindings.truncate(len),
                Step::Enter(n) => match &self.n(n).kind {
                    NodeKind::Element(e) => {
                        if require_well_formed && e.name.local.contains(':') {
                            return Err(DomError::new(
                                DomErrorKind::InvalidState,
                                "Element local name cannot contain ':' in well-formed XML.",
                            ));
                        }
                        let scope_len = namespaces.bindings.len();
                        let tag = namespaces.start_tag(&mut out, e);
                        let src = if e.template_contents() != NIL { e.template_contents() } else { n };
                        if self.n(src).first_child == NIL {
                            // HTML-namespace elements keep an explicit end tag unless void.
                            if e.name.ns != xhtml {
                                out.push_str("/>");
                                namespaces.bindings.truncate(scope_len);
                            } else if is_void(&e.name.local) {
                                out.push_str(" />");
                                namespaces.bindings.truncate(scope_len);
                            } else {
                                out.push_str("></");
                                out.push_str(&tag);
                                out.push('>');
                                namespaces.bindings.truncate(scope_len);
                            }
                            continue;
                        }
                        out.push('>');
                        stack.push(Step::PopScope(scope_len));
                        stack.push(Step::Close(tag));
                        let mut k = self.n(src).last_child;
                        while k != NIL {
                            stack.push(Step::Enter(k));
                            k = self.n(k).prev;
                        }
                    }
                    NodeKind::Text(s) => {
                        if require_well_formed && !s.chars().all(is_xml_char) {
                            return Err(DomError::new(
                                DomErrorKind::InvalidState,
                                "Text node contains characters that are not valid in XML.",
                            ));
                        }
                        xml_escape(&mut out, s, false);
                    }
                    NodeKind::CData(s) => {
                        out.push_str("<![CDATA[");
                        out.push_str(s);
                        out.push_str("]]>");
                    }
                    NodeKind::Comment(s) => {
                        out.push_str("<!--");
                        out.push_str(s);
                        out.push_str("-->");
                    }
                    NodeKind::ProcessingInstruction(pi) => {
                        out.push_str("<?");
                        out.push_str(&pi.target);
                        out.push(' ');
                        out.push_str(&pi.data);
                        out.push_str("?>");
                    }
                    // An attribute serializes to the empty string.
                    NodeKind::Attr(_) => {}
                    NodeKind::Doctype(d) => {
                        out.push_str("<!DOCTYPE ");
                        out.push_str(&d.name);
                        if !d.public_id.is_empty() {
                            out.push_str(" PUBLIC \"");
                            out.push_str(&d.public_id);
                            out.push('"');
                        }
                        if !d.system_id.is_empty() {
                            if d.public_id.is_empty() {
                                out.push_str(" SYSTEM");
                            }
                            out.push_str(" \"");
                            out.push_str(&d.system_id);
                            out.push('"');
                        }
                        out.push('>');
                    }
                    NodeKind::Document(_) | NodeKind::Fragment(_) => {
                        let mut k = self.n(n).last_child;
                        while k != NIL {
                            stack.push(Step::Enter(k));
                            k = self.n(k).prev;
                        }
                    }
                },
            }
        }
        Ok(out)
    }

    /// `getHTML({serializableShadowRoots, shadowRoots})` on an element or
    /// shadow root.
    pub fn get_html(&self, id: NodeId, serializable: bool, roots: &[NodeId]) -> DomResult<String> {
        let i = self.check(id)?;
        let mut roots_idx = Vec::with_capacity(roots.len());
        for r in roots {
            roots_idx.push(self.check(*r)?);
        }
        let opts = ShadowRoots { serializable, roots: &roots_idx };
        let mut out = String::new();
        let mut src = i;
        let mut shadow = None;
        if let Some(e) = self.n(i).element() {
            if e.is_html() && is_void(&e.name.local) {
                return Ok(out);
            }
            if e.template_contents() != NIL {
                src = e.template_contents();
            }
            shadow = self.included_shadow(e, &opts);
        }
        let mut stack = Vec::new();
        let mut k = self.n(src).last_child;
        while k != NIL {
            stack.push(Step::Enter(k));
            k = self.n(k).prev;
        }
        stack.extend(shadow.map(Step::Shadow));
        self.serialize_steps(stack, &mut out, Some(&opts));
        Ok(out)
    }

    fn included_shadow(&self, e: &ElementData, opts: &ShadowRoots<'_>) -> Option<u32> {
        let sr = e.shadow_root;
        if sr == NIL {
            return None;
        }
        let NodeKind::Fragment(f) = &self.n(sr).kind else { return None };
        ((opts.serializable && f.flags & shadow_flags::SERIALIZABLE != 0) || opts.roots.contains(&sr)).then_some(sr)
    }

    fn serialize_children(&self, parent: u32, out: &mut String) {
        let mut stack = Vec::new();
        let mut k = self.n(parent).last_child;
        while k != NIL {
            stack.push(Step::Enter(k));
            k = self.n(k).prev;
        }
        if !stack.is_empty() {
            self.serialize_steps(stack, out, None);
        }
    }

    fn serialize_node(&self, i: u32, out: &mut String) {
        self.serialize_steps(vec![Step::Enter(i)], out, None);
    }

    fn serialize_steps(&self, mut stack: Vec<Step>, out: &mut String, shadow: Option<&ShadowRoots<'_>>) {
        while let Some(step) = stack.pop() {
            match step {
                Step::ShadowClose => out.push_str("</template>"),
                Step::Shadow(sr) => {
                    let NodeKind::Fragment(f) = &self.n(sr).kind else { continue };
                    out.push_str(if f.shadow == Some(ShadowRootMode::Closed) {
                        "<template shadowrootmode=\"closed\""
                    } else {
                        "<template shadowrootmode=\"open\""
                    });
                    if f.flags & shadow_flags::DELEGATES_FOCUS != 0 {
                        out.push_str(" shadowrootdelegatesfocus=\"\"");
                    }
                    if f.flags & shadow_flags::SERIALIZABLE != 0 {
                        out.push_str(" shadowrootserializable=\"\"");
                    }
                    if f.flags & shadow_flags::MANUAL_SLOTS != 0 {
                        out.push_str(" shadowrootslotassignment=\"manual\"");
                    }
                    if f.flags & shadow_flags::CLONABLE != 0 {
                        out.push_str(" shadowrootclonable=\"\"");
                    }
                    if let Some(target) = f.reference_target.as_deref() {
                        out.push_str(" shadowrootreferencetarget=\"");
                        escape(out, target, true);
                        out.push('"');
                    }
                    if let Some(sheets) = f.ids.as_deref().and_then(|s| s.adopted_stylesheets.as_deref()) {
                        out.push_str(" shadowrootadoptedstylesheets=\"");
                        escape(out, sheets, true);
                        out.push('"');
                    }
                    use crate::RegistryAssociation::{Default, Null};
                    let document_registry = self.registry_idx(self.n(sr).owner_doc);
                    if !matches!((document_registry, self.registry_idx(sr)), (Null, Null) | (Default, Default)) {
                        out.push_str(" shadowrootcustomelementregistry=\"\"");
                    }
                    out.push('>');
                    stack.push(Step::ShadowClose);
                    let mut k = self.n(sr).last_child;
                    while k != NIL {
                        stack.push(Step::Enter(k));
                        k = self.n(k).prev;
                    }
                }
                Step::Close(e) => {
                    out.push_str("</");
                    self.write_serialized_tag(e, out);
                    out.push('>');
                }
                Step::Enter(n) => match &self.n(n).kind {
                    NodeKind::Element(e) => {
                        out.push('<');
                        self.write_serialized_tag(n, out);
                        // HTML fragment serialization: an is value without an `is` attribute is
                        // written as one, before the other attributes (step 4 of "serializing HTML fragments" precedes the attribute loop).
                        if let Some(is) = &e.is_value {
                            if !e.attrs.iter().any(|a| a.name.ns == ns!() && &*a.name.local == "is") {
                                out.push_str(" is=\"");
                                escape(out, is, true);
                                out.push('"');
                            }
                        }
                        for a in &e.attrs {
                            out.push(' ');
                            let ns = &a.name.ns;
                            if *ns == ns!() {
                                out.push_str(&a.name.local);
                            } else if *ns == ns!(xml) {
                                out.push_str("xml:");
                                out.push_str(&a.name.local);
                            } else if *ns == ns!(xmlns) {
                                if a.name.local != local_name!("xmlns") {
                                    out.push_str("xmlns:");
                                }
                                out.push_str(&a.name.local);
                            } else if *ns == ns!(xlink) {
                                out.push_str("xlink:");
                                out.push_str(&a.name.local);
                            } else {
                                out.push_str(&a.qualified_name());
                            }
                            out.push_str("=\"");
                            escape(out, &a.value, true);
                            out.push('"');
                        }
                        out.push('>');
                        if e.is_html() && is_void(&e.name.local) {
                            continue;
                        }
                        stack.push(Step::Close(n));
                        let src = if e.template_contents() != NIL { e.template_contents() } else { n };
                        let mut k = self.n(src).last_child;
                        while k != NIL {
                            stack.push(Step::Enter(k));
                            k = self.n(k).prev;
                        }
                        if let Some(sr) = shadow.and_then(|o| self.included_shadow(e, o)) {
                            stack.push(Step::Shadow(sr));
                        }
                    }
                    NodeKind::Text(s) | NodeKind::CData(s) => {
                        let p = self.n(n).parent;
                        // `noscript` text is raw only where scripting is
                        // enabled for the node: not in a DOMParser, XHR or
                        // script-created document, nor in template contents.
                        let raw = p != NIL
                            && self.n(p).element().is_some_and(|e| {
                                e.is_html()
                                    && match &*e.name.local {
                                        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" => true,
                                        "noscript" => self.scripting_of(self.n(n).owner_doc),
                                        _ => false,
                                    }
                            });
                        if raw {
                            out.push_str(s);
                        } else {
                            escape(out, s, false);
                        }
                    }
                    NodeKind::Comment(s) => {
                        out.push_str("<!--");
                        out.push_str(s);
                        out.push_str("-->");
                    }
                    NodeKind::ProcessingInstruction(pi) => {
                        out.push_str("<?");
                        out.push_str(&pi.target);
                        out.push(' ');
                        out.push_str(&pi.data);
                        // (`?>`: HTML parses `<?target data?>` as a processing instruction.)
                        out.push_str("?>");
                    }
                    NodeKind::Attr(_) => {}
                    NodeKind::Doctype(d) => {
                        out.push_str("<!DOCTYPE ");
                        out.push_str(&d.name);
                        out.push('>');
                    }
                    NodeKind::Document(_) | NodeKind::Fragment(_) => {
                        let mut k = self.n(n).last_child;
                        while k != NIL {
                            stack.push(Step::Enter(k));
                            k = self.n(k).prev;
                        }
                    }
                },
            }
        }
    }

    fn write_serialized_tag(&self, i: u32, out: &mut String) {
        let e = self.n(i).element().expect("element");
        if e.is_html() || e.name.ns == ns!(svg) || e.name.ns == ns!(mathml) {
            out.push_str(&e.name.local);
        } else {
            if let Some(p) = &e.name.prefix {
                if !p.is_empty() {
                    out.push_str(p);
                    out.push(':');
                }
            }
            out.push_str(&e.name.local);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn serialized_tag(&self, i: u32) -> String {
        let mut out = String::new();
        self.write_serialized_tag(i, &mut out);
        out
    }

    pub(crate) fn serialized_tag_cow(&self, i: u32) -> std::borrow::Cow<'_, str> {
        let e = self.n(i).element().expect("element");
        if e.is_html() || e.name.ns == ns!(svg) || e.name.ns == ns!(mathml) {
            return std::borrow::Cow::Borrowed(&e.name.local);
        }
        if let Some(p) = &e.name.prefix {
            if !p.is_empty() {
                let mut out = String::with_capacity(p.len() + 1 + e.name.local.len());
                out.push_str(p);
                out.push(':');
                out.push_str(&e.name.local);
                return std::borrow::Cow::Owned(out);
            }
        }
        std::borrow::Cow::Borrowed(&e.name.local)
    }
}
