//! Native Rust `DOMRectReadOnly` and `DOMRect` (`Geometry Interfaces Module Level 1`).
//!
//! Constructed directly via [`Scope::wrap_fresh`] from layout hot paths
//! (`getBoundingClientRect`, `getClientRects`, `Range`, `IntersectionObserver`,
//! `ResizeObserver`, perf entries) with zero JS VM re-entry and zero
//! `LazyModule` initialization.

use std::cell::Cell;

use pyro_js::{Args, ClassDef, GetterResult, JsClass, JsError, JsResult, NoParent, Object, Scope, Value};

#[derive(Clone, Debug)]
pub struct DomRectData {
    pub x: Cell<f64>,
    pub y: Cell<f64>,
    pub width: Cell<f64>,
    pub height: Cell<f64>,
}

impl DomRectData {
    #[inline]
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x: Cell::new(x), y: Cell::new(y), width: Cell::new(width), height: Cell::new(height) }
    }

    #[inline]
    pub fn from_rect(r: pyro_dom::layout::Rect) -> Self {
        Self::new(r.x, r.y, r.width, r.height)
    }

    #[inline]
    pub fn left(&self) -> f64 {
        js_min(self.x.get(), self.x.get() + self.width.get())
    }

    #[inline]
    pub fn right(&self) -> f64 {
        js_max(self.x.get(), self.x.get() + self.width.get())
    }

    #[inline]
    pub fn top(&self) -> f64 {
        js_min(self.y.get(), self.y.get() + self.height.get())
    }

    #[inline]
    pub fn bottom(&self) -> f64 {
        js_max(self.y.get(), self.y.get() + self.height.get())
    }

    #[inline]
    pub fn parts(&self) -> [f64; 4] {
        [self.x.get(), self.y.get(), self.width.get(), self.height.get()]
    }
}

/// IEEE 754 `Math.min` (returns `NaN` if either operand is `NaN`, unlike `f64::min`).
#[inline]
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

/// IEEE 754 `Math.max` (returns `NaN` if either operand is `NaN`, unlike `f64::max`).
#[inline]
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

fn arg_number_or_zero(args: &Args<'_>, idx: usize) -> JsResult<f64> {
    let v = args.get(idx);
    if v.is_undefined() {
        Ok(0.0)
    } else {
        v.to_number()
    }
}

fn dict_number_or_zero(obj: Object<'_>, key: &'static str) -> JsResult<f64> {
    let v = obj.get_atom(key)?;
    if v.is_undefined() {
        Ok(0.0)
    } else {
        v.to_number()
    }
}

fn parse_ctor_args(args: &Args<'_>) -> JsResult<DomRectData> {
    Ok(DomRectData::new(
        arg_number_or_zero(args, 0)?,
        arg_number_or_zero(args, 1)?,
        arg_number_or_zero(args, 2)?,
        arg_number_or_zero(args, 3)?,
    ))
}

fn parse_from_rect(args: &Args<'_>) -> JsResult<DomRectData> {
    let other = args.get(0);
    if other.is_undefined() || other.is_null() {
        return Ok(DomRectData::new(0.0, 0.0, 0.0, 0.0));
    }
    let Some(obj) = other.as_object() else {
        return Err(JsError::Type("The provided value is not of type 'DOMRectInit'.".into()));
    };
    Ok(DomRectData::new(
        dict_number_or_zero(obj, "x")?,
        dict_number_or_zero(obj, "y")?,
        dict_number_or_zero(obj, "width")?,
        dict_number_or_zero(obj, "height")?,
    ))
}

pub struct DomRectReadOnly;

impl JsClass for DomRectReadOnly {
    const NAME: &'static str = "DOMRectReadOnly";
    type Data = DomRectData;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, args| {
            let data = parse_ctor_args(&args)?;
            s.wrap_new::<Self>(data, nt, None)
        });
        def.static_method("fromRect", 0, |s, args| {
            let data = parse_from_rect(&args)?;
            Ok(s.wrap_fresh::<Self>(data, None)?.value())
        });
        def.pure_getter_typed("x", GetterResult::Number, |s, d| Ok(s.number(d.x.get())));
        def.pure_getter_typed("y", GetterResult::Number, |s, d| Ok(s.number(d.y.get())));
        def.pure_getter_typed("width", GetterResult::Number, |s, d| Ok(s.number(d.width.get())));
        def.pure_getter_typed("height", GetterResult::Number, |s, d| Ok(s.number(d.height.get())));
        def.pure_getter_typed("top", GetterResult::Number, |s, d| Ok(s.number(d.top())));
        def.pure_getter_typed("right", GetterResult::Number, |s, d| Ok(s.number(d.right())));
        def.pure_getter_typed("bottom", GetterResult::Number, |s, d| Ok(s.number(d.bottom())));
        def.pure_getter_typed("left", GetterResult::Number, |s, d| Ok(s.number(d.left())));
        def.current_realm_method("toJSON", 0, |s, d, _args| {
            let o = s.object();
            o.set_atom("x", s.number(d.x.get()))?;
            o.set_atom("y", s.number(d.y.get()))?;
            o.set_atom("width", s.number(d.width.get()))?;
            o.set_atom("height", s.number(d.height.get()))?;
            o.set_atom("top", s.number(d.top()))?;
            o.set_atom("right", s.number(d.right()))?;
            o.set_atom("bottom", s.number(d.bottom()))?;
            o.set_atom("left", s.number(d.left()))?;
            Ok(o.value())
        });
    }
}

pub struct DomRect;

impl JsClass for DomRect {
    const NAME: &'static str = "DOMRect";
    type Data = DomRectData;
    type Parent = DomRectReadOnly;

    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, args| {
            let data = parse_ctor_args(&args)?;
            s.wrap_new::<Self>(data, nt, None)
        });
        def.static_method("fromRect", 0, |s, args| {
            let data = parse_from_rect(&args)?;
            Ok(s.wrap_fresh::<Self>(data, None)?.value())
        });
        def.pure_accessor_typed(
            "x",
            GetterResult::Number,
            |s, d| Ok(s.number(d.x.get())),
            |_, d, v| {
                d.x.set(v.to_number()?);
                Ok(())
            },
        );
        def.pure_accessor_typed(
            "y",
            GetterResult::Number,
            |s, d| Ok(s.number(d.y.get())),
            |_, d, v| {
                d.y.set(v.to_number()?);
                Ok(())
            },
        );
        def.pure_accessor_typed(
            "width",
            GetterResult::Number,
            |s, d| Ok(s.number(d.width.get())),
            |_, d, v| {
                d.width.set(v.to_number()?);
                Ok(())
            },
        );
        def.pure_accessor_typed(
            "height",
            GetterResult::Number,
            |s, d| Ok(s.number(d.height.get())),
            |_, d, v| {
                d.height.set(v.to_number()?);
                Ok(())
            },
        );
    }
}

/// Fast native `DOMRect` / `DOMRectReadOnly` construction (zero JS VM re-entry).
#[inline]
pub(crate) fn rect_value<'s>(s: &Scope<'s>, readonly: bool, rect: pyro_dom::layout::Rect) -> JsResult<Value<'s>> {
    let data = DomRectData::from_rect(rect);
    if readonly {
        Ok(s.wrap_fresh::<DomRectReadOnly>(data, None)?.value())
    } else {
        Ok(s.wrap_fresh::<DomRect>(data, None)?.value())
    }
}

/// Returns `Some(("DOMRect" | "DOMRectReadOnly", [x, y, width, height]))` when
/// `value` is a native `DOMRect` or `DOMRectReadOnly` (for `structuredClone`).
pub(crate) fn rect_parts<'s>(s: &Scope<'s>, value: Value<'s>) -> Option<(&'static str, [f64; 4])> {
    if let Some(d) = s.unwrap::<DomRect>(value) {
        return Some(("DOMRect", d.parts()));
    }
    if let Some(d) = s.unwrap::<DomRectReadOnly>(value) {
        return Some(("DOMRectReadOnly", d.parts()));
    }
    None
}

/// Constructs a native `DOMRect` or `DOMRectReadOnly` from structured-clone
/// parts (`kind`, `[x, y, width, height]`), returning `Ok(None)` for other
/// geometry types (`DOMPoint`, `DOMQuad`, `DOMMatrix`).
pub(crate) fn rect_from_parts<'s>(s: &Scope<'s>, kind: &str, values: Value<'s>) -> JsResult<Option<Value<'s>>> {
    let readonly = match kind {
        "DOMRect" => false,
        "DOMRectReadOnly" => true,
        _ => return Ok(None),
    };
    let Some(arr) = values.as_object() else {
        return Err(JsError::dom("DataCloneError", "Malformed DOMRect"));
    };
    let data = DomRectData::new(
        arr.get_index(0)?.to_number()?,
        arr.get_index(1)?.to_number()?,
        arr.get_index(2)?.to_number()?,
        arr.get_index(3)?.to_number()?,
    );
    Ok(Some(if readonly {
        s.wrap_fresh::<DomRectReadOnly>(data, None)?.value()
    } else {
        s.wrap_fresh::<DomRect>(data, None)?.value()
    }))
}
