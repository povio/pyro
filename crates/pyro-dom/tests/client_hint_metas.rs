//! `<meta http-equiv="Accept-CH">` / `"Delegate-CH"` count for the document only when its parser
//! inserts them into the head (Client Hints Infrastructure; Chrome ignores script-made ones and the
//! preload scanner's are provisional).
use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::*;

fn metas(html: &str) -> Vec<(bool, String)> {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = parse_document(&dom, "https://test/", html);
    let d = dom.borrow();
    d.client_hint_metas(doc).into_iter().map(|(delegate, content)| (delegate, content.to_string())).collect()
}

#[test]
fn only_head_metas_of_the_parser_count() {
    let got = metas(
        r#"<html><head><meta http-equiv="Accept-CH" content="rtt"><meta http-equiv="delegate-ch" content="dpr https://b.test"></head>
        <body><meta http-equiv="Delegate-CH" content="sec-ch-ua-model https://evil.test"></body></html>"#,
    );
    assert_eq!(got, [(false, "rtt".to_owned()), (true, "dpr https://b.test".to_owned())]);
}

#[test]
fn a_scanned_meta_is_dropped_once_the_parser_reaches_the_body() {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = parse_document(&dom, "https://test/", "<html><head></head><body></body></html>");
    let mut d = dom.borrow_mut();
    // `parse_document` finished: the body exists, so a late scan result is not taken at all.
    d.add_client_hint_meta(doc, true, "sec-ch-ua-model https://evil.test");
    assert!(d.client_hint_metas(doc).is_empty());
    // A document still in its head takes it, provisionally.
    let fresh = d.create_document(DocumentKind::Html, "https://test/");
    d.add_client_hint_meta(fresh, true, "dpr");
    assert_eq!(d.client_hint_metas(fresh).len(), 1);
}

#[test]
fn written_markup_keeps_accept_ch_but_not_delegate_ch() {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = parse_document(&dom, "https://test/", "<html><head><meta http-equiv=Accept-CH content=rtt>");
    // A script-fed parse (what `document.write` does) marks the DOM while it feeds.
    assert!(!dom.borrow_mut().set_parsing_written(true));
    let fragment = parse_document(&dom, "https://test/", "<html><head><meta http-equiv=Delegate-CH content=dpr><meta http-equiv=Accept-CH content=downlink>");
    dom.borrow_mut().set_parsing_written(false);
    let d = dom.borrow();
    assert_eq!(d.client_hint_metas(doc).len(), 1);
    // The second document was parsed entirely while "writing": its Delegate-CH is not kept, its Accept-CH is.
    assert_eq!(d.client_hint_metas(fragment).iter().map(|(delegate, _)| *delegate).collect::<Vec<_>>(), [false]);
}
