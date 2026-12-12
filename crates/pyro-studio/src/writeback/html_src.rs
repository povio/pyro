//! A spans-preserving HTML reader for plain `.html` sources.
//!
//! Parser choice: a small tolerant tokenizer written for this purpose, in the manner of
//! `html5gum`/`lol_html` token offsets. Why not a crate: `tree-sitter-html` and `lol_html` add a C
//! or large dependency to the cdylib for what is a tree of tag spans; `html5gum` gives token
//! offsets but no tree, so the implied-end-tag rules (`<li>`, `<p>`, table cells) and raw text
//! elements would still be ours. What the edits need is exact byte spans of start tags,
//! attributes, end tags and text, and a tree good enough for real-world pages: unclosed `<p>` and
//! `<li>`, void elements, `<script>`/`<style>`/`<textarea>`/`<title>` raw text, comments,
//! doctype, unquoted and boolean attributes, a missing `<html>/<head>/<body>`. Nothing is
//! normalised: every span indexes the file as it is.

use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct Attr {
    /// Lower-cased.
    pub name: String,
    pub value: Option<String>,
    /// The whole attribute: name through the closing quote.
    pub span: (usize, usize),
    /// The value without its quotes.
    pub value_span: Option<(usize, usize)>,
    pub quote: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct Node {
    /// Lower-cased. The root has the empty tag.
    pub tag: String,
    pub attrs: Vec<Attr>,
    /// The start tag `<div ...>`.
    pub open: (usize, usize),
    /// The end tag, when the file has one.
    pub close: Option<(usize, usize)>,
    /// Where the element ends (after its end tag, or where it was closed implicitly).
    pub end: usize,
    pub parent: Option<usize>,
    /// Child elements, in order.
    pub children: Vec<usize>,
    /// Direct text runs `(start, end)` (raw text of script/style/textarea/title too).
    pub texts: Vec<(usize, usize)>,
    pub self_closing: bool,
}

#[derive(Clone, Debug)]
pub struct Doc {
    pub src: String,
    /// Node 0 is the virtual root.
    pub nodes: Vec<Node>,
}

pub fn is_void(tag: &str) -> bool {
    matches!(tag, "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "param" | "source" | "track" | "wbr")
}

fn raw_text(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title")
}

/// Open elements that a start tag `tag` closes when they are on top of the stack.
fn closes(tag: &str, top: &str) -> bool {
    match tag {
        "li" => top == "li",
        "dt" | "dd" => matches!(top, "dt" | "dd"),
        "tr" => matches!(top, "td" | "th" | "tr"),
        "td" | "th" => matches!(top, "td" | "th"),
        "thead" | "tbody" | "tfoot" => matches!(top, "td" | "th" | "tr" | "thead" | "tbody" | "tfoot"),
        "option" => top == "option",
        "optgroup" => matches!(top, "option" | "optgroup"),
        "p" | "div" | "ul" | "ol" | "table" | "section" | "article" | "header" | "footer" | "nav" | "main" | "aside" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "blockquote" | "hr" | "fieldset" | "figure" | "dl" => top == "p",
        _ => false,
    }
}

fn name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.')
}

impl Doc {
    pub fn parse(src: &str) -> Doc {
        let b = src.as_bytes();
        let mut nodes = vec![Node { tag: String::new(), attrs: vec![], open: (0, 0), close: None, end: src.len(), parent: None, children: vec![], texts: vec![], self_closing: false }];
        let mut stack = vec![0usize];
        let mut i = 0;
        let mut text_from: Option<usize> = None;
        macro_rules! flush_text {
            ($upto:expr) => {
                if let Some(s) = text_from.take() {
                    if $upto > s {
                        let top = *stack.last().unwrap();
                        nodes[top].texts.push((s, $upto));
                    }
                }
            };
        }
        while i < b.len() {
            if b[i] != b'<' {
                if text_from.is_none() {
                    text_from = Some(i);
                }
                i += 1;
                continue;
            }
            let rest = &src[i..];
            if rest.starts_with("<!--") {
                flush_text!(i);
                i = rest.find("-->").map_or(src.len(), |e| i + e + 3);
                continue;
            }
            if rest.starts_with("<!") || rest.starts_with("<?") {
                flush_text!(i);
                i = rest.find('>').map_or(src.len(), |e| i + e + 1);
                continue;
            }
            if rest.starts_with("</") && b.get(i + 2).is_some_and(|c| c.is_ascii_alphabetic()) {
                flush_text!(i);
                let ns = i + 2;
                let mut ne = ns;
                while ne < b.len() && name_char(b[ne]) {
                    ne += 1;
                }
                let name = src[ns..ne].to_ascii_lowercase();
                let gt = src[ne..].find('>').map_or(src.len(), |e| ne + e + 1);
                if let Some(pos) = stack.iter().rposition(|&n| n != 0 && nodes[n].tag == name) {
                    while stack.len() > pos + 1 {
                        let n = stack.pop().unwrap();
                        nodes[n].end = trim_end(src, nodes[n].open.1, i);
                    }
                    let n = stack.pop().unwrap();
                    nodes[n].close = Some((i, gt));
                    nodes[n].end = gt;
                }
                i = gt;
                continue;
            }
            if b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
                flush_text!(i);
                let ns = i + 1;
                let mut ne = ns;
                while ne < b.len() && name_char(b[ne]) {
                    ne += 1;
                }
                let tag = src[ns..ne].to_ascii_lowercase();
                let (attrs, tag_end, self_closing) = read_attrs(src, ne);
                while stack.len() > 1 && closes(&tag, &nodes[*stack.last().unwrap()].tag) {
                    let n = stack.pop().unwrap();
                    nodes[n].end = trim_end(src, nodes[n].open.1, i);
                }
                let parent = *stack.last().unwrap();
                let idx = nodes.len();
                nodes.push(Node { tag: tag.clone(), attrs, open: (i, tag_end), close: None, end: tag_end, parent: Some(parent), children: vec![], texts: vec![], self_closing });
                nodes[parent].children.push(idx);
                i = tag_end;
                if is_void(&tag) || self_closing && !raw_text(&tag) {
                    continue;
                }
                if raw_text(&tag) {
                    let lower = src[i..].to_ascii_lowercase();
                    let pat = format!("</{tag}");
                    let end = lower.find(&pat).map_or(src.len(), |e| i + e);
                    if end > i {
                        nodes[idx].texts.push((i, end));
                    }
                    let gt = src[end..].find('>').map_or(src.len(), |e| end + e + 1);
                    if end < src.len() {
                        nodes[idx].close = Some((end, gt));
                    }
                    nodes[idx].end = gt;
                    i = gt;
                    continue;
                }
                stack.push(idx);
                continue;
            }
            // A lone `<`: text.
            if text_from.is_none() {
                text_from = Some(i);
            }
            i += 1;
        }
        flush_text!(src.len());
        while stack.len() > 1 {
            let n = stack.pop().unwrap();
            nodes[n].end = trim_end(src, nodes[n].open.1, src.len());
        }
        Doc { src: src.to_string(), nodes }
    }

    /// The `<html>` element, if the file has one.
    pub fn html(&self) -> Option<usize> {
        self.nodes[0].children.iter().copied().find(|&n| self.nodes[n].tag == "html")
    }

    fn child_by_tag(&self, p: usize, tag: &str) -> Option<usize> {
        self.nodes[p].children.iter().copied().find(|&n| self.nodes[n].tag == tag)
    }

    /// The node whose element children are the DOM's body children: `<body>`, or the closest thing
    /// when the file leaves the tag out.
    pub fn body(&self) -> usize {
        let top = self.html().unwrap_or(0);
        self.child_by_tag(top, "body").unwrap_or(top)
    }

    pub fn head(&self) -> Option<usize> {
        self.child_by_tag(self.html().unwrap_or(0), "head")
    }

    fn headish(tag: &str) -> bool {
        matches!(tag, "head" | "title" | "meta" | "link" | "base")
    }

    /// The element children of `n` as the DOM has them (a body-less file: its non-head elements).
    pub fn dom_children(&self, n: usize) -> Vec<usize> {
        let node = &self.nodes[n];
        let implied_body = n == self.body() && node.tag != "body";
        if !implied_body {
            return node.children.clone();
        }
        // Elements before the first body element belong to the head (as a browser builds it).
        let mut started = false;
        node.children
            .iter()
            .copied()
            .filter(|&c| {
                let t = self.nodes[c].tag.as_str();
                if !started && (Self::headish(t) || matches!(t, "script" | "style" | "noscript" | "template")) {
                    return false;
                }
                started = true;
                true
            })
            .collect()
    }

    /// Position among the DOM children of its parent.
    pub fn index_in_parent(&self, n: usize) -> Option<usize> {
        let p = self.nodes[n].parent?;
        self.dom_children(p).iter().position(|&c| c == n)
    }

    /// The element a DOM path (child-element indexes from `<html>`) names.
    pub fn at_path(&self, path: &[u32]) -> Option<usize> {
        let (&first, rest) = path.split_first()?;
        let mut n = match first {
            0 => self.head()?,
            1 => self.body(),
            _ => return None,
        };
        for &i in rest {
            n = *self.dom_children(n).get(i as usize)?;
        }
        Some(n)
    }

    pub fn attr(&self, n: usize, name: &str) -> Option<&Attr> {
        self.nodes[n].attrs.iter().find(|a| a.name == name)
    }

    pub fn id(&self, n: usize) -> &str {
        self.attr(n, "id").and_then(|a| a.value.as_deref()).unwrap_or("")
    }

    pub fn classes(&self, n: usize) -> Vec<String> {
        self.attr(n, "class").and_then(|a| a.value.as_deref()).map(|v| v.split_whitespace().map(str::to_string).collect()).unwrap_or_default()
    }

    /// Own text, entities decoded, whitespace collapsed.
    pub fn own_text(&self, n: usize) -> String {
        let t: String = self.nodes[n].texts.iter().map(|&(s, e)| decode(&self.src[s..e])).collect::<Vec<_>>().join("");
        t.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Every element, in document order.
    pub fn all(&self) -> Vec<usize> {
        let mut out = Vec::new();
        fn walk(d: &Doc, n: usize, out: &mut Vec<usize>) {
            for &c in &d.nodes[n].children {
                out.push(c);
                walk(d, c, out);
            }
        }
        walk(self, 0, &mut out);
        out
    }

    pub fn line_col(&self, at: usize) -> (u32, u32) {
        super::line_col(&self.src, at)
    }

    pub fn is_ancestor(&self, anc: usize, mut n: usize) -> bool {
        while let Some(p) = self.nodes[n].parent {
            if p == anc {
                return true;
            }
            n = p;
        }
        false
    }

    /// Finds the element a live element is in this file: by `id` (when unique), by its DOM path
    /// (tag and classes must agree), then by tag, classes and own text (when that is unique),
    /// then by a line hint. `Err` says why not.
    pub fn locate(&self, path: &[u32], tag: &str, id: &str, classes: &[String], text: &str, line: Option<u32>) -> Result<usize, String> {
        let all = self.all();
        let same_classes = |n: usize| {
            let mut a = self.classes(n);
            let mut b = classes.to_vec();
            a.sort();
            b.sort();
            a == b
        };
        if !id.is_empty() {
            let with_id: Vec<usize> = all.iter().copied().filter(|&n| self.id(n) == id && self.nodes[n].tag == tag).collect();
            if with_id.len() == 1 {
                return Ok(with_id[0]);
            }
        }
        if let Some(n) = self.at_path(path) {
            if self.nodes[n].tag == tag && (same_classes(n) || self.id(n) == id && !id.is_empty()) {
                return Ok(n);
            }
        }
        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let cands: Vec<usize> = all.iter().copied().filter(|&n| self.nodes[n].tag == tag && same_classes(n) && self.own_text(n) == norm(text)).collect();
        if cands.len() == 1 {
            return Ok(cands[0]);
        }
        if let Some(l) = line {
            let on_line: Vec<usize> = all.iter().copied().filter(|&n| self.nodes[n].tag == tag && self.line_col(self.nodes[n].open.0).0 == l).collect();
            if on_line.len() == 1 {
                return Ok(on_line[0]);
            }
        }
        if cands.len() > 1 {
            return Err(format!("{} elements <{tag}> look the same here, so it is not clear which one is meant", cands.len()));
        }
        Err(format!("no <{tag}> in this file matches the element (it may be created by a script)"))
    }

    // ───────────── text helpers for edits ─────────────

    pub fn line_start(&self, at: usize) -> usize {
        self.src[..at].rfind('\n').map_or(0, |p| p + 1)
    }

    /// The whitespace at the start of the line `at` is on.
    pub fn indent_at(&self, at: usize) -> String {
        let ls = self.line_start(at);
        self.src[ls..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
    }

    /// Nothing but whitespace before `at` on its line.
    pub fn starts_line(&self, at: usize) -> bool {
        self.src[self.line_start(at)..at].chars().all(|c| c == ' ' || c == '\t')
    }

    /// Nothing but whitespace after `at` on its line.
    pub fn ends_line(&self, at: usize) -> bool {
        let le = self.src[at..].find('\n').map_or(self.src.len(), |p| at + p);
        self.src[at..le].trim().is_empty()
    }

    /// The indentation step the file uses (a tab, or the smallest positive indent difference).
    pub fn unit(&self) -> String {
        let mut best: Option<usize> = None;
        let mut prev = 0;
        for line in self.src.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if line.starts_with('\t') {
                return "\t".into();
            }
            let n = line.len() - line.trim_start().len();
            if n > prev {
                let d = n - prev;
                best = Some(best.map_or(d, |b| b.min(d)));
            }
            prev = n;
        }
        " ".repeat(best.filter(|b| *b <= 8).unwrap_or(2))
    }

    /// `(start, end)` to remove to delete the element `n`: the whole lines when it owns them.
    pub fn removal(&self, n: usize) -> (usize, usize) {
        let (s, e) = (self.nodes[n].open.0, self.nodes[n].end);
        if self.starts_line(s) && self.ends_line(e) {
            let ls = self.line_start(s);
            let le = self.src[e..].find('\n').map_or(self.src.len(), |p| e + p + 1);
            (ls, le)
        } else {
            (s, e)
        }
    }

    /// Whether the file looks minified (a long file in very few lines).
    pub fn minified(&self) -> bool {
        self.src.len() > 800 && self.src.lines().count() <= 3
    }
}

fn trim_end(src: &str, floor: usize, at: usize) -> usize {
    let mut e = at;
    while e > floor && src.as_bytes()[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    e
}

/// Reads attributes from `from` (just after the tag name) to the closing `>`.
fn read_attrs(src: &str, from: usize) -> (Vec<Attr>, usize, bool) {
    let b = src.as_bytes();
    let mut i = from;
    let mut attrs = Vec::new();
    let mut self_closing = false;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'>' {
            return (attrs, i + 1, self_closing);
        }
        if b[i] == b'/' {
            if b.get(i + 1) == Some(&b'>') {
                return (attrs, i + 2, true);
            }
            i += 1;
            continue;
        }
        let ns = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>') && !(b[i] == b'/' && b.get(i + 1) == Some(&b'>')) {
            i += 1;
        }
        let name = src[ns..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < b.len() && b[j] == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                let vs = j + 1;
                let ve = src[vs..].find(q as char).map_or(src.len(), |p| vs + p);
                let end = (ve + 1).min(src.len());
                attrs.push(Attr { name, value: Some(decode(&src[vs..ve])), span: (ns, end), value_span: Some((vs, ve)), quote: Some(q) });
                i = end;
            } else {
                let vs = j;
                let mut ve = j;
                while ve < b.len() && !b[ve].is_ascii_whitespace() && b[ve] != b'>' {
                    ve += 1;
                }
                attrs.push(Attr { name, value: Some(decode(&src[vs..ve])), span: (ns, ve), value_span: Some((vs, ve)), quote: None });
                i = ve;
            }
        } else {
            attrs.push(Attr { name, value: None, span: (ns, i), value_span: None, quote: None });
        }
    }
    (attrs, src.len(), self_closing)
}

/// The entities text usually has.
pub fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&nbsp;", "\u{a0}").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&")
}

pub fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

/// A map of ids to elements, for lookups.
pub fn ids(doc: &Doc) -> HashMap<String, Vec<usize>> {
    let mut m: HashMap<String, Vec<usize>> = HashMap::new();
    for n in doc.all() {
        let id = doc.id(n);
        if !id.is_empty() {
            m.entry(id.to_string()).or_default().push(n);
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_and_tree() {
        let src = "<!doctype html>\n<html>\n<head><title>T</title></head>\n<body>\n  <ul id=u class='a b'>\n    <li>one\n    <li>two\n  </ul>\n  <img src=x.png alt>\n  <p>hi <b>there</b></p>\n</body>\n</html>\n";
        let d = Doc::parse(src);
        let ul = d.all().into_iter().find(|&n| d.nodes[n].tag == "ul").unwrap();
        assert_eq!(d.id(ul), "u");
        assert_eq!(d.classes(ul), vec!["a", "b"]);
        assert_eq!(d.nodes[ul].children.len(), 2);
        let (s, e) = d.nodes[ul].open;
        assert_eq!(&src[s..e], "<ul id=u class='a b'>");
        let li = d.nodes[ul].children[0];
        assert_eq!(&src[d.nodes[li].open.0..d.nodes[li].end], "<li>one");
        let img = d.all().into_iter().find(|&n| d.nodes[n].tag == "img").unwrap();
        assert!(d.attr(img, "alt").unwrap().value.is_none());
        assert_eq!(d.at_path(&[1, 0]), Some(ul));
        assert_eq!(d.at_path(&[0, 0]).map(|n| d.nodes[n].tag.clone()), Some("title".into()));
        let p = d.all().into_iter().find(|&n| d.nodes[n].tag == "p").unwrap();
        assert_eq!(d.own_text(p), "hi");
    }

    #[test]
    fn raw_text_and_missing_body() {
        let src = "<title>x</title>\n<script>if (a<b) {}</script>\n<div id=a>t</div>";
        let d = Doc::parse(src);
        let div = d.all().into_iter().find(|&n| d.nodes[n].tag == "div").unwrap();
        assert_eq!(d.dom_children(d.body()).len(), 1);
        assert_eq!(d.at_path(&[1, 0]), Some(div));
    }
}
