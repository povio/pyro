use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::parse::{prescan_charset, DocumentParser, DomRef, ParseStep};
use pyro_dom::script::{ResourceKind, ResourceReason, ScriptKind};
use pyro_dom::*;

#[test]
fn parser_scripts_start_at_their_start_tags_line() {
    // An inline script's text starts on the line of its start tag's end (a tag across lines:
    // the line of its `>`), as Chrome numbers inline script lines in the document; a script
    // created by script has none (1).
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = dom.borrow_mut().create_document(DocumentKind::Html, "http://t/");
    dom.borrow_mut().set_document_active(doc, true).unwrap();
    let mut p = DocumentParser::new(dom.clone(), doc, true).unwrap();
    let html = "<!doctype html>\n<p>a\n\n<script>\nx()\n</script>\n<script\n  nonce=abc>y()</script>";
    let mut lines = Vec::new();
    let mut step = p.feed(html);
    while let ParseStep::Script(s) = step {
        lines.push(dom.borrow().script_info(s).unwrap().start_line);
        step = p.resume();
    }
    p.end();
    assert_eq!(lines, [4, 8]);
    let mut d = dom.borrow_mut();
    let script = d.create_element(doc, "script").unwrap();
    assert_eq!(d.script_info(script).unwrap().start_line, 1);
}

#[test]
fn parser_yields_scripts_and_reports_resources() {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    dom.borrow_mut().set_resource_tracking(true);
    let doc = dom.borrow_mut().create_document(DocumentKind::Html, "http://t/");
    dom.borrow_mut().set_document_active(doc, true).unwrap();
    let mut p = DocumentParser::new(dom.clone(), doc, true).unwrap();
    let html = r#"<head><link rel=stylesheet href=a.css><style>p{}</style>
        <script src=app.js defer></script><script type=module>import x from "/m.js"</script>
        <script type="text/x-template">t</script></head><body><img src=i.png><iframe src=f.html></iframe>"#;
    let mut scripts = Vec::new();
    let mut step = p.feed(html);
    while let ParseStep::Script(s) = step {
        scripts.push(dom.borrow().script_info(s).unwrap());
        step = p.resume();
    }
    p.end();
    let kinds: Vec<_> = scripts.iter().map(|s| (s.kind, s.src.clone(), s.defer, s.parser_inserted)).collect();
    assert_eq!(
        kinds,
        [
            (ScriptKind::Classic, Some("app.js".to_string()), true, true),
            (ScriptKind::Module, None, false, true),
            (ScriptKind::Data, None, false, true),
        ]
    );
    assert_eq!(scripts[1].inline_text, r#"import x from "/m.js""#);
    let evs = dom.borrow_mut().take_resource_events();
    let summary: Vec<_> = evs.iter().map(|e| (e.kind, e.reason)).collect();
    assert!(summary.contains(&(ResourceKind::Stylesheet, ResourceReason::Connected)));
    assert!(summary.contains(&(ResourceKind::StyleText, ResourceReason::ChildrenChanged)));
    assert!(summary.contains(&(ResourceKind::Img, ResourceReason::Connected)));
    assert!(summary.contains(&(ResourceKind::Iframe, ResourceReason::Connected)));
    assert!(!summary.iter().any(|(k, _)| *k == ResourceKind::Script), "parser scripts go through ParseStep");

    // Script-inserted <link> and <script> (Vite pattern) are reported.
    let mut d = dom.borrow_mut();
    let head = d.head(doc).unwrap().unwrap();
    let link = d.create_element(doc, "link").unwrap();
    d.set_attribute(link, "rel", "stylesheet").unwrap();
    d.set_attribute(link, "href", "/v.css").unwrap();
    assert!(d.take_resource_events().is_empty(), "detached elements load nothing");
    d.append_child(head, link).unwrap();
    let script = d.create_element(doc, "script").unwrap();
    d.set_attribute(script, "src", "/dyn.js").unwrap();
    d.append_child(head, script).unwrap();
    let evs = d.take_resource_events();
    assert_eq!(evs.len(), 2);
    assert_eq!((evs[0].node, evs[0].kind, evs[0].reason), (link, ResourceKind::Stylesheet, ResourceReason::Connected));
    assert_eq!((evs[1].node, evs[1].kind), (script, ResourceKind::Script));
    assert!(!d.script_info(script).unwrap().parser_inserted);
    d.set_attribute(link, "href", "/w.css").unwrap();
    d.remove_node(link).unwrap();
    let evs = d.take_resource_events();
    assert_eq!(
        evs.iter().map(|e| e.reason).collect::<Vec<_>>(),
        [ResourceReason::AttrChanged, ResourceReason::Removed]
    );
}

#[test]
fn byte_decoding() {
    assert_eq!(prescan_charset(br#"<meta charset="windows-1252">"#).unwrap().name(), "windows-1252");
    assert_eq!(
        prescan_charset(br#"<meta http-equiv="Content-Type" content="text/html; charset=ISO-8859-2">"#).unwrap().name(),
        "ISO-8859-2"
    );
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = dom.borrow_mut().create_document(DocumentKind::Html, "http://t/");
    let mut p = DocumentParser::new(dom.clone(), doc, false).unwrap();
    // "café" in windows-1252, split so the multi-byte boundary logic is exercised.
    let bytes = b"<meta charset=windows-1252><p id=x>caf\xe9</p>";
    let (a, b) = bytes.split_at(20);
    let _ = p.feed_bytes(a);
    let _ = p.feed_bytes(b);
    let _ = p.finish_bytes();
    p.end();
    let d = dom.borrow();
    let x = d.get_element_by_id(doc, "x").unwrap().unwrap();
    assert_eq!(d.text_content(x).unwrap().unwrap(), "café");
    assert_eq!(d.document_data(doc).unwrap().charset, "windows-1252");

    // UTF-8 split inside a multi-byte sequence.
    let dom2: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc2 = dom2.borrow_mut().create_document(DocumentKind::Html, "http://t/");
    let mut p2 = DocumentParser::new(dom2.clone(), doc2, false).unwrap();
    p2.set_transport_charset(Some("utf-8"));
    let s = "<p id=y>žš😀</p>".as_bytes();
    let _ = p2.feed_bytes(&s[..10]);
    let _ = p2.feed_bytes(&s[10..]);
    let _ = p2.finish_bytes();
    p2.end();
    let d2 = dom2.borrow();
    let y = d2.get_element_by_id(doc2, "y").unwrap().unwrap();
    assert_eq!(d2.text_content(y).unwrap().unwrap(), "žš😀");
}

#[test]
fn regression_parser_roots_detached_open_elements() {
    let d: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = d.borrow_mut().create_document(DocumentKind::Html, "http://test/");
    d.borrow_mut().set_document_active(doc, true).unwrap();
    let mut p = DocumentParser::new(d.clone(), doc, true).unwrap();
    assert!(matches!(p.feed("<body><div id=x><script></script><span>after</span></div>"), ParseStep::Script(_)));
    let div = d.borrow().get_element_by_id(doc, "x").unwrap().unwrap();
    d.borrow_mut().remove_node(div).unwrap();
    d.borrow_mut().collect_garbage();
    p.resume();
    p.end();
    assert!(d.borrow().is_alive(div), "parser lost the open div");
    assert_eq!(d.borrow().text_content(div).unwrap().unwrap(), "after");
    d.borrow_mut().collect_garbage();
    assert!(!d.borrow().is_alive(div), "ended parser retained detached elements");
}

#[test]
fn ended_parser_releases_a_document_left_while_parsing() {
    let d: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = d.borrow_mut().create_document(DocumentKind::Html, "http://test/");
    d.borrow_mut().set_document_active(doc, true).unwrap();
    let mut p = DocumentParser::new(d.clone(), doc, true).unwrap();
    assert!(matches!(p.feed("<body><div id=x><script></script><span>after</span></div>"), ParseStep::Script(_)));
    let div = d.borrow().get_element_by_id(doc, "x").unwrap().unwrap();
    // Navigated away mid-parse: the parser's references keep the tree.
    d.borrow_mut().set_document_active(doc, false).unwrap();
    d.borrow_mut().collect_garbage();
    assert!(d.borrow().is_alive(div), "parser lost its document's tree");
    p.resume();
    p.end();
    // Its connected nodes are released through the document.
    d.borrow_mut().collect_garbage();
    assert!(!d.borrow().is_alive(div), "ended parser retained an inactive document's tree");
    assert!(!d.borrow().is_alive(doc), "ended parser retained an inactive document");
}
#[test]
fn regression_replace_child_record_sibling() {
    use pyro_dom::mutation::ObserveInit;
    let mut d = Dom::new();
    let doc = d.create_document(DocumentKind::Html, "http://test/");
    let p = d.create_element(doc, "p").unwrap();
    let a = d.create_element(doc, "a").unwrap();
    let b = d.create_element(doc, "b").unwrap();
    d.append_child(p, a).unwrap();
    d.append_child(p, b).unwrap();
    let o = d.create_observer();
    d.observe(o, p, ObserveInit { child_list: true, ..Default::default() }).unwrap();
    d.replace_child(p, a, b).unwrap();
    let records = d.take_records(o);
    assert_eq!(records.last().unwrap().previous_sibling, None, "previousSibling is the inserted node itself");
}
#[test]
fn regression_split_bom_beats_transport() {
    let d: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = d.borrow_mut().create_document(DocumentKind::Html, "http://test/");
    let mut p = DocumentParser::new(d.clone(), doc, false).unwrap();
    p.set_transport_charset(Some("windows-1252"));
    p.feed_bytes(&[0xef]);
    p.feed_bytes(b"\xbb\xbf<p id=x>\xc3\xa9</p>");
    p.finish_bytes();
    p.end();
    let d = d.borrow();
    let x = d.get_element_by_id(doc, "x").unwrap().unwrap();
    assert_eq!(d.text_content(x).unwrap().unwrap(), "é");
}
#[test]
fn regression_resource_queue_pins_nodes() {
    let mut d = Dom::new();
    let doc = d.create_document(DocumentKind::Html, "http://test/");
    d.set_document_active(doc, true).unwrap();
    d.set_resource_tracking(true);
    let s = d.create_element(doc, "script").unwrap();
    d.set_attribute(s, "src", "/side-effect.js").unwrap();
    d.append_child(doc, s).unwrap();
    d.remove_node(s).unwrap();
    d.collect_garbage();
    let events = d.take_resource_events();
    assert!(events.iter().all(|ev| d.is_alive(ev.node)), "resource event contains a stale node: {events:?}");
    d.collect_garbage();
    assert!(!d.is_alive(s), "drained resource queue retained detached script");
}

/// HTML "prescan a byte stream" and "get an XML encoding"
/// (html/syntax/charset/meta-*.html, html/syntax/xmldecl/): comments are
/// skipped, attributes parse as the prescan reads them, `content` needs
/// `http-equiv=content-type`, a `<meta>` beats an XML declaration, and an
/// XML declaration's encoding applies when no `<meta>` declares one.
#[test]
fn prescan_follows_the_html_algorithm() {
    let name = |bytes: &[u8]| prescan_charset(bytes).map(|e| e.name());
    assert_eq!(name(b"<!--<meta charset=\"ISO-8859-8\">--><meta charset  =\n \"ISO-8859-5\"/>"), Some("ISO-8859-5"));
    assert_eq!(name(b"<meta content=\"text/html; charset=ISO-8859-5\" http-equiv=\"Content-Type\">"), Some("ISO-8859-5"));
    assert_eq!(name(b"<meta content=\"text/html; charset=ISO-8859-5\">"), None);
    assert_eq!(name(b"<meta charset=x-user-defined>"), Some("windows-1252"));
    assert_eq!(name(b"<meta charset=utf-16le>"), Some("UTF-8"));
    assert_eq!(name(b"<p title=\"<meta charset=windows-1251>\"><meta charset=windows-1253>"), Some("windows-1253"));
    assert_eq!(name(b"<?xml version=\"1.0\" encoding=\"windows-1251\"?><p>"), Some("windows-1251"));
    assert_eq!(name(b"<?xml version=\"1.0\" encoding=\"windows-1251\"?>\n<meta charset=\"windows-1253\">"), Some("windows-1253"));
    assert_eq!(name(b"<?xml version=\"1.0\" <meta charset=\"windows-1253\" encoding=\"windows-1251\"?>"), Some("windows-1251"));
    assert_eq!(name(b"<?XML encoding=\"windows-1251\"?>"), None);
    assert_eq!(name(b"<?xml encoding=windows-1251?>"), None);
}

/// With no declared encoding, a document takes the fallback its embedder
/// sets (a same-origin parent document's), not UTF-8
/// (html/syntax/charset/with-inheritance.html).
#[test]
fn an_undeclared_encoding_falls_back_to_the_inherited_one() {
    let d: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = d.borrow_mut().create_document(DocumentKind::Html, "http://test/");
    let mut p = DocumentParser::new(d.clone(), doc, false).unwrap();
    p.set_fallback_charset(Some("windows-1251"));
    p.feed_bytes(b"<p id=x>\xe6</p>");
    p.finish_bytes();
    p.end();
    let d = d.borrow();
    let x = d.get_element_by_id(doc, "x").unwrap().unwrap();
    assert_eq!(d.text_content(x).unwrap().unwrap(), "ж");
}

#[test]
fn json_document_keeps_utf8_text_across_chunks_and_charset_hints() {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = dom.borrow_mut().create_document(DocumentKind::Html, "http://test/data");
    let mut parser = DocumentParser::new_json(dom.clone(), doc, "application/problem+json").unwrap();
    parser.set_fallback_charset(Some("windows-1251"));
    parser.set_transport_charset(Some("windows-1252"));
    let text = r#"{"text":"雪 <b> &amp;"}"#;
    for byte in b"\xef\xbb\xbf".iter().chain(text.as_bytes()) {
        parser.feed_bytes(std::slice::from_ref(byte));
    }
    parser.finish_bytes();
    parser.end();
    let dom = dom.borrow();
    let data = dom.document_data(doc).unwrap();
    assert_eq!(data.content_type.as_ref(), "application/problem+json");
    assert_eq!(data.charset, "UTF-8");
    assert_eq!(dom.text_content(dom.body(doc).unwrap().unwrap()).unwrap().as_deref(), Some(text));
}

#[test]
fn document_parser_keeps_sanitize_patches_inert() {
    // The document's parser patches a `<template for>` live, but has no sanitizer: a
    // `sanitize` one stays an ordinary template (its contents inert), the target untouched.
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = dom.borrow_mut().create_document(DocumentKind::Html, "http://t/");
    let mut p = DocumentParser::new(dom.clone(), doc, false).unwrap();
    p.enable_template_patches();
    let html = "<div id=a><?start name='a'>old a<?end></div><template for=a sanitize><b id=sa>new</b></template>\
                <div id=b><?start name='b'>old b<?end></div><template for=b><b id=sb>new</b></template>";
    let mut step = p.feed(html);
    while let ParseStep::Script(_) = step {
        step = p.resume();
    }
    p.end();
    let d = dom.borrow();
    let a = d.get_element_by_id(doc, "a").unwrap().unwrap();
    assert_eq!(d.text_content(a).unwrap().unwrap(), "old a");
    assert!(d.get_element_by_id(doc, "sa").unwrap().is_none());
    let b = d.get_element_by_id(doc, "b").unwrap().unwrap();
    assert_eq!(d.text_content(b).unwrap().unwrap(), "new");
}

/// A parser the way the loader sets one up for an http document with no encoding declared.
fn detecting_parser() -> (DomRef, NodeId, DocumentParser) {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = dom.borrow_mut().create_document(DocumentKind::Html, "http://example.com/");
    let mut p = DocumentParser::new(dom.clone(), doc, false).unwrap();
    p.set_detect_charset(true);
    p.set_detect_tld(Some("com"));
    p.set_fallback_charset(Some("windows-1252"));
    (dom, doc, p)
}

/// The encoding a document got and the text of its `#x`, with its bytes fed in `pieces`.
fn parsed_in_pieces(
    bytes: &[u8],
    cuts: &[usize],
    transport: Option<&str>,
    queued: bool,
) -> (String, String) {
    let (dom, doc, mut p) = detecting_parser();
    p.set_transport_charset(transport);
    let mut from = 0;
    for (i, &cut) in cuts.iter().chain(std::iter::once(&bytes.len())).enumerate() {
        let cut = cut.min(bytes.len());
        let piece = &bytes[from..cut];
        from = cut;
        // What a network delivers after the first piece may reach a parser a script holds.
        if queued && i > 0 {
            p.queue_bytes(piece);
        } else {
            p.feed_bytes(piece);
        }
    }
    p.resume();
    p.finish_bytes();
    p.end();
    let d = dom.borrow();
    let charset = d.document_data(doc).unwrap().charset.to_string();
    let text = d.get_element_by_id(doc, "x").unwrap().map(|x| d.text_content(x).unwrap().unwrap()).unwrap_or_default();
    (charset, text)
}

/// The encoding of a document depends on its first bytes, never on where the network cut them:
/// BOM, transport label, the `<meta>` prescan (1024 bytes and on while the head lasts), then detection
/// of the first 1024 bytes.
#[test]
fn encoding_is_the_same_wherever_the_input_is_cut() {
    let pad = |n: usize| "<!-- ".to_string() + &"x".repeat(n) + " -->";
    let docs: Vec<Vec<u8>> = vec![
        b"<meta charset=windows-1251><p id=x>\xe6</p>".to_vec(),
        // A <meta> after the first 1024 bytes of a head.
        [b"<!doctype html><head>".as_slice(), pad(1500).as_bytes(), b"<meta charset=windows-1251></head><p id=x>\xe6</p>"].concat(),
        // No declaration, ASCII for a long time, then bytes only a detector can place.
        [b"<!doctype html><body>".as_slice(), pad(900).as_bytes(), b"<p id=x>".as_slice(), "Привет, мир".as_bytes(), b"</p>"].concat(),
        [b"<p id=x>".as_slice(), b"\xe3\x81\x93\xe3\x82\x93\xe3\x81\xab\xe3\x81\xa1\xe3\x81\xaf".as_slice(), b"</p>"].concat(),
        b"\xef\xbb\xbf<p id=x>\xc3\xa9</p>".to_vec(),
        b"<?xml version=\"1.0\" encoding=\"windows-1251\"?><p id=x>\xe6</p>".to_vec(),
        b"<p id=x>plain</p>".to_vec(),
        // The first byte that is not ASCII comes late: the detector reads from it on.
        [b"<!doctype html><body>".as_slice(), pad(3000).as_bytes(), b"<p id=x>".as_slice(), b"\x82\xb1\x82\xf1\x82\xc9\x82\xbf\x82\xcd\x81\x41\x90\xa2\x8a\x45\x81\x42\x93\xfa\x96\x7b\x8c\xea\x82\xcc\x83\x65\x83\x4c\x83\x58\x83\x67\x82\xc5\x82\xb7\x81\x42\x82\xb1\x82\xea\x82\xcd\x95\xb6\x8e\x9a\x83\x52\x81\x5b\x83\x68\x82\xcc\x8c\x9f\x8f\x6f\x82\xcc\x82\xbd\x82\xdf\x82\xcc\x83\x65\x83\x4c\x83\x58\x83\x67\x82\xc5\x82\xb7\x81\x42".as_slice(), b"</p>"].concat(),
        [b"<!doctype html><body>".as_slice(), pad(1500).as_bytes(), b"<p id=x>".as_slice(), b"\xcf\xf0\xe8\xe2\xe5\xf2\x2c\x20\xec\xe8\xf0\x21\x20\xdd\xf2\xee\x20\xf2\xe5\xf1\xf2\x20\xee\xef\xf0\xe5\xe4\xe5\xeb\xe5\xed\xe8\xff\x20\xea\xee\xe4\xe8\xf0\xee\xe2\xea\xe8\x20\xf0\xf3\xf1\xf1\xea\xee\xe3\xee\x20\xf2\xe5\xea\xf1\xf2\xe0\x2e".as_slice(), b"</p>", pad(3000).as_bytes()].concat(),
        [b"<!doctype html><body>".as_slice(), pad(1200).as_bytes(), b"<p id=x>\x1b$B$3$s$K$A$O\x1b(B</p>".as_slice()].concat(),
        // Only ASCII: the document's default encoding, as with a declared-nothing document ever.
        [b"<!doctype html><body>".as_slice(), pad(5000).as_bytes(), b"<p id=x>ascii</p>".as_slice()].concat(),
        // Much text after the first non-ASCII byte (the detector reads it all, up to its window).
        [b"<!doctype html><body>".as_slice(), pad(300).as_bytes(), b"<p>ab\xe9\xe8</p><p id=x>caf\xe9</p>".as_slice(), pad(70000).as_bytes(), "<p>Привет, мир</p>".as_bytes()].concat(),
        // The first non-ASCII byte is the last.
        [b"<!doctype html><body>".as_slice(), pad(2000).as_bytes(), b"<p id=x>a\xe9".as_slice()].concat(),
    ];
    for (n, doc) in docs.iter().enumerate() {
        for transport in [None, Some("windows-1250")] {
            let whole = parsed_in_pieces(doc, &[], transport, false);
            // Around the start, the 1024 and 4096 byte windows, and the end.
            // (And around the first byte that is not ASCII, and the end of the detector's window from it.)
            let trigger = doc.iter().position(|&b| b >= 0x80).unwrap_or(0);
            let mut every: Vec<usize> = (0..=40)
                .chain(1015..1035)
                .chain(4090..4100)
                .chain(doc.len().saturating_sub(4)..=doc.len())
                .chain(trigger.saturating_sub(3)..trigger + 4)
                .chain(trigger + 1021..trigger + 1028)
                .collect();
            every.retain(|&cut| cut <= doc.len());
            every.sort_unstable();
            every.dedup();
            for cut in every {
                for queued in [false, true] {
                    assert_eq!(
                        parsed_in_pieces(doc, &[cut], transport, queued),
                        whole,
                        "document {n} with {transport:?} cut at {cut} (queued: {queued})"
                    );
                }
            }
            // A few pieces.
            for (a, b) in [(1, 2), (3, 1030), (1023, 1024), (1024, 4096), (500, 4100), (trigger, trigger + 1024), (trigger + 1, trigger + 1023)] {
                let cuts: Vec<usize> = [a.min(doc.len()), b.min(doc.len())].to_vec();
                assert_eq!(parsed_in_pieces(doc, &cuts, transport, false), whole, "document {n} cut at {cuts:?}");
            }
        }
    }
}

/// A large document fed in 16 KB pieces costs what its pieces cost: the encoding is decided from its
/// head, once, and what the parser reads of the input per piece is the piece.
#[test]
fn a_large_document_in_pieces_costs_per_piece() {
    let mut html = String::from("<!doctype html><meta charset=utf-8><body>");
    let unit = "<div class=row><span>cell</span><a href=\"/x\">link</a> text &amp; more</div>\n";
    while html.len() < 3 * 1024 * 1024 {
        html.push_str(unit);
    }
    html.push_str("<p id=x>end</p>");
    let rows = html.matches("class=row").count();
    for queued in [false, true] {
        let (dom, doc, mut p) = detecting_parser();
        let bytes = html.as_bytes();
        let pieces = bytes.chunks(16 * 1024);
        let count = pieces.len();
        for (i, piece) in pieces.enumerate() {
            if queued && i > 0 {
                p.queue_bytes(piece);
            } else {
                p.feed_bytes(piece);
            }
            // A parser a script holds is resumed once, with whatever queued up.
            if queued && i % 64 == 63 {
                p.resume();
            }
        }
        p.resume();
        p.finish_bytes();
        p.end();
        assert!(count > 150);
        assert_eq!(p.appended_input(), html.len(), "queued: {queued}");
        // The encoding was decided from the first piece(s), however many pieces came after.
        assert!(p.encoding_bytes_read() <= 2 * 64 * 1024, "{} bytes read (queued: {queued})", p.encoding_bytes_read());
        let d = dom.borrow();
        assert_eq!(d.text_content(d.get_element_by_id(doc, "x").unwrap().unwrap()).unwrap().unwrap(), "end");
        let mut seen = 0;
        for node in d.descendants(doc).unwrap() {
            if d.element(node).is_ok_and(|e| &*e.name.local == "div") {
                seen += 1;
            }
        }
        assert_eq!(seen, rows, "queued: {queued}");
    }
}

/// What the detector makes of a document whose first non-ASCII byte comes late: it reads from that
/// byte, so the late bytes decide, and what came before (ASCII) is the same in every encoding.
#[test]
fn a_late_non_ascii_byte_decides_the_encoding() {
    let pad = |n: usize| "<!-- ".to_string() + &"x".repeat(n) + " -->";
    let sjis = b"\x82\xb1\x82\xf1\x82\xc9\x82\xbf\x82\xcd\x81\x41\x90\xa2\x8a\x45\x81\x42\x93\xfa\x96\x7b\x8c\xea\x82\xcc\x83\x65\x83\x4c\x83\x58\x83\x67\x82\xc5\x82\xb7\x81\x42\x82\xb1\x82\xea\x82\xcd\x95\xb6\x8e\x9a\x83\x52\x81\x5b\x83\x68\x82\xcc\x8c\x9f\x8f\x6f\x82\xcc\x82\xbd\x82\xdf\x82\xcc\x83\x65\x83\x4c\x83\x58\x83\x67\x82\xc5\x82\xb7\x81\x42";
    let doc = [b"<!doctype html><body>".as_slice(), pad(9000).as_bytes(), b"<p id=x>".as_slice(), sjis.as_slice(), b"</p>"].concat();
    for pieces in [vec![], vec![5000], vec![9100, 9140], vec![9050, 9060, 9070, 9080, 10000]] {
        let (charset, text) = parsed_in_pieces(&doc, &pieces, None, false);
        assert_eq!(charset, "Shift_JIS", "{pieces:?}");
        assert!(text.starts_with("こんにちは"), "{pieces:?}: {text}");
    }
    // An ISO-2022-JP escape sequence is ASCII, and ISO-2022-JP is not detected: windows-1252.
    let esc = [b"<!doctype html><body>".as_slice(), pad(9000).as_bytes(), b"<p id=x>\x1b$B$3$s$K$A$O\x1b(B</p>".as_slice()].concat();
    for pieces in [vec![], vec![9040], vec![9034, 9035, 9036]] {
        let (charset, text) = parsed_in_pieces(&esc, &pieces, None, false);
        assert_eq!(charset, "windows-1252", "{pieces:?}");
        assert_eq!(text, "\u{1b}$B$3$s$K$A$O\u{1b}(B", "{pieces:?}");
    }
    // Nothing but ASCII: the encoding a document has when nothing says (windows-1252 here).
    let plain = [b"<!doctype html><body>".as_slice(), pad(9000).as_bytes(), b"<p id=x>ok</p>".as_slice()].concat();
    assert_eq!(parsed_in_pieces(&plain, &[100, 5000], None, false), ("windows-1252".to_string(), "ok".to_string()));
}

/// The piece that has the first byte that is not ASCII is held from its start until the detector's
/// window from that byte is there, so what is parsed of it has the detected encoding; the ASCII of the
/// pieces before it is parsed at once, with the default one.
#[test]
fn the_piece_with_the_first_non_ascii_byte_is_parsed_with_the_detected_encoding() {
    let (sj, _, _) = encoding_rs::SHIFT_JIS.encode("こんにちは、世界。日本語のテキストです。これは文字コードの検出のためのテキストです。");
    let charset = |dom: &DomRef, doc: NodeId| dom.borrow().document_data(doc).unwrap().charset.to_string();
    // The window (2 MiB from the byte) is in the piece: decided before anything of it is parsed.
    let body = sj.repeat(26_000);
    assert!(body.len() > 2 * 1024 * 1024);
    let (dom, doc, mut p) = detecting_parser();
    let head = format!("<!doctype html><p>ascii</p><!-- {} -->", "x".repeat(1100));
    p.feed_bytes(head.as_bytes());
    assert_eq!(charset(&dom, doc), "windows-1252");
    p.feed_bytes(&[b"<p id=x>".as_slice(), &body].concat());
    assert_eq!(charset(&dom, doc), "Shift_JIS");
    // Less of the window than that: held, parsed at the end of the input.
    let (dom, doc, mut p) = detecting_parser();
    p.feed_bytes(head.as_bytes());
    p.feed_bytes(&[b"<p>ascii</p><p id=x>".as_slice(), &sj].concat());
    assert_eq!(charset(&dom, doc), "windows-1252");
    assert!(dom.borrow().get_element_by_id(doc, "x").unwrap().is_none(), "nothing of the piece is parsed yet");
    p.finish_bytes();
    p.end();
    assert_eq!(charset(&dom, doc), "Shift_JIS");
    let x = dom.borrow().get_element_by_id(doc, "x").unwrap().unwrap();
    assert!(dom.borrow().text_content(x).unwrap().unwrap().starts_with("こんにちは"));
}

fn detector_on(bytes: &[u8]) -> String {
    let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    det.feed(bytes, true);
    det.guess(Some(b"com"), chardetng::Utf8Detection::Deny).name().to_string()
}

/// The encoding of `bytes` fed as one body that is not streamed.
fn parsed_whole(bytes: &[u8]) -> (String, DomRef, NodeId) {
    let (dom, doc, mut p) = detecting_parser();
    p.feed_bytes_whole(bytes);
    p.finish_bytes();
    p.end();
    let charset = dom.borrow().document_data(doc).unwrap().charset.to_string();
    (charset, dom, doc)
}

/// A few bytes that are not ASCII near the start (a short Shift_JIS run) and much Latin-1 text far
/// after them (more than 1024 bytes later).
fn short_run_then_latin1_text() -> Vec<u8> {
    let (sj, _, _) = encoding_rs::SHIFT_JIS.encode("日本語の短い文");
    let text = "Le café est très bon à Noël, après l'été. ".repeat(200);
    let (latin, _, _) = encoding_rs::WINDOWS_1252.encode(&text);
    [b"<!doctype html><body><p>".as_slice(), &sj, b"</p><!-- ".as_slice(), "x".repeat(1500).as_bytes(), b" --><p id=x>".as_slice(), &latin, b"</p>"].concat()
}

const WINDOW: usize = 2 * 1024 * 1024;

/// A body that is not streamed is read whole by the detector, as it always was: decisive bytes more than
/// the streamed window past the first non-ASCII byte count.
#[test]
fn a_body_that_is_not_streamed_is_detected_on_all_of_it() {
    let (sj, _, _) = encoding_rs::SHIFT_JIS.encode("日本語の短い文");
    let text = "Le café est très bon à Noël, après l'été. ".repeat(8000);
    let (latin, _, _) = encoding_rs::WINDOWS_1252.encode(&text);
    let head = [b"<!doctype html><body><p>".as_slice(), &sj, b"</p><!-- ".as_slice()].concat();
    let trigger = head.iter().position(|&b| b >= 0x80).unwrap();
    // The comment ends more than the window past the first non-ASCII byte; the text follows it.
    let comment = "x".repeat(WINDOW + 4000 - (head.len() - trigger));
    let doc = [head.as_slice(), comment.as_bytes(), b" --><p id=x>".as_slice(), &latin, b"</p>"].concat();
    let whole = detector_on(&doc);
    let window = detector_on(&doc[trigger.saturating_sub(2)..trigger + WINDOW]);
    // (The case is one where what comes after the window decides.)
    assert_ne!(whole, window);
    assert_eq!(parsed_whole(&doc).0, whole);
    // Streamed (the same bytes through `feed_bytes`): only the window, as the streamed rule says.
    assert_eq!(parsed_in_pieces(&doc, &[], None, false).0, window);
}

/// A streamed body is read from its first non-ASCII byte for exactly `WINDOW` bytes (and the two ASCII
/// bytes before it): text just inside the end of the window counts, text just outside does not, and
/// where the network cuts the input around the end of the window changes nothing.
#[test]
fn a_streamed_body_is_detected_on_the_window_from_the_first_non_ascii_byte() {
    let (sj, _, _) = encoding_rs::SHIFT_JIS.encode("日本語の短い文");
    let text = "Le café est très bon à Noël, après l'été. ".repeat(500);
    let (latin, _, _) = encoding_rs::WINDOWS_1252.encode(&text);
    let latin = &latin[..20_000];
    let head = [b"<!doctype html><body><p>".as_slice(), &sj, b"</p><!-- ".as_slice()].concat();
    let trigger = head.iter().position(|&b| b >= 0x80).unwrap();
    // `Latin-1 text` of 20,000 bytes starting `at` bytes after the first non-ASCII byte, after a comment.
    let build = |at: usize, with_text: bool| -> Vec<u8> {
        let comment = "x".repeat(at - (head.len() - trigger) - " -->".len());
        let text: Vec<u8> = if with_text { latin.to_vec() } else { vec![b'a'; latin.len()] };
        [head.as_slice(), comment.as_bytes(), b" -->".as_slice(), &text, b"<p id=x>end</p>".as_slice()].concat()
    };
    let inside = |with_text| build(WINDOW - latin.len(), with_text);
    let outside = |with_text| build(WINDOW, with_text);
    let result = |doc: &[u8], cuts: &[usize]| parsed_in_pieces(doc, cuts, None, false).0;
    // Just inside: the text decides; without it the Shift_JIS text does.
    let (a, b) = (result(&inside(true), &[]), result(&inside(false), &[]));
    assert_ne!(a, b, "text in the last bytes of the window is read");
    assert_eq!(b, "Shift_JIS");
    // Just outside (the first byte after the window): nothing of it is read.
    let (c, d) = (result(&outside(true), &[]), result(&outside(false), &[]));
    assert_eq!(c, d, "text after the window is not read");
    assert_eq!(c, "Shift_JIS");
    // Cuts around the end of the window: the same.
    let doc = outside(true);
    for cuts in [vec![trigger + WINDOW - 3], vec![trigger + WINDOW + 3], vec![trigger + WINDOW - 3, trigger + WINDOW + 3]] {
        assert_eq!(result(&doc, &cuts), c, "{cuts:?}");
        assert_eq!(parsed_in_pieces(&doc, &cuts, None, true).0, c, "{cuts:?} queued");
    }
}

/// A body that fails with the encoding's decision still waiting: what was held is decoded with the
/// detector's verdict, parsed once, as an input that was not held would be, and the parser stops there.
#[test]
fn a_body_that_fails_with_bytes_held_leaves_what_an_ascii_twin_leaves() {
    let (sj, _, _) = encoding_rs::SHIFT_JIS.encode("こんにちは、世界。日本語のテキストです。");
    let head = format!("<!doctype html><!-- {} --><body><p id=a>one</p>", "x".repeat(1200));
    let count = |dom: &DomRef, doc: NodeId| {
        let d = dom.borrow();
        d.descendants(doc).unwrap().filter(|&n| d.element(n).is_ok_and(|e| &*e.name.local == "p")).count()
    };
    // Held bytes (Shift_JIS text): decoded by the verdict, each paragraph there once.
    let (dom, doc, mut p) = detecting_parser();
    p.feed_bytes(head.as_bytes());
    p.feed_bytes(&[b"<p id=b>".as_slice(), &sj, b"</p><p id=c>end</p>"].concat());
    assert_eq!(count(&dom, doc), 1, "held: nothing of it is parsed yet");
    assert!(p.release_held());
    p.resume();
    assert!(!p.release_held(), "released once");
    p.stop();
    assert_eq!(count(&dom, doc), 3, "each paragraph once");
    let d = dom.borrow();
    assert_eq!(d.document_data(doc).unwrap().charset, "Shift_JIS");
    let b = d.get_element_by_id(doc, "b").unwrap().unwrap();
    assert_eq!(d.text_content(b).unwrap().unwrap(), "こんにちは、世界。日本語のテキストです。");
    drop(d);
    // The ASCII twin has nothing held and the same three paragraphs.
    let (dom, doc, mut p) = detecting_parser();
    p.feed_bytes(head.as_bytes());
    p.feed_bytes(b"<p id=b>caf\x65</p><p id=c>end</p>");
    assert!(!p.release_held());
    p.stop();
    assert_eq!(count(&dom, doc), 3);
    // The `<meta>` scan's buffer (under 1024 ASCII bytes and a `café`): released and parsed once.
    let (dom, doc, mut p) = detecting_parser();
    p.feed_bytes(b"<p id=a>caf\xe9</p>");
    assert_eq!(count(&dom, doc), 0, "still in the scan's buffer");
    assert!(p.release_held());
    p.resume();
    assert!(!p.release_held());
    p.stop();
    assert_eq!(count(&dom, doc), 1);
    let d = dom.borrow();
    let a = d.get_element_by_id(doc, "a").unwrap().unwrap();
    assert_eq!(d.text_content(a).unwrap().unwrap(), "café");
}
