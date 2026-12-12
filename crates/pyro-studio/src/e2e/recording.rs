//! Per-step recordings of a run, and how to read them back.
//!
//! What Pyro offers for this (searched `crates/pyro-cdp` and `packages/pyro/src/wright`): no
//! Playwright trace (`tracing.start/stop`, `trace.zip`), no MHTML or `DOMSnapshot.*`. It has
//! screenshots at device pixels, `page.content()`, `page.evaluate`, and the request, response,
//! console and `pageerror` events of Playwright's `Page`. So the recording is made by a small
//! harness (`recorder.ts`, [`HARNESS`]) that the run's copy of the spec calls between steps;
//! a Playwright trace viewer cannot open it, Studio's filmstrip does.
//!
//! One folder per plan and size in the run, `<run>/<plan-slug>@<size>/`:
//!
//! | File | Holds | Typical size |
//! | --- | --- | --- |
//! | `steps.json` | [`RecordedRun`]: status, error, and one [`StepRecord`] per step (0 is the start) | 1 KB per step |
//! | `step-N.png` | the page after step N, at device pixels | 5 to 40 KB |
//! | `step-N.html` | a replayable snapshot: the DOM with every stylesheet inlined, scripts removed, form values written into attributes | 2 to 60 KB |
//! | `step-N.a11y.json` | the interactive elements and headings: tag, role, accessible name, text, test id, placeholder, visible | 1 to 10 KB |
//! | `timeline.json` | [`Timeline`]: network calls (method, URL, status, timing) and console messages, each with the step it belongs to | 1 to 20 KB |
//! | `output.txt` | what the test process printed | |

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    Passed,
    Failed,
    /// Not reached (an earlier step failed).
    #[serde(rename = "notrun")]
    NotRun,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct BBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What the harness read from a failing assertion or action.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct FailureInfo {
    /// `locator`, `assertion`, `timeout`, `navigation` or `error`.
    pub kind: String,
    /// The locator that failed, as code (`page.getByRole('button', { name: 'Add' })`).
    pub locator: Option<String>,
    pub expected: Option<String>,
    pub received: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct StepRecord {
    /// 0 is the start; 1.. are the plan's steps.
    pub n: u32,
    pub sentence: String,
    pub status: StepStatus,
    /// Since the test started.
    pub started_ms: u64,
    pub duration_ms: u64,
    pub url: Option<String>,
    /// The element the step acts on, in CSS pixels.
    pub bbox: Option<BBox>,
    /// The locator the step acts on, as code.
    pub locator: Option<String>,
    pub error: Option<String>,
    pub failure: Option<FailureInfo>,
    /// File names inside the recording folder.
    pub capture: Option<String>,
    pub snapshot: Option<String>,
    pub a11y: Option<String>,
    pub network_calls: u32,
    pub console_errors: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RecordedRun {
    pub plan: String,
    pub size: String,
    pub passed: bool,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub steps: Vec<StepRecord>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct NetEvent {
    pub t_ms: u64,
    pub step: u32,
    pub method: String,
    pub url: String,
    pub status: Option<u32>,
    pub duration_ms: Option<u64>,
    pub failed: Option<String>,
    pub resource_type: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ConsoleEvent {
    pub t_ms: u64,
    pub step: u32,
    /// `error`, `warning`, `pageerror`, ...
    pub level: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Timeline {
    pub network: Vec<NetEvent>,
    pub console: Vec<ConsoleEvent>,
}

/// One frame of a filmstrip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Frame {
    pub n: u32,
    pub sentence: String,
    pub status: StepStatus,
    /// Absolute path of the PNG.
    pub capture_path: Option<String>,
    pub bbox: Option<BBox>,
    pub at_ms: u64,
}

/// A step with absolute paths, for the step view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct StepDetail {
    pub record: StepRecord,
    pub capture_path: Option<String>,
    pub snapshot_path: Option<String>,
    /// `file://` URL of the snapshot: open it in a frame to replay the step without the app.
    pub snapshot_url: Option<String>,
    pub a11y_path: Option<String>,
    pub network: Vec<NetEvent>,
    pub console: Vec<ConsoleEvent>,
}

pub fn folder_name(plan: &str, size: &str) -> String {
    format!("{}@{size}", plan.replace('/', "__"))
}

pub fn read_run(dir: &Path) -> Result<RecordedRun, String> {
    let t = std::fs::read_to_string(dir.join("steps.json")).map_err(|e| format!("no recording in {}: {e}", dir.display()))?;
    serde_json::from_str(&t).map_err(|e| format!("unreadable recording {}: {e}", dir.display()))
}

pub fn read_timeline(dir: &Path) -> Timeline {
    std::fs::read_to_string(dir.join("timeline.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn filmstrip(dir: &Path) -> Result<Vec<Frame>, String> {
    let run = read_run(dir)?;
    Ok(run
        .steps
        .iter()
        .map(|s| Frame { n: s.n, sentence: s.sentence.clone(), status: s.status, capture_path: s.capture.as_ref().map(|c| dir.join(c).to_string_lossy().into_owned()), bbox: s.bbox.clone(), at_ms: s.started_ms + s.duration_ms })
        .collect())
}

pub fn step_detail(dir: &Path, n: u32) -> Result<StepDetail, String> {
    let run = read_run(dir)?;
    let record = run.steps.iter().find(|s| s.n == n).cloned().ok_or_else(|| format!("no step {n} in the recording"))?;
    let tl = read_timeline(dir);
    let abs = |f: &Option<String>| f.as_ref().map(|f| dir.join(f).to_string_lossy().into_owned());
    let snapshot_path = abs(&record.snapshot);
    Ok(StepDetail {
        capture_path: abs(&record.capture),
        snapshot_url: snapshot_path.as_ref().map(|p| format!("file://{p}")),
        snapshot_path,
        a11y_path: abs(&record.a11y),
        network: tl.network.into_iter().filter(|e| e.step == n).collect(),
        console: tl.console.into_iter().filter(|e| e.step == n).collect(),
        record,
    })
}

/// Bytes the recording takes, per step (all files of the step), for a size report.
pub fn bytes_per_step(dir: &Path) -> Vec<(u32, u64)> {
    let Ok(run) = read_run(dir) else { return vec![] };
    run.steps
        .iter()
        .map(|s| {
            let size = [&s.capture, &s.snapshot, &s.a11y].iter().filter_map(|f| f.as_ref()).filter_map(|f| std::fs::metadata(dir.join(f)).ok()).map(|m| m.len()).sum();
            (s.n, size)
        })
        .collect()
}

pub fn path_in(dir: &Path, f: &str) -> PathBuf {
    dir.join(f)
}

/// The recorder the run's copy of a spec imports. Written next to it as `recorder.ts`.
pub const HARNESS: &str = r#"// Pyro Studio's per-step recorder. Generated; do not edit.
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const SNAPSHOT = () => {
  const doc = document.documentElement.cloneNode(true) as HTMLElement;
  doc.querySelectorAll('script, noscript').forEach((e) => e.remove());
  doc.querySelectorAll('link[rel~="stylesheet"]').forEach((e) => e.remove());
  let css = '';
  for (const sheet of Array.from(document.styleSheets)) {
    try { css += Array.from(sheet.cssRules).map((r) => r.cssText).join('\n') + '\n'; } catch (_e) { /* cross-origin sheet */ }
  }
  doc.querySelectorAll('style').forEach((e) => e.remove());
  const style = document.createElement('style');
  style.setAttribute('data-pyro-snapshot', '');
  style.textContent = css;
  (doc.querySelector('head') ?? doc).appendChild(style);
  const live = Array.from(document.querySelectorAll('input, textarea, select'));
  const copy = Array.from(doc.querySelectorAll('input, textarea, select'));
  live.forEach((el: any, i) => {
    const c: any = copy[i];
    if (!c) return;
    if (el.tagName === 'INPUT') {
      if (el.type === 'checkbox' || el.type === 'radio') { if (el.checked) c.setAttribute('checked', ''); else c.removeAttribute('checked'); }
      else c.setAttribute('value', el.value);
    } else if (el.tagName === 'TEXTAREA') c.textContent = el.value;
    else if (el.tagName === 'SELECT') Array.from(c.options).forEach((o: any, k) => { if (el.options[k]?.selected) o.setAttribute('selected', ''); else o.removeAttribute('selected'); });
  });
  doc.querySelectorAll('dialog').forEach((d, i) => { if ((document.querySelectorAll('dialog')[i] as HTMLDialogElement)?.open) d.setAttribute('open', ''); });
  return '<!doctype html>\n' + doc.outerHTML;
};

const A11Y = () => {
  const norm = (s: any) => String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
  const roleOf = (el: Element) => {
    const ex = el.getAttribute('role');
    if (ex) return ex.split(/\s+/)[0];
    const t = el.tagName.toLowerCase();
    if (t === 'button' || t === 'summary') return 'button';
    if (t === 'a') return el.hasAttribute('href') ? 'link' : null;
    if (t === 'input') {
      const ty = (el.getAttribute('type') || 'text').toLowerCase();
      if (ty === 'checkbox' || ty === 'radio') return ty;
      if (['button', 'submit', 'reset', 'image'].includes(ty)) return 'button';
      if (ty === 'search') return 'searchbox';
      if (ty === 'number') return 'spinbutton';
      if (ty === 'hidden') return null;
      return 'textbox';
    }
    if (t === 'textarea') return 'textbox';
    if (t === 'select') return 'combobox';
    if (/^h[1-6]$/.test(t)) return 'heading';
    if (t === 'dialog') return 'dialog';
    if (t === 'img') return 'img';
    if (t === 'li') return 'listitem';
    return null;
  };
  const labelOf = (el: any) => {
    const parts: string[] = [];
    if (el.id) document.querySelectorAll('label').forEach((l) => { if ((l as HTMLLabelElement).htmlFor === el.id) parts.push(norm(l.textContent)); });
    if (!parts.length) { const l = el.closest && el.closest('label'); if (l) parts.push(norm(l.textContent)); }
    return norm(parts.join(' '));
  };
  const nameOf = (el: any) => {
    const a = el.getAttribute('aria-label');
    if (a && norm(a)) return norm(a);
    const t = el.tagName.toLowerCase();
    if (t === 'input' && ['submit', 'button', 'reset'].includes((el.getAttribute('type') || '').toLowerCase())) return norm(el.value);
    if (t === 'input' || t === 'select' || t === 'textarea') return labelOf(el) || norm(el.getAttribute('placeholder') || el.getAttribute('title'));
    if (t === 'img') return norm(el.getAttribute('alt'));
    return norm(el.textContent) || norm(el.getAttribute('title'));
  };
  const visible = (el: Element) => {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return (r.width > 0 || r.height > 0) && cs.visibility !== 'hidden' && cs.display !== 'none';
  };
  const out: any[] = [];
  document.querySelectorAll('body *').forEach((el: any) => {
    const role = roleOf(el);
    const tid = el.getAttribute('data-testid');
    if (!role && !tid) return;
    if (role === 'listitem' && !tid) { out.push({ tag: 'li', role, name: nameOf(el).slice(0, 80), text: norm(el.textContent).slice(0, 80), visible: visible(el) }); return; }
    out.push({ tag: el.tagName.toLowerCase(), role, name: nameOf(el).slice(0, 80), text: norm(el.textContent).slice(0, 80), testid: tid, placeholder: el.getAttribute('placeholder'), label: ['input', 'select', 'textarea'].includes(el.tagName.toLowerCase()) ? labelOf(el) : null, visible: visible(el), disabled: !!el.disabled });
  });
  return out.slice(0, 400);
};

const within = <T>(p: Promise<T>, ms: number): Promise<T | undefined> => Promise.race([p, new Promise<undefined>((r) => setTimeout(() => r(undefined), ms))]);

export async function recorder(page: any, outDir: string, plan: string, size: string) {
  mkdirSync(outDir, { recursive: true });
  const t0 = Date.now();
  const steps: any[] = [];
  const net: any[] = [];
  const con: any[] = [];
  let cur: any = null;
  let n = 0;
  const open = new Map<any, any>();
  page.on('request', (r: any) => { const e = { t_ms: Date.now() - t0, step: n, method: r.method(), url: r.url(), status: null, duration_ms: null, failed: null, resource_type: String(r.resourceType?.() ?? 'other').toLowerCase() }; open.set(r, e); net.push(e); });
  page.on('response', (r: any) => { const e = open.get(r.request()); if (e) e.status = r.status(); });
  page.on('requestfinished', (r: any) => { const e = open.get(r); if (e) e.duration_ms = Date.now() - t0 - e.t_ms; });
  page.on('requestfailed', (r: any) => { const e = open.get(r); if (e) { e.failed = String(r.failure?.()?.errorText ?? 'failed'); e.duration_ms = Date.now() - t0 - e.t_ms; } });
  page.on('console', (m: any) => { const t = String(m.type()); if (t === 'error' || t === 'warning') con.push({ t_ms: Date.now() - t0, step: n, level: t, text: String(m.text()) }); });
  page.on('pageerror', (e: any) => con.push({ t_ms: Date.now() - t0, step: n, level: 'pageerror', text: String(e?.message ?? e) }));

  const save = (passed: boolean, error?: string) => {
    writeFileSync(join(outDir, 'steps.json'), JSON.stringify({ plan, size, passed, error: error ?? null, duration_ms: Date.now() - t0, steps }));
    writeFileSync(join(outDir, 'timeline.json'), JSON.stringify({ network: net, console: con }));
  };

  async function close(status: 'passed' | 'failed', err?: any) {
    if (!cur) return;
    const s = cur;
    cur = null;
    s.status = status;
    s.duration_ms = Date.now() - t0 - s.started_ms;
    try { s.url = page.url(); } catch (_e) { /* closed */ }
    if (!s.bbox && s.locatorFn) { try { const b = await within(s.locatorFn().boundingBox(), 400); if (b) s.bbox = b; } catch (_e) { /* gone */ } }
    delete s.locatorFn;
    try { await page.screenshot({ path: join(outDir, `step-${s.n}.png`) }); s.capture = `step-${s.n}.png`; } catch (_e) { /* no page */ }
    try { writeFileSync(join(outDir, `step-${s.n}.html`), await page.evaluate(SNAPSHOT)); s.snapshot = `step-${s.n}.html`; } catch (_e) { /* no page */ }
    try { writeFileSync(join(outDir, `step-${s.n}.a11y.json`), JSON.stringify(await page.evaluate(A11Y))); s.a11y = `step-${s.n}.a11y.json`; } catch (_e) { /* no page */ }
    s.network_calls = net.filter((e) => e.step === s.n).length;
    s.console_errors = con.filter((e) => e.step === s.n).length;
    if (err) {
      const msg = String(err?.message ?? err);
      s.error = msg.length > 4000 ? msg.slice(0, 4000) : msg;
      const loc = /Locator: (.+)/.exec(msg)?.[1];
      const exp = /Expected: (.+)/.exec(msg)?.[1];
      const got = /Received: (.+)/.exec(msg)?.[1];
      const timeout = /Timeout \d+ms exceeded|Timeout: \d+ms|timed out/i.test(msg);
      s.failure = { kind: /^expect|toBe|toHave/.test(msg) && exp && got && !/waiting for/.test(msg) && !/hidden|strict mode/.test(got ?? '') ? 'assertion' : /navigation|goto/i.test(msg) ? 'navigation' : timeout || loc ? 'locator' : 'error', locator: s.locator ?? loc ?? null, expected: exp ?? null, received: got ?? null };
    }
    steps.push(s);
    save(status === 'passed');
  }

  return {
    /** Closes the step before and starts step `k`: `locator` says what it acts on. */
    async begin(k: number, sentence: string, locatorFn?: () => any, locatorText?: string) {
      await close('passed');
      n = k;
      cur = { n: k, sentence, status: 'notrun', started_ms: Date.now() - t0, duration_ms: 0, url: null, bbox: null, locator: locatorText ?? null, locatorFn, error: null, failure: null, capture: null, snapshot: null, a11y: null, network_calls: 0, console_errors: 0 };
      if (locatorFn) { try { const b = await within(locatorFn().boundingBox(), 400); if (b) cur.bbox = b; } catch (_e) { /* not there yet */ } }
    },
    async finish() { await close('passed'); save(true); },
    async fail(err: any) { await close('failed', err); save(false, String(err?.message ?? err).slice(0, 4000)); },
  };
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_harness_writes() {
        let d = std::env::temp_dir().join(format!("pyro-e2e-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("steps.json"), r#"{"plan":"a","size":"480x360","passed":false,"error":"x","duration_ms":50,"steps":[
          {"n":0,"sentence":"start","status":"passed","started_ms":0,"duration_ms":10,"url":"http://x/","bbox":null,"locator":null,"error":null,"failure":null,"capture":"step-0.png","snapshot":"step-0.html","a11y":null,"network_calls":2,"console_errors":0},
          {"n":1,"sentence":"Click Add","status":"failed","started_ms":10,"duration_ms":30,"url":"http://x/","bbox":{"x":1,"y":2,"width":3,"height":4},"locator":"page.getByRole('button')","error":"boom","failure":{"kind":"locator","locator":"x","expected":null,"received":null},"capture":"step-1.png","snapshot":null,"a11y":null,"network_calls":0,"console_errors":1}]}"#).unwrap();
        std::fs::write(d.join("timeline.json"), r#"{"network":[{"t_ms":1,"step":0,"method":"GET","url":"http://x/api/items","status":200,"duration_ms":4,"failed":null,"resource_type":"fetch"}],"console":[{"t_ms":20,"step":1,"level":"error","text":"bad"}]}"#).unwrap();
        std::fs::write(d.join("step-0.png"), [0u8; 10]).unwrap();
        let f = filmstrip(&d).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].status, StepStatus::Failed);
        assert!(f[0].capture_path.as_deref().unwrap().ends_with("step-0.png"));
        let s0 = step_detail(&d, 0).unwrap();
        assert_eq!(s0.network.len(), 1);
        assert!(s0.snapshot_url.unwrap().starts_with("file:///"));
        assert_eq!(step_detail(&d, 1).unwrap().console[0].text, "bad");
        assert!(step_detail(&d, 9).is_err());
        assert_eq!(bytes_per_step(&d)[0], (0, 10));
        let _ = std::fs::remove_dir_all(&d);
    }
}
