//! `performance.measureUserAgentSpecificMemory()` of a Window (WICG Performance Measure Memory): what the
//! page's agent cluster holds, attributed to the contexts the caller may name. A document of the caller's origin
//! is named by its URL and, for a frame, the iframe element that holds it; a cross-origin frame is one aggregate
//! (`cross-origin-url`) that names only the caller's own iframe element that leads to it; a popup is not part of
//! the cluster; the document's dedicated workers each report the heap of their own VM. The numbers come from
//! `pyro_webapi::perf::memory`.
use crate::frames::{FrameHost, FrameKey};
use pyro_js::{JsResult, Scope, Value};
use pyro_webapi::perf::memory::{self, Attribution};
use pyro_webapi::PageDom;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long a dedicated worker may take to report its heap (it answers between its tasks).
const WORKER_REPORT: Duration = Duration::from_millis(500);

pub(crate) fn measure<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    memory::require_isolated(page)?;
    let mut attributions = Vec::new();
    let frames = s.global_data::<crate::window::Window>().and_then(|w| Some((w.frame_host()?, w.frame_key()?)));
    match frames {
        Some((host, caller)) => frame_attributions(&host, caller, &mut attributions),
        None => attributions.push(Attribution { url: page.document_url(), scope: "Window", container: None, bytes: None }),
    }
    attributions.extend(worker_attributions(page));
    memory::resolved(s, &attributions)
}

/// The frames of the caller's page, as the caller may name them.
fn frame_attributions(host: &Rc<FrameHost>, caller: FrameKey, out: &mut Vec<Attribution>) {
    let mut frames = vec![FrameKey { page: host.page, child: None }];
    let mut at = 0;
    while at < frames.len() {
        let children = host.child_keys(frames[at]);
        frames.extend(children);
        at += 1;
    }
    let mut aggregated: Vec<(String, String)> = Vec::new();
    for key in frames {
        let Some(url) = host.with_frame(key, |f| f.url.clone()) else { continue };
        // The iframe element of the caller's own origin that leads to this frame: the only container the
        // caller may name (a frame of the caller's origin inside a cross-origin frame has none it can see).
        let mut container = None;
        let mut below = key;
        let mut ancestor = host.parent_key(key);
        while ancestor != below {
            if host.same_origin(ancestor, caller) {
                container = container_of(host, below);
                break;
            }
            below = ancestor;
            ancestor = host.parent_key(ancestor);
        }
        if key == caller {
            out.push(Attribution { url, scope: "Window", container: None, bytes: None });
        } else if host.same_origin(key, caller) {
            out.push(Attribution { url, scope: "Window", container, bytes: None });
        } else if let Some(container) = container {
            // One entry per cross-origin iframe the caller holds, whatever is nested in it.
            if !aggregated.contains(&container) {
                aggregated.push(container.clone());
                out.push(Attribution {
                    url: "cross-origin-url".into(),
                    scope: "cross-origin-aggregated",
                    container: Some(container),
                    bytes: None,
                });
            }
        }
    }
}

/// The `id` and resolved `src` of the iframe element that holds frame `key`.
fn container_of(host: &FrameHost, key: FrameKey) -> Option<(String, String)> {
    let owner = host.with_frame(key, |f| f.owner)??;
    // The `src` is resolved against the base URL of the document that holds the iframe.
    let base = host.with_frame(host.parent_key(key), |f| f.base_url.clone())?;
    let dom = host.dom.borrow();
    let id = dom.get_attribute(owner, "id").ok().flatten().unwrap_or_default().to_owned();
    let src = dom.get_attribute(owner, "src").ok().flatten().unwrap_or_default().to_owned();
    let resolved = pyro_net::Url::parse(&base).ok().and_then(|base| base.join(&src).ok()).map_or(src, |url| url.to_string());
    Some((id, resolved))
}

/// The document's dedicated workers' heaps, asked on their own threads (each is a VM of its own). A worker
/// that does not answer in time (not started, busy) is left out.
fn worker_attributions(page: &PageDom) -> Vec<Attribution> {
    let deadline = Instant::now() + WORKER_REPORT;
    let mut waiting = Vec::new();
    for worker in pyro_webapi::dedicated_workers(page) {
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        worker.inspect(Box::new(move |context| {
            let _ = tx.send(context.engine.heap_counts().map_or(0, |counts| counts.heap_size));
        }));
        waiting.push((worker.url().to_owned(), rx));
    }
    let mut out = Vec::new();
    for (url, rx) in waiting {
        if let Ok(bytes) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            out.push(Attribution { url, scope: "DedicatedWorkerGlobalScope", container: None, bytes: Some(bytes) });
        }
    }
    out
}
