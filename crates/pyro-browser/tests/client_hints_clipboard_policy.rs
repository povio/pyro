//! A document in a cross-origin frame reads the client hints and the context's clipboard only as its permissions
//! policy allows, whatever its script replaced first: `getHighEntropyValues` is answered natively with only the
//! hints the policy lets it see (no JSON text of all of them ever reaches the module), and the clipboard natives
//! refuse a frame that was not given `clipboard-read` / `clipboard-write` (both default to `self`).
use pyro_browser::{NavigateOpts, StaticLoader};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The frame's script: a `JSON.parse` that notes every text it is given is installed first, then the hints and the
/// clipboard are asked for and the answers posted to the embedding page.
const FRAME: &str = r#"<script>
const seen = [];
const rawPush = Array.prototype.push, rawParse = JSON.parse;
JSON.parse = function (text) { rawPush.call(seen, String(text)); return rawParse.apply(this, arguments); };
(async () => {
  const out = {};
  try {
  try {
    out.high = JSON.stringify(await navigator.userAgentData.getHighEntropyValues(['architecture', 'bitness', 'model', 'platformVersion', 'uaFullVersion']));
  } catch (e) { out.high = e.name; }
  out.leak = seen.some((t) => /architecture|bitness|platformVersion|uaFullVersion/.test(t));
  try { await navigator.clipboard.writeText('r10'); out.write = 'resolved'; } catch (e) { out.write = e.name; }
  try { await navigator.clipboard.readText(); out.read = 'resolved'; } catch (e) { out.read = e.name; }
  const text = document.createElement('p');
  text.textContent = 'r10';
  document.documentElement.appendChild(text);
  getSelection().selectAllChildren(text);
  out.copy = document.execCommand('copy');
  } catch (e) { out.error = String(e && e.stack || e); }
  parent.postMessage(JSON.stringify([location.pathname, out]), '*');
})();
</script>"#;

const TOP: &str = r#"<script>globalThis.msgs = []; addEventListener('message', (e) => msgs.push(e.data));</script>
<iframe src="http://b.test/denied" allow="ch-ua-high-entropy-values 'none'"></iframe>
<iframe src="http://b.test/allowed" allow="clipboard-write; clipboard-read"></iframe>"#;

fn eval(t: &pyro_browser::BrowserThread, page: pyro_browser::PageId, source: &str) -> String {
    let s = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().scope().unwrap();
    s.eval(source, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&s).text())).to_string().unwrap()
}

#[test]
fn a_cross_origin_frame_gets_only_what_its_permissions_policy_allows() {
    let mut t = crate::browser_thread().unwrap();
    let page = t.browser.create_page().unwrap();
    let loader = Rc::new(StaticLoader::default());
    loader.insert("http://a.test/", "text/html", TOP, Duration::ZERO);
    loader.insert("http://b.test/denied", "text/html", FRAME, Duration::ZERO);
    loader.insert("http://b.test/allowed", "text/html", FRAME, Duration::ZERO);
    t.browser.set_loader(Some(loader));
    t.browser.navigate(page, NavigateOpts::address_bar("http://a.test/")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    // (`msgs` exists once the embedding document's script ran: ask without assuming it did.)
    let count = "typeof msgs === 'undefined' ? '-1' : String(msgs.length)";
    while eval(&t, page, count) != "2" {
        assert!(
            Instant::now() < deadline,
            "the frames did not answer: {} {:?}",
            eval(&t, page, count),
            t.browser.frames(page).iter().map(|f| (f.url.clone(), f.loaded)).collect::<Vec<_>>()
        );
        let _ = t.run_until_idle(Some(Instant::now() + Duration::from_millis(500)));
    }
    let all = eval(&t, page, "msgs.join('\\n')");
    let line = |path: &str| all.lines().find(|l| l.contains(&format!("\"{path}\""))).unwrap_or_else(|| panic!("{path} in {all}")).to_owned();
    let denied = line("/denied");
    let allowed = line("/allowed");
    // The hints the policy withholds are not in the answer, and no script-visible JSON text held them.
    assert!(!denied.contains("architecture") && !denied.contains("platformVersion"), "{denied}");
    assert!(denied.contains("\\\"platform\\\""), "the low-entropy hints stay: {denied}");
    assert!(denied.contains("\"leak\":false"), "{denied}");
    assert!(allowed.contains("architecture") && allowed.contains("platformVersion"), "{allowed}");
    assert!(allowed.contains("\"leak\":false"), "{allowed}");
    // The clipboard: a cross-origin frame without `allow` neither writes nor reads; with it, it writes (reading needs
    // the permission as well, which nothing granted).
    assert!(denied.contains("\"write\":\"NotAllowedError\"") && denied.contains("\"read\":\"NotAllowedError\""), "{denied}");
    // `execCommand("copy")` reaches the same clipboard: the same policy applies.
    assert!(denied.contains("\"copy\":false"), "{denied}");
    assert!(allowed.contains("\"copy\":true"), "{allowed}");
    assert!(allowed.contains("\"write\":\"resolved\"") && allowed.contains("\"read\":\"NotAllowedError\""), "{allowed}");
}
