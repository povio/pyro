//! Web Preferences API (`navigator.preferences`, `PreferenceManager`, `PreferenceObject`).
//! https://wicg.github.io/web-preferences-api/

use std::rc::Rc;

use pyro_dom::media::{ColorScheme, ContrastPref, Viewport};
use pyro_js::{ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Scope, Value};

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;
use crate::target::{self, EventTarget, EventTargetData};
use crate::util::opt_dom_string;
use crate::window::{same_object, LivePage};

/// Which preference a `PreferenceObject` represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PreferenceKind {
    ColorScheme = 0,
    Contrast = 1,
    ReducedMotion = 2,
    ReducedTransparency = 3,
    ReducedData = 4,
}

impl PreferenceKind {
    fn valid_values(self) -> &'static [&'static str] {
        match self {
            Self::ColorScheme => &["light", "dark"],
            Self::Contrast => &["more", "less", "no-preference"],
            Self::ReducedMotion | Self::ReducedTransparency | Self::ReducedData => {
                &["reduce", "no-preference"]
            }
        }
    }

    fn base_value(self, base: &Viewport) -> &'static str {
        match self {
            Self::ColorScheme => match base.color_scheme {
                ColorScheme::Dark => "dark",
                _ => "light",
            },
            Self::Contrast => match base.contrast {
                ContrastPref::More => "more",
                ContrastPref::Less => "less",
                ContrastPref::Custom => "custom",
                ContrastPref::NoPreference => "no-preference",
            },
            Self::ReducedMotion => if base.reduced_motion { "reduce" } else { "no-preference" },
            Self::ReducedTransparency => {
                if base.reduced_transparency { "reduce" } else { "no-preference" }
            }
            Self::ReducedData => if base.reduced_data { "reduce" } else { "no-preference" },
        }
    }
}

/// Active per-page Web Preferences API overrides.
#[derive(Default, Clone)]
pub(crate) struct PreferenceOverrides {
    pub color_scheme: Option<ColorScheme>,
    pub contrast: Option<ContrastPref>,
    pub reduced_motion: Option<bool>,
    pub reduced_transparency: Option<bool>,
    pub reduced_data: Option<bool>,
    pub targets: [Option<pyro_dom::events::TargetKey>; 5],
}

impl PreferenceOverrides {
    pub(crate) fn apply_to(&self, viewport: &mut Viewport) {
        if let Some(cs) = self.color_scheme {
            viewport.color_scheme = cs;
        }
        if let Some(c) = self.contrast {
            viewport.contrast = c;
        }
        if let Some(rm) = self.reduced_motion {
            viewport.reduced_motion = rm;
        }
        if let Some(rt) = self.reduced_transparency {
            viewport.reduced_transparency = rt;
        }
        if let Some(rd) = self.reduced_data {
            viewport.reduced_data = rd;
        }
    }

    pub(crate) fn get_str(&self, kind: PreferenceKind) -> Option<&'static str> {
        match kind {
            PreferenceKind::ColorScheme => self.color_scheme.map(|cs| match cs {
                ColorScheme::Dark => "dark",
                _ => "light",
            }),
            PreferenceKind::Contrast => self.contrast.map(|c| match c {
                ContrastPref::More => "more",
                ContrastPref::Less => "less",
                ContrastPref::Custom => "custom",
                ContrastPref::NoPreference => "no-preference",
            }),
            PreferenceKind::ReducedMotion => {
                self.reduced_motion.map(|v| if v { "reduce" } else { "no-preference" })
            }
            PreferenceKind::ReducedTransparency => {
                self.reduced_transparency.map(|v| if v { "reduce" } else { "no-preference" })
            }
            PreferenceKind::ReducedData => {
                self.reduced_data.map(|v| if v { "reduce" } else { "no-preference" })
            }
        }
    }

    pub(crate) fn set_str(&mut self, kind: PreferenceKind, value: Option<&str>) -> bool {
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            match kind {
                PreferenceKind::ColorScheme => self.color_scheme = None,
                PreferenceKind::Contrast => self.contrast = None,
                PreferenceKind::ReducedMotion => self.reduced_motion = None,
                PreferenceKind::ReducedTransparency => self.reduced_transparency = None,
                PreferenceKind::ReducedData => self.reduced_data = None,
            }
            return true;
        };
        if !kind.valid_values().contains(&value) {
            return false;
        }
        match kind {
            PreferenceKind::ColorScheme => {
                self.color_scheme = Some(if value == "dark" {
                    ColorScheme::Dark
                } else {
                    ColorScheme::Light
                });
            }
            PreferenceKind::Contrast => {
                self.contrast = Some(match value {
                    "more" => ContrastPref::More,
                    "less" => ContrastPref::Less,
                    _ => ContrastPref::NoPreference,
                });
            }
            PreferenceKind::ReducedMotion => self.reduced_motion = Some(value == "reduce"),
            PreferenceKind::ReducedTransparency => {
                self.reduced_transparency = Some(value == "reduce");
            }
            PreferenceKind::ReducedData => self.reduced_data = Some(value == "reduce"),
        }
        true
    }
}

pub struct PreferenceObjectData {
    target: EventTargetData,
    kind: PreferenceKind,
}

pub struct PreferenceManager;
impl JsClass for PreferenceManager {
    const NAME: &'static str = "PreferenceManager";
    type Data = LivePage;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("colorScheme", |s, p| preference_object(s, &p.page(), PreferenceKind::ColorScheme));
        def.getter("contrast", |s, p| preference_object(s, &p.page(), PreferenceKind::Contrast));
        def.getter("reducedMotion", |s, p| preference_object(s, &p.page(), PreferenceKind::ReducedMotion));
        def.getter("reducedTransparency", |s, p| preference_object(s, &p.page(), PreferenceKind::ReducedTransparency));
        def.getter("reducedData", |s, p| preference_object(s, &p.page(), PreferenceKind::ReducedData));
    }
}

pub struct PreferenceObject;
impl JsClass for PreferenceObject {
    const NAME: &'static str = "PreferenceObject";
    type Data = PreferenceObjectData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &PreferenceObjectData| &d.target);
        def.getter("override", |s, d| {
            let page = &d.target.page;
            Ok(page
                .preference_overrides
                .borrow()
                .get_str(d.kind)
                .map_or_else(|| s.null(), |v| s.string(v)))
        });
        def.getter("value", |s, d| {
            let page = &d.target.page;
            let val = page
                .preference_overrides
                .borrow()
                .get_str(d.kind)
                .unwrap_or_else(|| d.kind.base_value(&page.base_viewport()));
            Ok(s.string(val))
        });
        def.getter("validValues", |s, d| {
            let page = &d.target.page;
            let key = IdentityKey(page.same_object_id() | (1 << 57), 110 + d.kind as u64);
            same_object(s, page, key, || {
                let values: Vec<Value<'_>> =
                    d.kind.valid_values().iter().map(|v| s.string(v)).collect();
                let arr = s.array(&values)?;
                if let Some(obj_ctor) = s.global().get_atom("Object")?.as_object() {
                    if let Some(freeze) = obj_ctor.get_atom("freeze")?.as_object() {
                        let _ = freeze.call(Some(obj_ctor), &[arr.value()]);
                    }
                }
                Ok(arr)
            })
        });
        def.accessor(
            "onchange",
            |s, d| target::event_handler(s, &d.target, "change"),
            |s, d, v| target::set_event_handler(s, &d.target, "change", v),
        );
        def.method("clearOverride", 0, |s, d, _a| {
            let page = d.target.page.clone();
            let target_key = d.target.key;
            let _ = page.preference_overrides.borrow_mut().set_str(d.kind, None);
            page.apply_preference_overrides();
            let weak_page = Rc::downgrade(&page);
            page.post_task(Box::new(move || {
                let Some(page) = weak_page.upgrade() else { return };
                fire_preference_change(&page, target_key);
            }));
            Ok(s.undefined())
        });
        def.promise_method("requestOverride", 1, |s, d, a| {
            let page = d.target.page.clone();
            let target_key = d.target.key;
            let kind = d.kind;
            let raw = opt_dom_string(a.get(0))?;
            if let Some(val) = raw.as_deref().filter(|v| !v.is_empty()) {
                if !kind.valid_values().contains(&val) {
                    return Err(JsError::dom(
                        "NotSupportedError",
                        format!("The value '{val}' is not supported for this preference."),
                    ));
                }
            }
            let deferred = s.deferred()?;
            let promise = deferred.promise.get(s);
            let realm = s.realm().downgrade();
            let weak_page = Rc::downgrade(&page);
            page.post_task(Box::new(move || {
                if let Some(page) = weak_page.upgrade() {
                    let _ = page.preference_overrides.borrow_mut().set_str(kind, raw.as_deref());
                    page.apply_preference_overrides();
                    fire_preference_change(&page, target_key);
                }
                let Some(realm) = realm.upgrade() else { return };
                let Ok(scope) = realm.scope() else { return };
                if !realm.is_disposed() {
                    let _ = deferred.resolve(&scope, scope.undefined());
                }
            }));
            Ok(promise)
        });
    }
}

fn fire_preference_change(page: &Rc<PageDom>, target_key: pyro_dom::events::TargetKey) {
    if page.is_disposed() {
        return;
    }
    let event = EventCore::trusted(page, EventInterface::Event, "change", false, false);
    target::fire(page, target_key, &event);
    for (mql_target, query, matches) in page.media_query_changes() {
        page.fire_media_query_change(mql_target, &query, matches);
    }
}

pub(crate) fn manager<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let key = IdentityKey(page.same_object_id() | (1 << 57), 100);
    same_object(s, page, key, || {
        s.wrap::<PreferenceManager>(LivePage(page.clone()), Some(key))
    })
}

fn preference_object<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    kind: PreferenceKind,
) -> JsResult<Value<'s>> {
    let target_key = {
        let mut overrides = page.preference_overrides.borrow_mut();
        let slot = &mut overrides.targets[kind as usize];
        *slot.get_or_insert_with(|| page.dom.borrow_mut().new_target_key())
    };
    let key = page.other_identity(match target_key {
        pyro_dom::events::TargetKey::Other(k) => k,
        pyro_dom::events::TargetKey::Node(_) => unreachable!(),
    });
    same_object(s, page, key, || {
        let data = PreferenceObjectData {
            target: EventTargetData::for_key(page.clone(), target_key),
            kind,
        };
        s.wrap::<PreferenceObject>(data, Some(key))
    })
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<PreferenceManager>();
    engine.register::<PreferenceObject>();
}
