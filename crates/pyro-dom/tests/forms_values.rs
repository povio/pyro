//! Input value sanitization, maxlength on insertion, numeric values and
//! stepping, and the constraint-validation flags that depend on them
//! (html/semantics/forms/the-input-element/{range,date,time-2,week,
//! datetime-local,maxlength,input-stepup,input-valueasdate}.html,
//! constraints/form-validation-validity-*.html).

use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::*;

fn doc(html: &str) -> (DomRef, NodeId) {
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let d = parse_document(&dom, "http://test/", html);
    (dom, d)
}

fn el(dom: &Dom, d: NodeId, id: &str) -> NodeId {
    dom.get_element_by_id(d, id).unwrap().unwrap()
}

#[test]
fn maxlength_truncates_insertion() {
    let (dom, d) =
        doc(r#"<input id=t maxlength=4><textarea id=ta maxlength=3></textarea><input id=n type=number maxlength=2>
        <input id=e maxlength=3>"#);
    let mut dom = dom.borrow_mut();
    let t = el(&dom, d, "t");
    assert!(dom.insert_text(t, "12345678").unwrap());
    assert_eq!(dom.value(t).unwrap(), "1234");
    assert_eq!(dom.selection(t).unwrap(), (4, 4));
    assert!(!dom.insert_text(t, "x").unwrap(), "no room left");
    // Replacing a selection frees its room.
    dom.set_selection_range(t, 1, 3).unwrap();
    assert!(dom.insert_text(t, "abc").unwrap());
    assert_eq!(dom.value(t).unwrap(), "1ab4");
    let ta = el(&dom, d, "ta");
    assert!(dom.insert_text(ta, "ab😀").unwrap());
    assert_eq!(dom.value(ta).unwrap(), "ab", "a surrogate pair is not split");
    // maxlength does not apply to a number input.
    let n = el(&dom, d, "n");
    assert!(dom.insert_text(n, "12345").unwrap());
    assert_eq!(dom.value(n).unwrap(), "12345");
    // A script-set value over the limit is kept; typing adds nothing.
    let e = el(&dom, d, "e");
    dom.set_value(e, "abcdef").unwrap();
    assert!(!dom.insert_text(e, "g").unwrap());
    assert_eq!(dom.value(e).unwrap(), "abcdef");
}

#[test]
fn range_value_sanitization() {
    let (dom, d) = doc(
        r#"<input type=range id=empty><input type=range id=mid min=2 max=6><input type=range id=step min=0 max=7 step=2>
        <input type=range id=rev min=2 max=-3><input type=range id=over min=0 max=5 value=7>
        <input type=range id=bad min=0 max=5 value=ppp step=xyz><input type=range id=f min=5.3 max=12 step=0.5 value=6.7>
        <input type=range id=s2 min=5.3 max=12 value=6.7><input type=range id=ws value=" 123">"#,
    );
    let mut dom = dom.borrow_mut();
    let v = |dom: &Dom, id: &str| dom.value(el(dom, d, id)).unwrap();
    assert_eq!(v(&dom, "empty"), "50");
    assert_eq!(v(&dom, "mid"), "4");
    assert_eq!(v(&dom, "step"), "4", "a tie snaps up");
    assert_eq!(v(&dom, "rev"), "2");
    assert_eq!(v(&dom, "over"), "5");
    assert_eq!(v(&dom, "bad"), "3");
    assert_eq!(v(&dom, "f"), "6.8");
    assert_eq!(v(&dom, "s2"), "6.3");
    assert_eq!(v(&dom, "ws"), "50");
    // Re-sanitized when the attributes change.
    let over = el(&dom, d, "over");
    dom.set_attribute(over, "max", "3").unwrap();
    assert_eq!(dom.value(over).unwrap(), "3");
    dom.set_value(over, "-4").unwrap();
    assert_eq!(dom.value(over).unwrap(), "0");
    dom.step_value(over, 2.0, true).unwrap();
    assert_eq!(dom.value(over).unwrap(), "2");
}

#[test]
fn date_and_time_sanitization() {
    let (dom, d) =
        doc(r#"<input id=d type=date value=garbage><input id=t type=time><input id=w type=week><input id=m type=month>
        <input id=l type=datetime-local value="2022-04-19T12:34:56.010">"#);
    let mut dom = dom.borrow_mut();
    let d_ = el(&dom, d, "d");
    assert_eq!(dom.value(d_).unwrap(), "");
    for (value, expected) in [("2016-02-29", "2016-02-29"), ("2014-02-29", ""), ("2014-1-01", "")] {
        dom.set_value(d_, value).unwrap();
        assert_eq!(dom.value(d_).unwrap(), expected, "{value}");
    }
    let t = el(&dom, d, "t");
    for (value, expected) in [("00:00:00.0", "00:00:00.0"), ("00:00:00.0000", ""), ("24:00", "")] {
        dom.set_value(t, value).unwrap();
        assert_eq!(dom.value(t).unwrap(), expected, "{value}");
    }
    let w = el(&dom, d, "w");
    for (value, expected) in [("2015-W53", "2015-W53"), ("2014-W53", ""), ("2017-w52", "")] {
        dom.set_value(w, value).unwrap();
        assert_eq!(dom.value(w).unwrap(), expected, "{value}");
    }
    let m = el(&dom, d, "m");
    dom.set_value(m, "2019-13").unwrap();
    assert_eq!(dom.value(m).unwrap(), "");
    let l = el(&dom, d, "l");
    assert_eq!(dom.value(l).unwrap(), "2022-04-19T12:34:56.01");
    dom.set_value(l, "2014-01-01 00:00:00.000").unwrap();
    assert_eq!(dom.value(l).unwrap(), "2014-01-01T00:00");
}

#[test]
fn numeric_values_and_stepping() {
    let (dom, d) = doc(
        r#"<input id=d type=date value=2019-12-10><input id=m type=month value=1970-03><input id=t type=time value=12:00>
        <input id=w type=week><input id=n type=number value=0.1 step=0.1><input id=x type=text>
        <input id=c type=number min=10 max=5 value=0><input id=k type=number step=3 max=7 value=0>
        <input id=a type=number step=any>"#,
    );
    let mut dom = dom.borrow_mut();
    let g = |dom: &Dom, id: &str| el(dom, d, id);
    let date = g(&dom, "d");
    assert_eq!(dom.value_as_number(date).unwrap(), 1_575_936_000_000.0);
    assert_eq!(dom.value_as_date(date).unwrap(), Some(1_575_936_000_000.0));
    dom.step_value(date, 1.0, true).unwrap();
    assert_eq!(dom.value(date).unwrap(), "2019-12-11");
    let month = g(&dom, "m");
    assert_eq!(dom.value_as_number(month).unwrap(), 2.0);
    dom.set_value_as_date(month, Some(1_575_158_400_000.0)).unwrap();
    assert_eq!(dom.value(month).unwrap(), "2019-12");
    let time = g(&dom, "t");
    dom.set_attribute(time, "step", "0.001").unwrap();
    dom.step_value(time, 1.0, false).unwrap();
    assert_eq!(dom.value(time).unwrap(), "11:59:59.999");
    let week = g(&dom, "w");
    dom.step_value(week, 1.0, true).unwrap();
    let first = dom.value_as_number(week).unwrap();
    dom.step_value(week, 1.0, true).unwrap();
    assert_eq!(dom.value_as_number(week).unwrap(), first + 604_800_000.0);
    assert_eq!(dom.value(week).unwrap(), "1970-W03");
    let n = g(&dom, "n");
    dom.step_value(n, 2.0, true).unwrap();
    assert_eq!(dom.value(n).unwrap(), "0.3", "decimal stepping");
    let c = g(&dom, "c");
    dom.step_value(c, 1.0, true).unwrap();
    assert_eq!(dom.value(c).unwrap(), "0", "min > max: no change");
    let k = g(&dom, "k");
    dom.step_value(k, 3.0, true).unwrap();
    assert_eq!(dom.value(k).unwrap(), "6", "clamped to the largest step under max");
    let x = g(&dom, "x");
    assert_eq!(dom.step_value(x, 1.0, true).unwrap_err().kind(), Some(DomErrorKind::InvalidState));
    assert!(dom.value_as_number(x).unwrap().is_nan());
    assert_eq!(dom.value_as_date(x).unwrap(), None);
    let a = g(&dom, "a");
    assert_eq!(dom.step_value(a, 1.0, true).unwrap_err().kind(), Some(DomErrorKind::InvalidState));
}

#[test]
fn pattern_step_bad_input_and_ranges() {
    let (dom, d) = doc(r#"<input id=p pattern="[0-9]+" value=abc><input id=pok pattern="[0-9]+" value=123>
        <input id=pv pattern="[\p{L}--[a-z]]+" value=ABC><input id=pbad pattern="(" value=x>
        <input id=pe type=email multiple pattern="[a-z]+@x\.com" value="a@x.com, b@y.com">
        <input id=s type=number><input id=sv type=number value=1.5><input id=s2 type=number step=0.1 value=0.3>
        <input id=b type=number><input id=dt type=date min=2020-01-02 value=2020-01-01>
        <input id=tr type=time min=22:00 max=02:00 value=12:00><input id=tm type=time min=22:00 max=02:00 value=23:00>
        <input id=e type=email value="a@b"><input id=e2 type=email value="a@-b.com"><input id=u type=url value="nope">
        <input id=u2 type=url value="https://x.test/">"#);
    let mut dom = dom.borrow_mut();
    let v = |dom: &Dom, id: &str| dom.validity(el(dom, d, id)).unwrap();
    assert!(v(&dom, "p").pattern_mismatch);
    assert!(v(&dom, "pok").valid());
    assert!(v(&dom, "pv").valid(), "the v flag: set subtraction");
    assert!(v(&dom, "pbad").valid(), "an invalid pattern is ignored");
    assert!(v(&dom, "pe").pattern_mismatch, "each address of a multiple email");
    let s = el(&dom, d, "s");
    dom.set_value(s, "1.5").unwrap();
    assert!(v(&dom, "s").step_mismatch);
    assert!(v(&dom, "sv").valid(), "the value attribute is the step base");
    assert!(v(&dom, "s2").valid());
    assert!(v(&dom, "dt").range_underflow);
    let tr = v(&dom, "tr");
    assert!(tr.range_underflow && tr.range_overflow, "outside a reversed time range");
    assert!(v(&dom, "tm").valid());
    assert!(v(&dom, "e").valid());
    assert!(v(&dom, "e2").type_mismatch);
    assert!(v(&dom, "u").type_mismatch);
    assert!(v(&dom, "u2").valid());
    // Typed text that is not a number: empty value, bad input.
    let b = el(&dom, d, "b");
    assert!(dom.insert_text(b, "1e").unwrap());
    assert_eq!(dom.value(b).unwrap(), "");
    assert!(v(&dom, "b").bad_input);
    assert!(dom.insert_text(b, "5").unwrap());
    assert_eq!(dom.value(b).unwrap(), "1e5");
    assert!(v(&dom, "b").valid());
}

#[test]
fn length_constraints_need_a_user_edit_and_a_text_state() {
    let (dom, d) = doc(r#"<input id=t minlength=3 value=ab><input id=n type=number minlength=3>"#);
    let mut dom = dom.borrow_mut();
    let t = el(&dom, d, "t");
    assert!(dom.validity(t).unwrap().valid(), "no user edit yet");
    dom.insert_text(t, "c").unwrap();
    dom.set_selection_range(t, 2, 3).unwrap();
    dom.insert_text(t, "").unwrap();
    assert!(dom.validity(t).unwrap().too_short);
    let n = el(&dom, d, "n");
    dom.insert_text(n, "1").unwrap();
    assert!(dom.validity(n).unwrap().valid(), "minlength does not apply to numbers");
}

#[test]
fn opaque_ranges_follow_applied_utf16_replacements_before_selection_updates() {
    use pyro_dom::forms::RangeMode;
    let (dom, d) = doc("<textarea id=t>a🌱bc</textarea>");
    let mut dom = dom.borrow_mut();
    let t = el(&dom, d, "t");
    let inside = dom.create_value_range(t, 2, 4).unwrap();
    let boundary = dom.create_value_range(t, 3, 1).unwrap();
    assert_eq!(boundary.offsets(), (3, 3));
    dom.set_range_text(t, "xyz", 1, 3, RangeMode::End).unwrap();
    assert_eq!(inside.offsets(), (1, 5));
    assert_eq!(boundary.offsets(), (4, 4));
    dom.set_selection_range(t, 1, 1).unwrap();
    dom.insert_text(t, "🌱").unwrap();
    assert_eq!(inside.offsets(), (1, 7));
    assert_eq!(boundary.offsets(), (6, 6));
    dom.set_value(t, "a🌱xyzbc").unwrap();
    assert_eq!(inside.offsets(), (1, 7));
    dom.set_value(t, "ab").unwrap();
    assert_eq!(inside.offsets(), (0, 0));
    assert!(inside.element().is_some());
}

#[test]
fn opaque_ranges_disconnect_on_connected_removal_and_input_type_change() {
    let (dom, d) = doc("<div id=p><input id=i value=abc></div>");
    let mut dom = dom.borrow_mut();
    let p = el(&dom, d, "p");
    let i = el(&dom, d, "i");
    let first = dom.create_value_range(i, 1, 3).unwrap();
    let second = dom.create_value_range(i, 0, 1).unwrap();
    first.disconnect();
    first.disconnect();
    assert_eq!(second.offsets(), (0, 1));
    dom.remove_node(p).unwrap();
    assert_eq!(second.element(), None);
    let detached = dom.create_value_range(i, 0, 3).unwrap();
    dom.remove_node(i).unwrap();
    let other = dom.create_document(DocumentKind::Html, "about:blank");
    dom.adopt_node(other, i).unwrap();
    assert_eq!(detached.offsets(), (0, 3));
    dom.set_attribute(i, "type", "search").unwrap();
    assert_eq!(detached.element(), Some(i));
    assert_eq!(detached.offsets(), (0, 0));
    dom.set_attribute(i, "type", "email").unwrap();
    assert_eq!(detached.element(), None);
    assert_eq!(dom.create_value_range(i, 0, 0).err().unwrap().kind(), Some(DomErrorKind::NotSupported));
}

#[test]
fn opaque_ranges_reset_only_when_the_relevant_value_changes() {
    let (dom, d) = doc("<textarea id=t>abc</textarea><input id=i value=abc>");
    let mut dom = dom.borrow_mut();
    let t = el(&dom, d, "t");
    let i = el(&dom, d, "i");
    let clean = dom.create_value_range(i, 1, 3).unwrap();
    dom.set_attribute(i, "value", "a").unwrap();
    assert_eq!(clean.offsets(), (0, 0));
    let clean = dom.create_value_range(t, 1, 3).unwrap();
    // textContent replaces all children even for the same text (a new text node, as Chrome), so
    // the clean textarea's value passes through the empty string: Chrome resets the selection
    // to 0,0 there (measured), and the ranges over the value go with it.
    dom.set_text_content(t, "abc").unwrap();
    assert_eq!(clean.offsets(), (0, 0));
    let clean = dom.create_value_range(t, 1, 3).unwrap();
    dom.set_text_content(t, "a").unwrap();
    assert_eq!(clean.offsets(), (0, 0));
    for control in [t, i] {
        dom.set_value(control, "xyz").unwrap();
        let dirty = dom.create_value_range(control, 1, 3).unwrap();
        dom.set_custom_validity(control, "retained").unwrap();
        dom.reset_control(control).unwrap();
        assert_eq!(dirty.offsets(), (0, 0));
        assert_eq!(dom.value(control).unwrap(), "a");
        assert!(!dom.control_state(control).unwrap().unwrap().custom_validity.as_deref().unwrap().is_empty());
    }
}

/// html/semantics/forms/the-input-element/type-change-state.html: the
/// value mode transitions of a type attribute change.
#[test]
fn input_type_change_moves_the_value_between_value_modes() {
    let (dom, d) = doc(r#"<input id=a><input id=b type=range><input id=c type=date><input id=e><input id=f type=hidden>"#);
    let mut dom = dom.borrow_mut();
    const INITIAL: &str = "  foo\rbar  ";
    // Value mode → default/default-on: the value goes to the value attribute.
    let a = el(&dom, d, "a");
    dom.set_value(a, INITIAL).unwrap();
    dom.set_attribute(a, "type", "checkbox").unwrap();
    assert_eq!(dom.value(a).unwrap(), "  foobar  ");
    assert_eq!(dom.get_attribute(a, "value").unwrap().as_deref(), Some("  foobar  "));
    // The value as sanitized by the old state.
    let b = el(&dom, d, "b");
    dom.set_value(b, INITIAL).unwrap();
    dom.set_attribute(b, "type", "hidden").unwrap();
    assert_eq!(dom.value(b).unwrap(), "50");
    // Value mode → filename: no value.
    let c = el(&dom, d, "c");
    dom.set_value(c, INITIAL).unwrap();
    dom.set_attribute(c, "type", "file").unwrap();
    assert_eq!(dom.value(c).unwrap(), "");
    // Free text → url: the new state's sanitization, cursor at the end.
    let e = el(&dom, d, "e");
    dom.set_value(e, INITIAL).unwrap();
    dom.set_selection_range(e, 2, 5).unwrap();
    dom.set_attribute(e, "type", "url").unwrap();
    assert_eq!(dom.value(e).unwrap(), "foobar");
    assert_eq!(dom.selection(e).unwrap(), (6, 6));
    // Text → search keeps value and selection.
    dom.set_attribute(e, "type", "search").unwrap();
    dom.set_selection_range(e, 1, 3).unwrap();
    dom.set_attribute(e, "type", "text").unwrap();
    assert_eq!(dom.value(e).unwrap(), "foobar");
    assert_eq!(dom.selection(e).unwrap(), (1, 3));
    // Default mode → value mode: the value attribute, not dirty.
    let f = el(&dom, d, "f");
    dom.set_attribute(f, "type", "text").unwrap();
    dom.set_value(f, "typed").unwrap();
    dom.set_attribute(f, "type", "hidden").unwrap();
    dom.set_value(f, "attr").unwrap();
    dom.set_attribute(f, "type", "text").unwrap();
    assert_eq!(dom.value(f).unwrap(), "attr");
    dom.set_attribute(f, "value", "later").unwrap();
    assert_eq!(dom.value(f).unwrap(), "later", "not dirty: follows the attribute");
}

#[test]
fn typed_number_with_a_trailing_dot_is_a_number() {
    let (dom, d) = doc(r#"<input id=n type=number>"#);
    let mut dom = dom.borrow_mut();
    let n = el(&dom, d, "n");
    // WPT the-input-element/number-constraint-validation.html: "1." typed is the value "1", no bad input.
    assert!(dom.insert_text(n, "1.").unwrap());
    assert_eq!(dom.value(n).unwrap(), "1");
    assert!(!dom.validity(n).unwrap().bad_input);
    // `.value = "1."` goes through the value sanitization algorithm: empty, and not bad input.
    dom.set_value(n, "1.").unwrap();
    assert_eq!(dom.value(n).unwrap(), "");
    assert!(!dom.validity(n).unwrap().bad_input);
    // `1.e` is not a number even typed.
    assert!(dom.insert_text(n, "1.e").unwrap());
    assert_eq!(dom.value(n).unwrap(), "");
    assert!(dom.validity(n).unwrap().bad_input);
}

#[test]
fn radios_inserted_together_keep_the_last_checked_one() {
    let (dom, d) = doc("<body></body>");
    let mut dom = dom.borrow_mut();
    let form = dom.create_element(d, "form").unwrap();
    pyro_dom::parse::set_inner_html(
        &mut dom,
        form,
        r#"<input type=radio name=g checked><input type=radio name=g checked>"#,
    )
    .unwrap();
    let kids: Vec<NodeId> = dom.children(form).unwrap().collect();
    assert_eq!(kids.len(), 2);
    assert!(!dom.checked(kids[0]).unwrap(), "the first radio is unchecked by the second");
    assert!(dom.checked(kids[1]).unwrap());
}

#[test]
fn a_clone_has_no_selection_direction_and_an_email_keeps_its_typed_spaces() {
    let (dom, d) = doc(r#"<input id=t value=foobar><input id=e type=email><input id=c type=color>"#);
    let mut dom = dom.borrow_mut();
    let t = el(&dom, d, "t");
    dom.set_selection_range(t, 1, 3).unwrap();
    dom.set_selection_direction(t, Some(true)).unwrap();
    let copy = dom.clone_node(t, false, None).unwrap();
    assert_eq!(dom.selection(copy).unwrap(), (0, 0));
    assert_eq!(dom.selection_direction(copy).unwrap(), None);
    // WPT the-input-element/email-set-value.html: select() covers the typed text, not the value.
    let e = el(&dom, d, "e");
    assert!(dom.insert_text(e, " foo@bar   ").unwrap());
    assert_eq!(dom.value(e).unwrap(), "foo@bar");
    assert_eq!(dom.edit_value(e).unwrap(), " foo@bar   ");
    // A system color keyword is a color (the-input-element/color.html).
    let c = el(&dom, d, "c");
    dom.set_value(c, "ActiveBorder").unwrap();
    assert_ne!(dom.value(c).unwrap(), "#000000");
    // focus({focusVisible: false}) on a text field turns its typed-text `:focus-visible` off.
    dom.set_focused(d, Some(t)).unwrap();
    assert!(dom.focus_visible(d));
    dom.set_focus_visible_off(d, t).unwrap();
    assert!(!dom.focus_visible(d));
}
