//! Gamepad API (https://w3c.github.io/gamepad/) and Gamepad Extensions
//! (https://w3c.github.io/gamepad/extensions.html) interfaces. Headless pyro has no connected
//! physical controllers, so `navigator.getGamepads()` returns an empty list once the permissions
//! policy check passes; these classes provide the WebIDL surface (`Gamepad`, `GamepadButton`,
//! `GamepadHapticActuator`, `GamepadPose`) and prototype checks.

use pyro_js::{ClassDef, Engine, JsClass, JsError, JsResult, NoParent, Scope, Value};

fn freeze_array<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    let arr = s.array(&[])?;
    let freeze = s
        .global()
        .get_atom("Object")?
        .as_object()
        .and_then(|o| o.get_atom("freeze").ok())
        .and_then(|f| f.as_object());
    if let Some(freeze) = freeze {
        freeze.call(None, &[arr.value()])
    } else {
        Ok(arr.value())
    }
}

pub struct Gamepad;
impl JsClass for Gamepad {
    const NAME: &'static str = "Gamepad";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("id", |s, _| Ok(s.string("")));
        def.getter("index", |s, _| Ok(s.number(0.0)));
        def.getter("connected", |s, _| Ok(s.boolean(false)));
        def.getter("timestamp", |s, _| Ok(s.number(0.0)));
        def.getter("mapping", |s, _| Ok(s.string("")));
        def.getter("axes", |s, _| freeze_array(s));
        def.getter("buttons", |s, _| freeze_array(s));
        def.getter("touches", |s, _| freeze_array(s));
        def.getter("vibrationActuator", |s, _| {
            Ok(s.wrap::<GamepadHapticActuator>((), None)?.value())
        });
        def.getter("hand", |s, _| Ok(s.string("")));
        def.getter("hapticActuators", |s, _| freeze_array(s));
        def.getter("pose", |s, _| Ok(s.null()));
    }
}

pub struct GamepadButton;
impl JsClass for GamepadButton {
    const NAME: &'static str = "GamepadButton";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("pressed", |s, _| Ok(s.boolean(false)));
        def.getter("touched", |s, _| Ok(s.boolean(false)));
        def.getter("value", |s, _| Ok(s.number(0.0)));
    }
}

pub struct GamepadHapticActuator;
impl JsClass for GamepadHapticActuator {
    const NAME: &'static str = "GamepadHapticActuator";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("effects", |s, _| freeze_array(s));
        def.promise_method("playEffect", 1, |s, _, a| {
            if a.len() < 1 {
                return Err(JsError::Type(
                    "Failed to execute 'playEffect' on 'GamepadHapticActuator': 1 argument required, but only 0 present."
                        .into(),
                ));
            }
            let kind = a.get(0).to_string()?;
            if !matches!(kind.as_str(), "dual-rumble" | "trigger-rumble") {
                return Err(JsError::Type(format!(
                    "Failed to execute 'playEffect' on 'GamepadHapticActuator': The provided value '{kind}' is not a valid enum value of type GamepadHapticEffectType."
                ).into()));
            }
            Ok(s.string("complete"))
        });
        def.promise_method("reset", 0, |s, _, _| Ok(s.string("complete")));
        def.promise_method("pulse", 2, |s, _, a| {
            if a.len() < 2 {
                return Err(JsError::Type(format!(
                    "Failed to execute 'pulse' on 'GamepadHapticActuator': 2 arguments required, but only {} present.",
                    a.len()
                ).into()));
            }
            let _value = a.get(0).to_number()?;
            let _duration = a.get(1).to_number()?;
            Ok(s.boolean(false))
        });
    }
}

pub struct GamepadPose;
impl JsClass for GamepadPose {
    const NAME: &'static str = "GamepadPose";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("hasOrientation", |s, _| Ok(s.boolean(false)));
        def.getter("hasPosition", |s, _| Ok(s.boolean(false)));
        def.getter("position", |s, _| Ok(s.null()));
        def.getter("linearVelocity", |s, _| Ok(s.null()));
        def.getter("linearAcceleration", |s, _| Ok(s.null()));
        def.getter("orientation", |s, _| Ok(s.null()));
        def.getter("angularVelocity", |s, _| Ok(s.null()));
        def.getter("angularAcceleration", |s, _| Ok(s.null()));
    }
}

pub(crate) fn register(engine: &Engine) {
    engine.register::<Gamepad>();
    engine.register::<GamepadButton>();
    engine.register::<GamepadHapticActuator>();
    engine.register::<GamepadPose>();
}
