//! Web Share API (`navigator.canShare()` and `navigator.share()`: https://w3c.github.io/web-share/).

use std::cell::RefCell;
use std::rc::Weak;

use pyro_js::{Args, JsError, JsResult, Scope, Value};
use rustc_hash::FxHashMap;

use crate::page::PageDom;

thread_local! {
    static SHARE_IN_FLIGHT: RefCell<FxHashMap<u64, Weak<PageDom>>> = RefCell::new(FxHashMap::default());
}

fn is_in_flight(page: &PageDom) -> bool {
    SHARE_IN_FLIGHT.with(|m| {
        let mut map = m.borrow_mut();
        map.retain(|_, w| w.upgrade().is_some_and(|p| !p.is_disposed()));
        map.contains_key(&page.id())
    })
}

fn set_in_flight(page: &std::rc::Rc<PageDom>, active: bool) {
    SHARE_IN_FLIGHT.with(|m| {
        let mut map = m.borrow_mut();
        map.retain(|_, w| w.upgrade().is_some_and(|p| !p.is_disposed()));
        if active {
            map.insert(page.id(), std::rc::Rc::downgrade(page));
        } else {
            map.remove(&page.id());
        }
    });
}

struct ParsedShareData {
    non_empty: bool,
    url_valid: bool,
}

fn parse_share_data(s: &Scope<'_>, page: &PageDom, val: Value<'_>, what: &str) -> JsResult<ParsedShareData> {
    if val.is_undefined() || val.is_null() {
        return Ok(ParsedShareData { non_empty: false, url_valid: true });
    }
    let Some(obj) = val.as_object() else {
        return Err(JsError::Type(format!("{what}: Failed to convert value to 'ShareData'.").into()));
    };

    let mut non_empty = false;
    let files_val = obj.get_atom("files")?;
    if !files_val.is_undefined() {
        let files = s.convert_sequence(files_val, what, |s, item| {
            if s.unwrap::<crate::file::File>(item).is_none() {
                return Err(JsError::Type("Failed to convert value to 'File'.".into()));
            }
            Ok(())
        })?;
        if !files.is_empty() {
            non_empty = true;
        }
    }

    let text_val = obj.get_atom("text")?;
    if !text_val.is_undefined() {
        let _ = crate::util::dom_string(text_val)?;
        non_empty = true;
    }

    let title_val = obj.get_atom("title")?;
    if !title_val.is_undefined() {
        let _ = crate::util::dom_string(title_val)?;
        non_empty = true;
    }

    let mut url_valid = true;
    let url_val = obj.get_atom("url")?;
    if !url_val.is_undefined() {
        let raw = crate::util::dom_string(url_val)?;
        non_empty = true;
        let resolved = crate::html::resolve_url(&page.dom.borrow(), page.document(), &raw);
        url_valid = pyro_net::Url::parse(&resolved)
            .ok()
            .is_some_and(|u| matches!(u.scheme(), "http" | "https"));
    }

    Ok(ParsedShareData { non_empty, url_valid })
}

/// `navigator.canShare(data = {})`
pub(crate) fn can_share<'s>(s: &Scope<'s>, page: &PageDom, a: &Args<'s>) -> JsResult<Value<'s>> {
    let data = parse_share_data(s, page, a.get(0), "Failed to execute 'canShare' on 'Navigator'")?;
    if !page.is_fully_active() || !crate::permissions_policy::feature_allowed(page, "web-share") {
        return Ok(s.boolean(false));
    }
    Ok(s.boolean(data.non_empty && data.url_valid))
}

/// `navigator.share(data = {})`
pub(crate) fn share<'s>(s: &Scope<'s>, page: &std::rc::Rc<PageDom>, a: &Args<'s>) -> JsResult<Value<'s>> {
    let data = parse_share_data(s, page, a.get(0), "Failed to execute 'share' on 'Navigator'")?;
    if !page.is_fully_active() {
        return Err(JsError::dom("InvalidStateError", "The document is not fully active."));
    }
    if !crate::permissions_policy::check_feature(s, page, "web-share") {
        return Err(JsError::dom(
            "NotAllowedError",
            "Access to the feature 'web-share' is disallowed by permissions policy.",
        ));
    }
    if is_in_flight(page) {
        return Err(JsError::dom("InvalidStateError", "An earlier share has not yet completed."));
    }
    if !page.has_transient_activation() {
        return Err(JsError::dom(
            "NotAllowedError",
            "Must be handling a user gesture to perform a share request.",
        ));
    }
    page.consume_transient_activation();
    if !data.non_empty {
        return Err(JsError::Type("No known share data fields supplied. If using only new fields (other than title, text and url), you must feature-detect them first.".into()));
    }
    if !data.url_valid {
        return Err(JsError::Type("Invalid URL".into()));
    }

    set_in_flight(page, true);
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    let weak = std::rc::Rc::downgrade(page);
    let realm = s.realm().downgrade();
    page.post_task(Box::new(move || {
        if let Some(page) = weak.upgrade() {
            set_in_flight(&page, false);
        }
        if let Some(realm) = realm.upgrade() {
            if let Ok(s) = realm.scope() {
                let _ = deferred.resolve(&s, s.undefined());
            }
        }
    }));
    Ok(promise)
}
