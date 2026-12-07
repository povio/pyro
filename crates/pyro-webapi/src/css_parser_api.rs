//! CSS Parser API: `CSSParserRule` / `CSSParserValue` class hierarchy and `CSS.parse*` methods.

use std::rc::Rc;

use pyro_js::{JsResult, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::page::PageDom;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpCssParserApi",
    source: include_str!("css_parser_api.js"),
    url: "pyro://internal/css_parser_api.js",
    natives: None,
};

/// Defines the CSS Parser API interfaces on a window global.
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    crate::lazy_module::lazy_globals!(
        def,
        MODULE,
        "CSSParserRule",
        "CSSParserAtRule",
        "CSSParserQualifiedRule",
        "CSSParserDeclaration",
        "CSSParserValue",
        "CSSParserBlock",
        "CSSParserFunction",
    );
}

/// Adds the `CSS.parse*` methods to a realm's `CSS` namespace object.
pub(crate) fn add_methods(s: &Scope<'_>, page: &Rc<PageDom>, css: Value<'_>) -> JsResult<()> {
    MODULE.helper(s, page, "addMethods", &[css])?;
    Ok(())
}
