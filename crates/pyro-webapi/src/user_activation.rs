//! `navigator.userActivation` (HTML § 6.4.4, the `UserActivation` interface): the window's
//! sticky and transient activation, read live from the page.

use std::rc::Rc;

use pyro_js::{ClassDef, IdentityKey, JsClass, JsResult, NoParent, Scope, Value};

use crate::page::PageDom;

pub enum UserActivationData {
    Live(Rc<PageDom>),
    Snapshot { is_active: bool, has_been_active: bool },
}

pub struct UserActivation;
impl JsClass for UserActivation {
    const NAME: &'static str = "UserActivation";
    type Data = UserActivationData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("hasBeenActive", |s, d| {
            let v = match d {
                UserActivationData::Live(p) => p.has_dom_sticky_activation(),
                UserActivationData::Snapshot { has_been_active, .. } => *has_been_active,
            };
            Ok(s.boolean(v))
        });
        def.getter("isActive", |s, d| {
            let v = match d {
                UserActivationData::Live(p) => p.has_transient_activation(),
                UserActivationData::Snapshot { is_active, .. } => *is_active,
            };
            Ok(s.boolean(v))
        });
    }
}

/// `navigator.userActivation`, [SameObject].
pub(crate) fn user_activation<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    // Slot 11 of the page's [SameObject] keys (window.rs uses 0, 1 and 3 to 10, indexeddb 2).
    let key = IdentityKey(page.id() | (1 << 57), 11);
    crate::window::same_object(s, page, key, || s.wrap::<UserActivation>(UserActivationData::Live(page.clone()), Some(key)))
}

/// A snapshot `UserActivation` for `MessageEvent.userActivation` (`postMessage(..., { includeUserActivation: true })`).
pub(crate) fn snapshot<'s>(s: &Scope<'s>, is_active: bool, has_been_active: bool) -> JsResult<Value<'s>> {
    Ok(s.wrap::<UserActivation>(UserActivationData::Snapshot { is_active, has_been_active }, None)?.value())
}
