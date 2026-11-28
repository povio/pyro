//! `performance.measureUserAgentSpecificMemory()` (WICG Performance Measure Memory, a Chrome API): the memory
//! of the JavaScript heap this agent's VM holds, attributed to the contexts of its agent cluster that it can
//! name. Only a cross-origin isolated context may ask: the numbers would leak what other origins allocate.
//!
//! The numbers are estimates, as the specification allows: JavaScriptCore accounts per VM, not per global, so the
//! VM's live heap (array buffers and strings included) is the total, shared out equally among the attributed
//! contexts. Window and workers of a document each have a VM of their own, so a measurement reports the VM it
//! runs in; the result always carries the empty breakdown entry the specification requires (it stands for
//! memory attributed to no context).
use crate::PageDom;
use pyro_js::{JsError, JsResult, Scope, Value};

/// One context a result attributes memory to (`MemoryAttribution`).
pub struct Attribution {
    /// The document's or worker's URL; `cross-origin-url` for the aggregate of a cross-origin frame.
    pub url: String,
    /// `Window`, a worker global's class name, or `cross-origin-aggregated`.
    pub scope: &'static str,
    /// The `id` and `src` of the iframe that holds it (`None` for the measuring context itself).
    pub container: Option<(String, String)>,
    /// The bytes of a context that has a VM of its own (a dedicated worker, which reported them); `None`:
    /// the measuring VM's, shared out among those that have none.
    pub bytes: Option<u64>,
}

/// The `SecurityError` a context that is not cross-origin isolated gets (the method is `[SecureContext]` too,
/// and only a secure context can be isolated).
pub fn require_isolated(page: &PageDom) -> JsResult<()> {
    if page.cross_origin_isolated() {
        Ok(())
    } else {
        Err(JsError::dom("SecurityError", "performance.measureUserAgentSpecificMemory requires a cross-origin isolated context."))
    }
}

/// The promise `measureUserAgentSpecificMemory()` returns, resolved with the measurement of this realm's VM
/// (and the heaps `attributions` bring) attributed to `attributions`. Chrome resolves after a random delay of up to 20 seconds so that a page cannot
/// time allocations; nothing here can be timed with a resolution better than the heap walk, and tests wait on it.
pub fn resolved<'s>(s: &Scope<'s>, attributions: &[Attribution]) -> JsResult<Value<'s>> {
    let total = s.heap_size().unwrap_or(0);
    let count = attributions.iter().filter(|a| a.bytes.is_none()).count().max(1) as u64;
    let (share, remainder) = (total / count, total % count);
    let mut breakdown = Vec::with_capacity(attributions.len() + 1);
    let mut bytes = 0u64;
    let mut first = true;
    for attribution in attributions {
        let entry_bytes = attribution.bytes.unwrap_or_else(|| {
            let bytes = share + if first { remainder } else { 0 };
            first = false;
            bytes
        });
        bytes += entry_bytes;
        let context = s.object();
        context.set("url", s.string(&attribution.url))?;
        context.set("scope", s.string(attribution.scope))?;
        if let Some((id, src)) = &attribution.container {
            let container = s.object();
            container.set("id", s.string(id))?;
            container.set("src", s.string(src))?;
            context.set("container", container.value())?;
        }
        let entry = s.object();
        entry.set("bytes", s.number(entry_bytes as f64))?;
        entry.set("attribution", s.array(&[context.value()])?.value())?;
        entry.set("types", s.array(&[s.string("JavaScript")])?.value())?;
        breakdown.push(entry.value());
    }
    // The memory no context owns: always present, and empty here.
    let empty = s.object();
    empty.set("bytes", s.number(0.0))?;
    empty.set("attribution", s.array(&[])?.value())?;
    empty.set("types", s.array(&[])?.value())?;
    breakdown.push(empty.value());
    let result = s.object();
    result.set("bytes", s.number(bytes as f64))?;
    result.set("breakdown", s.array(&breakdown)?.value())?;
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    deferred.resolve(s, result.value())?;
    Ok(promise)
}

/// `measureUserAgentSpecificMemory()` of a worker global: the worker itself.
pub(crate) fn in_worker<'s>(s: &Scope<'s>, page: &PageDom) -> JsResult<Value<'s>> {
    require_isolated(page)?;
    let Some((scope, url)) = crate::worker_scope::measurement_scope(s) else {
        return Err(JsError::dom("NotSupportedError", "performance.measureUserAgentSpecificMemory is not available here."));
    };
    resolved(s, &[Attribution { url, scope, container: None, bytes: None }])
}
