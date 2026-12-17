//! Ordered form-url-encoded name/value pairs. Conversion happens before native
//! borrows; iteration reads one current pair at a time rather than snapshotting.
use crate::{target::page_of, util::{dom_string, with_str}};
use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Persistent, Scope, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
pub(crate) struct ParamsState {
    pub(crate) pairs: RefCell<Vec<(String, String)>>,
    pub(crate) url: RefCell<Option<url::Url>>,
    dirty: Cell<bool>,
    pairs_loaded: Cell<bool>,
}
#[derive(Clone, Default)]
pub struct ParamsData(pub(crate) Rc<ParamsState>);
impl ParamsData {
    fn from_pairs(pairs: Vec<(String, String)>) -> Self {
        Self(Rc::new(ParamsState {
            pairs: RefCell::new(pairs),
            url: RefCell::new(None),
            dirty: Cell::new(false),
            pairs_loaded: Cell::new(true),
        }))
    }
    pub(crate) fn from_url(url: url::Url) -> Self {
        Self(Rc::new(ParamsState {
            pairs: RefCell::new(Vec::new()),
            url: RefCell::new(Some(url)),
            dirty: Cell::new(false),
            pairs_loaded: Cell::new(false),
        }))
    }
    #[inline]
    pub(crate) fn ensure_pairs(&self) {
        if !self.0.pairs_loaded.get() {
            self.load_pairs_from_url();
        }
    }
    #[cold]
    fn load_pairs_from_url(&self) {
        self.0.pairs_loaded.set(true);
        if let Some(url) = self.0.url.borrow().as_ref() {
            let pairs = url.query_pairs().into_owned().collect();
            *self.0.pairs.borrow_mut() = pairs;
        }
    }
    pub(crate) fn refresh_pairs(&self) {
        self.0.dirty.set(false);
        self.0.pairs_loaded.set(false);
        self.0.pairs.borrow_mut().clear();
    }
    pub(crate) fn flush_url(&self) {
        if !self.0.dirty.replace(false) {
            return;
        }
        if let Some(url) = self.0.url.borrow_mut().as_mut() {
            let query = self.serialize();
            url.set_query((!query.is_empty()).then_some(&query));
        }
    }
    fn update_url(&self) {
        if self.0.url.borrow().is_some() {
            self.0.dirty.set(true);
        }
    }
    pub(crate) fn serialize(&self) -> String {
        self.ensure_pairs();
        url::form_urlencoded::Serializer::new(String::new()).extend_pairs(self.0.pairs.borrow().iter()).finish()
    }
}
pub struct URLSearchParams;
impl JsClass for URLSearchParams {
    const NAME: &'static str = "URLSearchParams";
    type Data = ParamsData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, args| {
            let arg0 = args.get(0);
            if arg0.is_undefined() {
                return s.wrap_new::<Self>(ParamsData::from_pairs(Vec::new()), nt, None);
            }
            if arg0.is_string() {
                let pairs = with_str(arg0, |text| {
                    Ok(url::form_urlencoded::parse(text.strip_prefix('?').unwrap_or(text).as_bytes())
                        .into_owned()
                        .collect())
                })?;
                return s.wrap_new::<Self>(ParamsData::from_pairs(pairs), nt, None);
            }
            let converted = helper(s, "fill")?.as_object().unwrap().call(None, &[arg0])?;
            let converted_root = Persistent::new(s, converted);
            let converted = converted_root.get(s);
            let pairs = if let Some(array) = converted.as_object() {
                let len = array.get_atom("length")?.to_number()? as u32;
                let mut pairs = Vec::with_capacity(len as usize);
                for i in 0..len {
                    let pair = array.get_index(i)?.as_object().unwrap();
                    pairs.push((pair.get_index(0)?.to_string()?, pair.get_index(1)?.to_string()?));
                }
                pairs
            } else {
                let text = converted.to_string()?;
                url::form_urlencoded::parse(text.strip_prefix('?').unwrap_or(&text).as_bytes()).into_owned().collect()
            };
            s.wrap_new::<Self>(ParamsData::from_pairs(pairs), nt, None)
        });
        def.getter("size", |s, data| {
            data.ensure_pairs();
            Ok(s.number(data.0.pairs.borrow().len() as f64))
        });
        def.method("append", 2, |s, data, args| {
            args.require(2, "URLSearchParams.append")?;
            let name = dom_string(args.get(0))?;
            let value = dom_string(args.get(1))?;
            data.ensure_pairs();
            data.0.pairs.borrow_mut().push((name, value));
            data.update_url();
            Ok(s.undefined())
        });
        def.method("set", 2, |s, data, args| {
            args.require(2, "URLSearchParams.set")?;
            let name = dom_string(args.get(0))?;
            let value = dom_string(args.get(1))?;
            data.ensure_pairs();
            let mut value = Some(value);
            let mut pairs = data.0.pairs.borrow_mut();
            pairs.retain_mut(|(n, v)| {
                if *n != name {
                    return true;
                }
                if let Some(value) = value.take() {
                    *v = value;
                    true
                } else {
                    false
                }
            });
            if let Some(value) = value {
                pairs.push((name, value));
            }
            drop(pairs);
            data.update_url();
            Ok(s.undefined())
        });
        def.method("delete", 1, |s, data, args| {
            args.require(1, "URLSearchParams.delete")?;
            let arg1 = args.get(1);
            if arg1.is_undefined() {
                with_str(args.get(0), |name| {
                    data.ensure_pairs();
                    data.0.pairs.borrow_mut().retain(|(n, _)| n != name);
                    data.update_url();
                    Ok(s.undefined())
                })
            } else {
                let name = dom_string(args.get(0))?;
                let value = dom_string(arg1)?;
                data.ensure_pairs();
                data.0.pairs.borrow_mut().retain(|(n, v)| *n != name || *v != value);
                data.update_url();
                Ok(s.undefined())
            }
        });
        def.pure_method("has", 1, |s, data, args| {
            args.require(1, "URLSearchParams.has")?;
            let arg1 = args.get(1);
            if arg1.is_undefined() {
                with_str(args.get(0), |name| {
                    data.ensure_pairs();
                    Ok(s.boolean(data.0.pairs.borrow().iter().any(|(n, _)| n == name)))
                })
            } else {
                let name = dom_string(args.get(0))?;
                let value = dom_string(arg1)?;
                data.ensure_pairs();
                Ok(s.boolean(data.0.pairs.borrow().iter().any(|(n, v)| *n == name && *v == value)))
            }
        });
        def.pure_method("get", 1, |s, data, args| {
            args.require(1, "URLSearchParams.get")?;
            with_str(args.get(0), |name| {
                data.ensure_pairs();
                Ok(data.0.pairs.borrow().iter().find(|(n, _)| n == name).map_or(s.null(), |(_, v)| s.string(v)))
            })
        });
        def.pure_method("getAll", 1, |s, data, args| {
            args.require(1, "URLSearchParams.getAll")?;
            with_str(args.get(0), |name| {
                data.ensure_pairs();
                let mut values = pyro_js::RootedVec::new();
                for (_, value) in data.0.pairs.borrow().iter().filter(|(n, _)| n == name) {
                    values.push(s, s.string(value));
                }
                Ok(s.array(&values.iter(s).collect::<Vec<_>>())?.value())
            })
        });
        def.method("sort", 0, |s, data, _| {
            data.ensure_pairs();
            // Stable order by UTF-16 code units, including supplementary names.
            data.0.pairs.borrow_mut().sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            data.update_url();
            Ok(s.undefined())
        });
        def.pure_method("toString", 0, |s, data, _| Ok(s.string(&data.serialize())));
        def.method("entries", 0, |s, data, _| iterator(s, data, IterKind::Entries));
        def.method("keys", 0, |s, data, _| iterator(s, data, IterKind::Keys));
        def.method("values", 0, |s, data, _| iterator(s, data, IterKind::Values));
    }
}
enum IterKind {
    Entries,
    Keys,
    Values,
}
pub struct IteratorData {
    list: Rc<ParamsState>,
    index: Cell<usize>,
    done: Cell<bool>,
    kind: IterKind,
}
pub(crate) struct ParamsIterator;
impl JsClass for ParamsIterator {
    const NAME: &'static str = "URLSearchParams Iterator";
    type Data = IteratorData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        // No global name; `install` gives the prototype its iterator shape.
        def.not_exposed();
        def.method("next", 0, |s, data, _| {
            if !data.done.get() && !data.list.pairs_loaded.get() {
                ParamsData(data.list.clone()).ensure_pairs();
            }
            let out = s.object();
            let (value, done) = if data.done.get() {
                (s.undefined(), true)
            } else {
                let pairs = data.list.pairs.borrow();
                match pairs.get(data.index.get()) {
                    Some((name, value)) => {
                        data.index.set(data.index.get() + 1);
                        let v = match data.kind {
                            IterKind::Keys => s.string(name),
                            IterKind::Values => s.string(value),
                            IterKind::Entries => {
                                let k = s.string(name);
                                let v = s.string(value);
                                s.array(&[k, v])?.value()
                            }
                        };
                        (v, false)
                    }
                    None => {
                        data.done.set(true);
                        (s.undefined(), true)
                    }
                }
            };
            out.set_atom("value", value)?;
            out.set_atom("done", s.boolean(done))?;
            Ok(out.value())
        });
    }
}
fn iterator<'s>(s: &Scope<'s>, data: &ParamsData, kind: IterKind) -> JsResult<Value<'s>> {
    Ok(s.wrap::<ParamsIterator>(
        IteratorData { list: data.0.clone(), index: Cell::new(0), done: Cell::new(false), kind },
        None,
    )?
    .value())
}
fn ensure_installed<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Object<'s>> {
    if let Some(parts) = s.kept_value("url_params_parts").and_then(|v| v.as_object()) {
        return Ok(parts);
    }
    let factory = s
        .kept_value("url_params_factory")
        .and_then(|v| v.as_object())
        .ok_or(JsError::ContextDestroyed)?;
    let convert = s.function("usvString", |s, _, args| Ok(s.string(&dom_string(args.get(0))?)))?;
    let parts_val = factory.call(None, &[convert.value()])?;
    let parts = parts_val.as_object().expect("URLSearchParams helpers");
    let helper = parts.get_index(0)?;
    page_of(s)?.url_params_helpers.borrow_mut().insert(s.realm_id(), Persistent::new(s, helper));
    s.keep_value("url_params_parts", parts_val);
    Ok(parts)
}

fn helper<'s>(s: &Scope<'s>, name: &str) -> JsResult<Value<'s>> {
    let page = page_of(s)?;
    let cached = page.url_params_helpers.borrow().get(&s.realm_id()).cloned();
    if let Some(helpers) = cached {
        return helpers.get(s).as_object().unwrap().get(name);
    }
    let parts = ensure_installed(s)?;
    parts.get_index(0)?.as_object().unwrap().get(name)
}

/// `factory` is install.js `urlSearchParams`: given the native USVString
/// conversion, [helpers, the steps completing URLSearchParams.prototype and
/// the iterator prototype once their members are installed], deferred until first use.
pub(crate) fn install(s: &Scope<'_>, factory: pyro_js::Value<'_>) -> JsResult<()> {
    s.keep_value("url_params_factory", factory);
    s.after_populate::<URLSearchParams>(s.function("uspPop", |s, _, a| {
        let parts = ensure_installed(s)?;
        parts.get_index(1)?.as_object().expect("URLSearchParams hook").call(None, &[a.get(0)])?;
        Ok(s.undefined())
    })?)?;
    s.after_populate::<ParamsIterator>(s.function("uspIterPop", |s, _, a| {
        let parts = ensure_installed(s)?;
        parts.get_index(2)?.as_object().expect("URLSearchParams iterator hook").call(None, &[a.get(0)])?;
        Ok(s.undefined())
    })?)
}
