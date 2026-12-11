//! Audio Session API (`navigator.audioSession`, `AudioSession`: https://w3c.github.io/audio-session/).

use std::cell::Cell;
use std::rc::Rc;

use pyro_js::{ClassDef, IdentityKey, JsClass, JsResult, Scope, Value};

use crate::page::PageDom;
use crate::target::{event_handler, set_event_handler, EventTarget, EventTargetData};

const VALID_TYPES: &[&str] = &[
    "auto",
    "playback",
    "transient",
    "transient-solo",
    "ambient",
    "play-and-record",
];

pub struct AudioSessionData {
    target: EventTargetData,
    kind: Cell<&'static str>,
}

pub struct AudioSession;
impl JsClass for AudioSession {
    const NAME: &'static str = "AudioSession";
    type Data = AudioSessionData;
    type Parent = EventTarget;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &AudioSessionData| &d.target);
        def.accessor(
            "type",
            |s, d| Ok(s.string(d.kind.get())),
            |_, d, v| {
                let s = crate::util::dom_string(v)?;
                if let Some(&valid) = VALID_TYPES.iter().find(|&&t| t == s) {
                    d.kind.set(valid);
                }
                Ok(())
            },
        );
        def.getter("state", |s, _| Ok(s.string("inactive")));
        def.accessor(
            "onstatechange",
            |s, d| event_handler(s, &d.target, "statechange"),
            |s, d, v| set_event_handler(s, &d.target, "statechange", v),
        );
    }
}

/// `navigator.audioSession`, `[SameObject]`.
pub(crate) fn audio_session<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let key = IdentityKey(page.id() | (1 << 57), 100);
    crate::window::same_object(s, page, key, || {
        s.wrap::<AudioSession>(
            AudioSessionData {
                target: EventTargetData::new(page),
                kind: Cell::new("auto"),
            },
            Some(key),
        )
    })
}
