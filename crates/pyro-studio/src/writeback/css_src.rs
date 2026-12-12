//! A spans-preserving CSS reader: rules, at-rules, nested rules and declarations with byte
//! offsets, plus selectors with specificity and matching against an [`html_src::Doc`].
//!
//! Parser choice: a scanner of our own. `lightningcss` keeps locations for rules only (not for
//! declarations or values), and its printer normalises text, which write-back must never do;
//! `cssparser` (already in the tree through Stylo) tokenises with positions but leaves rule
//! structure, nesting and at-rule bodies to a trait-heavy driver, so the structure we need would be
//! ours anyway. The scanner follows the tokenizer's rules for what hides a `{`, `;` or `}`:
//! comments, strings, `url()` and brackets. It handles `@media`/`@supports`/`@layer`/`@container`
//! blocks, `@layer a, b;` statements and CSS nesting (`&`, bare nested selectors).

use super::html_src::Doc;

#[derive(Clone, Debug)]
pub struct Decl {
    /// Lower-cased (custom properties keep their case).
    pub name: String,
    pub name_start: usize,
    /// The value without `!important` and surrounding whitespace.
    pub value: (usize, usize),
    pub important: bool,
    /// The declaration through its `;` (or through its value when it has none).
    pub span: (usize, usize),
    pub has_semi: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Style,
    At(String),
}

#[derive(Clone, Debug)]
pub struct CssRule {
    pub kind: Kind,
    /// The selector list or the at-rule's prelude, trimmed.
    pub prelude: String,
    pub prelude_start: usize,
    /// Position of `{`, and of the matching `}` (the text length when unclosed).
    pub open: usize,
    pub close: usize,
    pub decls: Vec<Decl>,
    pub parent: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Css {
    pub src: String,
    pub rules: Vec<CssRule>,
    /// `@layer` names in the order first mentioned (statements and blocks).
    pub layers: Vec<String>,
    /// `@import` targets in order, with the rule index they come before.
    pub imports: Vec<String>,
}

fn skip_ws_comments(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i.min(b.len())..].starts_with(b"/*") {
            i = std::str::from_utf8(&b[i + 2..]).ok().and_then(|s| s.find("*/")).map_or(b.len(), |p| i + 2 + p + 2);
            continue;
        }
        return i;
    }
}

/// Scans from `i` to the first top-level `{`, `;` or `}` (not inside a string, comment, parens or
/// brackets). Returns that position (or the end).
fn scan_head(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0i32;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = std::str::from_utf8(&b[i + 2..]).ok().and_then(|s| s.find("*/")).map_or(b.len(), |p| i + 2 + p + 2);
                continue;
            }
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'{' | b';' | b'}' if depth <= 0 => return i,
            _ => {}
        }
        i += 1;
    }
    b.len()
}

impl Css {
    pub fn parse(src: &str) -> Css {
        let mut css = Css { src: src.to_string(), ..Default::default() };
        let b = src.as_bytes();
        let end = css.items(b, 0, None);
        let _ = end;
        css
    }

    /// Parses items until a `}` that closes the enclosing block (or the end); returns where it stopped.
    fn items(&mut self, b: &[u8], mut i: usize, parent: Option<usize>) -> usize {
        loop {
            i = skip_ws_comments(b, i);
            if i >= b.len() {
                return b.len();
            }
            if b[i] == b'}' {
                return i;
            }
            if b[i] == b';' {
                i += 1;
                continue;
            }
            let start = i;
            let stop = scan_head(b, i);
            let head = &self.src[start..stop];
            if stop >= b.len() || b[stop] == b'}' || b[stop] == b';' {
                // A declaration or an at-rule statement.
                let text_end = stop;
                let has_semi = stop < b.len() && b[stop] == b';';
                if head.starts_with('@') {
                    let lower = head.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("@layer") {
                        for n in rest.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                            if !self.layers.iter().any(|l| l == n) {
                                self.layers.push(n.to_string());
                            }
                        }
                    } else if lower.starts_with("@import") {
                        if let Some(t) = import_target(head) {
                            self.imports.push(t);
                        }
                    }
                } else if let (Some(p), Some(colon)) = (parent, head.find(':')) {
                    let name_raw = head[..colon].trim();
                    if !name_raw.is_empty() {
                        let mut vs = start + colon + 1;
                        while vs < text_end && b[vs].is_ascii_whitespace() {
                            vs += 1;
                        }
                        let mut ve = text_end;
                        while ve > vs && b[ve - 1].is_ascii_whitespace() {
                            ve -= 1;
                        }
                        let mut important = false;
                        let val = &self.src[vs..ve];
                        if let Some(bang) = val.rfind('!') {
                            if val[bang + 1..].trim().eq_ignore_ascii_case("important") {
                                important = true;
                                ve = vs + bang;
                                while ve > vs && b[ve - 1].is_ascii_whitespace() {
                                    ve -= 1;
                                }
                            }
                        }
                        let name = if name_raw.starts_with("--") { name_raw.to_string() } else { name_raw.to_ascii_lowercase() };
                        let span_end = if has_semi { stop + 1 } else { text_end };
                        self.rules[p].decls.push(Decl { name, name_start: start, value: (vs, ve), important, span: (start, span_end), has_semi });
                    }
                }
                i = if has_semi { stop + 1 } else { stop };
                continue;
            }
            // A rule with a block.
            let kind = if head.starts_with('@') {
                let name: String = head[1..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>().to_ascii_lowercase();
                Kind::At(name)
            } else {
                Kind::Style
            };
            let prelude = head.trim().to_string();
            if let Kind::At(n) = &kind {
                if n == "layer" {
                    let name = prelude["@layer".len()..].trim();
                    if !name.is_empty() && !self.layers.iter().any(|l| l == name) {
                        self.layers.push(name.to_string());
                    }
                }
            }
            let idx = self.rules.len();
            self.rules.push(CssRule { kind, prelude, prelude_start: start, open: stop, close: b.len(), decls: vec![], parent });
            let close = self.items(b, stop + 1, Some(idx));
            self.rules[idx].close = close;
            i = (close + 1).min(b.len());
            if close >= b.len() {
                return b.len();
            }
        }
    }

    pub fn ancestors(&self, mut r: usize) -> Vec<usize> {
        let mut out = Vec::new();
        while let Some(p) = self.rules[r].parent {
            out.push(p);
            r = p;
        }
        out.reverse();
        out
    }

    /// True for rules inside `@keyframes`, `@font-face` and the like: not part of the cascade of elements.
    pub fn opaque(&self, r: usize) -> bool {
        self.ancestors(r).into_iter().chain([r]).any(|a| matches!(&self.rules[a].kind, Kind::At(n) if matches!(n.as_str(), "keyframes" | "-webkit-keyframes" | "font-face" | "property" | "page" | "counter-style" | "font-feature-values" | "view-transition" | "position-try" | "font-palette-values")))
    }

    /// The wrapping at-rules, outermost first: `("media", "(min-width: 600px)")`.
    pub fn at_chain(&self, r: usize) -> Vec<(String, String)> {
        self.ancestors(r)
            .into_iter()
            .filter_map(|a| match &self.rules[a].kind {
                Kind::At(n) => Some((n.clone(), self.rules[a].prelude[1 + n.len()..].trim().to_string())),
                Kind::Style => None,
            })
            .collect()
    }

    /// The `@layer` the rule is in (`a.b` for nested), or None for unlayered.
    pub fn layer_of(&self, r: usize) -> Option<String> {
        let names: Vec<String> = self.at_chain(r).into_iter().filter(|(n, _)| n == "layer").map(|(_, p)| if p.is_empty() { "<anonymous>".to_string() } else { p }).collect();
        if names.is_empty() {
            None
        } else {
            Some(names.join("."))
        }
    }

    /// Whether the rule only applies under a condition (media, supports, container, scope).
    pub fn conditional(&self, r: usize) -> bool {
        self.at_chain(r).iter().any(|(n, _)| matches!(n.as_str(), "media" | "supports" | "container" | "scope" | "starting-style" | "document"))
    }

    /// The selectors of a style rule with nesting resolved (`&`, bare nested selectors).
    pub fn full_selectors(&self, r: usize) -> Vec<String> {
        let rule = &self.rules[r];
        let own = split_list(&rule.prelude);
        // The nearest enclosing style rule.
        let mut p = rule.parent;
        while let Some(pi) = p {
            if self.rules[pi].kind == Kind::Style {
                break;
            }
            p = self.rules[pi].parent;
        }
        let Some(pi) = p else { return own };
        let outer = self.full_selectors(pi);
        let mut out = Vec::new();
        for s in &own {
            for o in &outer {
                out.push(if s.contains('&') {
                    s.replace('&', &format!(":is({o})"))
                } else if s.starts_with(['>', '+', '~']) {
                    format!("{o} {s}")
                } else {
                    format!("{o} {s}")
                });
            }
        }
        out
    }

    /// Where a new declaration goes in rule `r` and what to write: `(position, text)`.
    pub fn add_decl(&self, r: usize, name: &str, value: &str, unit: &str) -> (usize, String) {
        let rule = &self.rules[r];
        let body = &self.src[rule.open + 1..rule.close.min(self.src.len())];
        let multiline = body.contains('\n');
        if let Some(last) = rule.decls.last() {
            if multiline {
                let ls = self.src[..last.name_start].rfind('\n').map_or(0, |p| p + 1);
                let indent: String = self.src[ls..last.name_start].to_string();
                let indent = if indent.trim().is_empty() { indent } else { unit.to_string() };
                if last.has_semi {
                    return (last.span.1, format!("\n{indent}{name}: {value};"));
                }
                return (last.span.1, format!(";\n{indent}{name}: {value};"));
            }
            if last.has_semi {
                return (last.span.1, format!(" {name}: {value};"));
            }
            return (last.span.1, format!("; {name}: {value}"));
        }
        // An empty rule.
        if multiline {
            let ls = self.src[..rule.prelude_start].rfind('\n').map_or(0, |p| p + 1);
            let ind: String = self.src[ls..rule.prelude_start].chars().filter(|c| c.is_whitespace()).collect();
            let close_line = self.src[..rule.close].rfind('\n').map_or(0, |p| p + 1);
            if self.src[close_line..rule.close].trim().is_empty() {
                return (close_line, format!("{ind}{unit}{name}: {value};\n"));
            }
        }
        (rule.open + 1, format!(" {name}: {value}; "))
    }
}

fn import_target(head: &str) -> Option<String> {
    let rest = head["@import".len()..].trim();
    let rest = rest.strip_prefix("url(").map_or(rest, |r| r);
    let q = rest.find(['"', '\''])?;
    let quote = rest.as_bytes()[q] as char;
    let end = rest[q + 1..].find(quote)?;
    Some(rest[q + 1..q + 1 + end].to_string())
}

/// Splits a selector list at top-level commas.
pub fn split_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut cur) = (0i32, String::new());
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth -= 1,
            (None, ',') if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

// ───────────────────────────── selectors ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    Nth { last: bool, a: i32, b: i32, of_type: bool },
    FirstOfType,
    LastOfType,
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    Root,
    Empty,
    /// `:hover`, `:focus`, `::before`, `:checked` ...: not part of the element's resting style.
    State(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Compound {
    pub tag: Option<String>,
    pub ids: Vec<String>,
    pub classes: Vec<String>,
    /// `(name, op, value, case-insensitive)`.
    pub attrs: Vec<(String, String, String, bool)>,
    pub pseudos: Vec<Pseudo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comb {
    Descendant,
    Child,
    Next,
    Later,
}

/// `parts[0] combs[0] parts[1] ...` read left to right.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selector {
    pub parts: Vec<Compound>,
    pub combs: Vec<Comb>,
}

pub fn parse_selector(s: &str) -> Option<Selector> {
    let c: Vec<char> = s.trim().chars().collect();
    let mut sel = Selector::default();
    let mut cur = Compound::default();
    let mut touched = false;
    let mut i = 0;
    let mut pending: Option<Comb> = None;
    macro_rules! ident {
        () => {{
            let mut t = String::new();
            while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '-' | '_' | '\\') || !c[i].is_ascii()) {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                t.push(c[i]);
                i += 1;
            }
            t
        }};
    }
    let flush = |sel: &mut Selector, cur: &mut Compound, touched: &mut bool, pending: &mut Option<Comb>, next: Option<Comb>| -> bool {
        if !*touched {
            return false;
        }
        if !sel.parts.is_empty() {
            sel.combs.push(pending.take().unwrap_or(Comb::Descendant));
        }
        sel.parts.push(std::mem::take(cur));
        *touched = false;
        *pending = next;
        true
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            ' ' | '\t' | '\n' | '\r' => {
                flush(&mut sel, &mut cur, &mut touched, &mut pending, None);
                i += 1;
            }
            '>' | '+' | '~' => {
                flush(&mut sel, &mut cur, &mut touched, &mut pending, None);
                pending = Some(match ch {
                    '>' => Comb::Child,
                    '+' => Comb::Next,
                    _ => Comb::Later,
                });
                i += 1;
            }
            '*' => {
                touched = true;
                i += 1;
            }
            '#' => {
                i += 1;
                cur.ids.push(ident!());
                touched = true;
            }
            '.' => {
                i += 1;
                cur.classes.push(ident!());
                touched = true;
            }
            '[' => {
                let end = c[i..].iter().position(|x| *x == ']')? + i;
                let inner: String = c[i + 1..end].iter().collect();
                i = end + 1;
                let ops = ["~=", "|=", "^=", "$=", "*=", "="];
                let (mut name, mut op, mut val, mut ci) = (inner.trim().to_string(), String::new(), String::new(), false);
                for o in ops {
                    if let Some(p) = inner.find(o) {
                        name = inner[..p].trim().to_string();
                        op = o.to_string();
                        let mut v = inner[p + o.len()..].trim().to_string();
                        if v.ends_with(" i") || v.ends_with(" I") {
                            ci = true;
                            v = v[..v.len() - 2].trim().to_string();
                        }
                        val = v.trim_matches(['"', '\'']).to_string();
                        break;
                    }
                }
                cur.attrs.push((name.to_ascii_lowercase(), op, val, ci));
                touched = true;
            }
            ':' => {
                i += 1;
                let double = c.get(i) == Some(&':');
                if double {
                    i += 1;
                }
                let name = ident!().to_ascii_lowercase();
                let mut arg = None;
                if c.get(i) == Some(&'(') {
                    let mut d = 0;
                    let st = i + 1;
                    while i < c.len() {
                        if c[i] == '(' {
                            d += 1;
                        } else if c[i] == ')' {
                            d -= 1;
                            if d == 0 {
                                break;
                            }
                        }
                        i += 1;
                    }
                    arg = Some(c[st..i.min(c.len())].iter().collect::<String>());
                    i += 1;
                }
                let list = |a: &Option<String>| -> Option<Vec<Selector>> { split_list(a.as_deref()?).iter().map(|s| parse_selector(s)).collect() };
                let p = if double {
                    Pseudo::State(format!("::{name}"))
                } else {
                    match name.as_str() {
                        "first-child" => Pseudo::FirstChild,
                        "last-child" => Pseudo::LastChild,
                        "only-child" => Pseudo::OnlyChild,
                        "first-of-type" => Pseudo::FirstOfType,
                        "last-of-type" => Pseudo::LastOfType,
                        "root" => Pseudo::Root,
                        "empty" => Pseudo::Empty,
                        "not" => Pseudo::Not(list(&arg)?),
                        "is" | "matches" | "-webkit-any" | "-moz-any" => Pseudo::Is(list(&arg)?),
                        "where" => Pseudo::Where(list(&arg)?),
                        "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                            let (a, b) = parse_nth(arg.as_deref()?)?;
                            Pseudo::Nth { last: name.contains("last"), a, b, of_type: name.contains("of-type") }
                        }
                        other => Pseudo::State(other.to_string()),
                    }
                };
                cur.pseudos.push(p);
                touched = true;
            }
            _ if ch.is_alphabetic() || ch == '_' || ch == '-' || ch == '\\' => {
                cur.tag = Some(ident!().to_ascii_lowercase());
                touched = true;
            }
            '|' | '&' => return None,
            _ => return None,
        }
    }
    flush(&mut sel, &mut cur, &mut touched, &mut pending, None);
    if sel.parts.is_empty() || pending.is_some() {
        return None;
    }
    Some(sel)
}

fn parse_nth(s: &str) -> Option<(i32, i32)> {
    let s = s.trim().to_ascii_lowercase().replace(' ', "");
    let s = s.split("of").next()?.to_string();
    match s.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Some(p) = s.find('n') {
        let a = match &s[..p] {
            "" | "+" => 1,
            "-" => -1,
            x => x.parse().ok()?,
        };
        let b = if s[p + 1..].is_empty() { 0 } else { s[p + 1..].parse().ok()? };
        Some((a, b))
    } else {
        Some((0, s.parse().ok()?))
    }
}

/// `(ids, classes/attributes/pseudo-classes, types/pseudo-elements)`.
pub type Spec = (u32, u32, u32);

pub fn specificity(sel: &Selector) -> Spec {
    let mut s = (0, 0, 0);
    for c in &sel.parts {
        s.0 += c.ids.len() as u32;
        s.1 += (c.classes.len() + c.attrs.len()) as u32;
        if c.tag.as_deref().is_some_and(|t| t != "*") {
            s.2 += 1;
        }
        for p in &c.pseudos {
            match p {
                Pseudo::Where(_) => {}
                Pseudo::Not(l) | Pseudo::Is(l) => {
                    if let Some(m) = l.iter().map(specificity).max() {
                        s = (s.0 + m.0, s.1 + m.1, s.2 + m.2);
                    }
                }
                Pseudo::State(n) if n.starts_with("::") || matches!(n.as_str(), "before" | "after" | "first-line" | "first-letter") => s.2 += 1,
                _ => s.1 += 1,
            }
        }
    }
    s
}

/// The specificity of a selector text, `(0,0,0)` when it does not parse.
pub fn specificity_of(text: &str) -> Spec {
    parse_selector(text).map_or((0, 0, 0), |s| specificity(&s))
}

fn attr_ok(doc: &Doc, n: usize, (name, op, val, ci): &(String, String, String, bool)) -> bool {
    let Some(a) = doc.attr(n, name) else { return false };
    if op.is_empty() {
        return true;
    }
    let v = a.value.clone().unwrap_or_default();
    let (v, w) = if *ci { (v.to_ascii_lowercase(), val.to_ascii_lowercase()) } else { (v, val.clone()) };
    match op.as_str() {
        "=" => v == w,
        "~=" => v.split_whitespace().any(|t| t == w),
        "|=" => v == w || v.starts_with(&format!("{w}-")),
        "^=" => !w.is_empty() && v.starts_with(&w),
        "$=" => !w.is_empty() && v.ends_with(&w),
        "*=" => !w.is_empty() && v.contains(&w),
        _ => false,
    }
}

fn siblings(doc: &Doc, n: usize) -> Vec<usize> {
    match doc.nodes[n].parent {
        Some(p) => doc.dom_children(p),
        None => vec![n],
    }
}

fn compound_matches(doc: &Doc, n: usize, c: &Compound) -> bool {
    let node = &doc.nodes[n];
    if let Some(t) = &c.tag {
        if t != "*" && *t != node.tag {
            return false;
        }
    }
    if c.ids.iter().any(|i| doc.id(n) != i) {
        return false;
    }
    if !c.classes.is_empty() {
        let have = doc.classes(n);
        if !c.classes.iter().all(|x| have.contains(x)) {
            return false;
        }
    }
    if !c.attrs.iter().all(|a| attr_ok(doc, n, a)) {
        return false;
    }
    for p in &c.pseudos {
        let ok = match p {
            Pseudo::FirstChild => siblings(doc, n).first() == Some(&n),
            Pseudo::LastChild => siblings(doc, n).last() == Some(&n),
            Pseudo::OnlyChild => siblings(doc, n).len() == 1,
            Pseudo::FirstOfType => siblings(doc, n).iter().find(|&&s| doc.nodes[s].tag == node.tag) == Some(&n),
            Pseudo::LastOfType => siblings(doc, n).iter().rev().find(|&&s| doc.nodes[s].tag == node.tag) == Some(&n),
            Pseudo::Nth { last, a, b, of_type } => {
                let mut sib: Vec<usize> = siblings(doc, n).into_iter().filter(|&s| !*of_type || doc.nodes[s].tag == node.tag).collect();
                if *last {
                    sib.reverse();
                }
                let pos = sib.iter().position(|&s| s == n).map_or(0, |p| p as i32 + 1);
                if *a == 0 {
                    pos == *b
                } else {
                    let d = pos - b;
                    d % a == 0 && d / a >= 0
                }
            }
            Pseudo::Not(l) => !l.iter().any(|s| matches(doc, n, s)),
            Pseudo::Is(l) | Pseudo::Where(l) => l.iter().any(|s| matches(doc, n, s)),
            Pseudo::Root => doc.nodes[n].tag == "html" || doc.nodes[n].parent == Some(0) && doc.html().is_none(),
            Pseudo::Empty => doc.nodes[n].children.is_empty() && doc.nodes[n].texts.iter().all(|&(s, e)| doc.src[s..e].trim().is_empty()),
            Pseudo::State(_) => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Whether the (complex) selector matches element `n` of `doc` in its resting state.
pub fn matches(doc: &Doc, n: usize, sel: &Selector) -> bool {
    fn at(doc: &Doc, n: usize, sel: &Selector, k: usize) -> bool {
        if !compound_matches(doc, n, &sel.parts[k]) {
            return false;
        }
        if k == 0 {
            return true;
        }
        match sel.combs[k - 1] {
            Comb::Child => doc.nodes[n].parent.is_some_and(|p| p != 0 && at(doc, p, sel, k - 1)),
            Comb::Descendant => {
                let mut p = doc.nodes[n].parent;
                while let Some(a) = p {
                    if a != 0 && at(doc, a, sel, k - 1) {
                        return true;
                    }
                    p = doc.nodes[a].parent;
                }
                false
            }
            Comb::Next => {
                let sib = siblings(doc, n);
                sib.iter().position(|&s| s == n).is_some_and(|i| i > 0 && at(doc, sib[i - 1], sel, k - 1))
            }
            Comb::Later => {
                let sib = siblings(doc, n);
                sib.iter().position(|&s| s == n).is_some_and(|i| sib[..i].iter().any(|&s| at(doc, s, sel, k - 1)))
            }
        }
    }
    at(doc, n, sel, sel.parts.len() - 1)
}

/// A selector that is one compound of an id, classes or tag only (`.card`, `#hero`, `a.btn`).
pub fn is_simple(sel: &Selector) -> bool {
    sel.parts.len() == 1 && sel.parts[0].attrs.is_empty() && sel.parts[0].pseudos.is_empty() && (!sel.parts[0].ids.is_empty() || !sel.parts[0].classes.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_decls_and_nesting() {
        let src = "/* c { } */\n:root { --a: 1px; }\n.card {\n  padding: 8px;\n  color: red !important;\n  &:hover { color: blue }\n  .t { margin: 0 }\n}\n@media (min-width: 600px) { .card { padding: 16px } }\n@layer base, ui;\n@layer ui { .x { top: 0 } }\n";
        let css = Css::parse(src);
        let card = css.rules.iter().position(|r| r.prelude == ".card").unwrap();
        assert_eq!(css.rules[card].decls.len(), 2);
        let d = &css.rules[card].decls[1];
        assert!(d.important && &src[d.value.0..d.value.1] == "red");
        let t = css.rules.iter().position(|r| r.prelude == ".t").unwrap();
        assert_eq!(css.full_selectors(t), vec![".card .t"]);
        let hov = css.rules.iter().position(|r| r.prelude == "&:hover").unwrap();
        assert_eq!(css.full_selectors(hov), vec![":is(.card):hover"]);
        let m = css.rules.iter().rposition(|r| r.prelude == ".card").unwrap();
        assert!(css.conditional(m));
        assert_eq!(css.layers, vec!["base", "ui"]);
        let x = css.rules.iter().position(|r| r.prelude == ".x").unwrap();
        assert_eq!(css.layer_of(x).as_deref(), Some("ui"));
    }

    #[test]
    fn specificity_and_matching() {
        assert_eq!(specificity_of("#a .b:not(.c) > li:first-child::before"), (1, 3, 2));
        assert_eq!(specificity_of(":where(#x) p"), (0, 0, 1));
        let d = Doc::parse("<body><ul class=\"list\"><li id=a class=\"i x\">1</li><li class=\"i\">2</li></ul></body>");
        let li = d.all().into_iter().filter(|&n| d.nodes[n].tag == "li").collect::<Vec<_>>();
        let m = |n, s: &str| matches(&d, n, &parse_selector(s).unwrap());
        assert!(m(li[0], ".list > li.i"));
        assert!(m(li[0], "li:first-child"));
        assert!(!m(li[1], "li:first-child"));
        assert!(m(li[1], "li + li"));
        assert!(m(li[1], "li:nth-child(2n)"));
        assert!(!m(li[1], "li:hover"));
        assert!(m(li[0], "[id=a]"));
    }

    #[test]
    fn add_decl_styles() {
        let css = Css::parse(".a {\n  color: red;\n}\n.b { color: blue }\n.c {}\n");
        let (p, t) = css.add_decl(0, "padding", "4px", "  ");
        assert_eq!((&css.src[..p], t.as_str()), (".a {\n  color: red;", "\n  padding: 4px;"));
        let (_, t) = css.add_decl(1, "padding", "4px", "  ");
        assert_eq!(t, "; padding: 4px");
        let (_, t) = css.add_decl(2, "padding", "4px", "  ");
        assert_eq!(t, " padding: 4px; ");
    }
}
