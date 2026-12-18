//! The script Studio runs in a page to understand it: which locator names the element at a
//! point, which element a [`Target`](crate::states::model::Target) names, whether the page is
//! idle, and a structural fingerprint of the screen. One library, installed once per document
//! as `window.__pyroFlow` (and a request counter as `window.__pyroRec`).
//!
//! Locator choice (the recorder's): the first that names exactly one visible element wins.
//! 1. role + accessible name (`getByRole('button', { name: 'Add' })`)
//! 2. label of a form control (`getByLabel`)
//! 3. placeholder (`getByPlaceholder`, stored as the css `[placeholder="..."]`)
//! 4. visible text (`getByText`)
//! 5. test id (`data-testid`)
//! 6. css: `#id`, else a path of `tag:nth-of-type(n)` up to the nearest ancestor with an id.

use serde_json::Value;

use crate::states::model::Target;

/// The library. Evaluates to the `__pyroFlow` object.
pub const LIB: &str = r#"(() => {
if (window.__pyroFlow && window.__pyroFlow.v === 2) return window.__pyroFlow;
const norm = (s) => String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
const lc = (s) => norm(s).toLowerCase();
const visible = (el) => {
  if (!el || !el.getBoundingClientRect) return false;
  const r = el.getBoundingClientRect();
  if (!(r.width > 0 || r.height > 0)) return false;
  const cs = getComputedStyle(el);
  return cs.visibility !== 'hidden' && cs.display !== 'none';
};
const textOf = (el) => norm(el.textContent);
const labelOf = (el) => {
  let parts = [];
  if (el.id) { for (const l of document.querySelectorAll('label')) if (l.htmlFor === el.id) parts.push(textOf(l)); }
  if (!parts.length) { const l = el.closest && el.closest('label'); if (l) parts.push(textOf(l)); }
  return norm(parts.join(' '));
};
const roleOf = (el) => {
  const ex = el.getAttribute && el.getAttribute('role');
  if (ex) return ex.split(/\s+/)[0];
  const t = el.tagName.toLowerCase();
  if (t === 'button') return 'button';
  if (t === 'a') return el.hasAttribute('href') ? 'link' : null;
  if (t === 'input') {
    const ty = (el.getAttribute('type') || 'text').toLowerCase();
    if (ty === 'checkbox') return 'checkbox';
    if (ty === 'radio') return 'radio';
    if (ty === 'button' || ty === 'submit' || ty === 'reset' || ty === 'image') return 'button';
    if (ty === 'range') return 'slider';
    if (ty === 'number') return 'spinbutton';
    if (ty === 'search') return 'searchbox';
    if (ty === 'hidden' || ty === 'password' || ty === 'file') return null;
    return 'textbox';
  }
  if (t === 'textarea') return 'textbox';
  if (t === 'select') return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
  if (/^h[1-6]$/.test(t)) return 'heading';
  if (t === 'img') return el.getAttribute('alt') === '' ? 'presentation' : 'img';
  if (t === 'ul' || t === 'ol') return 'list';
  if (t === 'li') return 'listitem';
  if (t === 'nav') return 'navigation';
  if (t === 'main') return 'main';
  if (t === 'dialog') return 'dialog';
  if (t === 'table') return 'table';
  if (t === 'option') return 'option';
  if (t === 'summary') return 'button';
  return null;
};
const nameOf = (el) => {
  const a = el.getAttribute('aria-label');
  if (a && norm(a)) return norm(a);
  const lb = el.getAttribute('aria-labelledby');
  if (lb) { const t = norm(lb.split(/\s+/).map((i) => document.getElementById(i)).filter(Boolean).map(textOf).join(' ')); if (t) return t; }
  const t = el.tagName.toLowerCase();
  if (t === 'input') {
    const ty = (el.getAttribute('type') || 'text').toLowerCase();
    if (ty === 'submit' || ty === 'button' || ty === 'reset') return norm(el.value || (ty === 'submit' ? 'Submit' : ty === 'reset' ? 'Reset' : ''));
    if (ty === 'image') return norm(el.getAttribute('alt'));
  }
  if (t === 'input' || t === 'select' || t === 'textarea') {
    const l = labelOf(el);
    if (l) return l;
    return norm(el.getAttribute('placeholder') || el.getAttribute('title'));
  }
  if (t === 'img') return norm(el.getAttribute('alt') || el.getAttribute('title'));
  const r = roleOf(el);
  if (r === 'button' || r === 'link' || r === 'heading' || r === 'option' || r === 'tab' || r === 'menuitem' || r === 'listitem' || r === 'dialog') return textOf(el) || norm(el.getAttribute('title'));
  return norm(el.getAttribute('title'));
};
const all = () => Array.from(document.querySelectorAll('body *'));
const byRole = (role, name) => all().filter((el) => roleOf(el) === role && (name == null || lc(nameOf(el)).includes(lc(name))) && visible(el));
const byLabel = (label) => all().filter((el) => /^(input|select|textarea)$/i.test(el.tagName) && lc(labelOf(el)).includes(lc(label)) && visible(el));
const byText = (text) => {
  const t = lc(text);
  const hits = all().filter((el) => !/^(script|style)$/i.test(el.tagName) && lc(el.textContent).includes(t) && visible(el));
  return hits.filter((el) => !hits.some((o) => o !== el && el.contains(o)));
};
const byCss = (css) => { try { return Array.from(document.querySelectorAll(css)); } catch (e) { return []; } };
const find = (t) => {
  if (t.role) return byRole(t.role, t.name);
  if (t.label) return byLabel(t.label);
  if (t.text) return byText(t.text);
  if (t.test_id) return byCss('[data-testid="' + String(t.test_id).replace(/"/g, '\\"') + '"]');
  if (t.css) return byCss(t.css);
  return [];
};
const cssPath = (el) => {
  if (el.id && byCss('#' + CSS.escape(el.id)).length === 1) return '#' + CSS.escape(el.id);
  const parts = [];
  let e = el;
  while (e && e.nodeType === 1 && e.tagName.toLowerCase() !== 'html') {
    if (e.id && byCss('#' + CSS.escape(e.id)).length === 1) { parts.unshift('#' + CSS.escape(e.id)); break; }
    const tag = e.tagName.toLowerCase();
    if (tag === 'body') { parts.unshift('body'); break; }
    const sibs = Array.from(e.parentNode.children).filter((c) => c.tagName === e.tagName);
    parts.unshift(sibs.length > 1 ? tag + ':nth-of-type(' + (sibs.indexOf(e) + 1) + ')' : tag);
    e = e.parentNode;
  }
  return parts.join(' > ');
};
const q = (s) => String(s).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
const INTERACTIVE = 'button, a[href], input, select, textarea, summary, label, [role=button], [role=link], [role=checkbox], [role=radio], [role=tab], [role=menuitem], [role=switch]';
const interactive = (el) => {
  const c = el.closest ? el.closest(INTERACTIVE) : null;
  if (c && c.tagName.toLowerCase() === 'label') {
    const ctl = c.control || c.querySelector('input, select, textarea') || (c.htmlFor && document.getElementById(c.htmlFor));
    return ctl || c;
  }
  return c || el;
};
const describe = (el) => {
  const tag = el.tagName.toLowerCase();
  const role = roleOf(el), name = nameOf(el);
  const type = tag === 'input' ? (el.getAttribute('type') || 'text').toLowerCase() : null;
  const form = tag === 'input' || tag === 'select' || tag === 'textarea';
  const info = { tag, role, name, type, checked: el.checked === true, value: form ? String(el.value == null ? '' : el.value) : null, textField: (tag === 'textarea' || (tag === 'input' && !/^(checkbox|radio|button|submit|reset|image|range|file|color)$/.test(type))) };
  let target = null, how = '';
  if (role && name && byRole(role, name).length === 1) { target = { role, name }; how = 'role'; }
  if (!target && form) {
    const l = labelOf(el);
    if (l && byLabel(l).length === 1) { target = { label: l }; how = 'label'; }
    const ph = el.getAttribute('placeholder');
    if (!target && ph && byCss('[placeholder="' + q(ph) + '"]').length === 1) { target = { css: '[placeholder="' + q(ph) + '"]' }; how = 'placeholder'; }
  }
  if (!target) {
    const own = norm(Array.from(el.childNodes).filter((n) => n.nodeType === 3).map((n) => n.nodeValue).join(' ')) || textOf(el);
    if (own && own.length <= 80 && byText(own).length === 1 && byText(own)[0] === el) { target = { text: own }; how = 'text'; }
  }
  const tid = el.getAttribute('data-testid');
  if (!target && tid && byCss('[data-testid="' + q(tid) + '"]').length === 1) { target = { test_id: tid }; how = 'testid'; }
  if (!target) { target = { css: cssPath(el) }; how = 'css'; }
  info.target = target;
  info.how = how;
  return info;
};
const F = {
  v: 2,
  install() {
    if (window.__pyroRec) return false;
    const r = (window.__pyroRec = { inflight: 0, requests: 0 });
    const f = window.fetch;
    if (f) {
      window.fetch = function () {
        r.inflight++; r.requests++;
        let p;
        try { p = f.apply(this, arguments); } catch (e) { r.inflight--; throw e; }
        const done = () => { r.inflight--; };
        p.then(done, done);
        return p;
      };
    }
    if (window.XMLHttpRequest) {
      const send = XMLHttpRequest.prototype.send;
      XMLHttpRequest.prototype.send = function () {
        r.inflight++; r.requests++;
        let n = false;
        const done = () => { if (!n) { n = true; r.inflight--; } };
        this.addEventListener('loadend', done);
        try { return send.apply(this, arguments); } catch (e) { done(); throw e; }
      };
    }
    return true;
  },
  state() {
    const had = !!window.__pyroRec;
    F.install();
    return { fresh: !had, href: location.pathname + location.search, requests: window.__pyroRec.requests, inflight: window.__pyroRec.inflight };
  },
  at(x, y) {
    const el = document.elementFromPoint(x, y);
    return el ? describe(interactive(el)) : null;
  },
  active() {
    const el = document.activeElement;
    if (!el || el === document.body || el === document.documentElement) return null;
    return describe(el);
  },
  activeValue() {
    const el = document.activeElement;
    return el && 'value' in el ? String(el.value) : null;
  },
  count(t) { return find(t).length; },
  // The center of the first element `t` names, scrolled into view; null when it names none.
  center(t) {
    const els = find(t).filter(visible);
    const el = els[0] || find(t)[0];
    if (!el) return null;
    if (el.scrollIntoView) el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2, matches: els.length, tag: el.tagName.toLowerCase(), visible: visible(el) };
  },
  focus(t, select) {
    const el = find(t)[0];
    if (!el) return false;
    el.focus();
    if (select && el.select) el.select();
    return document.activeElement === el;
  },
  visible(t) { return find(t).some(visible); },
  isChecked(t) { const el = find(t)[0]; return el ? el.checked === true : null; },
  idle() { return window.__pyroRec ? window.__pyroRec.inflight === 0 : true; },
  fingerprint() {
    const tokens = new Set();
    for (const el of all()) {
      const tag = el.tagName.toLowerCase();
      if (/^(script|style|link|meta|template|noscript|svg|path)$/.test(tag) || !visible(el)) continue;
      const own = norm(Array.from(el.childNodes).filter((n) => n.nodeType === 3).map((n) => n.nodeValue).join(' ')).slice(0, 60);
      if (/^(input|select|textarea)$/.test(tag)) tokens.add(tag + '|' + (el.getAttribute('type') || '') + '|' + (nameOf(el) || el.getAttribute('name') || ''));
      else if (own) tokens.add(tag + '|' + own);
      else if (/^(button|a|img|dialog|form|table|nav|main)$/.test(tag)) tokens.add(tag + '|' + nameOf(el).slice(0, 60));
    }
    return { route: location.pathname + location.search, title: document.title, tokens: Array.from(tokens).sort() };
  },
};
return (window.__pyroFlow = F);
})()"#;

/// A script that runs `expr` on the library (`at(1, 2)` is `F.at(1, 2)`) and returns its
/// value as JSON text.
pub fn call(expr: &str) -> String {
    format!("(() => {{ const F = {LIB}; return JSON.stringify(F.{expr}); }})()")
}

/// A target as the library's JSON.
pub fn target_json(t: &Target) -> String {
    let mut m = serde_json::Map::new();
    if let Some(v) = &t.role {
        m.insert("role".into(), Value::String(v.clone()));
        if let Some(n) = &t.name {
            m.insert("name".into(), Value::String(n.clone()));
        }
    } else if let Some(v) = &t.label {
        m.insert("label".into(), Value::String(v.clone()));
    } else if let Some(v) = &t.text {
        m.insert("text".into(), Value::String(v.clone()));
    } else if let Some(v) = &t.test_id {
        m.insert("test_id".into(), Value::String(v.clone()));
    } else if let Some(v) = &t.css {
        m.insert("css".into(), Value::String(v.clone()));
    }
    Value::Object(m).to_string()
}

/// The target of the library's `{role, name} | {label} | {css} | {text} | {test_id}` answer.
pub fn target_from(v: &Value) -> Target {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    Target { role: s("role"), name: s("name"), text: s("text"), label: s("label"), css: s("css"), test_id: s("test_id") }
}
