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
  // Resolves when nothing changed for `quiet` ms (or after `max` ms of changes), then once nothing in view is
  // loading (spinners, skeletons, aria-busy; at most `busyMax` ms in all): {changes since n0, ms, busy}.
  F.quiet = (n0, quiet, max, busyMax) => new Promise(res => {
    const t0 = performance.now(); busyMax = Math.max(busyMax || 0, max);
    const check = () => {
      const now = performance.now(), idle = now - F.at, el = now - t0;
      const still = (idle >= quiet && el >= Math.min(quiet, 60)) || el >= max;
      if (still) { const b = F.busy(); if (!b || el >= busyMax) return res({ changes: F.n - n0, ms: Math.round(el), busy: b }); }
      setTimeout(check, still ? 50 : Math.max(1, Math.min(quiet - idle, max - el)));
    };
    check();
  });
  // Resolves on the next change after n0, or after `max` ms.
  F.next = (n0, max) => new Promise(res => {
    if (F.n !== n0) return res(F.n);
    const t = setTimeout(() => res(F.n), max);
    F.wake.push(() => { clearTimeout(t); res(F.n); });
  });
  // A rich editor's text, one line per paragraph (ProseMirror, Lexical, Quill, CodeMirror 6, Slate…), where
  // innerText would put blank lines between paragraphs.
  const BLOCK = /^(P|DIV|LI|H[1-6]|PRE|BLOCKQUOTE|TR)$/;
  const edText = el => {
    let out = '';
    const walk = n => {
      for (const c of n.childNodes) {
        if (c.nodeType === 3) out += c.data;
        else if (c.nodeType !== 1 || c.getAttribute('aria-hidden') === 'true' || c.contentEditable === 'false') continue;
        else if (c.tagName === 'BR') out += '\n';
        else if (BLOCK.test(c.tagName)) {
          if (out && !out.endsWith('\n')) out += '\n';
          const at = out.length; walk(c);
          if (out.length === at || !out.endsWith('\n')) out += '\n';
        } else walk(c);
      }
    };
    walk(el);
    return out.replace(/\n$/, '');
  };
  F.text = el => {
    // Monaco types through a hidden textarea: its text is the drawn lines (those in view).
    const monaco = el.closest && el.closest('.monaco-editor');
    if (monaco) return [...monaco.querySelectorAll('.view-line')].sort((a, b) => a.offsetTop - b.offsetTop).map(l => l.textContent.replace(/\u00a0/g, ' ')).join('\n');
    if (el.isContentEditable) return edText(el);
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
  // ---- Modern pages: what is loading, what the page is made with, banners, walls, and finding what isn't drawn yet.
  const shown = e => { const r = e.getBoundingClientRect(); return r.width > 1 && r.height > 1 && r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth && (!e.checkVisibility || e.checkVisibility({ opacityProperty: true, visibilityProperty: true })); };
  F.shown = shown;
  const label = e => ((e.innerText || e.value || e.getAttribute('aria-label') || e.title || '') + '').replace(/\s+/g, ' ').trim();
  const LOADER = '[aria-busy="true"], [role=progressbar]:not([aria-valuenow]), [class*="skeleton" i], [class*="shimmer" i], [class*="spinner" i], [class*="loading-indicator" i], [class*="loader" i]:not(html):not(body), [data-loading="true"]';
  // What is still loading in view ('' when nothing is).
  F.busy = () => { for (const e of document.querySelectorAll(LOADER)) if (shown(e) && e.getBoundingClientRect().width < innerWidth * 0.98) return (e.getAttribute('aria-label') || String(e.className && e.className.baseVal === undefined ? e.className : '') || e.tagName).slice(0, 40); return ''; };
  // Every open shadow root (web components) and the document: where to search.
  F.roots = () => { const roots = [document]; for (let i = 0; i < roots.length && i < 400; i++) for (const e of roots[i].querySelectorAll('*')) if (e.shadowRoot) roots.push(e.shadowRoot); return roots; };
  const all = sel => { const out = []; for (const r of F.roots()) out.push(...r.querySelectorAll(sel)); return out; };
  const MORE = /^(load|show|see|view) (more|all)|^more (results|items|posts)|^voir (plus|tout)|^afficher plus|^charger plus|^mehr (laden|anzeigen)|^cargar más|^ver más|^mostra altri/i;
  // A "load more" button in view.
  F.loadMore = () => all('button, [role=button], a').find(e => shown(e) && MORE.test(label(e))) || null;
  const REJECT = /^(reject|decline|refuse|deny|disagree)( all| everything)?( cookies)?$|only (necessary|essential|required)|(necessary|essential|required) (cookies )?only|continue without (accepting|agreeing)|^tout refuser|^refuser( tout| et fermer| les cookies)?$|continuer sans accepter|nur (notwendige|erforderliche)|alle ablehnen|^ablehnen$|^rechazar( todo| todas)?$|^rifiuta( tutto)?$|^weigeren$|^odrzuć/i;
  const CMP = '#onetrust-reject-all-handler, #CybotCookiebotDialogBodyButtonDecline, #didomi-notice-disagree-button, [data-testid="uc-deny-all-button"], #tarteaucitronAllDenied2, .cky-btn-reject, .cmplz-deny, .fc-cta-do-not-consent, .sp_choice_type_REJECT_ALL, #truste-consent-required';
  const COOKIE_WORDS = /cookie|consent|gdpr|rgpd|tracking|traceurs|datenschutz|privacy|confidentialit/i;
  // A cookie / consent banner in view, if any.
  F.banner = () => {
    const c = all('[id*=cookie i], [class*=cookie i], [id*=consent i], [class*=consent i], [id*=gdpr i], [class*=cmp i], [id*=didomi i], [role=dialog], [role=alertdialog], dialog[open], [aria-modal=true]');
    return c.find(e => shown(e) && COOKIE_WORDS.test((e.innerText || '').slice(0, 3000)) && e.querySelector('button, [role=button], a')) || null;
  };
  // Declines non-essential cookies when a banner offers it: the button's words, 'banner' (no decline button: left
  // for the user), or null (no banner).
  F.declineCookies = () => {
    const known = all(CMP).find(shown);
    const b = F.banner();
    const btn = known || (b && [...b.querySelectorAll('button, [role=button], a, input[type=button], input[type=submit]')].find(x => shown(x) && REJECT.test(label(x))));
    if (btn) { const t = label(btn) || 'reject'; btn.click(); return t.slice(0, 40); }
    return b ? 'banner' : null;
  };
  const host = location.hostname;
  // The kind of page, and what Foxy should do differently: [notes for the model, flags].
  F.traits = () => {
    const q = s => document.querySelector(s), notes = [], flags = {};
    const fw = [];
    if (q('#__next, script#__NEXT_DATA__')) fw.push('React/Next.js'); else if (q('#___gatsby')) fw.push('React/Gatsby'); else if (q('[data-reactroot], #root > div, [data-reactid]')) fw.push('React');
    if (q('#__nuxt, #__layout')) fw.push('Vue/Nuxt'); else if (q('[data-v-app], #app[data-v-app]') || [...document.querySelectorAll('body *')].slice(0, 300).some(e => [...e.attributes].some(a => a.name.startsWith('data-v-')))) fw.push('Vue');
    if (q('[ng-version], [_nghost-ng-c], app-root')) fw.push('Angular');
    if (q('[class*="svelte-"]')) fw.push('Svelte');
    if (q('astro-island')) fw.push('Astro');
    if (q('[q\\:container]')) fw.push('Qwik');
    if (q('.ember-view')) fw.push('Ember');
    const wc = [...document.querySelectorAll('body *')].slice(0, 2000).filter(e => e.tagName.includes('-') && e.shadowRoot).length;
    if (wc) fw.push('web components (' + wc + ')');
    if (fw.length) notes.push('made with ' + fw.join(', '));
    const virt = q('[class*="react-window" i], [class*="ReactVirtualized" i], [data-virtuoso-scroller], [data-test-id="virtuoso-scroller"], .ag-body-viewport, .ag-center-cols-viewport, cdk-virtual-scroll-viewport, .vue-recycle-scroller, [class*="virtual-list" i], [class*="virtualized" i], [class*="VirtualScroll" i]');
    const rc = q('[aria-rowcount]'), rows = rc ? +rc.getAttribute('aria-rowcount') : 0;
    if (virt || (rows > 0 && rows > rc.querySelectorAll('[role=row]').length + 2)) { flags.virtual = true; notes.push('a virtualized list' + (rows ? ' of ' + rows + ' rows' : '') + ': only the rows in view exist; find_text scrolls it to reach the others'); }
    if (F.loadMore()) { flags.more = true; notes.push('a "load more" button: find_text presses it while searching'); }
    const b = F.busy(); if (b) { flags.busy = true; notes.push('still loading (' + b + ')'); }
    const canvases = [...document.querySelectorAll('canvas')].filter(shown);
    const area = canvases.reduce((s, c) => { const r = c.getBoundingClientRect(); return s + r.width * r.height; }, 0);
    if (area > innerWidth * innerHeight * 0.4 || /(^|\.)(docs\.google\.com|figma\.com|excalidraw\.com|miro\.com|canva\.com|tldraw\.com|photopea\.com)$/.test(host)) {
      flags.canvas = true; notes.push('drawn on a canvas: its content is not in this table; use the app\'s keyboard shortcuts, its accessibility mode (Google Docs: ctrl+alt+z), or see_screen');
    }
    const captcha = [...document.querySelectorAll('iframe')].find(f => /recaptcha|hcaptcha|challenges\.cloudflare\.com|turnstile|arkoselabs|funcaptcha|geetest|captcha/i.test(f.src || '') && shown(f))
      || q('.g-recaptcha, .h-captcha, .cf-turnstile, #challenge-form, #cf-challenge-running') || (/^just a moment|attention required|verify you are human|are you a robot/i.test(document.title));
    if (captcha) { flags.captcha = true; notes.push('a CAPTCHA / bot check: Foxy never solves these; ask the user to do it, then go on'); }
    const pw = all('input[type=password]').find(shown);
    if (pw) { flags.login = true; notes.push('a sign-in form: the user signs in themselves (Foxy never types passwords); ask them'); }
    if (F.banner()) { flags.cookies = true; notes.push('a cookie banner'); }
    return { notes, flags, fw };
  };
  // The element showing `needle` (case-insensitive), through open shadow roots; drawn ones first.
  F.find = needle => {
    const w = needle.toLowerCase().replace(/\s+/g, ' ').trim();
    let hidden = null;
    for (const r of F.roots()) {
      const tw = document.createTreeWalker(r, NodeFilter.SHOW_TEXT);
      for (let n = tw.nextNode(); n; n = tw.nextNode()) {
        if (!n.data.toLowerCase().includes(w.slice(0, 60))) continue;
        const e = n.parentElement; if (!e) continue;
        if (e.getClientRects().length) return e; hidden = hidden || e;
      }
      for (const e of r.querySelectorAll('[aria-label], [title], [alt], input[value]')) if (label(e).toLowerCase().includes(w) && e.getClientRects().length) return e;
    }
    return null;
  };
  // Boxes that scroll: virtualized lists first, then the biggest scrollable box in view, then the page.
  F.scrollers = () => {
    const out = [], seen = new Set();
    const ok = e => e && e.scrollHeight > e.clientHeight + 40 && /(auto|scroll|overlay)/.test(getComputedStyle(e).overflowY);
    for (const v of all('[class*="react-window" i], [class*="ReactVirtualized__Grid" i], [data-virtuoso-scroller], .ag-body-viewport, .ag-center-cols-viewport, cdk-virtual-scroll-viewport, .vue-recycle-scroller, [class*="virtual-list" i], [class*="virtualized" i], [aria-rowcount]')) {
      let e = v; for (let i = 0; e && i < 4 && !ok(e); i++) e = e.parentElement;
      if (ok(e) && !seen.has(e)) { seen.add(e); out.push(e); }
    }
    const boxes = all('div, section, main, ul, ol, table, tbody').filter(e => shown(e) && ok(e) && !seen.has(e)).sort((a, b) => b.clientHeight * b.clientWidth - a.clientHeight * a.clientWidth).slice(0, 3);
    out.push(...boxes, document.scrollingElement);
    return out;
  };
  // One step of a search for `needle`: found (and scrolled to the middle), or the i-th scroller moved on.
  F.step = (needle, i) => {
    const e = F.find(needle);
    if (e) { e.scrollIntoView({ block: 'center', inline: 'nearest' }); return { found: true }; }
    const s = F.scrollers()[i];
    if (!s) return { done: true };
    const before = s.scrollTop, h = s.scrollHeight;
    s.scrollTop = before + Math.max(150, s.clientHeight * 0.8);
    if (s === document.scrollingElement) window.scrollTo(0, s.scrollTop);
    return { moved: s.scrollTop > before + 1, height: h, n: F.n };
  };
  F.pressMore = () => { const m = F.loadMore(); if (!m) return ''; const t = label(m); m.click(); return t.slice(0, 40); };
  // Brings el out from under a sticky header (or anything fixed): centred, then a check.
  F.clear = el => { el.scrollIntoView({ block: 'center', inline: 'center' }); return F.hit(el); };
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
