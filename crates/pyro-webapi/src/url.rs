//! URL component parsing uses rust-url's browser-compatible quirks API.
//! URL/searchParams share native state and traced JS links, without self-roots.
use crate::{
    target::page_of,
    url_search_params::{ParamsData, URLSearchParams},
    util::{dom_string, with_str},
};
use ::url::{quirks, Url};
use pyro_js::{
    Args, ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Persistent, Scope, Value, WeakRealm,
};

/// What only the creating document keeps of an object URL (its hyperlink-origin
/// registration lives in that document's DOM, which is not `Send`); the blob itself
/// is in the context's [`BlobUrlStore`].
pub(crate) struct BlobUrlEntry {
    _origin_registration: Option<pyro_dom::BlobOriginRegistration>,
}

/// One entry of the blob URL store (File API "blob URL entry"): the object, and the
/// storage key and creator it belongs to.
#[derive(Clone)]
pub(crate) struct SharedBlob {
    pub(crate) bytes: bytes::Bytes,
    pub(crate) mime: String,
    /// `PageDom::origin_key` of the creating global (workers have their owner's): only a
    /// global of this origin resolves or revokes the URL.
    pub(crate) origin: String,
    /// The creating global's storage partition (`PageDom::blob_partition`: its top-level site, and
    /// whether its ancestors are cross-site): a global of another top-level site does not see the
    /// entry (storage partitioning).
    pub(crate) partition: Option<String>,
    /// `PageDom::id` of the creating global: its end (document replaced or removed, worker
    /// terminated) revokes the entry (File API "blob URL store" lifetime).
    pub(crate) owner: u64,
    /// Creating global's embedder policy and reporting configuration (`blob:` workers inherit creator COEP).
    pub(crate) embedder_policy: pyro_net::EmbedderPolicy,
    pub(crate) embedder_reporting: pyro_net::EmbedderReporting,
}

/// File API "blob URL store" of a browser context, shared by its documents and workers
/// (the threads of its workers included): object URLs are visible to every global of the
/// creator's origin and partition, not just the creating document.
#[derive(Clone, Default)]
pub struct BlobUrlStore(std::sync::Arc<std::sync::Mutex<rustc_hash::FxHashMap<String, SharedBlob>>>);

impl SharedBlob {
    /// Whether a document whose origin key is `own_origin()` may navigate to the URL, which names the origin
    /// `url_origin`: a tuple origin is the URL's own; an opaque origin has no name, so only a document of the
    /// creator's very origin (its `opaque:` key) is, never another opaque origin that knows the URL.
    pub(crate) fn navigable_from(&self, url_origin: &str, own_origin: impl FnOnce() -> String) -> bool {
        if self.origin.starts_with("opaque") {
            url_origin == "null" && own_origin() == self.origin
        } else {
            self.origin == url_origin
        }
    }

    /// Whether a global of storage partition `partition` resolves the entry: one of the creator's,
    /// or the document the URL itself names (a navigation to the blob URL made it, and Chrome gives
    /// such a document the entry's storage key, so it can fetch itself even when the navigation
    /// crossed top-level sites).
    pub(crate) fn may_resolve(&self, partition: &Option<String>, page: &crate::page::PageDom, url: &str) -> bool {
        self.partition == *partition
            // A document with a `StorageAccessHandle` for blob URLs (or a dedicated worker of one) also
            // resolves its origin's first-party entries; another top-level site's partition stays closed to it.
            || (page.blob_storage_access.get() && self.partition == crate::storage_access::first_party_partition(page))
            || page.dom.try_borrow().ok().is_some_and(|dom| {
                dom.document_data(page.document())
                    .is_ok_and(|data| BlobUrlStore::key(&data.url.to_string()) == BlobUrlStore::key(url))
            })
    }
}

impl BlobUrlStore {
    fn map(&self) -> std::sync::MutexGuard<'_, rustc_hash::FxHashMap<String, SharedBlob>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The store's key of a URL: its serialization without the fragment.
    fn key(url: &str) -> &str {
        url.split_once('#').map_or(url, |(base, _)| base)
    }
    pub(crate) fn insert(&self, url: &str, blob: SharedBlob) {
        self.map().insert(Self::key(url).to_owned(), blob);
    }
    pub(crate) fn get(&self, url: &str) -> Option<SharedBlob> {
        self.map().get(Self::key(url)).cloned()
    }
    /// Removes the entry when the caller's origin and partition are its creator's. `url` must be
    /// the entry's exact URL: `revokeObjectURL(url + '#fragment')` revokes nothing (WPT
    /// `FileAPI/url/resources/fetch-tests.js`, as Chrome), while a fetch of it with a fragment succeeds.
    pub(crate) fn remove(&self, url: &str, origin: &str, partition: &Option<String>) -> bool {
        let mut map = self.map();
        let key = url;
        if map.get(key).is_some_and(|entry| entry.origin == origin && entry.partition == *partition) {
            map.remove(key);
            return true;
        }
        false
    }
    /// A global ended: its entries go (the bytes with them).
    pub(crate) fn remove_owner(&self, owner: u64) {
        let mut map = self.map();
        if !map.is_empty() {
            map.retain(|_, entry| entry.owner != owner);
        }
    }
    pub(crate) fn count_owner(&self, owner: u64) -> usize {
        self.map().values().filter(|entry| entry.owner == owner).count()
    }
}

pub struct UrlData {
    params: ParamsData,
    realm: WeakRealm,
    identity: IdentityKey,
}
impl UrlData {
    pub(crate) fn origin_url(&self) -> Option<Url> {
        self.params.flush_url();
        self.params.0.url.borrow().clone()
    }
}

/// File API "generate a new blob URL" and "add an entry to the blob URL store" for a Blob of `page`.
/// `unpartitioned` (a `StorageAccessHandle`'s `createObjectURL`): the entry is in the document's
/// first-party storage key, which a document with a same-site ancestor chain at the origin shares.
pub(crate) fn create_object_url(
    s: &Scope<'_>,
    page: &std::rc::Rc<crate::page::PageDom>,
    bytes: bytes::Bytes,
    mime: String,
    unpartitioned: bool,
) -> JsResult<String> {
    let origin = crate::storage::tuple_origin(s, page).unwrap_or_else(|| "null".into());
    let url = format!("blob:{origin}/{}", crate::crypto::random_uuid()?);
    // A full hyperlink URL parse associates the live blob entry. For
    // ordinary HTTP(S) origins its serialized form is sufficient.
    let registration = if origin.starts_with("https://") || origin.starts_with("http://") {
        None
    } else {
        let creator = page.origin_key();
        Some(page.dom.borrow_mut().register_blob_link_origin(&url, creator))
    };
    // The entry belongs to the creator's storage key (origin, top-level site, cross-site ancestor
    // chain): only a global of the same key resolves or revokes it.
    page.context_services().blob_urls.insert(&url, SharedBlob {
        bytes,
        mime,
        origin: if origin == "null" { page.origin_key() } else { origin },
        partition: if unpartitioned { crate::storage_access::first_party_partition(page) } else { page.blob_partition() },
        owner: page.id(),
        embedder_policy: page.embedder_policy(),
        embedder_reporting: page.embedder_reporting(),
    });
    page.blob_urls.borrow_mut().insert(url.clone(), BlobUrlEntry { _origin_registration: registration });
    Ok(url)
}

pub struct URL;
impl JsClass for URL {
    const NAME: &'static str = "URL";
    type Data = UrlData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        macro_rules! component {
            ($name:literal, $get:ident, $set:ident) => {
                def.accessor(
                    $name,
                    |s, data| Ok(s.string(quirks::$get(data.params.0.url.borrow().as_ref().unwrap()))),
                    |_, data, value| {
                        let value = dom_string(value)?;
                        // Component parser failure is a no-op; href assignment throws.
                        let _ = quirks::$set(data.params.0.url.borrow_mut().as_mut().unwrap(), &value);
                        Ok(())
                    },
                );
            };
        }

        def.constructor(1, |s, nt, args| {
            let url = parse(&args)?.ok_or_else(|| JsError::Type("Invalid URL".into()))?;
            wrap(s, url, Some(nt))
        });
        def.static_method("canParse", 1, |s, args| Ok(s.boolean(parse(&args)?.is_some())));
        def.static_method("parse", 1, |s, args| match parse(&args)? {
            Some(url) => Ok(wrap(s, url, None)?.value()),
            None => Ok(s.null()),
        });
        def.static_method("createObjectURL", 1, |s, args| {
            args.require(1, "URL.createObjectURL")?;
            let page = page_of(s)?;
            if s.unwrap::<crate::media_source::MediaSource>(args.get(0)).is_some() {
                let url = crate::media_source::object_url(s, &page)?;
                crate::media::mse_playback::register(s, &page, url.clone(), args.get(0));
                return Ok(s.string(&url));
            }
            let blob = s.unwrap::<crate::file::Blob>(args.get(0)).ok_or_else(|| {
                JsError::Type(
                    "Failed to execute 'createObjectURL' on 'URL': parameter 1 is not of type 'Blob' or 'MediaSource'."
                        .into(),
                )
            })?;
            let url = create_object_url(s, &page, blob.bytes.clone(), blob.mime.clone(), false)?;
            Ok(s.string(&url))
        });
        def.static_method("revokeObjectURL", 1, |s, args| {
            args.require(1, "URL.revokeObjectURL")?;
            let url = dom_string(args.get(0))?;
            let page = page_of(s)?;
            // File API "revokeObjectURL": any global of the creating origin and partition
            // (another frame, a worker) may revoke; other attempts fail silently.
            let origin = crate::storage::tuple_origin(s, &page).unwrap_or_else(|| "null".into());
            if url
                .strip_prefix("blob:")
                .and_then(|rest| rest.strip_prefix(origin.as_str()))
                .is_some_and(|r| r.starts_with('/'))
            {
                let caller = if origin == "null" { page.origin_key() } else { origin };
                page.context_services().blob_urls.remove(&url, &caller, &page.blob_partition());
                page.blob_urls.borrow_mut().remove(&url);
                crate::media::mse_playback::revoke(&page, &url);
            }
            Ok(s.undefined())
        });
        def.getter("origin", |s, data| Ok(s.string(&quirks::origin(data.params.0.url.borrow().as_ref().unwrap()))));
        def.accessor(
            "href",
            |s, data| {
                data.params.flush_url();
                Ok(s.string(data.params.0.url.borrow().as_ref().unwrap().as_str()))
            },
            |_, data, value| {
                let value = dom_string(value)?;
                quirks::set_href(data.params.0.url.borrow_mut().as_mut().unwrap(), &value)
                    .map_err(|_| JsError::Type("Invalid URL".into()))?;
                data.params.refresh_pairs();
                Ok(())
            },
        );
        component!("protocol", protocol, set_protocol);
        component!("username", username, set_username);
        component!("password", password, set_password);
        component!("host", host, set_host);
        component!("hostname", hostname, set_hostname);
        component!("port", port, set_port);
        def.accessor(
            "pathname",
            |s, data| Ok(s.string(quirks::pathname(data.params.0.url.borrow().as_ref().unwrap()))),
            |_, data, value| {
                let value = dom_string(value)?;
                quirks::set_pathname(data.params.0.url.borrow_mut().as_mut().unwrap(), &value);
                Ok(())
            },
        );
        def.accessor(
            "search",
            |s, data| {
                data.params.flush_url();
                Ok(s.string(quirks::search(data.params.0.url.borrow().as_ref().unwrap())))
            },
            |_, data, value| {
                let value = dom_string(value)?;
                quirks::set_search(data.params.0.url.borrow_mut().as_mut().unwrap(), &value);
                data.params.refresh_pairs();
                Ok(())
            },
        );
        def.accessor(
            "hash",
            |s, data| Ok(s.string(quirks::hash(data.params.0.url.borrow().as_ref().unwrap()))),
            |_, data, value| {
                let value = dom_string(value)?;
                quirks::set_hash(data.params.0.url.borrow_mut().as_mut().unwrap(), &value);
                Ok(())
            },
        );
        def.getter("searchParams", |s, data| {
            let realm = data.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
            let owner = realm.scope()?;
            let object = owner.lookup_identity(data.identity).ok_or(JsError::ContextDestroyed)?;
            let value = match owner.get_hidden(object, "params")? {
                Some(v) => v,
                None => {
                    let root = Persistent::new(&owner, object.value());
                    let params = owner.wrap::<URLSearchParams>(data.params.clone(), None)?;
                    let params_root = Persistent::new(&owner, params.value());
                    owner.set_hidden(object, "params", params.value())?;
                    owner.set_hidden(params, "url", root.get(&owner))?;
                    let v = params_root.get(&owner);
                    drop(params_root);
                    drop(root);
                    v
                }
            };
            // SAFETY: both realms share the VM; the receiver's traced property
            // roots the cached params wrapper throughout this getter.
            Ok(unsafe { Value::from_raw(s.ctx(), value.as_raw()) })
        });
        for name in ["toString", "toJSON"] {
            def.method(name, 0, |s, data, _| {
                data.params.flush_url();
                Ok(s.string(data.params.0.url.borrow().as_ref().unwrap().as_str()))
            });
        }
    }
}
fn parse(args: &Args<'_>) -> JsResult<Option<Url>> {
    args.require(1, "URL")?;
    let input_val = args.get(0);
    let base_val = args.get(1);
    if base_val.is_undefined() {
        return with_str(input_val, |input| Ok(Url::parse(input).ok()));
    }
    let input = dom_string(input_val)?;
    with_str(base_val, |base| {
        let Ok(base) = Url::parse(base) else { return Ok(None) };
        Ok(Url::options().base_url(Some(&base)).parse(&input).ok())
    })
}
fn wrap<'s>(s: &Scope<'s>, url: Url, new_target: Option<Object<'s>>) -> JsResult<Object<'s>> {
    let page = page_of(s)?;
    let identity = page.event_identity(page.next_event_id());
    let params = ParamsData::from_url(url);
    let data = UrlData { params, realm: s.realm().downgrade(), identity };
    match new_target {
        Some(nt) => s.wrap_new::<URL>(data, nt, Some(identity)),
        None => s.wrap::<URL>(data, Some(identity)),
    }
}

#[cfg(test)]
mod store_tests {
    use super::{BlobUrlStore, SharedBlob};

    fn entry(origin: &str, partition: Option<&str>, owner: u64) -> SharedBlob {
        SharedBlob {
            bytes: bytes::Bytes::from_static(b"x"),
            mime: "text/plain".into(),
            origin: origin.into(),
            partition: partition.map(str::to_owned),
            owner,
            embedder_policy: Default::default(),
            embedder_reporting: Default::default(),
        }
    }

    #[test]
    fn revoke_needs_the_creators_origin_and_partition_and_owner_end_revokes() {
        let store = BlobUrlStore::default();
        let url = "blob:https://a.test/1";
        store.insert(url, entry("https://a.test", Some("https://a.test"), 7));
        store.insert("blob:https://a.test/2", entry("https://a.test", Some("https://a.test"), 8));
        // Another origin, or another top-level site, revokes nothing.
        assert!(!store.remove(url, "https://b.test", &Some("https://a.test".into())));
        assert!(!store.remove(url, "https://a.test", &Some("https://c.test".into())));
        assert!(store.get(url).is_some());
        // A lookup ignores the fragment; a revoke needs the exact URL.
        assert!(store.get("blob:https://a.test/1#frag").is_some());
        assert!(!store.remove("blob:https://a.test/1#frag", "https://a.test", &Some("https://a.test".into())));
        assert!(store.get(url).is_some());
        assert_eq!(store.count_owner(7), 1);
        store.remove_owner(7);
        assert!(store.get(url).is_none());
        assert!(store.get("blob:https://a.test/2").is_some());
        assert!(store.remove("blob:https://a.test/2", "https://a.test", &Some("https://a.test".into())));
    }
}
