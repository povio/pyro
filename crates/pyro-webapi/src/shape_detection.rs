//! Shape Detection API (`FaceDetector`, `BarcodeDetector`, `TextDetector`) for secure windows and workers.

use pyro_js::{ClassDef, JsClass, JsResult, Object, Scope};

use crate::lazy_module::LazyModule;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpShapeDetection",
    source: include_str!("shape_detection.js"),
    url: "pyro://internal/shape_detection.js",
    natives: Some(natives),
};

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let inspect = s.function("inspectSource", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let what = a.get(1).to_string()?;
        let ok = crate::canvas::inspect_image_bitmap_source(s, &page, a.get(0), &what)?;
        Ok(s.boolean(ok))
    })?;
    native.set_atom("inspectSource", inspect.value())?;
    Ok(native)
}

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    macro_rules! secure_interface {
        ($($name:literal),+) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let page = WindowHost::page(w);
                    if !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    MODULE.global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, WindowHost::page(w), $name, value),
            );
        )+};
    }
    secure_interface!("FaceDetector", "BarcodeDetector", "TextDetector");
}
