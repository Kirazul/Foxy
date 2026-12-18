//! The page-side helpers, fixed in Foxy's code (the model never sends script). They run in an isolated world
//! named "foxy": they see the page's DOM but not its scripts, and the page can't see or change them.

/// Installs `__foxy` once per document (idempotent). Every function declaration below starts with it.
const INSTALL: &str = r#"
if (!globalThis.__foxy) {
  const F = globalThis.__foxy = { n: 0, at: performance.now(), wake: [] };
  const bump = () => { F.n++; F.at = performance.now(); const w = F.wake; F.wake = []; for (const f of w) f(); };
  new MutationObserver(r => { F.n += r.length - 1; bump(); })
    .observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  for (const t of ['input', 'change', 'focusin', 'scroll']) addEventListener(t, bump, { capture: true, passive: true });
  // Resolves when nothing changed for `quiet` ms, or after `max` ms: {changes since n0, ms}.
  F.quiet = (n0, quiet, max) => new Promise(res => {
    const t0 = performance.now();
    const check = () => {
      const now = performance.now(), idle = now - F.at;
      if ((idle >= quiet && now - t0 >= Math.min(quiet, 60)) || now - t0 >= max) return res({ changes: F.n - n0, ms: Math.round(now - t0) });
      setTimeout(check, Math.max(1, Math.min(quiet - idle, max - (now - t0))));
    };
    check();
  });
  // Resolves on the next change after n0, or after `max` ms.
  F.next = (n0, max) => new Promise(res => {
    if (F.n !== n0) return res(F.n);
    const t = setTimeout(() => res(F.n), max);
    F.wake.push(() => { clearTimeout(t); res(F.n); });
  });
  F.text = el => {
    if (el.isContentEditable) return el.innerText;
    if ('value' in el && typeof el.value === 'string') return el.value;
    return el.innerText || el.textContent || '';
  };
  F.editable = el => el.isContentEditable || el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !/^(checkbox|radio|button|submit|reset|file|image|range|color|hidden)$/i.test(el.type));
  F.multiline = el => el.isContentEditable || el.tagName === 'TEXTAREA';
  F.caretEnd = el => {
    el.focus({ preventScroll: true });
    if (el.isContentEditable) {
      const r = document.createRange(); r.selectNodeContents(el); r.collapse(false);
      const s = getSelection(); s.removeAllRanges(); s.addRange(r);
    } else if (typeof el.setSelectionRange === 'function') {
      try { const n = el.value.length; el.setSelectionRange(n, n); } catch (e) {}
    }
  };
  F.selectAll = el => {
    el.focus({ preventScroll: true });
    if (el.isContentEditable) {
      const r = document.createRange(); r.selectNodeContents(el);
      const s = getSelection(); s.removeAllRanges(); s.addRange(r);
    } else if (typeof el.select === 'function') { el.select(); }
  };
  // What covers the centre of `el`, if anything else does: '' when a click there reaches it.
  F.hit = el => {
    const r = el.getBoundingClientRect();
    if (r.width === 0 && r.height === 0) return 'no-box';
    const x = r.left + r.width / 2, y = r.top + r.height / 2;
    if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return 'outside';
    let top = document.elementFromPoint(x, y);
    while (top && top.shadowRoot) { const inner = top.shadowRoot.elementFromPoint(x, y); if (!inner || inner === top) break; top = inner; }
    if (!top || top === el || el.contains(top)) return '';
    // Above el in the composed tree (a field's own host, through the browser's shadow parts): not covering it.
    for (let up = el; up; up = up.parentNode || up.host) if (up === top) return '';
    if (el.labels && [...el.labels].some(l => l === top || l.contains(top))) return '';
    const name = (top.getAttribute('aria-label') || top.innerText || top.tagName).trim().slice(0, 40);
    return 'covered by ' + top.tagName.toLowerCase() + (name ? ' "' + name.replace(/\s+/g, ' ') + '"' : '');
  };
  F.where = el => { const r = el.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; };
  // Sets a value through the element's own (native) setter, then fires the events frameworks listen to.
  F.setNative = (el, v) => {
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : el.tagName === 'SELECT' ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, v);
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  };
  // A <select>: the option whose label or value matches (exactly, then case-insensitively, then by prefix).
  F.choose = (el, want) => {
    const opts = [...el.options], w = want.trim().toLowerCase();
    const o = opts.find(o => o.label === want || o.value === want) || opts.find(o => o.label.trim().toLowerCase() === w || o.value.toLowerCase() === w)
      || opts.find(o => o.label.trim().toLowerCase().startsWith(w));
    if (!o) return { ok: false, options: opts.map(o => o.label.trim()).slice(0, 30) };
    F.setNative(el, o.value);
    return { ok: el.value === o.value, now: el.selectedOptions[0] ? el.selectedOptions[0].label.trim() : '' };
  };
  // The readable text of the page: the main article if there is one, as plain lines (# headings, - items).
  F.read = () => {
    const skip = /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE|SVG|CANVAS|IFRAME|NAV|FOOTER|ASIDE|BUTTON|SELECT|INPUT|TEXTAREA|FORM)$/;
    const hidden = e => e.getAttribute('aria-hidden') === 'true' || e.hidden || (e.checkVisibility && !e.checkVisibility());
    const score = e => { let s = 0; for (const p of e.querySelectorAll('p')) s += Math.min(p.textContent.length, 600); return s; };
    let root = document.querySelector('article, [role=main], main, #mw-content-text, #content');
    if (!root || score(root) < 300) {
      let best = document.body, bs = score(document.body) * 0.5;
      for (const d of document.querySelectorAll('div, section')) { const s = score(d) - d.querySelectorAll('a').length * 8; if (s > bs) { best = d; bs = s; } }
      root = best;
    }
    const out = [];
    const walk = e => {
      for (const c of e.childNodes) {
        if (c.nodeType === 3) { const t = c.textContent.replace(/\s+/g, ' '); if (t.trim()) out.push(t); continue; }
        if (c.nodeType !== 1 || skip.test(c.tagName) || hidden(c)) continue;
        const tag = c.tagName, cls = (c.className && c.className.baseVal === undefined) ? c.className : '';
        if (/(^|\s)(reference|mw-editsection|navbox|infobox|sidebar|toc|reflist|noprint)(\s|$)/.test(cls)) continue;
        if (/^H[1-6]$/.test(tag)) { out.push('\n' + '#'.repeat(+tag[1]) + ' ' + c.innerText.trim() + '\n'); continue; }
        if (tag === 'LI') { out.push('\n- '); walk(c); continue; }
        if (tag === 'BR') { out.push('\n'); continue; }
        if (tag === 'TR') { out.push('\n' + [...c.cells].map(x => x.innerText.trim().replace(/\s+/g, ' ')).join(' | ')); continue; }
        const block = /^(P|DIV|SECTION|ARTICLE|UL|OL|TABLE|BLOCKQUOTE|PRE|FIGURE|DL|DT|DD|HEADER|MAIN)$/.test(tag);
        if (block) out.push('\n');
        walk(c);
        if (block) out.push('\n');
      }
    };
    walk(root);
    const text = out.join('').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
    return { title: document.title, url: location.href, text: text.length > 200 ? text : document.body.innerText };
  };
  // Does the page show `needle` (case-insensitive)?
  F.has = needle => (document.body ? document.body.innerText : '').toLowerCase().includes(needle.toLowerCase());
}
"#;

/// A function declaration for `Runtime.callFunctionOn` on an element: `body` uses `el` and `a` (the arguments).
pub fn on_element(body: &str) -> String {
    format!("function(...a) {{ {INSTALL}; const F = globalThis.__foxy; const el = this.nodeType === 3 ? this.parentElement : this; {body} }}")
}

/// An expression for `Runtime.evaluate` in the isolated world.
pub fn expr(body: &str) -> String {
    format!("(() => {{ {INSTALL}; const F = globalThis.__foxy; {body} }})()")
}

#[cfg(test)]
mod tests {
    #[test]
    fn helpers_never_run_page_or_model_text_as_code() {
        let all = super::INSTALL;
        for banned in ["eval(", "new Function", "setTimeout('", "innerHTML ="] {
            assert!(!all.contains(banned), "{banned}");
        }
        assert!(super::on_element("return F.text(el);").starts_with("function(...a)"));
    }
}
