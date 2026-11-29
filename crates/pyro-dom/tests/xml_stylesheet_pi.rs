//! `<?xml-stylesheet?>` processing instructions as stylesheet owners: the resource events a
//! loader acts on (`Dom::take_resource_events`), and only for the prolog of an XML document.
use pyro_dom::script::{ResourceKind, ResourceReason};
use pyro_dom::*;

fn document(kind: DocumentKind) -> (Dom, NodeId, NodeId) {
    let mut dom = Dom::new();
    dom.set_resource_tracking(true);
    let doc = dom.create_document(kind, "http://t/x");
    dom.set_document_active(doc, true).unwrap();
    let root = dom.create_element(doc, "r").unwrap();
    dom.append_child(doc, root).unwrap();
    dom.take_resource_events();
    (dom, doc, root)
}

#[test]
fn an_xml_stylesheet_instruction_reports_like_a_link() {
    let (mut dom, doc, root) = document(DocumentKind::Xml);
    let pi = dom.create_processing_instruction(doc, "xml-stylesheet", "href=\"a.css\"").unwrap();
    assert!(dom.take_resource_events().is_empty(), "detached nodes load nothing");
    dom.insert_before(doc, pi, Some(root)).unwrap();
    let events: Vec<_> = dom.take_resource_events().iter().map(|e| (e.node, e.kind, e.reason)).collect();
    assert_eq!(events, [(pi, ResourceKind::Stylesheet, ResourceReason::Connected)]);
    // Its data is what it links: a change is what a link's `href` change is.
    dom.set_char_data(pi, "href=\"b.css\"").unwrap();
    let events: Vec<_> = dom.take_resource_events().iter().map(|e| (e.node, e.kind, e.reason)).collect();
    assert_eq!(events, [(pi, ResourceKind::Stylesheet, ResourceReason::AttrChanged)]);
    assert_eq!(dom.pi_stylesheet(pi).unwrap().href, "b.css");
    dom.remove_node(pi).unwrap();
    let events: Vec<_> = dom.take_resource_events().iter().map(|e| (e.node, e.kind, e.reason)).collect();
    assert_eq!(events, [(pi, ResourceKind::Stylesheet, ResourceReason::Removed)]);
}

#[test]
fn other_instructions_and_places_are_not_stylesheet_owners() {
    let (mut dom, doc, root) = document(DocumentKind::Xml);
    // Another target, and one inside an element.
    let other = dom.create_processing_instruction(doc, "pi", "href=\"a.css\"").unwrap();
    dom.insert_before(doc, other, Some(root)).unwrap();
    let inside = dom.create_processing_instruction(doc, "xml-stylesheet", "href=\"a.css\"").unwrap();
    dom.append_child(root, inside).unwrap();
    assert!(dom.take_resource_events().is_empty());
    assert!(dom.pi_stylesheet(inside).is_none());
}

/// An HTML document's parser makes a comment of the instruction, but one a script inserts loads
/// its sheet, as Chrome loads it (WPT referrer-policy/css-integration/*/processing-instruction).
#[test]
fn a_script_inserted_instruction_in_an_html_document_is_a_stylesheet_owner() {
    let (mut html, doc, root) = document(DocumentKind::Html);
    let pi = html.create_processing_instruction(doc, "xml-stylesheet", "href=\"a.css\"").unwrap();
    html.insert_before(doc, pi, Some(root)).unwrap();
    let events: Vec<_> = html.take_resource_events().iter().map(|e| (e.node, e.kind, e.reason)).collect();
    assert_eq!(events, [(pi, ResourceKind::Stylesheet, ResourceReason::Connected)]);
    assert_eq!(html.pi_stylesheet(pi).unwrap().href, "a.css");
}

#[test]
fn inert_documents_make_no_stylesheet_requests() {
    // DOMParser and XHR `responseXML` documents are parsed without insertion steps: the PI in them
    // reports nothing for a loader to fetch (and the loader drops the events of a document that
    // has no frame, which a script-inserted PI in one would raise).
    let mut dom = Dom::new();
    dom.set_resource_tracking(true);
    let doc = pyro_dom::xml::parse_document(&mut dom, "http://t/x", "<?xml-stylesheet href=\"a.css\"?><r/>", "text/xml");
    assert!(dom.take_resource_events().is_empty(), "parsed");
    assert!(dom.pi_stylesheet(dom.first_child(doc).unwrap().unwrap()).is_some(), "it is an owner when the loader looks");
}
