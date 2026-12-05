// 注入瀏覽器 WebView 每個頁面的 runtime（由 page_runtime/mod.rs 把 __MCP_TOKEN__ 換成隨機暗號）。
//
// 安全：網頁內容不可信，所以
//   1. 暗號只存在這個閉包裡，並且在頁面自己的腳本執行前就先抓好 ipc.postMessage 等原生函式。
//   2. window.__mcp 是唯讀的；就算網頁去呼叫它，結果也只會回給 Rust，不會洩漏暗號。
(() => {
  'use strict';
  if (window.top !== window) return;
  if (window.__mcp) return;

  const TOKEN = '__MCP_TOKEN__';

  // 回報通道：優先用 wry 的 window.ipc；它不在時改用 WebView2 原生的 window.chrome.webview
  // （wry 在 Windows 上的 ipc 底層就是它，Rust 端會收到同樣的訊息）。
  // 兩個都必須在這裡、頁面自己的腳本執行前就抓好。不能事後輪詢等 window.ipc 出現：
  // 網頁可以搶先定義一個假的 window.ipc，把下面的暗號騙走。
  const pickChannel = () => {
    const native = window.ipc;
    if (native && typeof native.postMessage === 'function') {
      return { via: 'ipc', post: native.postMessage.bind(native) };
    }
    const wv = window.chrome && window.chrome.webview;
    if (wv && typeof wv.postMessage === 'function') {
      return { via: 'webview2', post: wv.postMessage.bind(wv) };
    }
    return null;
  };
  const channel = pickChannel();
  if (!channel) {
    // 沒有通道就沒辦法回報給 Rust；留在 WebView 的 console（DevTools）裡，方便排查。
    // Rust 端會在工具逾時時印出「這個頁面的 runtime 沒有回報過」。
    try {
      console.warn('[mcp] runtime not started: neither window.ipc nor window.chrome.webview is available');
    } catch (_) {
      /* console 被改壞就算了 */
    }
    return;
  }

  // 先把會用到的原生函式抓起來，避免網頁事後覆寫。
  const post = channel.post;
  const stringify = JSON.stringify.bind(JSON);
  const later = window.setTimeout.bind(window);
  const every = window.setInterval.bind(window);
  const getStyle = window.getComputedStyle.bind(window);
  const Observer = window.MutationObserver;
  const clock = Date.now.bind(Date);

  const NAV_ACK = '__navigating__'; // 要跟 browser/navigation.rs 的 NAV_ACK 一致（page_runtime/mod.rs 有測試會檢查）
  const SNAPSHOT_MAX = 40000;

  const sleep = (ms) => new Promise((resolve) => later(resolve, ms));
  const clamp = (n, lo, hi) => Math.min(hi, Math.max(lo, n));

  // 等頁面穩定：載入完成，而且畫面有一小段時間（quietMs）沒有再變動。
  // 有 maxMs 的上限，所以一直在動的頁面（輪播、時鐘）不會把呼叫卡住。
  const settle = async (maxMs, quietMs) => {
    const deadline = clock() + maxMs;
    while (document.readyState !== 'complete' && clock() < deadline) await sleep(50);
    if (typeof Observer !== 'function' || !document.documentElement) return;
    let last = clock();
    const watcher = new Observer(() => {
      last = clock();
    });
    watcher.observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      characterData: true,
    });
    try {
      while (clock() < deadline && clock() - last < quietMs) await sleep(50);
    } finally {
      watcher.disconnect();
    }
  };
  const num = (v, fallback) => (typeof v === 'number' && isFinite(v) ? v : fallback);

  const send = (obj) => {
    obj.t = TOKEN;
    try {
      post(stringify(obj));
    } catch (_) {
      /* 回報通道不可用就算了 */
    }
  };

  let lastUrl = '';
  let lastTitle = '';
  const reportPage = () => {
    try {
      const url = location.href;
      const title = document.title || '';
      if (url === lastUrl && title === lastTitle) return;
      lastUrl = url;
      lastTitle = title;
      send({ kind: 'page', url, title });
    } catch (_) {
      /* 頁面還沒準備好 */
    }
  };
  document.addEventListener('DOMContentLoaded', reportPage);
  window.addEventListener('load', reportPage);
  window.addEventListener('pageshow', reportPage);
  window.addEventListener('popstate', reportPage);
  window.addEventListener('hashchange', reportPage);
  // 單頁應用用 pushState 換網址、或標題被改，這裡一併抓到。
  // 參數順序是 (處理函式, 毫秒)：寫反的話數字會被當成字串程式碼，在強制 Trusted Types 的頁面
  // （例如 YouTube）會丟 TypeError，整個 runtime 就不會啟動。
  every(reportPage, 1000);

  let refs = [null]; // refs[n] = 元素，編號從 1 開始，每次 snapshot 重建

  const getEl = (ref) => {
    const n = Number(ref);
    if (!Number.isInteger(n) || n < 1) {
      throw new Error('ref must be a positive integer from the latest snapshot.');
    }
    const el = refs[n];
    if (!el || !el.isConnected) {
      throw new Error(`ref ${n} is not valid any more. Call snapshot again to get fresh refs.`);
    }
    return el;
  };

  const squash = (s, max) => {
    const t = String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
    return max && t.length > max ? t.slice(0, max) + '…' : t;
  };

  const visible = (el) => {
    if (typeof el.checkVisibility === 'function') {
      if (!el.checkVisibility({ checkVisibilityCSS: true })) return false;
    } else {
      const cs = getStyle(el);
      if (cs.display === 'none' || cs.visibility === 'hidden') return false;
    }
    return true;
  };

  const hasBox = (el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 || r.height > 0;
  };

  const INTERACTIVE = [
    'a[href]',
    'button',
    'input:not([type=hidden])',
    'select',
    'textarea',
    'summary',
    '[role=button]',
    '[role=link]',
    '[role=checkbox]',
    '[role=radio]',
    '[role=switch]',
    '[role=tab]',
    '[role=menuitem]',
    '[role=option]',
    '[role=combobox]',
    '[role=textbox]',
    '[role=searchbox]',
    '[contenteditable=""]',
    '[contenteditable="true"]',
    '[onclick]',
    '[tabindex]:not([tabindex="-1"])',
  ].join(',');

  const SKIP_TAGS = new Set([
    'SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'META', 'LINK', 'TITLE',
    'SVG', 'CANVAS', 'VIDEO', 'AUDIO', 'OBJECT', 'EMBED',
  ]);

  const BLOCK_TAGS = new Set([
    'ADDRESS', 'ARTICLE', 'ASIDE', 'BLOCKQUOTE', 'DD', 'DETAILS', 'DIV', 'DL', 'DT',
    'FIELDSET', 'FIGCAPTION', 'FIGURE', 'FOOTER', 'FORM', 'H1', 'H2', 'H3', 'H4', 'H5',
    'H6', 'HEADER', 'HR', 'LI', 'MAIN', 'NAV', 'OL', 'P', 'PRE', 'SECTION', 'TABLE',
    'TR', 'UL', 'BR',
  ]);

  const labelOf = (el) => {
    const aria = el.getAttribute('aria-label');
    if (aria && aria.trim()) return squash(aria, 80);

    const by = el.getAttribute('aria-labelledby');
    if (by) {
      const text = by
        .split(/\s+/)
        .map((id) => {
          const n = document.getElementById(id);
          return n ? n.textContent : '';
        })
        .join(' ');
      if (text.trim()) return squash(text, 80);
    }

    const tag = el.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
      if (el.labels && el.labels.length) {
        const t = squash(el.labels[0].textContent, 80);
        if (t) return t;
      }
      const type = (el.getAttribute('type') || '').toLowerCase();
      if (['submit', 'button', 'reset'].includes(type) && el.value) return squash(el.value, 80);
      if (type === 'image' && el.alt) return squash(el.alt, 80);
      const ph = el.getAttribute('placeholder');
      if (ph && ph.trim()) return squash(ph, 80);
      const title = el.getAttribute('title');
      if (title && title.trim()) return squash(title, 80);
      return squash(el.getAttribute('name') || '', 80);
    }

    const text = squash(el.innerText || el.textContent, 80);
    if (text) return text;
    const img = el.querySelector && el.querySelector('img[alt]');
    if (img && img.alt.trim()) return squash(img.alt, 80);
    const title = el.getAttribute('title');
    if (title && title.trim()) return squash(title, 80);
    return '';
  };

  const describe = (el) => {
    const tag = el.tagName.toLowerCase();
    const role = (el.getAttribute('role') || '').toLowerCase();
    const label = labelOf(el);
    const q = label ? ` "${label}"` : '';
    const dis = el.disabled || el.getAttribute('aria-disabled') === 'true' ? ' (disabled)' : '';

    if (tag === 'a') {
      let href = '';
      try {
        href = el.href || '';
      } catch (_) {}
      return `link${q}${href ? ' → ' + squash(href, 120) : ''}${dis}`;
    }
    if (tag === 'input') {
      const type = (el.getAttribute('type') || 'text').toLowerCase();
      if (type === 'checkbox' || type === 'radio') {
        return `${type}${q} [${el.checked ? 'checked' : 'unchecked'}]${dis}`;
      }
      if (['submit', 'button', 'reset', 'image'].includes(type)) return `button${q}${dis}`;
      if (type === 'file') return `file input${q}${dis}`;
      if (type === 'password') {
        return `textbox(password)${q} value=(${el.value.length} chars hidden)${dis}`;
      }
      return `textbox(${type})${q} value="${squash(el.value, 80)}"${dis}`;
    }
    if (tag === 'textarea') return `textbox${q} value="${squash(el.value, 80)}"${dis}`;
    if (tag === 'select') {
      const opts = Array.from(el.options).slice(0, 15).map((o) => squash(o.text, 40));
      const sel = el.selectedOptions && el.selectedOptions[0];
      const more = el.options.length > 15 ? ` | … (${el.options.length} total)` : '';
      return `select${q} selected="${sel ? squash(sel.text, 40) : ''}" options: ${opts.join(' | ')}${more}${dis}`;
    }
    if (tag === 'button' || role === 'button') return `button${q}${dis}`;
    if (tag === 'summary') return `button${q} (expand/collapse)`;
    if (el.isContentEditable) return `textbox${q} value="${squash(el.textContent, 80)}"${dis}`;
    if (role) {
      const checked = el.getAttribute('aria-checked');
      const state = checked ? ` [${checked === 'true' ? 'checked' : 'unchecked'}]` : '';
      return `${role}${q}${state}${dis}`;
    }
    return `clickable${q}${dis}`;
  };

  // ---- snapshot：範圍（target）、大綱（depth）與編號 ----

  const DEPTH_MAX = 30;

  // 大綱模式把這些元素當成「區塊」。depth 算的是區塊的巢狀層數，不是 DOM 的層數：
  // 現代網頁的 div 常常巢狀十幾層，用 DOM 層數的話 depth 幾乎沒有意義。
  const SECTION_TAGS = new Set([
    'NAV', 'MAIN', 'SECTION', 'ARTICLE', 'ASIDE', 'HEADER', 'FOOTER', 'FORM',
    'UL', 'OL', 'TABLE', 'DIALOG', 'DETAILS', 'FIELDSET',
  ]);
  const SECTION_ROLES = new Set([
    'navigation', 'main', 'region', 'dialog', 'alertdialog', 'form', 'search', 'banner',
    'contentinfo', 'complementary', 'article', 'list', 'listbox', 'menu', 'menubar', 'tablist',
    'tree', 'grid', 'table', 'toolbar',
  ]);
  // 只有這些區塊才拿裡面的第一個標題當名字；main / header 這類大區塊的第一個標題會誤導。
  const HEADING_NAMED = new Set(['SECTION', 'ARTICLE', 'ASIDE', 'DIALOG', 'FORM', 'FIELDSET']);
  const DISPLAY_BLOCK = /^(block|flex|grid|list-item|table|flow-root)/;

  const isSection = (el) =>
    SECTION_TAGS.has(el.tagName) || SECTION_ROLES.has((el.getAttribute('role') || '').toLowerCase());

  const blockish = (el) =>
    BLOCK_TAGS.has(el.tagName) ||
    el.tagName === 'TD' ||
    el.tagName === 'TH' ||
    DISPLAY_BLOCK.test(getStyle(el).display);

  const kindOf = (el) => (el.getAttribute('role') || el.tagName).toLowerCase();

  const sectionName = (el) => {
    const aria = el.getAttribute('aria-label');
    if (aria && aria.trim()) return squash(aria, 60);
    const by = el.getAttribute('aria-labelledby');
    if (by) {
      const text = by
        .split(/\s+/)
        .map((id) => {
          const n = document.getElementById(id);
          return n ? n.textContent : '';
        })
        .join(' ');
      if (text.trim()) return squash(text, 60);
    }
    let named = null;
    if (HEADING_NAMED.has(el.tagName)) named = el.querySelector('h1,h2,h3,h4,h5,h6');
    else if (el.tagName === 'DETAILS') named = el.querySelector('summary');
    else if (el.tagName === 'TABLE') named = el.querySelector('caption');
    return named ? squash(named.textContent, 60) : '';
  };

  const quoted = (name) => (name ? ` "${name}"` : '');

  const countInteractive = (el) => {
    let n = 0;
    el.querySelectorAll(INTERACTIVE).forEach((c) => {
      if (visible(c) && hasBox(c)) n++;
    });
    return n;
  };

  // 被 depth 摺起來的區塊：給編號，讓 snapshot 的 target 可以展開它。
  const collapsedLine = (el) => {
    const chars = String(el.innerText || '').trim().length;
    return `${kindOf(el)}${quoted(sectionName(el))} — ${countInteractive(el)} interactive, ~${chars} chars (collapsed)`;
  };

  // target 那一行：互動元素照平常的寫法，其他元素（區塊、find 找到的段落）寫種類和名字。
  const elementLine = (el) => {
    if (el.matches(INTERACTIVE)) return describe(el);
    const name = sectionName(el) || squash(el.innerText != null ? el.innerText : el.textContent, 60);
    return `${kindOf(el)}${quoted(name)}`;
  };

  // 產生編號的函式。target 的 snapshot 只重新看頁面的一部分，所以要沿用已經發出去的編號
  // （reuse），不能重建，否則先前拿到的 ref 會悄悄指到別的元素。
  const makeRefOf = (reuse) => {
    const known = new Map();
    if (reuse) {
      refs.forEach((el, i) => {
        if (el) known.set(el, i);
      });
    }
    return (el) => {
      let n = known.get(el);
      if (n === undefined) {
        n = refs.length;
        refs.push(el);
        known.set(el, n);
      }
      return n;
    };
  };

  // 把頁面走過一遍，依文件順序整理成一串條目（snapshot 的大綱和 find 共用）：
  //   kind 'element'  可互動元素，當成葉節點（文字就是它的名字），ref: true
  //   kind 'folded'   被 depth 摺起來的區塊，ref: true
  //   kind 'section'  展開的區塊的標題行
  //   kind 'text'     一段文字；el 是這段文字所在的區塊
  // 深度 <= depth 的區塊展開，更深的摺成一行；depth 給 Infinity 就全部展開。
  // runMax 是一段文字最多留幾個字（0 = 不限，find 要搜到完整的內容，所以不能截）。
  const walkPage = (root, depth, runMax) => {
    const entries = [];
    let indent = 0;
    let buf = '';
    let owner = root;
    const flush = () => {
      const t = squash(buf, runMax);
      buf = '';
      if (t.replace(/^#+/, '').trim()) entries.push({ kind: 'text', indent, text: t, el: owner });
    };
    const walkChildren = (el, level) => {
      if (el.shadowRoot) el.shadowRoot.childNodes.forEach((c) => walk(c, level));
      el.childNodes.forEach((c) => walk(c, level));
    };
    const walk = (node, level) => {
      if (node.nodeType === Node.TEXT_NODE) {
        buf += node.nodeValue;
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const el = node;
      if (SKIP_TAGS.has(el.tagName) || el.hasAttribute('hidden') || el.tagName === 'IFRAME') return;
      if (!visible(el)) return;
      if (el.matches(INTERACTIVE) && hasBox(el)) {
        flush();
        entries.push({ kind: 'element', indent, el, text: describe(el), ref: true });
        return;
      }
      const outer = owner;
      if (isSection(el)) {
        flush();
        if (level >= depth) {
          entries.push({ kind: 'folded', indent, el, text: collapsedLine(el), ref: true });
          return;
        }
        entries.push({ kind: 'section', indent, el, text: `${kindOf(el)}${quoted(sectionName(el))}:` });
        indent++;
        owner = el;
        walkChildren(el, level + 1);
        flush();
        owner = outer;
        indent--;
        return;
      }
      const heading = /^H[1-6]$/.test(el.tagName) ? '#'.repeat(Number(el.tagName[1])) + ' ' : '';
      const block = blockish(el);
      if (block || heading) {
        flush();
        owner = el;
      }
      if (heading) buf = heading;
      walkChildren(el, level);
      if (block || heading) {
        flush();
        owner = outer;
      }
    };
    walkChildren(root, 0);
    flush();
    return entries;
  };

  const FIND_QUERY_MAX = 200;
  const FIND_RESULTS_DEFAULT = 10;
  const FIND_RESULTS_MAX = 30;

  // 比對到的地方前後各留一段，太長的部分用 … 標示。
  const excerpt = (text, index, length) => {
    const start = Math.max(0, index - 60);
    const end = Math.min(text.length, index + length + 100);
    return (start > 0 ? '…' : '') + text.slice(start, end) + (end < text.length ? '…' : '');
  };

  const tools = {
    async snapshot(a) {
      // 動作之後自動附的 snapshot（settle）要先等頁面穩定，不然常常取到換頁或更新到一半的畫面。
      if (a.settle) await settle(2500, 300);
      const max = clamp(num(a.max_chars, SNAPSHOT_MAX), 2000, 150000);

      const outlined = a.depth != null;
      if (outlined && (!Number.isInteger(a.depth) || a.depth < 0 || a.depth > DEPTH_MAX)) {
        throw new Error(`depth must be an integer from 0 to ${DEPTH_MAX}.`);
      }
      const scoped = a.target != null;
      // 先確認 target 有效再動編號：出錯時不能害先前的 ref 失效。
      const root = scoped ? getEl(a.target) : document.body;
      if (!scoped) refs = [null];
      const refOf = makeRefOf(scoped);

      let body;
      let empty;
      let truncation = ''; // 說明被截掉了什麼；空字串表示完整。
      if (outlined) {
        const entries = root ? walkPage(root, a.depth, 400) : [];
        const lines = [];
        let used = 0;
        for (const e of entries) {
          const prefix = '  '.repeat(e.indent);
          const label = e.ref ? `[${String(refs.length)}] ` : ''; // 只用來估長度，編號在確定要顯示時才配
          if (used + prefix.length + label.length + e.text.length + 1 > max) break;
          const line = e.ref ? `${prefix}[${refOf(e.el)}] ${e.text}` : `${prefix}${e.text}`;
          lines.push(line);
          used += line.length + 1;
        }
        if (lines.length < entries.length) {
          truncation = `showing the first ${lines.length} of ${entries.length} outline lines`;
        }
        body = `== 頁面大綱 ==\n${lines.join('\n')}`;
        empty = !lines.length;
      } else {
        const elements = [];

        // 可互動元素：只編號真正看得到、能點的元素。文字不從這裡取，所以不會因為過濾條件讓文字消失。
        const collect = (node) => {
          if (node.nodeType !== Node.ELEMENT_NODE) return;
          const el = node;
          if (SKIP_TAGS.has(el.tagName)) return;
          if (el.hasAttribute('hidden') || el.tagName === 'IFRAME') return;
          if (el.matches(INTERACTIVE) && visible(el) && hasBox(el)) elements.push(el);
          if (el.shadowRoot) el.shadowRoot.childNodes.forEach(collect);
          el.childNodes.forEach(collect);
        };
        if (root) collect(root);

        // 頁面文字：用 innerText，跟使用者在畫面上看到的內容一致。
        const pageText = root ? String(root.innerText != null ? root.innerText : root.textContent || '') : '';
        const textLines = pageText
          .split('\n')
          .map((l) => l.replace(/\s+$/, ''))
          .filter((l) => l.trim());
        const picked = [];
        let total = 0;
        for (const t of textLines) {
          if (total + t.length + 1 > max) break;
          picked.push(t);
          total += t.length + 1;
        }

        const refLines = [];
        let refTotal = 0;
        for (const el of elements) {
          const desc = describe(el);
          if (refTotal + String(refs.length).length + desc.length + 4 > max) break;
          const line = `[${refOf(el)}] ${desc}`;
          refLines.push(line);
          refTotal += line.length + 1;
        }

        const parts = [];
        if (picked.length < textLines.length) parts.push(`${picked.length} of ${textLines.length} text lines`);
        if (refLines.length < elements.length) {
          parts.push(`${refLines.length} of ${elements.length} interactive elements`);
        }
        if (parts.length) truncation = `showing ${parts.join(' and ')}`;
        body = `== 頁面文字 ==\n${picked.join('\n')}\n\n== 可互動元素 ==\n${refLines.join('\n')}`;
        empty = !picked.length && !refLines.length;
      }

      const maxY = Math.max(0, document.documentElement.scrollHeight - window.innerHeight);
      let out = `Title: ${document.title || '(none)'}\nURL: ${location.href}\n`;
      out += `Scroll: ${Math.round(window.scrollY)} of ${Math.round(maxY)} px\n`;
      if (scoped) out += `Target: [${a.target}] ${elementLine(root)}\n`;
      if (truncation) {
        const how = outlined
          ? 'lower depth, snapshot a smaller part with target=<ref>'
          : 'snapshot a smaller part with target=<ref> (optionally with depth for an outline)';
        out += `Truncated: ${truncation}. To see the rest: ${how}, raise max_chars (up to 150000), or use get_text.\n`;
      }
      out += outlined
        ? `Outline: sections nested deeper than depth ${a.depth} are collapsed into one line with a [ref]; open one with snapshot target=<ref>. Other [ref] lines work with click, type_text, scroll or press_key.\n\n`
        : `Interactive elements are marked [ref]; use the number with click, type_text, scroll or press_key.\n\n`;
      out += body;
      if (truncation) out += '\n… [snapshot truncated: see the "Truncated:" line at the top]';
      if (empty) out += '\n(the page has no visible content yet)';
      return out;
    },

    async click(a) {
      const el = getEl(a.ref);
      if (el.disabled) throw new Error(`ref ${a.ref} is disabled.`);
      el.scrollIntoView({ block: 'center', inline: 'center' });
      const r = el.getBoundingClientRect();
      const opts = {
        bubbles: true,
        cancelable: true,
        view: window,
        clientX: r.left + r.width / 2,
        clientY: r.top + r.height / 2,
        button: 0,
      };
      if (typeof el.focus === 'function') el.focus({ preventScroll: true });
      for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) {
        const Ctor = type.startsWith('pointer') ? PointerEvent : MouseEvent;
        el.dispatchEvent(new Ctor(type, opts));
      }
      el.click();
      await sleep(400); // 給點擊後的換頁或畫面更新一點時間
      return `Clicked ref ${a.ref}. Page: ${location.href} — "${document.title}"`;
    },

    async type_text(a) {
      const el = getEl(a.ref);
      const text = String(a.text == null ? '' : a.text);
      el.scrollIntoView({ block: 'center' });
      if (typeof el.focus === 'function') el.focus({ preventScroll: true });
      const tag = el.tagName;

      if (tag === 'SELECT') {
        const lower = text.toLowerCase();
        const opts = Array.from(el.options);
        const opt =
          opts.find((o) => o.value === text || o.text.trim() === text) ||
          opts.find((o) => o.text.trim().toLowerCase() === lower) ||
          opts.find((o) => o.text.toLowerCase().includes(lower));
        if (!opt) {
          const names = opts.slice(0, 20).map((o) => squash(o.text, 40)).join(' | ');
          throw new Error(`No option matches "${text}". Options: ${names}`);
        }
        el.value = opt.value;
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
        return `Selected "${squash(opt.text, 60)}" in ref ${a.ref}`;
      }

      if (tag === 'INPUT' || tag === 'TEXTAREA') {
        const type = (el.getAttribute('type') || 'text').toLowerCase();
        if (['checkbox', 'radio', 'button', 'submit', 'reset', 'image'].includes(type)) {
          throw new Error(`ref ${a.ref} is a ${type} input; use click instead.`);
        }
        if (type === 'file') throw new Error('File inputs are not supported.');
        // 用原生 setter，React / Vue 這類框架才會察覺值變了。
        const proto = tag === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, text);
        el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      } else if (el.isContentEditable) {
        document.execCommand('selectAll', false);
        document.execCommand('insertText', false, text);
      } else {
        throw new Error(`ref ${a.ref} is not a text field.`);
      }

      if (a.submit) {
        await pressEnter(el, false);
        return `Typed ${text.length} characters into ref ${a.ref} and pressed Enter. Page: ${location.href}`;
      }
      return `Typed ${text.length} characters into ref ${a.ref}`;
    },

    async get_text(a) {
      const max = clamp(num(a.max_chars, 20000), 1000, 200000);
      const el = a.ref != null ? getEl(a.ref) : document.body;
      if (!el) return '(the page has no content yet)';
      let t = String(el.innerText != null ? el.innerText : el.textContent || '')
        .replace(/[ \t]+\n/g, '\n')
        .replace(/\n{3,}/g, '\n\n')
        .trim();
      if (!t) return '(no text)';
      if (t.length > max) t = t.slice(0, max) + `\n… [truncated, ${t.length} characters in total]`;
      return t;
    },

    // 在目前的頁面（跟 snapshot 看到的一樣：可見文字 + 可互動元素）裡找文字，不分大小寫。
    // 每個結果都有 ref。編號沿用 snapshot 已經發出去的，不重建，所以不會讓先前拿到的 ref 失效。
    async find(a) {
      const query = typeof a.query === 'string' ? squash(a.query) : '';
      if (!query) throw new Error('query is required: the text to look for.');
      if (query.length > FIND_QUERY_MAX) {
        throw new Error(
          `query is too long (${query.length} characters; the limit is ${FIND_QUERY_MAX}). Search for a shorter piece of it.`,
        );
      }
      const limit = clamp(Math.floor(num(a.max_results, FIND_RESULTS_DEFAULT)), 1, FIND_RESULTS_MAX);
      const re = new RegExp(query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'i');

      const entries = document.body ? walkPage(document.body, Infinity, 0) : [];
      const hits = [];
      const seen = new Set(); // 同一個區塊裡好幾段文字都符合，只留第一段，省 token。
      for (const e of entries) {
        if (e.kind !== 'element' && e.kind !== 'text') continue;
        const text = e.kind === 'text' ? e.text.replace(/^#+ /, '') : e.text; // 標題前面的 # 只是大綱的排版記號
        const hay = e.kind === 'element' ? `${text} ${squash(e.el.innerText || '', 2000)}` : text;
        const m = re.exec(hay);
        if (!m) continue;
        if (e.kind === 'text') {
          if (seen.has(e.el)) continue;
          seen.add(e.el);
        }
        hits.push({ e, text, hay, m });
      }

      const shown = quoted(query).trim();
      if (!hits.length) {
        return `No matches for ${shown}. The search covers the visible text and interactive elements of the current page; try a shorter or different query.`;
      }
      const refOf = makeRefOf(true);
      const lines = hits.slice(0, limit).map(({ e, text, hay, m }) => {
        const n = refOf(e.el);
        if (e.kind === 'text') return `[${n}] ${e.el.tagName.toLowerCase()}: ${excerpt(text, m.index, m[0].length)}`;
        // 比對到的是元素名稱以外的文字（例如連結裡比較後面的字）時，補上那一段。
        if (m.index + m[0].length <= e.text.length) return `[${n}] ${e.text}`;
        return `[${n}] ${e.text}\n    match: ${excerpt(hay, m.index, m[0].length)}`;
      });
      const count = hits.length === 1 ? '1 match' : `${hits.length} matches`;
      const more =
        hits.length > limit
          ? `; showing the first ${limit}. Narrow the query or raise max_results (up to ${FIND_RESULTS_MAX})`
          : '';
      return `Found ${count} for ${shown}${more}.\nUse a [ref] with click, scroll, get_text or snapshot target.\n${lines.join('\n')}`;
    },

    async wait_for(a) {
      if (a.seconds != null) {
        const s = clamp(num(a.seconds, 0), 0, 60);
        await sleep(s * 1000);
        return `Waited ${s} seconds.`;
      }
      const appear = typeof a.text === 'string' && a.text !== '' ? a.text : null;
      const gone = typeof a.text_gone === 'string' && a.text_gone !== '' ? a.text_gone : null;
      if (!appear && !gone) throw new Error('wait_for needs one of: text, text_gone, seconds.');
      const timeout = clamp(num(a.timeout, 10), 0, 60);
      const deadline = Date.now() + timeout * 1000;
      for (;;) {
        const body = document.body ? document.body.innerText : '';
        if (appear && body.includes(appear)) return `Found the text "${squash(appear, 60)}".`;
        if (gone && !body.includes(gone)) return `The text "${squash(gone, 60)}" is gone.`;
        if (Date.now() >= deadline) {
          throw new Error(`Timed out after ${timeout} seconds waiting for the text "${squash(appear || gone, 60)}".`);
        }
        await sleep(250);
      }
    },

    async go_back() {
      if (history.length <= 1) throw new Error('There is no previous page in the history.');
      history.back();
      return NAV_ACK;
    },

    async scroll(a) {
      const maxY = () => Math.max(0, document.documentElement.scrollHeight - window.innerHeight);
      if (a.ref != null) {
        getEl(a.ref).scrollIntoView({ block: 'center', inline: 'nearest' });
        await sleep(150);
        return `Scrolled ref ${a.ref} into view. Scroll: ${Math.round(window.scrollY)} of ${Math.round(maxY())} px`;
      }
      const dir = String(a.direction || 'down').toLowerCase();
      if (!['down', 'up', 'top', 'bottom'].includes(dir)) {
        throw new Error('direction must be one of: down, up, top, bottom.');
      }
      const step = window.innerHeight * 0.8;
      const before = window.scrollY;
      if (dir === 'down') window.scrollBy(0, step);
      else if (dir === 'up') window.scrollBy(0, -step);
      else if (dir === 'top') window.scrollTo(0, 0);
      else window.scrollTo(0, document.documentElement.scrollHeight);
      await sleep(150);

      if (window.scrollY === before && dir !== 'top') {
        // 有些網站是在內層容器捲動，找最大的那個來捲。
        let best = null;
        let bestArea = 0;
        for (const el of document.querySelectorAll('*')) {
          const cs = getStyle(el);
          if (!/(auto|scroll)/.test(cs.overflowY)) continue;
          if (el.scrollHeight <= el.clientHeight + 20) continue;
          const area = el.clientWidth * el.clientHeight;
          if (area > bestArea) {
            best = el;
            bestArea = area;
          }
        }
        if (best) {
          const s = best.clientHeight * 0.8;
          if (dir === 'down') best.scrollBy(0, s);
          else if (dir === 'up') best.scrollBy(0, -s);
          else best.scrollTo(0, best.scrollHeight);
          await sleep(150);
          return `Scrolled ${dir} inside a scrollable area (${Math.round(best.scrollTop)} of ${Math.round(best.scrollHeight - best.clientHeight)} px).`;
        }
      }
      return `Scrolled ${dir}. Scroll: ${Math.round(window.scrollY)} of ${Math.round(maxY())} px`;
    },

    async press_key(a) {
      const spec = String(a.key || '').trim();
      if (!spec) throw new Error('key is required, for example "Enter", "Tab", "Escape" or "Control+a".');
      const parts = spec.split('+');
      let key = parts.pop();
      if (key === '' && spec.endsWith('+')) key = '+';
      const mods = parts.map((m) => m.toLowerCase());
      const ctrl = mods.includes('control') || mods.includes('ctrl');
      const shift = mods.includes('shift');
      const alt = mods.includes('alt');
      const meta = mods.includes('meta') || mods.includes('cmd') || mods.includes('command');

      let el;
      if (a.ref != null) {
        el = getEl(a.ref);
        el.scrollIntoView({ block: 'center' });
        if (typeof el.focus === 'function') el.focus({ preventScroll: true });
      } else {
        el = document.activeElement && document.activeElement !== document.documentElement
          ? document.activeElement
          : document.body;
      }
      if (key === 'Space') key = ' ';
      const info = keyInfo(key);
      const init = {
        key: info.key,
        code: info.code,
        keyCode: info.keyCode,
        which: info.keyCode,
        ctrlKey: ctrl,
        shiftKey: shift,
        altKey: alt,
        metaKey: meta,
        bubbles: true,
        cancelable: true,
      };

      const allowed = el.dispatchEvent(new KeyboardEvent('keydown', init));
      if (info.key.length === 1 || info.key === 'Enter') el.dispatchEvent(new KeyboardEvent('keypress', init));
      if (allowed) await defaultKeyAction(el, info, { ctrl, alt, meta, shift });
      el.dispatchEvent(new KeyboardEvent('keyup', init));
      await sleep(250);
      return `Pressed ${spec}.`;
    },
  };

  const KEYS = {
    Enter: ['Enter', 13], Tab: ['Tab', 9], Escape: ['Escape', 27], Esc: ['Escape', 27],
    Backspace: ['Backspace', 8], Delete: ['Delete', 46], ArrowUp: ['ArrowUp', 38],
    ArrowDown: ['ArrowDown', 40], ArrowLeft: ['ArrowLeft', 37], ArrowRight: ['ArrowRight', 39],
    Home: ['Home', 36], End: ['End', 35], PageUp: ['PageUp', 33], PageDown: ['PageDown', 34],
  };

  const keyInfo = (key) => {
    if (KEYS[key]) return { key: KEYS[key][0], code: KEYS[key][0], keyCode: KEYS[key][1] };
    if (key === ' ') return { key: ' ', code: 'Space', keyCode: 32 };
    if (key.length === 1) {
      const up = key.toUpperCase();
      const code = /[A-Z]/.test(up) ? 'Key' + up : /[0-9]/.test(up) ? 'Digit' + up : '';
      return { key, code, keyCode: up.charCodeAt(0) };
    }
    return { key, code: key, keyCode: 0 };
  };

  const isTextField = (el) => {
    if (el.tagName === 'TEXTAREA') return true;
    if (el.tagName !== 'INPUT') return false;
    const type = (el.getAttribute('type') || 'text').toLowerCase();
    return !['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file', 'range', 'color'].includes(type);
  };

  const insertText = (el, text) => {
    if (isTextField(el)) {
      try {
        el.setRangeText(text, el.selectionStart, el.selectionEnd, 'end');
      } catch (_) {
        const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, el.value + text);
      }
      el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text }));
    } else if (el.isContentEditable) {
      document.execCommand('insertText', false, text);
    }
  };

  const pressEnter = async (el, allowNewline) => {
    const init = { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true, cancelable: true };
    const allowed = el.dispatchEvent(new KeyboardEvent('keydown', init));
    el.dispatchEvent(new KeyboardEvent('keypress', init));
    if (allowed) await defaultKeyAction(el, { key: 'Enter' }, {}, allowNewline);
    el.dispatchEvent(new KeyboardEvent('keyup', init));
    await sleep(400);
  };

  // 合成的鍵盤事件不會觸發瀏覽器的預設行為，所以常用的幾個要自己做。
  const defaultKeyAction = async (el, info, mods, allowNewline = true) => {
    const { ctrl, alt, meta } = mods;
    const key = info.key;

    if (key === 'Enter') {
      const tag = el.tagName;
      if ((tag === 'TEXTAREA' || el.isContentEditable) && allowNewline) {
        insertText(el, '\n');
      } else if (tag === 'A' || tag === 'BUTTON' || tag === 'SUMMARY' || el.getAttribute('role') === 'button') {
        el.click();
      } else if (el.form) {
        if (typeof el.form.requestSubmit === 'function') el.form.requestSubmit();
        else el.form.submit();
      }
      return;
    }
    if (key === 'Tab') {
      const focusables = Array.from(
        document.querySelectorAll('a[href],button,input:not([type=hidden]),select,textarea,[tabindex]:not([tabindex="-1"])'),
      ).filter((n) => !n.disabled && visible(n) && hasBox(n));
      if (!focusables.length) return;
      const i = focusables.indexOf(el);
      const next = focusables[(i + (mods.shift ? -1 : 1) + focusables.length) % focusables.length];
      next.focus();
      return;
    }
    if (ctrl || alt || meta) {
      if (ctrl && key.toLowerCase() === 'a') {
        if (typeof el.select === 'function' && isTextField(el)) el.select();
        else document.execCommand('selectAll', false);
      }
      return;
    }
    if (key === ' ') {
      if (el.tagName === 'BUTTON' || (el.tagName === 'INPUT' && ['checkbox', 'radio', 'button', 'submit'].includes((el.getAttribute('type') || '').toLowerCase()))) {
        el.click();
      } else if (isTextField(el) || el.isContentEditable) {
        insertText(el, ' ');
      } else {
        window.scrollBy(0, window.innerHeight * 0.8);
      }
      return;
    }
    if (key === 'Backspace' || key === 'Delete') {
      if (isTextField(el)) {
        try {
          if (el.selectionStart === el.selectionEnd) {
            const p = el.selectionStart;
            if (key === 'Backspace' && p > 0) el.setRangeText('', p - 1, p, 'end');
            else if (key === 'Delete' && p < el.value.length) el.setRangeText('', p, p + 1, 'end');
          } else {
            el.setRangeText('', el.selectionStart, el.selectionEnd, 'end');
          }
          el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContentBackward' }));
        } catch (_) { /* 這種 input 不支援選取範圍 */ }
      } else if (el.isContentEditable) {
        document.execCommand(key === 'Backspace' ? 'delete' : 'forwardDelete', false);
      }
      return;
    }
    if (key === 'PageDown') return void window.scrollBy(0, window.innerHeight * 0.8);
    if (key === 'PageUp') return void window.scrollBy(0, -window.innerHeight * 0.8);
    if (key === 'Home' && !isTextField(el)) return void window.scrollTo(0, 0);
    if (key === 'End' && !isTextField(el)) return void window.scrollTo(0, document.documentElement.scrollHeight);
    if ((key === 'ArrowDown' || key === 'ArrowUp') && el.tagName === 'SELECT') {
      const next = el.selectedIndex + (key === 'ArrowDown' ? 1 : -1);
      if (next >= 0 && next < el.options.length) {
        el.selectedIndex = next;
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      }
      return;
    }
    if (key.length === 1) insertText(el, key);
  };

  const run = async (id, tool, args) => {
    try {
      const fn = tools[tool];
      if (!fn) throw new Error(`Unsupported tool in the page: ${tool}`);
      const result = await fn(args || {});
      send({ id, ok: true, result: result === undefined ? 'ok' : result });
    } catch (e) {
      send({ id, ok: false, error: String((e && e.message) || e) });
    }
  };

  Object.defineProperty(window, '__mcp', {
    value: Object.freeze({ run }),
    writable: false,
    configurable: false,
    enumerable: false,
  });

  // 告訴 Rust：__mcp 已經定義好了，以及用的是哪一條回報通道（ipc / webview2）。
  send({ kind: 'boot', via: channel.via, url: location.href });
  reportPage();
})();
