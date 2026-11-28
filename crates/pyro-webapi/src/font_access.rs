//! Local Font Access (`queryLocalFonts()`, `FontData`; https://wicg.github.io/local-font-access/): made
//! in JS (font_access.js) over the process's fonts, the ones layout uses (`pyro_canvas::fonts`): the
//! system's and those `serve --font` installed. `[SecureContext]`; gated by the `local-fonts`
//! permission and Permissions Policy feature.

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::navigator_extras::PermissionSetting;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpFontAccess",
    source: include_str!("font_access.js"),
    url: "pyro://internal/font_access.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "FontData", "queryLocalFonts");
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // check() -> what the document may do: see font_access.js.
    let check = s.function("check", |s, _, _| {
        let page = crate::target::page_of(s)?;
        if !page.is_fully_active() {
            return Ok(s.string("inactive"));
        }
        if !crate::permissions_policy::check_feature(s, &page, "local-fonts") {
            return Ok(s.string("policy"));
        }
        Ok(s.string(match crate::navigator_extras::permission_state(&page, "local-fonts") {
            PermissionSetting::Granted => "granted",
            PermissionSetting::Denied => "empty",
            // "Request permission to use": nobody is there to answer the prompt of a headless browser,
            // as in headless Chrome (which asks with or without a user gesture): it is dismissed, and the
            // list is empty.
            PermissionSetting::Prompt => "empty",
        }))
    })?;
    native.set_atom("check", check.value())?;
    // faces() -> JSON [[postscriptName, fullName, family, style], ...], by postscriptName.
    let faces = s.function("faces", |s, _, _| {
        let list: Vec<[&str; 4]> = pyro_canvas::fonts::local_fonts()
            .iter()
            .map(|f| [f.postscript_name.as_str(), f.full_name.as_str(), f.family.as_str(), f.style.as_str()])
            .collect();
        Ok(s.string(&serde_json::to_string(&list).map_err(|e| JsError::Type(e.to_string().into()))?))
    })?;
    native.set_atom("faces", faces.value())?;
    // sfnt(index) -> a Blob of the face `index` of faces() as a font file.
    let sfnt = s.function("sfnt", |s, _, a| {
        let index = a.get(0).to_number()? as usize;
        let font = pyro_canvas::fonts::local_fonts().get(index).ok_or_else(|| JsError::Type("no such font".into()))?;
        let bytes = font.sfnt().ok_or_else(|| JsError::Type("the font cannot be read".into()))?;
        crate::file::make_blob(s, bytes.into(), "application/octet-stream".into(), None)
    })?;
    native.set_atom("sfnt", sfnt.value())?;
    Ok(native)
}
