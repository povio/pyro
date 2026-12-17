//! Bounded XML 1.0 parsing for DOMParser, XHR and navigations. DOCTYPEs become nodes; their
//! internal subset declares general entities and attribute defaults under hard caps, and
//! nothing external is ever read (see "the internal DTD subset" below). The XHTML and MathML
//! public identifiers define HTML's named character references, as the HTML spec's XML parser
//! has it.
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::LazyLock;

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace as XmlNamespace, NamespaceResolver, PrefixDeclaration, QName, ResolveResult};
use quick_xml::{Reader, XmlVersion};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::dom::validate_name;
use crate::node::{element_flags, DoctypeData, ElementData, FragmentData, PiData, NIL};
use crate::{Attr, DocumentKind, Dom, NodeId, NodeKind, QualName};

pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_NODES: usize = 100_000;
pub const MAX_DEPTH: usize = 256;
const MAX_ATTRIBUTES: usize = 256;
const XMLNS: &str = "http://www.w3.org/2000/xmlns/";
/// The error of a resource with no root element or an unclosed one.
const NO_ROOT: &str = "Missing or unclosed XML root";
const PARSERERROR: &str = "http://www.mozilla.org/newlayout/xml/parsererror.xml";
type Result<T> = std::result::Result<T, &'static str>;

/// The DOCTYPE public identifiers for which the XML parser acts as if the document's DTD
/// defined HTML's named character references (HTML, "Parsing XML documents"; Chromium and
/// Firefox do the same): with one of them, `&nbsp;` is a no-break space instead of a fatal
/// error. Many XHTML documents use them (most of WPT's CSS 2.1 tests).
const HTML_ENTITY_PUBLIC_IDS: [&str; 11] = [
    "-//W3C//DTD XHTML 1.0 Transitional//EN",
    "-//W3C//DTD XHTML 1.1//EN",
    "-//W3C//DTD XHTML 1.0 Strict//EN",
    "-//W3C//DTD XHTML 1.0 Frameset//EN",
    "-//W3C//DTD XHTML Basic 1.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0 plus SVG 1.1//EN",
    "-//W3C//DTD MathML 2.0//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.0//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.1//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.2//EN",
];

/// The text HTML's named character reference `&name;` stands for, one or two characters
/// (the entities with a semicolon of HTML's table: XML references always end with one).
fn html_entity(name: &str) -> Option<&'static str> {
    static ENTITIES: LazyLock<FxHashMap<&'static str, Box<str>>> = LazyLock::new(|| {
        markup5ever::data::NAMED_ENTITIES
            .entries()
            .filter_map(|(key, &(first, second))| {
                let name = key.strip_suffix(';')?;
                let text: String = [first, second].into_iter().filter(|&c| c != 0).filter_map(char::from_u32).collect();
                Some((name, text.into_boxed_str()))
            })
            .collect()
    });
    ENTITIES.get(name).map(|text| &**text)
}

struct Prepared {
    parent: Option<usize>,
    kind: NodeKind,
}
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}
fn qname(namespace: Option<&str>, qualified: &str) -> Result<QualName> {
    if qualified.len() > 1024 {
        return Err("XML name limit exceeded");
    }
    let (prefix, local) = match qualified.split_once(':') {
        Some((prefix, local)) if !local.contains(':') => {
            validate_name(prefix).map_err(|_| "Invalid XML prefix")?;
            (Some(prefix), local)
        }
        Some(_) => return Err("Invalid XML qualified name"),
        None => (None, qualified),
    };
    validate_name(local).map_err(|_| "Invalid XML local name")?;
    if prefix.is_some() && namespace.is_none() {
        return Err("Undeclared XML prefix");
    }
    Ok(QualName::new(prefix.map(Into::into), namespace.unwrap_or("").into(), local.into()))
}
fn namespace(result: ResolveResult<'_>) -> Result<Option<&str>> {
    match result {
        ResolveResult::Unbound => Ok(None),
        ResolveResult::Bound(ns) => Ok(Some(ns.into_inner())),
        ResolveResult::Unknown(_) => Err("Undeclared XML namespace prefix"),
    }
}
fn push(nodes: &mut Vec<Prepared>, parent: Option<usize>, kind: NodeKind) -> Result<usize> {
    if nodes.len() >= MAX_NODES {
        return Err("XML node limit exceeded");
    }
    let index = nodes.len();
    nodes.push(Prepared { parent, kind });
    Ok(index)
}
fn text(nodes: &mut Vec<Prepared>, parent: Option<usize>, value: &str, fragment: bool) -> Result<()> {
    if parent.is_none() && !fragment {
        return if value.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
            Ok(())
        } else {
            Err("Text outside XML root")
        };
    }
    if let Some(Prepared { parent: previous_parent, kind: NodeKind::Text(previous) }) = nodes.last_mut() {
        if *previous_parent == parent {
            previous.push_str(value);
            return Ok(());
        }
    }
    if !value.is_empty() {
        push(nodes, parent, NodeKind::Text(value.into()))?;
    }
    Ok(())
}
/// Parses `<!DOCTYPE name [PUBLIC "pub" "sys" | SYSTEM "sys"] [[subset]]>` (the text between
/// `<!DOCTYPE` and `>`) into the node's data and the text of the internal subset (empty without one;
/// the DocumentType has no member for it, so it is not serialized back).
fn doctype(text: &str) -> Result<(DoctypeData, &str)> {
    let text = text.trim();
    let end = text.find(|c: char| c.is_ascii_whitespace() || c == '[').unwrap_or(text.len());
    let name = &text[..end];
    validate_name(name).map_err(|_| "Invalid XML doctype name")?;
    let mut rest = text[end..].trim_start();
    let literal = |rest: &mut &str| -> Result<String> {
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\'')).ok_or("Invalid XML doctype literal")?;
        let body = &rest[1..];
        let close = body.find(quote).ok_or("Unterminated XML doctype literal")?;
        let value = body[..close].to_owned();
        *rest = body[close + 1..].trim_start();
        Ok(value)
    };
    let (public_id, system_id) = if let Some(after) = rest.strip_prefix("PUBLIC") {
        rest = after.trim_start();
        let public = literal(&mut rest)?;
        // XML 1.0 [75] `'PUBLIC' S PubidLiteral S SystemLiteral`: the system literal is required
        // (the empty one is fine); the HTML doctype's lone public identifier is a fatal error here
        // (Chrome, WPT domparsing/DOMParser-parseFromString-xml-doctype.html).
        let system = literal(&mut rest).map_err(|_| "XML doctype public identifier without a system literal")?;
        (public, system)
    } else if let Some(after) = rest.strip_prefix("SYSTEM") {
        rest = after.trim_start();
        (String::new(), literal(&mut rest)?)
    } else {
        (String::new(), String::new())
    };
    let mut subset = "";
    if let Some(inner) = rest.strip_prefix('[') {
        // The text ends at the `>` the reader found outside quotes, so the subset's `]` is the last one.
        let close = inner.rfind(']').ok_or("Unterminated XML doctype internal subset")?;
        if !inner[close + 1..].trim().is_empty() {
            return Err("Invalid XML doctype");
        }
        subset = &inner[..close];
    } else if !rest.is_empty() {
        return Err("Invalid XML doctype");
    }
    Ok((DoctypeData { name: name.into(), public_id: public_id.into(), system_id: system_id.into() }, subset))
}

fn prepare(source: &str) -> Result<Vec<Prepared>> {
    prepare_with(source, false)
}

/// `scripting`: elements are parser-inserted and their scripts may run
/// (a navigated XHTML document); otherwise they are inert.
fn prepare_with(source: &str, scripting: bool) -> Result<Vec<Prepared>> {
    read_nodes(source, scripting, None)
}

fn read_nodes(source: &str, scripting: bool, context: Option<NamespaceResolver>) -> Result<Vec<Prepared>> {
    let mut nodes = Vec::new();
    read_nodes_into(source, scripting, context, &mut nodes)?;
    Ok(nodes)
}

/// `read_nodes` that leaves the nodes read so far in `nodes` when it fails.
fn read_nodes_into(source: &str, scripting: bool, context: Option<NamespaceResolver>, nodes: &mut Vec<Prepared>) -> Result<()> {
    let fragment = context.is_some();
    if source.len() > MAX_INPUT_BYTES {
        return Err("XML input limit exceeded");
    }
    if !source.chars().all(xml_char) {
        return Err("Invalid XML character");
    }
    let mut namespaces = context.unwrap_or_default();
    namespaces.set_max_namespace_bindings(256);
    let mut parser = Parser {
        scripting,
        fragment,
        nodes,
        namespaces,
        stack: Vec::new(),
        roots: 0,
        html_entities: false,
        dtd: Dtd::default(),
        work: 0,
        default_work: 0,
        defaulted: 0,
    };
    parser.run(source, 0)?;
    if (!fragment && parser.roots != 1) || !parser.stack.is_empty() {
        return Err(NO_ROOT);
    }
    Ok(())
}

// ----- the internal DTD subset ---------------------------------------------------------------
//
// SECURITY: a DOCTYPE's internal subset is attacker-controlled text that can make a small document
// expand to gigabytes ("billion laughs": each entity is ten references to the one before; "quadratic
// blow-up": one large entity referenced many times). Only INTERNAL general entities and ATTLIST
// defaults are processed; every other declaration is read for its end and dropped. Nothing is
// fetched: no external subset (the doctype's public and system identifiers are only data), no
// external general entity (`<!ENTITY x SYSTEM "...">` declares nothing, so `&x;` is the undefined
// entity error it is without a DTD), no parameter entity (declared ones are skipped, their
// references between declarations ignored). The caps below end a document that exceeds one with a
// parsererror document, like any other well-formedness error; they are the same for DOMParser,
// XHR and navigations.

/// The text of the internal subset.
const MAX_DTD_BYTES: usize = 256 * 1024;
/// Declared general entities.
const MAX_ENTITY_DECLS: usize = 4096;
/// The replacement text of one entity.
const MAX_ENTITY_BYTES: usize = 64 * 1024;
/// How deep references nest (an entity's text referencing another, and so on); a cycle ends here too.
const MAX_ENTITY_DEPTH: usize = 8;
/// What attribute defaults may cost in one document: each default an element gets is a copy (its
/// value, its name and about 48 bytes of attribute record), charged once when made. Its own budget,
/// apart from the entity one below: a 12-byte default on every element of a large document is no
/// more memory than the elements themselves (Chrome parses a million of them), while one big
/// default on many elements is what this stops (200 KB x 5000 was 1.35 GB).
const MAX_DEFAULT_WORK: usize = 16 << 20;
/// Attributes made from defaults in one document (a belt: [`MAX_NODES`] elements bound it too).
const MAX_DEFAULTED_ATTRS: usize = 1 << 20;
/// Work spent expanding references in one document: the bytes of every replacement text a
/// reference stands for (counted again at each use and inside each nesting level) plus one per
/// reference, so an empty entity referenced a million times is not free either.
const MAX_ENTITY_WORK: usize = 1 << 20;
/// Attribute definitions declared by ATTLISTs, of any default (a `#IMPLIED` one costs a lookup
/// entry too), and per element name (no tag has more attributes than [`MAX_ATTRIBUTES`]).
const MAX_ATTRIBUTE_DEFS: usize = 4096;

const BAD_SUBSET: &str = "Invalid XML doctype internal subset";

/// What the internal subset of the document declares.
#[derive(Default)]
struct Dtd {
    /// General internal entities: the replacement text, with character references already
    /// replaced (XML 4.5) and general references left for the use.
    entities: FxHashMap<String, Rc<str>>,
    /// The attributes an ATTLIST declares, by element name; the first declaration of an attribute binds.
    attlists: FxHashMap<String, ElementAtts>,
    /// How many definitions `attlists` holds (against [`MAX_ATTRIBUTE_DEFS`]); the ones a
    /// duplicate declaration drops count too.
    declared: usize,
}

/// The attribute definitions of one element name: in declaration order (defaults are applied in
/// it), and by name, so no start tag scans them (cost per attribute is one hash lookup).
#[derive(Default)]
struct ElementAtts {
    defs: Vec<AttDef>,
    by_name: FxHashMap<String, usize>,
    /// Some definition has a default to apply.
    has_defaults: bool,
}

struct AttDef {
    name: String,
    /// Not of type CDATA: its value has its spaces collapsed (XML 3.3.3).
    tokenized: bool,
    /// The literal of `"v"` and `#FIXED "v"` (`#REQUIRED` and `#IMPLIED` have none).
    default: Option<String>,
}

fn is_xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// A cursor over the text of one markup declaration.
struct Cursor<'a>(&'a str);

impl<'a> Cursor<'a> {
    /// Skips white space; whether there was any.
    fn space(&mut self) -> bool {
        let rest = self.0.trim_start_matches(is_xml_space);
        let skipped = rest.len() != self.0.len();
        self.0 = rest;
        skipped
    }
    fn eat(&mut self, c: char) -> bool {
        match self.0.strip_prefix(c) {
            Some(rest) => {
                self.0 = rest;
                true
            }
            None => false,
        }
    }
    fn keyword(&mut self, word: &str) -> bool {
        match self.0.strip_prefix(word) {
            Some(rest) => {
                self.0 = rest;
                true
            }
            None => false,
        }
    }
    fn name(&mut self) -> Result<&'a str> {
        let end = self
            .0
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | ':' | '-' | '.') || !c.is_ascii()))
            .unwrap_or(self.0.len());
        let name = &self.0[..end];
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '.')) {
            return Err(BAD_SUBSET);
        }
        self.0 = &self.0[end..];
        Ok(name)
    }
    /// A quoted literal, without the quotes.
    fn literal(&mut self) -> Result<&'a str> {
        let quote = self.0.chars().next().filter(|c| matches!(c, '"' | '\'')).ok_or(BAD_SUBSET)?;
        let body = &self.0[1..];
        let close = body.find(quote).ok_or(BAD_SUBSET)?;
        self.0 = &body[close + 1..];
        Ok(&body[..close])
    }
}

/// The text of a markup declaration up to its `>` outside quotes, and the text after it.
fn declaration(text: &str) -> Result<(&str, &str)> {
    let mut quote = None;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, '>') => return Ok((&text[..i], &text[i + 1..])),
            _ => {}
        }
    }
    Err(BAD_SUBSET)
}

/// `value` with its character references replaced (the "included" step of XML 4.4.5 that entity
/// values get when declared); `&name;` is kept.
fn expand_character_references(value: &str) -> Result<String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("&#") {
        out.push_str(&rest[..at]);
        let digits = &rest[at + 2..];
        let end = digits.find(';').ok_or("Invalid XML character reference")?;
        let number = &digits[..end];
        // Digits only: `from_str_radix` and `parse` accept a leading `+`.
        let (radix, figures) = match number.strip_prefix('x') {
            Some(hex) => (16, hex),
            None => (10, number),
        };
        let code = if !figures.is_empty() && figures.chars().all(|c| c.is_digit(radix)) {
            u32::from_str_radix(figures, radix).ok()
        } else {
            None
        };
        let c = code.and_then(char::from_u32).filter(|&c| xml_char(c)).ok_or("Invalid XML character reference")?;
        out.push(c);
        rest = &digits[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Reads the declarations of an internal subset (the text between its brackets).
fn parse_subset(subset: &str) -> Result<Dtd> {
    if subset.len() > MAX_DTD_BYTES {
        return Err("XML doctype internal subset limit exceeded");
    }
    let mut dtd = Dtd::default();
    let mut rest = subset;
    loop {
        rest = rest.trim_start_matches(is_xml_space);
        if rest.is_empty() {
            return Ok(dtd);
        }
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = &after[after.find("-->").ok_or(BAD_SUBSET)? + 3..];
        } else if let Some(after) = rest.strip_prefix("<?") {
            rest = &after[after.find("?>").ok_or(BAD_SUBSET)? + 2..];
        } else if let Some(after) = rest.strip_prefix("<!ENTITY") {
            let (body, tail) = declaration(after)?;
            entity_declaration(&mut dtd, body)?;
            rest = tail;
        } else if let Some(after) = rest.strip_prefix("<!ATTLIST") {
            let (body, tail) = declaration(after)?;
            attlist_declaration(&mut dtd, body)?;
            rest = tail;
        } else if let Some(after) = rest.strip_prefix("<!ELEMENT").or_else(|| rest.strip_prefix("<!NOTATION")) {
            rest = declaration(after)?.1;
        } else if rest.starts_with('%') {
            // A parameter entity reference between declarations: nothing is declared by it here.
            rest = &rest[rest.find(';').ok_or(BAD_SUBSET)? + 1..];
        } else {
            return Err(BAD_SUBSET);
        }
    }
}

/// `<!ENTITY name "value">`: the first declaration of a name binds. Parameter entities, external
/// ones (`SYSTEM`/`PUBLIC`, unparsed `NDATA` too) and the five predefined names declare nothing.
fn entity_declaration(dtd: &mut Dtd, body: &str) -> Result<()> {
    let mut c = Cursor(body);
    if !c.space() {
        return Err(BAD_SUBSET);
    }
    let parameter = c.eat('%');
    if parameter && !c.space() {
        return Err(BAD_SUBSET);
    }
    let name = c.name()?;
    if !c.space() {
        return Err(BAD_SUBSET);
    }
    if !c.0.starts_with(['"', '\'']) {
        return if c.0.starts_with("SYSTEM") || c.0.starts_with("PUBLIC") { Ok(()) } else { Err(BAD_SUBSET) };
    }
    let value = c.literal()?;
    c.space();
    if !c.0.is_empty() {
        return Err(BAD_SUBSET);
    }
    if parameter || resolve_predefined_entity(name).is_some() || dtd.entities.contains_key(name) {
        return Ok(());
    }
    if dtd.entities.len() >= MAX_ENTITY_DECLS || value.len() > MAX_ENTITY_BYTES {
        return Err("XML entity declaration limit exceeded");
    }
    dtd.entities.insert(name.to_owned(), expand_character_references(value)?.into());
    Ok(())
}

/// `<!ATTLIST element (attribute type default)*>`.
fn attlist_declaration(dtd: &mut Dtd, body: &str) -> Result<()> {
    let mut c = Cursor(body);
    if !c.space() {
        return Err(BAD_SUBSET);
    }
    let element = c.name()?;
    loop {
        let separated = c.space();
        if c.0.is_empty() {
            return Ok(());
        }
        if !separated {
            return Err(BAD_SUBSET);
        }
        let attribute = c.name()?;
        if !c.space() {
            return Err(BAD_SUBSET);
        }
        // AttType: CDATA, a tokenized type, NOTATION (names) or an enumeration; the names listed
        // are not checked (a non-validating processor).
        let tokenized = if c.eat('(') {
            let close = c.0.find(')').ok_or(BAD_SUBSET)?;
            c.0 = &c.0[close + 1..];
            true
        } else {
            match c.name()? {
                "CDATA" => false,
                "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS" => true,
                "NOTATION" => {
                    c.space();
                    if !c.eat('(') {
                        return Err(BAD_SUBSET);
                    }
                    let close = c.0.find(')').ok_or(BAD_SUBSET)?;
                    c.0 = &c.0[close + 1..];
                    true
                }
                _ => return Err(BAD_SUBSET),
            }
        };
        if !c.space() {
            return Err(BAD_SUBSET);
        }
        let default = if c.keyword("#REQUIRED") || c.keyword("#IMPLIED") {
            None
        } else {
            if c.keyword("#FIXED") && !c.space() {
                return Err(BAD_SUBSET);
            }
            Some(c.literal()?.to_owned())
        };
        dtd.declared += 1;
        if dtd.declared > MAX_ATTRIBUTE_DEFS {
            return Err("XML attribute definition limit exceeded");
        }
        let atts = dtd.attlists.entry(element.to_owned()).or_default();
        if atts.by_name.contains_key(attribute) {
            continue;
        }
        if atts.defs.len() >= MAX_ATTRIBUTES {
            return Err("XML attribute definition limit exceeded");
        }
        atts.has_defaults |= default.is_some();
        atts.by_name.insert(attribute.to_owned(), atts.defs.len());
        atts.defs.push(AttDef { name: attribute.to_owned(), tokenized, default });
    }
}

impl Dtd {
    /// The replacement text of the entity reference `&name;`: a predefined XML entity, a general
    /// internal entity of the subset, or with `html_entities` (an [`HTML_ENTITY_PUBLIC_IDS`]
    /// doctype) one of HTML's.
    fn entity(&self, name: &str, html_entities: bool) -> Option<&str> {
        let predefined: Option<&str> = resolve_predefined_entity(name);
        predefined
            .or_else(|| self.entities.get(name).map(|text| &**text))
            .or_else(|| html_entities.then(|| html_entity(name)).flatten())
    }
}

/// Collapses runs of spaces to one and trims the ends (the normalization of a non-CDATA attribute).
fn collapse_spaces(value: &str) -> String {
    value.split(' ').filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// One attribute of a start tag, normalized (XML 3.3.3): references expanded (the entities of the
/// subset with a total `work` bound), white space turned into spaces, and with a declared non-CDATA
/// type the spaces collapsed.
fn read_attribute<'a>(
    attr: Attribute<'a>,
    dtd: &Dtd,
    html_entities: bool,
    work: &Cell<usize>,
    declared: Option<&ElementAtts>,
    namespaces: &mut NamespaceResolver,
) -> Result<(QName<'a>, String)> {
    if attr.value.contains('<') {
        return Err("Literal '<' in XML attribute");
    }
    let mut value = attr
        .normalized_value_with(XmlVersion::Implicit1_0, MAX_ENTITY_DEPTH + 1, |name| {
            let text = dtd.entity(name, html_entities)?;
            if resolve_predefined_entity(name).is_none() && dtd.entities.contains_key(name) {
                // XML 3.1: the replacement text of an entity an attribute value refers to has no `<`.
                if text.contains('<') {
                    return None;
                }
                let spent = work.get().saturating_add(text.len() + 1);
                work.set(spent);
                if spent > MAX_ENTITY_WORK {
                    return None;
                }
            }
            Some(text)
        })
        .map_err(|_| "Invalid XML attribute value")?
        .into_owned();
    if !value.chars().all(xml_char) {
        return Err("Invalid XML character reference");
    }
    if declared.is_some_and(|atts| {
        atts.by_name.get(attr.key.into_inner()).is_some_and(|&i| atts.defs[i].tokenized)
    }) {
        value = collapse_spaces(&value);
    }
    if let Some(prefix) = attr.key.as_namespace_binding() {
        if matches!(prefix, PrefixDeclaration::Named(_)) && value.is_empty() {
            return Err("XML 1.0 forbids empty prefixed namespace bindings");
        }
        namespaces.add(prefix, XmlNamespace(&value)).map_err(|_| "Invalid XML namespace binding")?;
    }
    Ok((attr.key, value))
}

/// The error of an attribute value that could not be made: the entity budget's own message when
/// its expansion ran it out (the resolver refuses past it, which reads as an invalid value).
fn expansion_error(work: &Cell<usize>, error: &'static str) -> &'static str {
    if work.get() > MAX_ENTITY_WORK {
        "XML entity expansion limit exceeded"
    } else {
        error
    }
}

/// The state of one read of XML source: the document, a fragment, or the replacement text of an
/// entity reference inside either (`run` at a depth).
struct Parser<'n> {
    /// Elements are parser-inserted and their scripts may run (a navigated XHTML document).
    scripting: bool,
    fragment: bool,
    nodes: &'n mut Vec<Prepared>,
    namespaces: NamespaceResolver,
    /// The open elements, as indices of `nodes`.
    stack: Vec<usize>,
    roots: usize,
    /// The doctype names a public identifier that defines HTML's entities.
    html_entities: bool,
    dtd: Dtd,
    /// Spent on entity references so far, against [`MAX_ENTITY_WORK`] (the expansion of an
    /// entity inside an attribute default too).
    work: usize,
    /// Spent on the attribute defaults made so far, against [`MAX_DEFAULT_WORK`], and how many.
    default_work: usize,
    defaulted: usize,
}

impl Parser<'_> {
    /// Reads `source`, the document (`depth` 0) or the replacement text of an entity reference
    /// (`depth` its nesting), appending to `nodes`. An entity's text is content of the element that
    /// refers to it: it has to open and close its own elements and holds no declarations.
    fn run(&mut self, source: &str, depth: usize) -> Result<()> {
        let mut reader = Reader::from_str(source);
        reader.config_mut().check_comments = true;
        let base = self.stack.len();
        let mut first = true;
        loop {
            let event = reader.read_event().map_err(|_| "Malformed XML")?;
            let parent = self.stack.last().copied();
            match event {
                Event::Start(ref start) | Event::Empty(ref start) => {
                    let empty = matches!(event, Event::Empty(_));
                    if self.stack.len() >= MAX_DEPTH {
                        return Err("XML depth limit exceeded");
                    }
                    if parent.is_none() && !self.fragment {
                        self.roots += 1;
                        if self.roots > 1 {
                            return Err("Multiple XML roots");
                        }
                    }
                    self.namespaces.set_level((self.stack.len() + 1) as u16);
                    // Decode declarations before namespace resolution (NsReader stores
                    // raw declaration values). Keep all explicit xmlns attributes.
                    let declared = self.dtd.attlists.get(start.name().into_inner());
                    let work = Cell::new(self.work);
                    let mut attributes = Vec::new();
                    for attr in start.attributes() {
                        if attributes.len() >= MAX_ATTRIBUTES {
                            return Err("XML attribute limit exceeded");
                        }
                        let attr = attr.map_err(|_| "Invalid/duplicate XML attribute")?;
                        attributes.push(
                            read_attribute(
                                attr,
                                &self.dtd,
                                self.html_entities,
                                &work,
                                declared,
                                &mut self.namespaces,
                            )
                            .map_err(|e| expansion_error(&work, e))?,
                        );
                    }
                    // ATTLIST defaults of the attributes the tag omits (XML 3.3.2; a `#FIXED` one is
                    // given the same way, a different explicit value being only a validity error).
                    if let Some(atts) = declared.filter(|atts| atts.has_defaults) {
                        // The names the tag has, once (not a scan of them per declared default).
                        let explicit: FxHashSet<&str> = attributes.iter().map(|(key, _)| key.into_inner()).collect();
                        for def in &atts.defs {
                            let Some(default) = &def.default else { continue };
                            if explicit.contains(def.name.as_str()) {
                                continue;
                            }
                            if attributes.len() >= MAX_ATTRIBUTES {
                                return Err("XML attribute limit exceeded");
                            }
                            // Every element that omits it gets its own copy: charged to the defaults'
                            // budget before it is made (a 200 KB default on 5000 elements was 1.35 GB).
                            // What an entity in it expands to is the entity budget's (`read_attribute`).
                            self.default_work =
                                self.default_work.saturating_add(default.len() + def.name.len() + 48);
                            self.defaulted += 1;
                            if self.default_work > MAX_DEFAULT_WORK || self.defaulted > MAX_DEFAULTED_ATTRS {
                                return Err("XML attribute default limit exceeded");
                            }
                            let attr = Attribute { key: QName(&def.name), value: Cow::Borrowed(default.as_str()) };
                            let made = read_attribute(
                                attr,
                                &self.dtd,
                                self.html_entities,
                                &work,
                                declared,
                                &mut self.namespaces,
                            )
                            .map_err(|e| expansion_error(&work, e))?;
                            attributes.push(made);
                        }
                    }
                    self.work = work.get();
                    let name = qname(
                        namespace(self.namespaces.resolve_element(start.name()).0)?,
                        start.name().as_ref(),
                    )?;
                    if name.prefix.as_ref().is_some_and(|prefix| &**prefix == "xmlns") {
                        return Err("Reserved xmlns prefix on XML element");
                    }
                    let mut element = ElementData::new(name);
                    element.flags |= if self.scripting {
                        element_flags::PARSER_INSERTED
                    } else {
                        element_flags::SCRIPT_ALREADY_STARTED
                    };
                    // The XML parser's scripts are not force async either.
                    element.set_script_force_async(false);
                    let mut expanded = FxHashSet::default();
                    for (key, value) in attributes {
                        let ns = if key.as_namespace_binding().is_some() {
                            Some(XMLNS)
                        } else {
                            namespace(self.namespaces.resolve_attribute(key).0)?
                        };
                        let name = qname(ns, key.as_ref())?;
                        if !expanded.insert((name.ns.clone(), name.local.clone())) {
                            return Err("Duplicate expanded XML attribute");
                        }
                        element.push_attr(Attr { name, value: value.into() });
                    }
                    let index = push(self.nodes, parent, NodeKind::Element(Box::new(element)))?;
                    if empty {
                        self.namespaces.pop();
                    } else {
                        self.stack.push(index);
                    }
                }
                Event::End(_) => {
                    if self.stack.len() <= base {
                        return Err("Unexpected XML end tag");
                    }
                    self.stack.pop();
                    self.namespaces.pop();
                }
                Event::Text(value) => {
                    if value.as_ref().contains("]]>") {
                        return Err("Invalid XML text delimiter");
                    }
                    text(self.nodes, parent, &value.xml10_content(), self.fragment)?;
                }
                Event::GeneralRef(value) => {
                    if parent.is_none() && !self.fragment {
                        return Err("Reference outside XML root");
                    }
                    if let Some(c) = value.resolve_char_ref().map_err(|_| "Invalid XML character reference")? {
                        if !xml_char(c) {
                            return Err("Invalid XML character reference");
                        }
                        text(self.nodes, parent, c.encode_utf8(&mut [0; 4]), self.fragment)?;
                    } else if let Some(replacement) = self.dtd.entities.get(&*value).cloned() {
                        // A predefined entity cannot be redeclared (`entity_declaration`), so this one is
                        // the subset's: its text is content, markup included, of the element it is in.
                        if depth >= MAX_ENTITY_DEPTH {
                            return Err("XML entity nesting limit exceeded");
                        }
                        self.work = self.work.saturating_add(replacement.len() + 1);
                        if self.work > MAX_ENTITY_WORK {
                            return Err("XML entity expansion limit exceeded");
                        }
                        self.run(&replacement, depth + 1)?;
                    } else {
                        let value = self.dtd.entity(&*value, self.html_entities).ok_or("Unknown XML entity")?;
                        text(self.nodes, parent, value, self.fragment)?;
                    }
                }
                Event::CData(value) => {
                    if parent.is_none() && !self.fragment {
                        return Err("CDATA outside XML root");
                    }
                    push(self.nodes, parent, NodeKind::CData(value.xml10_content().into_owned()))?;
                }
                Event::Comment(value) => {
                    push(self.nodes, parent, NodeKind::Comment(value.xml10_content().into_owned()))?;
                }
                Event::PI(value) => {
                    validate_name(value.target()).map_err(|_| "Invalid XML processing instruction")?;
                    if value.target().eq_ignore_ascii_case("xml") {
                        return Err("Reserved XML processing instruction");
                    }
                    push(
                        self.nodes,
                        parent,
                        NodeKind::ProcessingInstruction(Box::new(PiData {
                            target: value.target().into(),
                            data: value
                                .content()
                                .trim_start_matches([' ', '\t', '\r', '\n'])
                                .replace("\r\n", "\n")
                                .replace('\r', "\n"),
                        })),
                    )?;
                }
                Event::Decl(value) => {
                    let ver = value.version().map_err(|_| "Invalid XML declaration")?;
                    let valid_ver = ver.strip_prefix("1.").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
                    if depth > 0 || self.fragment || !first || !valid_ver {
                        return Err("Only XML 1.0 declarations are supported");
                    }
                    if let Some(standalone) = value.standalone() {
                        if !matches!(standalone.map_err(|_| "Invalid XML declaration")?.as_ref(), "yes" | "no") {
                            return Err("Invalid XML standalone declaration");
                        }
                    }
                    let declaration = BytesStart::from_content(value.as_ref(), 3);
                    let mut previous = 0;
                    for attribute in declaration.attributes() {
                        let attribute = attribute.map_err(|_| "Invalid XML declaration")?;
                        let order = match attribute.key.as_ref() {
                            "version" => 1,
                            "encoding" => {
                                let mut chars = attribute.value.chars();
                                if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                                    || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                                {
                                    return Err("Invalid XML encoding name");
                                }
                                2
                            }
                            "standalone" => 3,
                            _ => return Err("Unknown XML declaration attribute"),
                        };
                        if order <= previous {
                            return Err("Invalid XML declaration order");
                        }
                        previous = order;
                    }
                }
                Event::DocType(value) => {
                    if depth > 0
                        || self.fragment
                        || self.roots > 0
                        || parent.is_some()
                        || self.nodes.iter().any(|n| matches!(n.kind, NodeKind::Doctype(_)))
                    {
                        return Err("Misplaced XML doctype");
                    }
                    let content = value.xml10_content();
                    let (doctype, subset) = doctype(&content)?;
                    self.html_entities = HTML_ENTITY_PUBLIC_IDS.contains(&&*doctype.public_id);
                    self.dtd = parse_subset(subset)?;
                    push(self.nodes, None, NodeKind::Doctype(Box::new(doctype)))?;
                }
                Event::Eof => break,
            }
            first = false;
        }
        if self.stack.len() != base {
            return Err(NO_ROOT);
        }
        Ok(())
    }
}

/// `encoding="..."` of a leading XML declaration.
pub fn declared_encoding(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let head = bytes.strip_prefix(b"<?xml")?;
    let declaration = &head[..head.iter().position(|&b| b == b'>')?];
    let at = declaration.windows(8).position(|w| w == b"encoding")?;
    let value = &declaration[at + 8..];
    let open = value.iter().position(|&b| b == b'"' || b == b'\'')?;
    let rest = &value[open + 1..];
    let close = rest.iter().position(|&b| b == value[open])?;
    encoding_rs::Encoding::for_label(&rest[..close])
}

/// Whether `bytes` decodes cleanly and parses as a well-formed XML document.
pub fn is_well_formed_xml(bytes: &[u8]) -> bool {
    let encoding = choose_encoding(bytes, None);
    let (source, _, had_errors) = encoding.decode(bytes);
    !had_errors && prepare(&source).is_ok()
}

/// Parses response bytes (XHR "XML response"): BOM, then the transport charset,
/// then the XML declaration, then UTF-8. `None` for a document that is not
/// well-formed, which includes undecodable bytes.
pub fn parse_bytes(
    dom: &mut Dom,
    url: &str,
    bytes: &[u8],
    charset: Option<&str>,
    content_type: &str,
) -> Option<NodeId> {
    let encoding = choose_encoding(bytes, charset);
    let (source, _, had_errors) = encoding.decode(bytes);
    if had_errors {
        return None;
    }
    let nodes = prepare(&source).ok()?;
    let document = new_document(dom, url, content_type);
    let registry = dom.registry_idx(document.index());
    attach(dom, document, nodes, registry, false);
    Some(document)
}

/// Chooses the encoding of an XML resource: BOM, transport charset, the
/// XML declaration, then UTF-8.
fn choose_encoding(bytes: &[u8], charset: Option<&str>) -> &'static encoding_rs::Encoding {
    encoding_rs::Encoding::for_bom(bytes)
        .map(|(encoding, _)| encoding)
        .or_else(|| charset.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes())))
        .or_else(|| declared_encoding(bytes))
        .unwrap_or(encoding_rs::UTF_8)
}

/// An element the tree builder of a navigated document has open.
struct Open {
    /// Its index among the prepared nodes.
    index: usize,
    node: u32,
    /// Where its children are linked (`create`).
    target: u32,
    /// An HTML or SVG `<script>` of the document: the builder stops at its
    /// end tag.
    script: bool,
    /// The parser holds a reference to it (it was open at a script).
    pinned: bool,
}

/// The tree builder of a navigated XML resource (XHTML, SVG, generic XML).
///
/// The whole resource is validated first: a malformed one becomes a
/// `parsererror` element and runs no script. Its nodes are then attached in
/// document order up to the end tag of each HTML or SVG `<script>` of the
/// document, where the builder stops until that script has run (HTML
/// "parsing XML documents"; SVG 2 runs a parser-inserted script there too, as
/// the HTML parser runs one in inline SVG). So a script does not find the
/// content after it, and nothing after it loads or fires events before it has
/// run: an `<iframe onload>` further down cannot call a function the scripts
/// above have yet to define.
pub(crate) struct Load {
    document: NodeId,
    /// The nodes not attached yet, in document order.
    nodes: std::iter::Peekable<std::vec::IntoIter<Prepared>>,
    /// How many are attached: the next one's index among the prepared nodes.
    attached: usize,
    /// The open elements, outermost first.
    open: Vec<Open>,
    /// What is attached has had its insertion steps: from the first stop at
    /// a script (or the end) on. Nothing can observe the tree before that,
    /// so it is linked as `attach` links it and the steps run once over all
    /// of it. Afterwards scripts may have run, and each node is inserted as
    /// a script would insert it.
    live: bool,
}

impl Load {
    /// Decodes and validates the resource for `document`, an empty document
    /// the browsing context created.
    pub(crate) fn new(
        dom: &mut Dom,
        document: NodeId,
        bytes: &[u8],
        charset: Option<&str>,
        content_type: &str,
    ) -> Self {
        let encoding = choose_encoding(bytes, charset);
        let (source, _, had_errors) = encoding.decode(bytes);
        let _ = dom.set_document_kind(document, DocumentKind::Xml, content_type, encoding.name());
        let (nodes, live) = if had_errors {
            parser_error(dom, document, "invalid byte sequence in encoding");
            (Vec::new(), true)
        } else {
            match prepare_with(&source, true) {
                Ok(nodes) => (nodes, false),
                Err(message) => {
                    parser_error(dom, document, message);
                    (Vec::new(), true)
                }
            }
        };
        Load { document, nodes: nodes.into_iter().peekable(), attached: 0, open: Vec::new(), live }
    }

    /// Attaches the nodes up to the end tag of the next script and returns
    /// that script, for the caller to prepare before the next call; `None`
    /// once the rest is attached. The elements open at a script get a
    /// reference each, added to `pins` for the caller to release: the script
    /// may remove them, and the nodes that follow still go into them.
    ///
    /// `cell` is borrowed here and released around a custom element's
    /// constructor (HTML "create an element for the token" runs it
    /// synchronously, in script).
    pub(crate) fn step(&mut self, cell: &std::cell::RefCell<Dom>, pins: &std::cell::RefCell<Vec<NodeId>>) -> Option<NodeId> {
        let mut guard = cell.borrow_mut();
        let mut dom: &mut Dom = &mut guard;
        let document = self.document.index();
        loop {
            // End tags: of every open element the next node is not a child of.
            let parent = self.nodes.peek().map(|node| node.parent);
            while let Some(open) = self.open.pop() {
                if parent == Some(Some(open.index)) {
                    self.open.push(open);
                    break;
                }
                if !open.script {
                    continue;
                }
                self.go_live(dom);
                let mut pins = pins.borrow_mut();
                for held in self.open.iter_mut().filter(|held| !held.pinned) {
                    held.pinned = pin(dom, held.node, &mut pins);
                }
                if !open.pinned {
                    pin(dom, open.node, &mut pins);
                }
                return Some(dom.id_of(open.node));
            }
            let Some(node) = self.nodes.next() else { break };
            let index = self.attached;
            self.attached += 1;
            // The parent as it is now: a script may have moved it to another
            // document, whose nodes its children then are.
            let (parent, owner) = match self.open.last() {
                Some(open) => (open.target, dom.n(open.target).owner_doc),
                None => (document, document),
            };
            let (is_element, script) = match &node.kind {
                NodeKind::Element(e) => {
                    if e.attrs.iter().any(|a| a.name.ns == markup5ever::ns!() && matches!(&*a.name.local, "elementtiming" | "containertiming")) {
                        dom.timing_attr_seen = true;
                    }
                    (
                        true,
                        owner == document
                            && (e.is_html() || &*e.name.ns == "http://www.w3.org/2000/svg")
                            && &*e.name.local == "script",
                    )
                }
                _ => (false, false),
            };
            let mut kind = node.kind;
            // An element of a defined name is constructed as the parser creates it (HTML "create an
            // element for the token", synchronous custom elements flag): made without its attributes,
            // which are appended after the constructor ran. Before the first script nothing is defined.
            let mut custom = None;
            // A `customelementregistry` attribute, or a parent that has no registry, leaves the element without one.
            let null_registry = dom.has_explicit_null_registry(parent)
                || matches!(&kind, NodeKind::Element(e) if e.attr("customelementregistry").is_some());
            if self.live && owner == document && !null_registry {
                if let NodeKind::Element(e) = &mut kind {
                    if e.is_html() {
                        let is = e.attrs.iter().find(|a| a.name.ns == markup5ever::ns!() && &*a.name.local == "is").map(|a| crate::LocalName::from(&*a.value));
                        if let Some(hooks) = dom.parser_custom_elements(document, &e.name, is.as_ref()) {
                            let attrs: Vec<(QualName, String)> = e.attrs.iter().map(|a| (a.name.clone(), a.value.to_string())).collect();
                            e.set_attrs(Vec::new());
                            e.is_value = is;
                            custom = Some((hooks, attrs));
                        }
                    }
                }
            }
            let (id, target) = create(dom, kind, owner);
            if null_registry && dom.n(id).element().is_some() {
                dom.set_registry_idx(id, crate::RegistryAssociation::Null);
            }
            if let Some((hooks, attrs)) = custom {
                let el = dom.id_of(id);
                // The constructor runs script: what is open (and the new element) must survive it.
                {
                    let mut held_pins = pins.borrow_mut();
                    for held in self.open.iter_mut().filter(|held| !held.pinned) {
                        held.pinned = pin(dom, held.node, &mut held_pins);
                    }
                    pin(dom, id, &mut held_pins);
                }
                drop(guard);
                let constructed = matches!(hooks.construct(el, &attrs), crate::custom::ParserConstruct::Constructed);
                guard = cell.borrow_mut();
                dom = &mut guard;
                if !constructed {
                    dom.set_parsed_attributes(id, attrs);
                }
                // The constructor may have put the element somewhere: the parser's insertion moves it.
                if dom.n(id).parent != NIL {
                    dom.unlink_raw(id);
                }
                dom.note_inline_handlers(id);
                dom.note_inline_style(id);
                dom.append_parsed(id, parent);
                drop(guard);
                hooks.run_reactions();
                guard = cell.borrow_mut();
                dom = &mut guard;
            } else if self.live {
                dom.note_inline_handlers(id);
                dom.note_inline_style(id);
                dom.append_parsed(id, parent);
            } else {
                dom.link_raw(id, parent, NIL);
            }
            if is_element {
                self.open.push(Open { index, node: id, target, script, pinned: false });
            }
        }
        self.go_live(dom);
        None
    }

    /// What the HTML parser does node by node, for the part of the document
    /// attached before any of its scripts ran: `on*` attributes are queued
    /// for compilation and the insertion steps run, so iframes get their
    /// browsing contexts and style sheets and images load.
    fn go_live(&mut self, dom: &mut Dom) {
        if std::mem::replace(&mut self.live, true) {
            return;
        }
        let elements: Vec<u32> =
            dom.descendants(self.document).map(|d| d.map(|n| n.index()).collect()).unwrap_or_default();
        for i in elements {
            dom.note_inline_handlers(i);
            dom.note_inline_style(i);
        }
        let top: Vec<u32> = dom.child_idx_iter(self.document.index()).collect();
        for node in top {
            dom.resources_after_insert(node);
        }
    }
}

/// References `node` for a parser: true when `pins` got it.
fn pin(dom: &mut Dom, node: u32, pins: &mut Vec<NodeId>) -> bool {
    let id = dom.id_of(node);
    let pinned = dom.add_ref(id).is_ok();
    if pinned {
        pins.push(id);
    }
    pinned
}

fn new_document(dom: &mut Dom, url: &str, content_type: &str) -> NodeId {
    let document = dom.create_document(DocumentKind::Xml, url);
    if let NodeKind::Document(data) = &mut dom.n_mut(document.index()).kind {
        data.content_type = content_type.into();
    }
    document
}

/// Allocates a prepared node for the document `owner`, unlinked. Returns it
/// and where its children are linked: those of an XHTML `<template>` go into
/// its template contents, a fragment in the inert document (HTML "parsing
/// XHTML documents"); templates in other namespaces keep their children.
fn create(dom: &mut Dom, kind: NodeKind, owner: u32) -> (u32, u32) {
    let mut track_iframe = false;
    let mut track_resource = false;
    let is_template = match &kind {
        NodeKind::Element(e) => {
            if !dom.inline_url_seen || !dom.inline_transitions_seen {
                for a in &e.attrs {
                    dom.note_layout_resource_attr(&e.name, &a.name.local, &a.value);
                    if dom.inline_url_seen && dom.inline_transitions_seen {
                        break;
                    }
                }
            }
            if e.is_html() {
                // `<base>` elements make `document_base_url` look for one.
                dom.base_seen |= &*e.name.local == "base";
                dom.meta_seen |= &*e.name.local == "meta";
                dom.fieldset_seen |= &*e.name.local == "fieldset";
                dom.datalist_seen |= &*e.name.local == "datalist";
                match &*e.name.local {
                    "select" => dom.select_seen = true,
                    "iframe" | "frame" | "object" | "embed" => {
                        dom.iframe_seen = true;
                        if matches!(&*e.name.local, "object" | "embed") {
                            dom.object_or_embed_seen = true;
                        }
                        track_iframe = true;
                    }
                    "script" => {
                        dom.iframe_seen = true;
                        dom.removal_resource_seen = true;
                        track_iframe = true;
                        track_resource = true;
                    }
                    "style" | "link" => {
                        dom.removal_resource_seen = true;
                        track_resource = true;
                    }
                    _ => {}
                }
                &*e.name.local == "template"
            } else {
                // pyro: SMIL animations to look for (`Dom::smil_seen`, which the HTML parser and
                // `create_element_raw` set): without it a standalone `.svg` document's timeline never ran.
                if e.name.ns == markup5ever::ns!(svg) {
                    match &*e.name.local {
                        "animate" | "animateTransform" | "set" | "animateMotion" => dom.smil_seen = true,
                        "script" => {
                            dom.iframe_seen = true;
                            dom.removal_resource_seen = true;
                            track_iframe = true;
                            track_resource = true;
                        }
                        "style" => {
                            dom.removal_resource_seen = true;
                            track_resource = true;
                        }
                        _ => {}
                    }
                }
                false
            }
        }
        NodeKind::ProcessingInstruction(pi) => {
            if &*pi.target == "xml-stylesheet" {
                dom.removal_resource_seen = true;
                track_resource = true;
            }
            false
        }
        _ => false,
    };
    let id = dom.alloc_raw(kind, owner);
    dom.track_removal_node(id, track_iframe, track_resource);
    if !is_template {
        return (id, id);
    }
    let inert = dom.inert_doc_for_pub(owner);
    let frag = dom.alloc_raw(NodeKind::Fragment(FragmentData::new(id, None, 0)), inert);
    dom.n_mut(id).element_mut().expect("template element").set_template_contents(frag);
    (id, frag)
}

/// XML fragment parsing inherits the context element's in-scope bindings. `registry_source` is the
/// node whose custom element registry the new elements get (the context, or a shadow root whose
/// host is the context). `strip_document_elements` is `Range.createContextualFragment`: the XML
/// parser returns `<html>`, `<head>` and `<body>` as any other elements, so (as Chrome does, WPT
/// domparsing/createContextualFragment-xhtml.xhtml) those of the XHTML namespace at the top of the
/// fragment, or directly inside one that was replaced, are replaced by their children:
/// `<html><head><title/></head><body><p/></body></html>` yields `<title/><p/>`. One deeper inside
/// another element (`<p><body/></p>`) stays, as does one of another namespace.
pub(crate) fn parse_fragment(
    dom: &mut Dom,
    context: NodeId,
    registry_source: NodeId,
    source: &str,
    body_context: bool,
    strip_document_elements: bool,
) -> crate::DomResult<NodeId> {
    use crate::{DomError, DomErrorKind};

    let syntax = |message| DomError::new(DomErrorKind::Syntax, message);
    let mut namespaces = NamespaceResolver::default();
    namespaces.set_max_namespace_bindings(256);
    let mut seen = FxHashSet::default();
    let mut bind = |prefix, uri: &str| -> crate::DomResult<()> {
        if seen.insert(prefix) {
            namespaces.add(prefix, XmlNamespace(uri)).map_err(|_| syntax("Invalid XML namespace context"))?;
        }
        Ok(())
    };
    if body_context {
        bind(PrefixDeclaration::Default, "http://www.w3.org/1999/xhtml")?;
    } else {
        // lookupNamespaceURI consults the element's own qualified name before
        // its declarations, then searches ancestors. An empty declaration
        // masks an ancestor's binding.
        let mut ancestor = Some(context);
        while let Some(id) = ancestor {
            let element = dom.element(id)?;
            if !element.name.ns.is_empty() {
                bind(
                    element.name.prefix.as_deref().map_or(PrefixDeclaration::Default, PrefixDeclaration::Named),
                    &element.name.ns,
                )?;
            }
            for attr in &element.attrs {
                if &*attr.name.ns == XMLNS {
                    let prefix = if attr.name.prefix.is_some() {
                        PrefixDeclaration::Named(&attr.name.local)
                    } else {
                        PrefixDeclaration::Default
                    };
                    bind(prefix, &attr.value)?;
                }
            }
            ancestor = dom.parent_element(id)?;
        }
    }
    let nodes = read_nodes(source, false, Some(namespaces)).map_err(syntax)?;
    let fragment = dom.create_fragment(dom.node_document(context)?)?;
    let registry = dom.registry_association(registry_source)?;
    attach(dom, fragment, nodes, registry, strip_document_elements);
    dom.upgrades_after_fragment_parse(fragment.index());
    Ok(fragment)
}

fn attach(
    dom: &mut Dom,
    root: NodeId,
    nodes: Vec<Prepared>,
    registry: crate::RegistryAssociation,
    strip_document_elements: bool,
) {
    let root = root.index();
    let owner = dom.n(root).owner_doc;
    // Per prepared node: where its children are linked and which document
    // owns them.
    let mut targets: Vec<(u32, u32)> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let (parent, child_owner) = node.parent.map_or((root, owner), |index| targets[index]);
        // A top-level XHTML html/head/body element is not made: its children go where it would be.
        if strip_document_elements
            && parent == root
            && matches!(&node.kind, NodeKind::Element(e) if e.is_html() && matches!(&*e.name.local, "html" | "head" | "body"))
        {
            targets.push((root, owner));
            continue;
        }
        let (id, target) = create(dom, node.kind, child_owner);
        if dom.n(id).element().is_some() {
            // A `customelementregistry` attribute leaves the element without a registry.
            let registry = if dom.n(id).element().is_some_and(|e| e.attr("customelementregistry").is_some()) {
                crate::RegistryAssociation::Null
            } else if parent == root {
                registry
            } else {
                dom.registry_idx(parent)
            };
            dom.set_registry_idx(id, registry);
        }
        dom.link_raw(id, parent, NIL);
        dom.note_raw_autofocus(id);
        targets.push((target, dom.n(target).owner_doc));
    }
}

/// The document of a resource that is not well-formed XML.
fn parser_error(dom: &mut Dom, document: NodeId, message: &str) {
    let error = dom.create_element_ns(document, Some(PARSERERROR), "parsererror").expect("fixed parsererror name");
    let text = dom.create_text(document, message).expect("live document");
    dom.append_child(document, error).expect("new document");
    dom.append_child(error, text).expect("new element");
}

/// Returns an inert XML document, or a parsererror document on malformed input
/// or an explicit parser limit. Validation finishes before allocating DOM nodes,
/// so failed parses retain no partial arena trees. Never performs I/O.
pub fn parse_document(dom: &mut Dom, url: &str, source: &str, content_type: &str) -> NodeId {
    let mut nodes = Vec::new();
    let prepared = read_nodes_into(source, false, None, &mut nodes);
    let document = new_document(dom, url, content_type);
    match prepared {
        Ok(()) => {
            let registry = dom.registry_idx(document.index());
            attach(dom, document, nodes, registry, false);
        }
        Err(message) => {
            // A resource with a prolog but no root element keeps its prolog (processing
            // instructions, comments, doctype) ahead of the parsererror, as Chrome's parser
            // had already inserted them; any other failure keeps no partial tree.
            if message == NO_ROOT && nodes.iter().all(|n| n.parent.is_none() && !matches!(n.kind, NodeKind::Element(_))) {
                let registry = dom.registry_idx(document.index());
                attach(dom, document, nodes, registry, false);
            }
            parser_error(dom, document, message)
        }
    }
    document
}

/// The longest `xml-stylesheet` instruction data that links a sheet.
pub const MAX_PI_STYLESHEET_BYTES: usize = 4096;

/// What an `<?xml-stylesheet ...?>` processing instruction says about its style sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiStylesheet {
    /// The `href` pseudo-attribute, as written (resolved against the document by the loader).
    pub href: String,
    pub title: String,
    pub media: String,
    /// The `charset` pseudo-attribute: the sheet's environment encoding before its document's.
    pub charset: String,
    /// `alternate="yes"`.
    pub alternate: bool,
}

impl Dom {
    /// The style sheet link of `node` when it is an `xml-stylesheet` processing instruction that
    /// links a CSS sheet (Associating Style Sheets with XML documents 1.0 and Chromium's
    /// `ProcessingInstruction::CheckStyleSheet`): a child of the document, with an `href` that is
    /// not a fragment-only reference (which would name an embedded sheet) and a `type` that is
    /// absent, empty or `text/css`. (An HTML document's parser makes a comment of one; a script-inserted one counts.)
    pub fn pi_stylesheet(&self, node: NodeId) -> Option<PiStylesheet> {
        let i = self.check(node).ok()?;
        if !self.is_xml_stylesheet_pi(i) {
            return None;
        }
        let NodeKind::ProcessingInstruction(pi) = &self.n(i).kind else { return None };
        // Page data, parsed on every sheet check and render snapshot: a real link is a few
        // hundred bytes, so a longer one is no link (and costs nothing to look at).
        if pi.data.len() > MAX_PI_STYLESHEET_BYTES {
            return None;
        }
        let attributes = crate::node::parse_pi_attributes(&pi.data)?;
        let get = |name: &str| attributes.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        let href = get("href").filter(|href| !href.is_empty() && !href.starts_with('#'))?;
        if get("type").is_some_and(|ty| !ty.is_empty() && !ty.trim().eq_ignore_ascii_case("text/css")) {
            return None;
        }
        Some(PiStylesheet {
            href: href.to_owned(),
            title: get("title").unwrap_or_default().to_owned(),
            media: get("media").unwrap_or_default().trim().to_owned(),
            charset: get("charset").unwrap_or_default().trim().to_owned(),
            alternate: get("alternate").is_some_and(|v| v.trim() == "yes"),
        })
    }

    /// Whether node `i` is an `xml-stylesheet` processing instruction child of a document: the
    /// owner of a style sheet if its data says so ([`Dom::pi_stylesheet`]; the loader decides, so a
    /// change of the data that invalidates it drops the sheet). O(1): `resource_kind` asks it of
    /// every node a subtree scan visits. An HTML document's parser makes a comment of one, but a
    /// script can insert one, and Chrome then loads its sheet as an XML document's (WPT
    /// referrer-policy/css-integration/*/processing-instruction).
    pub(crate) fn is_xml_stylesheet_pi(&self, i: u32) -> bool {
        let n = self.n(i);
        matches!(&n.kind, NodeKind::ProcessingInstruction(pi) if &*pi.target == "xml-stylesheet")
            && n.parent != NIL
            && matches!(&self.n(n.parent).kind, NodeKind::Document(_))
    }

    /// DOM "locate a namespace" (`lookupNamespaceURI`).
    pub fn lookup_namespace_uri(&self, node: NodeId, prefix: Option<&str>) -> crate::DomResult<Option<&str>> {
        let prefix = prefix.filter(|value| !value.is_empty());
        let mut current = match &self.node(node)?.kind {
            NodeKind::Document(_) => self.document_element(node)?,
            NodeKind::Element(_) => Some(node),
            NodeKind::Fragment(_) | NodeKind::Doctype(_) => None,
            NodeKind::Attr(a) => self.opt_id(a.owner),
            _ => self.parent_element(node)?,
        };
        if current.is_some() {
            if prefix == Some("xml") {
                return Ok(Some("http://www.w3.org/XML/1998/namespace"));
            }
            if prefix == Some("xmlns") {
                return Ok(Some(XMLNS));
            }
        }
        while let Some(id) = current {
            let element = self.element(id)?;
            if !element.name.ns.is_empty() && element.name.prefix.as_deref() == prefix {
                return Ok(Some(&element.name.ns));
            }
            for attr in &element.attrs {
                if &*attr.name.ns == XMLNS {
                    let declared = attr.name.prefix.as_ref().map(|_| &*attr.name.local);
                    if declared == prefix {
                        return Ok((!attr.value.is_empty()).then_some(&attr.value));
                    }
                }
            }
            current = self.parent_element(id)?;
        }
        Ok(None)
    }

    /// DOM "locate a namespace prefix" (`lookupPrefix`).
    pub fn lookup_prefix(&self, node: NodeId, namespace: Option<&str>) -> crate::DomResult<Option<&str>> {
        let Some(namespace) = namespace.filter(|value| !value.is_empty()) else { return Ok(None) };
        let mut current = match &self.node(node)?.kind {
            NodeKind::Document(_) => self.document_element(node)?,
            NodeKind::Element(_) => Some(node),
            NodeKind::Fragment(_) | NodeKind::Doctype(_) => None,
            NodeKind::Attr(a) => self.opt_id(a.owner),
            _ => self.parent_element(node)?,
        };
        while let Some(id) = current {
            let element = self.element(id)?;
            if &*element.name.ns == namespace {
                if let Some(prefix) = element.name.prefix.as_deref() {
                    return Ok(Some(prefix));
                }
            }
            for attr in &element.attrs {
                if &*attr.name.ns == XMLNS && attr.name.prefix.as_deref() == Some("xmlns") && &*attr.value == namespace
                {
                    return Ok(Some(&attr.name.local));
                }
            }
            current = self.parent_element(id)?;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod fragment_tests {
    use super::*;
    use crate::parse::{parse_contextual_fragment, parse_insertion_fragment};
    use crate::DomErrorKind;

    #[test]
    fn fragment_uses_context_bindings_and_preserves_mixed_top_level_content() {
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", r#"<R xmlns="urn:a" xmlns:p="urn:p"><C/></R>"#, "text/xml");
        let root = dom.document_element(doc).unwrap().unwrap();
        let context = dom.first_child(root).unwrap().unwrap();
        let frag =
            parse_insertion_fragment(&mut dom, context, r#"a&amp;<p:X xmlns:p="urn:local"/><p:Y/><Z/><![CDATA[<t>]]>"#)
                .unwrap();
        let children: Vec<_> = dom.children(frag).unwrap().collect();
        assert_eq!(children.len(), 5);
        assert!(matches!(&dom.node(children[0]).unwrap().kind, NodeKind::Text(t) if t == "a&"));
        for (&node, (ns, local)) in children[1..4].iter().zip([("urn:local", "X"), ("urn:p", "Y"), ("urn:a", "Z")]) {
            let el = dom.element(node).unwrap();
            assert_eq!((&*el.name.ns, &*el.name.local), (ns, local));
            assert_eq!(dom.node_document(node).unwrap(), doc);
        }
        assert!(matches!(&dom.node(children[4]).unwrap().kind, NodeKind::CData(t) if t == "<t>"));
    }

    #[test]
    fn ill_formed_fragments_leave_existing_children_intact() {
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", "<r><old/></r>", "text/xml");
        let root = dom.document_element(doc).unwrap().unwrap();
        let old = dom.first_child(root).unwrap();
        for source in ["<new/><open>", "<p:x/>", "]]>", "<!DOCTYPE root>", "<?xml version='1.0'?>"] {
            assert_eq!(parse_insertion_fragment(&mut dom, root, source).unwrap_err().kind(), Some(DomErrorKind::Syntax));
            assert_eq!(dom.first_child(root).unwrap(), old);
        }
    }

    #[test]
    fn range_preserves_namespace_and_case_in_xml_documents() {
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", "<r/>", "text/xml");
        let root = dom.document_element(doc).unwrap().unwrap();
        let source = r#"<html xmlns="urn:foreign"><Body/></html>"#;
        let frag = parse_contextual_fragment(&mut dom, root, source).unwrap();
        let html = dom.first_child(frag).unwrap().unwrap();
        assert_eq!(&*dom.element(html).unwrap().name.ns, "urn:foreign");
        assert_eq!(dom.tag_name(dom.first_child(html).unwrap().unwrap()).unwrap(), "Body");
    }

    #[test]
    fn setters_in_xml_documents_use_the_xml_parser() {
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", r#"<r xmlns="urn:a" xmlns:p="urn:p"><c/></r>"#, "text/xml");
        let root = dom.document_element(doc).unwrap().unwrap();
        let context = dom.first_child(root).unwrap().unwrap();
        crate::parse::set_inner_html_with(&mut dom, context, "<x/><p:y/>t", false, None).unwrap();
        let children: Vec<_> = dom.children(context).unwrap().collect();
        assert_eq!(children.len(), 3);
        assert_eq!(&*dom.element(children[0]).unwrap().name.ns, "urn:a");
        assert_eq!(&*dom.element(children[1]).unwrap().name.ns, "urn:p");
        // HTML's lenient parsing is not available: an unclosed tag is a SyntaxError and leaves the children.
        for source in ["<x>", "a<b", "&nbsp;"] {
            let err = crate::parse::set_inner_html_with(&mut dom, context, source, false, None).unwrap_err();
            assert_eq!(err.kind(), Some(DomErrorKind::Syntax));
            assert_eq!(dom.children(context).unwrap().count(), 3);
        }
        // The serialization starts with no default namespace in scope.
        assert!(dom.xml_inner(context).unwrap().starts_with(r#"<x xmlns="urn:a"/>"#));
    }

    #[test]
    fn contextual_fragment_strips_top_level_document_elements() {
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", r#"<html xmlns="http://www.w3.org/1999/xhtml"/>"#, "text/xml");
        let root = dom.document_element(doc).unwrap().unwrap();
        let xhtml = r#"xmlns="http://www.w3.org/1999/xhtml""#;
        let source = format!("<html {xhtml}><html><head><title>t</title></head>a<body><p>b<body/></p></body></html></html>");
        let frag = parse_contextual_fragment(&mut dom, root, &source).unwrap();
        let names: Vec<String> = dom
            .children(frag)
            .unwrap()
            .map(|n| dom.element(n).map_or("#text".to_owned(), |e| e.name.local.to_string()))
            .collect();
        assert_eq!(names, ["title", "#text", "p"]);
        // A nested body is not at the top and stays; so does an html element of another namespace.
        let p = dom.last_child(frag).unwrap().unwrap();
        assert_eq!(dom.element(dom.last_child(p).unwrap().unwrap()).unwrap().name.local.to_string(), "body");
        let frag = parse_contextual_fragment(&mut dom, root, r#"<html xmlns="urn:other"><head/></html>"#).unwrap();
        assert_eq!(&*dom.element(dom.first_child(frag).unwrap().unwrap()).unwrap().name.ns, "urn:other");
    }

    #[test]
    fn public_doctype_needs_a_system_literal() {
        let bad = |source: &str| {
            let mut dom = Dom::new();
            let doc = parse_document(&mut dom, "about:blank", source, "text/xml");
            let root = dom.document_element(doc).unwrap().unwrap();
            &*dom.element(root).unwrap().name.local == "parsererror"
        };
        assert!(bad(r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN"><html/>"#));
        assert!(!bad(r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" ""><html/>"#));
        assert!(!bad(r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "x"><html/>"#));
        assert!(!bad(r#"<!DOCTYPE html SYSTEM "x"><html/>"#));
    }

    #[test]
    fn xml_stylesheet_instruction_describes_its_sheet() {
        let mut dom = Dom::new();
        let source = "<?xml-stylesheet href=\"a.css?q=&#xE5;\" media=\" screen \" title=\"T\" alternate=\"yes\" charset=\"x\"?><r><?xml-stylesheet href=\"b.css\"?></r>";
        let doc = parse_document(&mut dom, "about:blank", source, "text/xml");
        let pi = dom.first_child(doc).unwrap().unwrap();
        let sheet = dom.pi_stylesheet(pi).unwrap();
        assert_eq!(
            sheet,
            PiStylesheet {
                href: "a.css?q=\u{e5}".into(),
                title: "T".into(),
                media: "screen".into(),
                charset: "x".into(),
                alternate: true
            }
        );
        // Only a child of the document links a sheet.
        let root = dom.document_element(doc).unwrap().unwrap();
        assert!(dom.pi_stylesheet(dom.first_child(root).unwrap().unwrap()).is_none());
        let kind = |attributes: &str| {
            let mut dom = Dom::new();
            let doc = parse_document(&mut dom, "about:blank", &format!("<?xml-stylesheet {attributes}?><r/>"), "text/xml");
            dom.pi_stylesheet(dom.first_child(doc).unwrap().unwrap()).is_some()
        };
        assert!(kind(r#"href="a" type="text/css""#));
        assert!(kind(r#"href="a" type="""#));
        assert!(!kind(r#"href="a" type="text/xsl""#));
        assert!(!kind(r##"href="#embedded""##));
        assert!(!kind(r#"type="text/css""#));
    }

    #[test]
    fn xml_stylesheet_data_is_bounded_before_it_is_parsed() {
        // A page's data: 1 MiB of `&` must not be looked at (it was quadratic: each `&` searched
        // the rest for a `;`), and a link is a few hundred bytes.
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", "<r/>", "text/xml");
        let root = dom.document_element(doc).unwrap().unwrap();
        let pi = dom.create_processing_instruction(doc, "xml-stylesheet", &format!("href=\"a\" x=\"{}\"", "&".repeat(1 << 20))).unwrap();
        dom.insert_before(doc, pi, Some(root)).unwrap();
        assert!(dom.pi_stylesheet(pi).is_none());
        let at_limit = format!("href=\"a\" x=\"{}\"", "y".repeat(MAX_PI_STYLESHEET_BYTES - 20));
        assert!(at_limit.len() <= MAX_PI_STYLESHEET_BYTES);
        dom.set_char_data(pi, &at_limit).unwrap();
        assert!(dom.pi_stylesheet(pi).is_some());
        // Under the limit: references decode as before, the first of a duplicate name wins, and
        // many distinct names are all kept.
        let attrs: String = (0..400).map(|i| format!(" n{i}=\"&&&&&\"")).collect();
        assert_eq!(crate::node::parse_pi_attributes(&attrs).unwrap().len(), 400);
        let parsed = crate::node::parse_pi_attributes("href=\"a\" b=\"&amp;&#65;&#x42;&;&bogus;\" b=\"dup\"").unwrap();
        assert_eq!(parsed, [("href".to_owned(), "a".to_owned()), ("b".to_owned(), "&AB&;&bogus;".to_owned())]);
    }
}

#[cfg(test)]
mod dtd_tests {
    use super::*;

    fn parse(source: &str) -> (Dom, NodeId) {
        let mut dom = Dom::new();
        let doc = parse_document(&mut dom, "about:blank", source, "text/xml");
        (dom, doc)
    }
    fn failed(source: &str) -> bool {
        let (dom, doc) = parse(source);
        let root = dom.document_element(doc).unwrap().unwrap();
        &*dom.element(root).unwrap().name.local == "parsererror"
    }
    /// The message of the parsererror document `source` gives.
    fn root_text_of_error(source: &str) -> String {
        assert!(failed(source));
        root_text(source)
    }
    fn root_text(source: &str) -> String {
        let (dom, doc) = parse(source);
        let root = dom.document_element(doc).unwrap().unwrap();
        dom.text_content(root).unwrap().unwrap_or_default()
    }

    #[test]
    fn internal_entities_expand_in_content_and_attributes() {
        assert_eq!(root_text(r#"<!DOCTYPE r [ <!ENTITY a "x&#38;#65;&lt;"> <!ENTITY b "[&a;&a;]"> ]><r>&b;</r>"#), "[xA<xA<]");
        let (dom, doc) = parse(r#"<!DOCTYPE r [ <!ENTITY a "v"> <!ENTITY a "ignored"> ]><r k="&a;&#65; &amp;&a;"/>"#);
        let root = dom.document_element(doc).unwrap().unwrap();
        assert_eq!(dom.get_attribute(root, "k").unwrap(), Some("vA &v"));
        // Markup in the replacement text builds elements of the element the reference is in.
        let (dom, doc) = parse(r#"<!DOCTYPE r [ <!ENTITY t "<i id='e'>x</i>y"> ]><r>&t;</r>"#);
        let root = dom.document_element(doc).unwrap().unwrap();
        let child = dom.first_child(root).unwrap().unwrap();
        assert_eq!(dom.get_attribute(child, "id").unwrap(), Some("e"));
        assert_eq!(dom.text_content(root).unwrap().as_deref(), Some("xy"));
        // The doctype node has no trace of the subset.
        let doctype = dom.first_child(doc).unwrap().unwrap();
        assert_eq!(dom.node_name(doctype).unwrap(), "r");
    }

    #[test]
    fn attlist_defaults_apply_when_omitted_and_the_first_declaration_wins() {
        let (dom, doc) = parse(
            r#"<!DOCTYPE r [ <!ENTITY e "E"> <!ATTLIST v a CDATA "&e; &#65;" t NMTOKENS "  x   y " f CDATA #FIXED "F" n CDATA #IMPLIED>
               <!ATTLIST v a CDATA "second" xmlns:p CDATA "urn:p"> ]><r><v/><v a="own"/><v p:z="1"/></r>"#,
        );
        let root = dom.document_element(doc).unwrap().unwrap();
        let kids: Vec<_> = dom.element_children(root).unwrap().collect();
        assert_eq!(dom.get_attribute(kids[0], "a").unwrap(), Some("E A"));
        assert_eq!(dom.get_attribute(kids[0], "t").unwrap(), Some("x y"));
        assert_eq!(dom.get_attribute(kids[0], "f").unwrap(), Some("F"));
        assert!(!dom.has_attribute(kids[0], "n").unwrap());
        assert_eq!(dom.get_attribute(kids[1], "a").unwrap(), Some("own"));
        // A defaulted namespace declaration is in force for the element's own attributes.
        assert_eq!(dom.get_attribute_ns(kids[2], Some("urn:p"), "z").unwrap(), Some("1"));
    }

    #[test]
    fn nothing_external_is_read_and_malformed_subsets_are_errors() {
        // External and parameter entities declare nothing: a reference is the unknown-entity error.
        assert!(failed(r#"<!DOCTYPE r [ <!ENTITY x SYSTEM "file:///etc/passwd"> ]><r>&x;</r>"#));
        assert!(failed(r#"<!DOCTYPE r [ <!ENTITY % p "<!ENTITY x 'y'>"> %p; ]><r>&x;</r>"#));
        assert!(!failed(r#"<!DOCTYPE r SYSTEM "http://example.invalid/r.dtd" [ <!ELEMENT r ANY> <!-- ] --> <?pi ]?> ]><r/>"#));
        // The external subset is never fetched, so what only it would declare is undefined.
        assert!(failed(r#"<!DOCTYPE r SYSTEM "http://example.invalid/r.dtd"><r>&x;</r>"#));
        for bad in [
            r#"<!DOCTYPE r [ <!ENTITY a "x> ]><r/>"#,
            r#"<!DOCTYPE r [ <!BOGUS> ]><r/>"#,
            r#"<!DOCTYPE r [ <!ENTITY a "&#xD800;"> ]><r/>"#,
            r#"<!DOCTYPE r [ <!ATTLIST v a BOGUS "x"> ]><r/>"#,
            // `<` in the replacement text of an entity an attribute value uses.
            r#"<!DOCTYPE r [ <!ENTITY a "&#60;"> ]><r k="&a;"/>"#,
            // An entity's markup must be balanced, and may not close its parent's element.
            r#"<!DOCTYPE r [ <!ENTITY a "<i>"> ]><r>&a;</r>"#,
            r#"<!DOCTYPE r [ <!ENTITY a "</r>"> ]><r>&a;</r>"#,
        ] {
            assert!(failed(bad), "{bad}");
        }
    }

    #[test]
    fn expansion_is_capped() {
        // Billion laughs: ten references per level, nine levels. Depth and work caps end it at once.
        let mut subset = String::from(r#"<!ENTITY l0 "ha">"#);
        for level in 1..10 {
            subset.push_str(&format!("<!ENTITY l{level} \"{}\">", format!("&l{};", level - 1).repeat(10)));
        }
        assert!(failed(&format!("<!DOCTYPE r [{subset}]><r>&l9;</r>")));
        assert!(failed(&format!(r#"<!DOCTYPE r [{subset}]><r k="&l9;"/>"#)));
        // The same blow-up inside the depth cap is still bounded by the work cap.
        let mut subset = String::from(r#"<!ENTITY l0 "0123456789012345678901234567890123456789">"#);
        for level in 1..6 {
            subset.push_str(&format!("<!ENTITY l{level} \"{}\">", format!("&l{};", level - 1).repeat(10)));
        }
        assert!(failed(&format!("<!DOCTYPE r [{subset}]><r>&l5;</r>")));
        // Quadratic blow-up: one big entity, referenced many times.
        let big = "x".repeat(MAX_ENTITY_BYTES);
        let doc = format!("<!DOCTYPE r [<!ENTITY b \"{big}\">]><r>{}</r>", "&b;".repeat(64));
        assert!(failed(&doc));
        assert!(!failed(&format!("<!DOCTYPE r [<!ENTITY b \"{big}\">]><r>{}</r>", "&b;".repeat(8))));
        // An entity that refers to itself (or in a cycle) is nested too deep, not followed forever.
        assert!(failed(r#"<!DOCTYPE r [ <!ENTITY a "&a;"> ]><r>&a;</r>"#));
        assert!(failed(r#"<!DOCTYPE r [ <!ENTITY a "&b;"> <!ENTITY b "&a;"> ]><r k="&a;"/>"#));
        // Declarations and the replacement text of one entity are capped.
        assert!(failed(&format!("<!DOCTYPE r [<!ENTITY b \"{}\">]><r/>", "x".repeat(MAX_ENTITY_BYTES + 1))));
        let many: String = (0..=MAX_ENTITY_DECLS).map(|i| format!("<!ENTITY e{i} \"\">")).collect();
        assert!(failed(&format!("<!DOCTYPE r [{many}]><r/>")));
        let big_subset = format!("<!-- {} -->", "c".repeat(MAX_DTD_BYTES));
        assert!(failed(&format!("<!DOCTYPE r [{big_subset}]><r/>")));
    }

    #[test]
    fn attribute_defaults_are_charged_per_element_and_declarations_are_counted() {
        // 20 000 elements each given its own copy of a 100 KB default: ended after a handful
        // (1 MiB of work), not 2 GB of attribute text.
        let default = "d".repeat(100 * 1024);
        let doc = format!("<!DOCTYPE r [<!ATTLIST a x CDATA \"{default}\">]><r>{}</r>", "<a/>".repeat(20_000));
        assert!(failed(&doc));
        // A small default on a few elements is fine, and applied to each.
        let (dom, document) = parse(&format!(
            "<!DOCTYPE r [<!ATTLIST a x CDATA \"{}\">]><r>{}</r>",
            "d".repeat(1024),
            "<a/>".repeat(100)
        ));
        let root = dom.document_element(document).unwrap().unwrap();
        let kids: Vec<_> = dom.element_children(root).unwrap().collect();
        assert_eq!(kids.len(), 100);
        assert_eq!(dom.get_attribute(kids[99], "x").unwrap().map(str::len), Some(1024));
        assert_eq!(root_text_of_error(&doc), "XML attribute default limit exceeded");
        // A small default on every element of a big document parses (the node limit is what ends
        // a document of 100 000 elements: the root and 99 000 of them here).
        let (dom, document) = parse(&format!("<!DOCTYPE r [<!ATTLIST a x CDATA \"twelve bytes\">]><r>{}</r>", "<a/>".repeat(99_000)));
        let root = dom.document_element(document).unwrap().unwrap();
        assert_eq!(dom.element_children(root).unwrap().count(), 99_000);
        let last = dom.last_child(root).unwrap().unwrap();
        assert_eq!(dom.get_attribute(last, "x").unwrap(), Some("twelve bytes"));
        // An entity in a default is the entity budget's, at the length it expands to: here the
        // default itself is 3 bytes and the budget of defaults is far from spent.
        let expanding = format!(
            "<!DOCTYPE r [<!ENTITY e \"{}\"><!ATTLIST a x CDATA \"&e;\">]><r>{}</r>",
            "e".repeat(10 * 1024),
            "<a/>".repeat(200)
        );
        assert_eq!(root_text_of_error(&expanding), "XML entity expansion limit exceeded");
        // ... and 100 of them stay inside it.
        let (dom, document) = parse(&expanding.replace(&"<a/>".repeat(200), &"<a/>".repeat(50)));
        let root = dom.document_element(document).unwrap().unwrap();
        let first = dom.first_child(root).unwrap().unwrap();
        assert_eq!(dom.get_attribute(first, "x").unwrap().map(str::len), Some(10 * 1024));
        // Every declaration counts, with or without a default, and per element name.
        let declarations: String =
            (0..=MAX_ATTRIBUTE_DEFS).map(|i| format!("<!ATTLIST e{} a ID #IMPLIED>", i % 64)).collect();
        assert!(failed(&format!("<!DOCTYPE r [{declarations}]><r/>")));
        // A declaration a duplicate drops is counted too: 4096 copies of one parse, 4097 do not.
        let same = |n: usize| format!("<!DOCTYPE r [{}]><r/>", "<!ATTLIST a x CDATA #IMPLIED>".repeat(n));
        assert!(!failed(&same(MAX_ATTRIBUTE_DEFS)));
        assert!(failed(&same(MAX_ATTRIBUTE_DEFS + 1)));
        let one_element: String = (0..=MAX_ATTRIBUTES).map(|i| format!("<!ATTLIST e a{i} ID #IMPLIED>")).collect();
        assert!(failed(&format!("<!DOCTYPE r [{one_element}]><r/>")));
        // Declared types are found by name: a tokenized attribute's spaces collapse, a CDATA one's do not.
        let (dom, document) = parse("<!DOCTYPE r [<!ATTLIST r t NMTOKENS #IMPLIED c CDATA #IMPLIED>]><r t=' a   b ' c=' a   b '/>");
        let root = dom.document_element(document).unwrap().unwrap();
        assert_eq!(dom.get_attribute(root, "t").unwrap(), Some("a b"));
        assert_eq!(dom.get_attribute(root, "c").unwrap(), Some(" a   b "));
    }

    #[test]
    fn html_entity_doctypes_and_documents_without_a_subset_are_unchanged() {
        assert_eq!(root_text(r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "x"><html>a&nbsp;b&amp;</html>"#), "a\u{a0}b&");
        assert!(failed("<r>&nbsp;</r>"));
        assert_eq!(root_text("<r>&lt;&#65;</r>"), "<A");
    }
}
