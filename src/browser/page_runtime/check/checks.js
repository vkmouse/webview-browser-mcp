// 在 fixture 頁面裡執行（由 run.mjs 塞進去）。可用的全域：
//   window.__mcp.run(id, tool, args)  runtime.js 的入口，結果透過假的 window.ipc 回來
// 每個 test 丟例外就算失敗。
(() => {
  const tests = [];
  const test = (name, fn) => tests.push([name, fn]);

  let seq = 0;
  const call = (tool, args = {}) =>
    new Promise((resolve) => {
      const id = ++seq;
      window.__waiters.set(id, resolve);
      window.__mcp.run(id, tool, args);
    });
  const ok = async (tool, args) => {
    const r = await call(tool, args);
    if (!r.ok) throw new Error(`${tool} failed: ${r.error}`);
    return r.result;
  };
  const fails = async (tool, args) => {
    const r = await call(tool, args);
    if (r.ok) throw new Error(`${tool} should have failed but returned:\n${r.result}`);
    return r.error;
  };
  const assert = (cond, msg) => {
    if (!cond) throw new Error(msg);
  };
  const has = (text, part) => assert(text.includes(part), `expected ${JSON.stringify(part)} in:\n${text}`);
  const lacks = (text, part) => assert(!text.includes(part), `did not expect ${JSON.stringify(part)} in:\n${text}`);
  const count = (text, part) => text.split(part).length - 1;
  /** 取出第一行含 `part` 的 "[n] ..." 行的 n。 */
  const refOf = (text, part) => {
    const line = text.split('\n').find((l) => /^\[\d+\] /.test(l) && l.includes(part));
    assert(line, `no [ref] line containing ${JSON.stringify(part)} in:\n${text}`);
    return Number(line.match(/^\[(\d+)\]/)[1]);
  };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  // ---------- snapshot 基本行為（沒有 depth / target 時） ----------

  test('snapshot shows the page text and the interactive elements', async () => {
    const s = await ok('snapshot');
    has(s, 'Title: Runtime check page');
    has(s, '== 頁面文字 ==');
    has(s, 'Comfortable red shoes for running.');
    has(s, '== 可互動元素 ==');
    has(s, 'link "Home"');
    has(s, 'button "Add Red shoes to cart"');
    has(s, 'select "Frequency"');
    lacks(s, 'Hidden button');
    lacks(s, 'Secret text nobody sees');
  });

  test('snapshot numbers interactive elements 1..n in document order', async () => {
    const s = await ok('snapshot');
    const nums = s
      .split('== 可互動元素 ==')[1]
      .split('\n')
      .filter((l) => /^\[\d+\] /.test(l))
      .map((l) => Number(l.match(/^\[(\d+)\]/)[1]));
    assert(nums.length > 10, `too few elements: ${nums.length}`);
    nums.forEach((n, i) => assert(n === i + 1, `ref #${i} is ${n}`));
  });

  test('a ref from the latest snapshot can be clicked', async () => {
    const s = await ok('snapshot');
    const card = refOf(s, 'clickable');
    const r = await ok('click', { ref: card });
    has(r, `Clicked ref ${card}`);
    assert(document.title === 'clicked', `title is ${document.title}`);
    document.title = 'Runtime check page';
  });

  test('a ref that does not exist is rejected clearly', async () => {
    const e = await fails('click', { ref: 9999 });
    has(e, 'not valid');
  });

  // ---------- settle：動作之後自動附的 snapshot 要等頁面穩定 ----------

  test('plain snapshot does not wait, snapshot with settle waits for late changes', async () => {
    const dyn = document.getElementById('dyn');
    dyn.innerHTML = '';
    setTimeout(() => (dyn.innerHTML = '<button>Late button</button>'), 150);
    const now = await ok('snapshot', {});
    lacks(now, 'Late button');
    await sleep(300);
    dyn.innerHTML = '';
    setTimeout(() => (dyn.innerHTML = '<button>Later button</button>'), 150);
    const settled = await ok('snapshot', { settle: true });
    has(settled, 'Later button');
    dyn.innerHTML = '';
  });

  test('settle gives up on a page that never stops changing', async () => {
    const dyn = document.getElementById('dyn');
    let n = 0;
    const timer = setInterval(() => (dyn.textContent = `tick ${++n}`), 30);
    const started = Date.now();
    const s = await ok('snapshot', { settle: true });
    clearInterval(timer);
    const took = Date.now() - started;
    assert(took < 6000, `took ${took} ms`);
    has(s, 'Title: Runtime check page');
    dyn.textContent = '';
  });

  // ---------- snapshot 的 depth（大綱）、target（範圍）和截斷標示 ----------

  /** 大綱的行有縮排，所以先 trim 再找 "[n] ..."。 */
  const refLine = (text, part) => {
    const line = text
      .split('\n')
      .map((l) => l.trim())
      .find((l) => /^\[\d+\] /.test(l) && l.includes(part));
    assert(line, `no [ref] line containing ${JSON.stringify(part)} in:\n${text}`);
    return Number(line.match(/^\[(\d+)\]/)[1]);
  };

  test('depth 0 folds every top-level section into one numbered line', async () => {
    const s = await ok('snapshot', { depth: 0 });
    has(s, '== 頁面大綱 ==');
    has(s, '(collapsed)');
    has(s, 'header — 3 interactive');
    has(s, 'main — ');
    has(s, 'footer — 1 interactive');
    lacks(s, '== 頁面文字 ==');
    lacks(s, 'Add Red shoes to cart');
    lacks(s, 'Comfortable red shoes for running.');
    lacks(s, 'Truncated:');
  });

  test('depth counts sections, not DOM levels', async () => {
    const d1 = await ok('snapshot', { depth: 1 });
    // main 展開了，它裡面的區塊摺起來。
    has(d1, 'main:');
    has(d1, 'section "Results" — 6 interactive');
    has(d1, 'section "Search" — 2 interactive');
    lacks(d1, 'Add Red shoes to cart');
    // Results > ul > article：depth 3 時 article 還是摺著，depth 4 才展開。
    const d3 = await ok('snapshot', { depth: 3 });
    has(d3, 'article "Red shoes" — 2 interactive');
    lacks(d3, 'Add Red shoes to cart');
    const d4 = await ok('snapshot', { depth: 4 });
    has(d4, 'article "Red shoes":');
    has(d4, '# Red shoes');
    has(d4, 'Comfortable red shoes for running.');
    has(d4, 'button "Add Red shoes to cart"');
  });

  test('a deep enough outline shows the whole page and keeps hidden things hidden', async () => {
    const s = await ok('snapshot', { depth: 30 });
    has(s, '# Tiny Shop');
    has(s, 'link "Home"');
    has(s, 'button "Add Green hat to cart"');
    has(s, 'select "Frequency"');
    has(s, '© 2026 Tiny Shop');
    lacks(s, '(collapsed)');
    lacks(s, 'Hidden button');
    lacks(s, 'Secret text nobody sees');
  });

  test('outline refs can be clicked and the collapsed ones can be opened with target', async () => {
    const outline = await ok('snapshot', { depth: 1 });
    const results = refLine(outline, 'section "Results"');
    const part = await ok('snapshot', { target: results });
    has(part, `Target: [${results}] section "Results"`);
    has(part, 'Add Blue jacket to cart');
    has(part, 'Comfortable red shoes for running.');
    lacks(part, 'Tiny Shop');
    lacks(part, 'Subscribe');
    lacks(part, 'Terms of service');
    // 區塊的編號也能給 scroll 這類動作用。
    const r = await ok('scroll', { ref: results });
    has(r, `Scrolled ref ${results} into view`);
  });

  test('a target snapshot keeps the numbers that were already handed out', async () => {
    const outline = await ok('snapshot', { depth: 1 });
    const nav = refLine(outline, 'section "Search"');
    const results = refLine(outline, 'section "Results"');
    const first = await ok('snapshot', { target: results });
    const second = await ok('snapshot', { target: results });
    // 同一個範圍重看，編號不變。
    const refsOf = (t) => t.split('\n').filter((l) => /^\[\d+\] /.test(l)).join('\n');
    assert(refsOf(first) === refsOf(second), `refs changed:\n${refsOf(first)}\n---\n${refsOf(second)}`);
    // 新編號接在已經發出去的後面，不會蓋掉別人的。
    const added = first.split('\n').filter((l) => /^\[\d+\] /.test(l)).map((l) => Number(l.match(/^\[(\d+)\]/)[1]));
    assert(added.length === 6, `expected 6 elements in Results, got ${added.length}`);
    assert(added.every((n) => n > Math.max(nav, results)), `new refs overlap old ones: ${added}`);
    // 先前的編號（Search 區塊）仍然有效。
    const r = await ok('scroll', { ref: nav });
    has(r, `Scrolled ref ${nav} into view`);
  });

  test('target on an interactive element reads just that element', async () => {
    const full = await ok('snapshot');
    const card = refOf(full, 'clickable');
    const part = await ok('snapshot', { target: card });
    has(part, `Target: [${card}] clickable`);
    has(part, 'Clickable card with nested text');
    lacks(part, 'Tiny Shop');
    lacks(part, 'Terms of service');
  });

  test('depth and target work together, relative to the target', async () => {
    const outline = await ok('snapshot', { depth: 1 });
    const results = refLine(outline, 'section "Results"');
    const s = await ok('snapshot', { target: results, depth: 0 });
    has(s, `Target: [${results}]`);
    has(s, '# Results');
    has(s, 'ul — 6 interactive');
    lacks(s, 'Add Red shoes to cart');
  });

  test('bad depth or target is rejected and does not break the refs handed out before', async () => {
    const full = await ok('snapshot');
    const home = refOf(full, 'link "Home"');
    has(await fails('snapshot', { depth: -1 }), 'depth must be');
    has(await fails('snapshot', { depth: 99 }), 'depth must be');
    has(await fails('snapshot', { depth: 1.5 }), 'depth must be');
    has(await fails('snapshot', { target: 9999 }), 'not valid');
    has(await fails('snapshot', { target: 0 }), 'positive integer');
    const r = await ok('scroll', { ref: home });
    has(r, `Scrolled ref ${home} into view`);
  });

  test('a snapshot that fits says nothing about truncation', async () => {
    const s = await ok('snapshot');
    lacks(s, 'Truncated');
    lacks(s, 'truncated');
  });

  test('a snapshot that is cut short says so at the top and at the end, with what is missing', async () => {
    const dyn = document.getElementById('dyn');
    let html = '';
    for (let i = 0; i < 300; i++) html += `<p>Filler line ${i} with enough words to take some room on the page.</p>`;
    for (let i = 0; i < 300; i++) html += `<button>Filler button ${i}</button> `;
    dyn.innerHTML = html;
    try {
      const flat = await ok('snapshot', { max_chars: 2000 });
      const top = flat.split('\n').slice(0, 6).join('\n');
      has(top, 'Truncated: showing');
      has(top, 'text lines');
      has(top, 'interactive elements');
      has(top, 'target=<ref>');
      assert(flat.trimEnd().endsWith('see the "Truncated:" line at the top]'), `no end marker:\n${flat.slice(-200)}`);
      // 顯示出來的編號仍然從 1 開始連續。
      const nums = flat.split('\n').filter((l) => /^\[\d+\] /.test(l)).map((l) => Number(l.match(/^\[(\d+)\]/)[1]));
      assert(nums.length > 5 && nums[0] === 1, `refs: ${nums.slice(0, 5)}`);

      const outline = await ok('snapshot', { depth: 30, max_chars: 2000 });
      has(outline.split('\n').slice(0, 6).join('\n'), 'Truncated: showing the first');
      has(outline, 'outline lines');
      has(outline, 'lower depth');

      // 範圍縮小之後就完整了。
      const outline1 = await ok('snapshot', { depth: 0, max_chars: 2000 });
      lacks(outline1, 'Truncated');
    } finally {
      dyn.innerHTML = '';
    }
  });

  // ---------- find：在頁面裡找文字 ----------

  /** find 的結果行是 "[n] ..."，取出所有編號。 */
  const refsIn = (text) =>
    text
      .split('\n')
      .filter((l) => /^\[\d+\] /.test(l))
      .map((l) => Number(l.match(/^\[(\d+)\]/)[1]));

  test('find matches text and elements, ignoring case, and every match has a ref', async () => {
    const r = await ok('find', { query: 'RED SHOES' });
    has(r, 'Found 4 matches for "RED SHOES".');
    has(r, 'h3: Red shoes');
    has(r, 'p: Comfortable red shoes for running.');
    has(r, 'link "View Red shoes"');
    has(r, 'button "Add Red shoes to cart"');
    lacks(r, 'Blue jacket');
    assert(refsIn(r).length === 4, `expected 4 refs in:\n${r}`);
    lacks(r, '### '); // 標題的 # 只是大綱的排版記號
  });

  test('find uses the numbers of the latest snapshot and does not invalidate any of them', async () => {
    const snap = await ok('snapshot');
    const blue = refOf(snap, 'button "Add Blue jacket to cart"');
    const home = refOf(snap, 'link "Home"');
    const r = await ok('find', { query: 'blue jacket' });
    has(r, `[${blue}] button "Add Blue jacket to cart"`);
    // find 給文字區塊新編號，接在後面。
    const nums = refsIn(r);
    assert(nums.some((n) => n !== blue && n > Math.max(blue, home)), `no new refs in:\n${r}`);
    // 先前的編號全部還有效，找到的編號也能用。
    has(await ok('scroll', { ref: home }), `Scrolled ref ${home} into view`);
    has(await ok('scroll', { ref: blue }), `Scrolled ref ${blue} into view`);
    for (const n of nums) has(await ok('scroll', { ref: n }), `Scrolled ref ${n} into view`);
    has(await ok('click', { ref: blue }), `Clicked ref ${blue}`);
  });

  test('find limits the number of matches and says how many there were', async () => {
    const r = await ok('find', { query: 'a', max_results: 2 });
    assert(refsIn(r).length === 2, `expected exactly 2 results:\n${r}`);
    assert(/Found \d+ matches for "a"; showing the first 2\./.test(r), r);
    has(r, 'raise max_results');
    // 範圍外的值會被夾住，不是錯誤。
    assert(refsIn(await ok('find', { query: 'a', max_results: 0 })).length === 1, 'max_results 0 should mean 1');
    const many = await ok('find', { query: 'a', max_results: 1000 });
    assert(refsIn(many).length <= 30, `more than 30 results:\n${many}`);
    // 沒超過的時候不囉嗦。
    lacks(await ok('find', { query: 'red shoes', max_results: 10 }), 'showing the first');
  });

  test('find limits the length of the query and rejects an empty one', async () => {
    has(await fails('find', { query: 'x'.repeat(201) }), 'too long');
    has(await fails('find', {}), 'query is required');
    has(await fails('find', { query: '   ' }), 'query is required');
    has(await fails('find', { query: 42 }), 'query is required');
    const r = await ok('find', { query: 'x'.repeat(200) });
    has(r, 'No matches');
  });

  test('find says so when nothing matches and never finds hidden content', async () => {
    has(await ok('find', { query: 'zzzz-not-here' }), 'No matches for "zzzz-not-here"');
    has(await ok('find', { query: 'Secret text nobody sees' }), 'No matches');
    has(await ok('find', { query: 'Hidden button' }), 'No matches');
  });

  test('find treats the query as plain text, not as a pattern', async () => {
    has(await ok('find', { query: '(a+b)?' }), 'No matches');
    has(await ok('find', { query: '.*' }), 'No matches');
    has(await ok('find', { query: '[' }), 'No matches');
    // 頁尾的 © 這種符號照樣找得到。
    has(await ok('find', { query: '© 2026' }), 'Tiny Shop');
  });

  test('find sees text that is split over inline elements and the tail of a long label', async () => {
    const dyn = document.getElementById('dyn');
    dyn.innerHTML =
      '<p>Alpha <b>beta</b> gamma</p>' + `<a href="#x">${'word '.repeat(40)}needle-in-the-tail</a>`;
    try {
      has(await ok('find', { query: 'alpha beta gamma' }), 'p: Alpha beta gamma');
      const r = await ok('find', { query: 'needle-in-the-tail' });
      has(r, 'link "word word');
      has(r, 'match: ');
      has(r, 'needle-in-the-tail');
    } finally {
      dyn.innerHTML = '';
    }
  });

  test('find reports a block once even when several runs of it match', async () => {
    const dyn = document.getElementById('dyn');
    dyn.innerHTML = '<div id="two">pear <button>one</button> pear <button>two</button> pear</div>';
    try {
      const r = await ok('find', { query: 'pear' });
      has(r, 'Found 1 match for "pear".');
      assert(refsIn(r).length === 1, r);
    } finally {
      dyn.innerHTML = '';
    }
  });

  // ---------- 跑全部 ----------

  const finish = (results) => {
    const el = document.createElement('script');
    el.type = 'application/json';
    el.id = 'check-results';
    el.textContent = JSON.stringify(results).replaceAll('<', '\\u003c');
    document.body.appendChild(el);
  };

  window.addEventListener('load', async () => {
    const results = [];
    for (const [name, fn] of tests) {
      try {
        await fn();
        results.push({ name, ok: true });
      } catch (e) {
        results.push({ name, ok: false, detail: String((e && e.message) || e) });
      }
    }
    finish(results);
  });
})();
