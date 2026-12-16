//! Thin bridge from `pyro-webapi` to `pyro-webapi-crypto`, attaching the
//! page/realm-aware natives (`foreignKey`, `rejectOnTask`, `publicOf`) and
//! keeping the per-thread `public_key` worker queue local to `pyro-webapi`.

use crypto_bigint::zeroize::Zeroizing;
use pyro_js::{JsResult, Object, Scope};

pub(crate) use pyro_webapi_crypto::{
    clone_bytes, dbsc, key_handle, material_handle, operation_error, public_material, rsa_certificate_key,
    rsa_certificate_sign, shared_material,
};

pub(crate) mod public_key;

pub(crate) fn register(engine: &pyro_js::Engine) {
    pyro_webapi_crypto::register(
        engine,
        pyro_webapi_crypto::BufferHost {
            buffer_source_bytes: crate::encoding::buffer_source_bytes,
            with_buffer_source_bytes: crate::encoding::with_buffer_source_bytes_dyn,
            array_buffer: crate::encoding::array_buffer,
            uint8_array: crate::encoding::uint8_array,
        },
    );
}

pub(crate) fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let n = pyro_webapi_crypto::natives(s)?;
    n.set(
        "foreignKey",
        s.function("foreignKey", |s, _this, a| crate::crypto::foreign_key(s, a.get(0)))?.value(),
    )?;
    n.set(
        "rejectOnTask",
        s.function("rejectOnTask", |s, _this, a| {
            let page = crate::target::page_of(s)?;
            let error = pyro_js::Persistent::new(s, a.get(0));
            let realm = s.realm().downgrade();
            let d = s.deferred()?;
            let promise = d.promise.get(s);
            page.post_task(Box::new(move || {
                let Some(realm) = realm.upgrade() else { return };
                if let Ok(scope) = realm.scope() {
                    let _ = d.reject(&scope, error.get(&scope));
                }
            }));
            Ok(promise)
        })?
        .value(),
    )?;
    n.set(
        "publicOf",
        s.function("publicOf", |s, _this, a| {
            let kind = a.get(0).to_string()?;
            let curve = a.get(1).to_string()?;
            let bytes = Zeroizing::new(pyro_webapi_crypto::key_bytes(s, a.get(2))?.to_vec());
            public_key::request(s, kind, curve, bytes, a.get(3))
        })?
        .value(),
    )?;
    n.set(
        "makeCryptoKey",
        s.function("makeCryptoKey", |s, _this, a| crate::crypto::make_crypto_key(s, a.get(0)))?.value(),
    )?;
    n.set(
        "cryptoKeySlots",
        s.function("cryptoKeySlots", |s, _this, a| crate::crypto::crypto_key_slots(s, a.get(0)))?.value(),
    )?;
    Ok(n)
}
