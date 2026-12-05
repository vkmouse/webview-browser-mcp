// 在真實瀏覽器（Edge headless，和 WebView2 同一個引擎）裡檢查 page_runtime/runtime.js。
//
// jsdom 沒有 innerText、版面和 checkVisibility，測不出 snapshot 真正會看到什麼，所以直接用 Edge：
//   node src/browser/page_runtime/check/run.mjs
//
// 流程：把 runtime.js（換上測試暗號）、一個假的 window.ipc 和 checks.js 塞進 fixture.html，
// 用 Edge 開起來，checks.js 跑完把結果寫回頁面，這裡再用 --dump-dom 讀出來。
// 找不到 Edge 時，可以用環境變數 BROWSER_PATH 指定（Chrome 也可以）。

import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const TOKEN = 'check-token-0123456789abcdef';

function findBrowser() {
  const candidates = [
    process.env.BROWSER_PATH,
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    '/usr/bin/microsoft-edge',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
  ].filter(Boolean);
  const found = candidates.find((p) => existsSync(p));
  if (!found) {
    console.error('找不到 Edge / Chrome。請設定環境變數 BROWSER_PATH。');
    process.exit(2);
  }
  return found;
}

const runtime = readFileSync(join(here, '..', 'runtime.js'), 'utf8').replaceAll('__MCP_TOKEN__', TOKEN);
const checks = readFileSync(join(here, 'checks.js'), 'utf8');
const fixture = readFileSync(join(here, 'fixture.html'), 'utf8');

const ipcStub = `
window.__TOKEN = ${JSON.stringify(TOKEN)};
window.__waiters = new Map();
window.__pageReports = [];
window.ipc = {
  postMessage(raw) {
    const msg = JSON.parse(raw);
    if (msg.t !== window.__TOKEN) return;
    if (msg.kind === 'page') { window.__pageReports.push(msg); return; }
    const waiter = window.__waiters.get(msg.id);
    if (waiter) { window.__waiters.delete(msg.id); waiter(msg); }
  },
};`;

// </script> 不能出現在內嵌的腳本裡。
const inline = (code) => `<script>\n${code.replaceAll('</script', '<\\/script')}\n</script>`;
const page = fixture.replace(
  '</body>',
  `${inline(ipcStub)}\n${inline(runtime)}\n${inline(checks)}\n</body>`,
);

const dir = mkdtempSync(join(tmpdir(), 'runtime-check-'));
const pagePath = join(dir, 'page.html');
writeFileSync(pagePath, page);

const browser = findBrowser();
const run = spawnSync(
  browser,
  [
    '--headless=new',
    '--disable-gpu',
    '--no-first-run',
    '--no-default-browser-check',
    `--user-data-dir=${join(dir, 'profile')}`,
    '--window-size=1000,800',
    '--virtual-time-budget=120000',
    '--dump-dom',
    pathToFileURL(pagePath).href,
  ],
  { encoding: 'utf8', timeout: 180000, maxBuffer: 64 * 1024 * 1024 },
);

let output = run.stdout || '';

// 強制 Trusted Types 的頁面（YouTube 等）：runtime.js 啟動時若用字串當 setInterval / setTimeout
// 的處理函式，會丟 TypeError，整支 runtime 中斷、window.__mcp 不會定義，之後所有工具呼叫都只會逾時。
// 主 fixture 不能套這個 CSP（checks.js 回報結果時要設 script.textContent，那本身就是被擋的寫入），
// 所以另開一個極小的頁面，只確認 runtime 能啟動。
const ttPage = `<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="require-trusted-types-for 'script'">
<title>Trusted Types check</title></head><body>
${inline(ipcStub)}
${inline(runtime)}
${inline("window.addEventListener('load', () => document.body.setAttribute('data-mcp', typeof window.__mcp));")}
</body></html>`;
const ttPath = join(dir, 'trusted-types.html');
writeFileSync(ttPath, ttPage);
const ttRun = spawnSync(
  browser,
  [
    '--headless=new',
    '--disable-gpu',
    '--no-first-run',
    '--no-default-browser-check',
    `--user-data-dir=${join(dir, 'profile-tt')}`,
    '--virtual-time-budget=20000',
    '--dump-dom',
    pathToFileURL(ttPath).href,
  ],
  { encoding: 'utf8', timeout: 60000, maxBuffer: 16 * 1024 * 1024 },
);
const ttState = ((ttRun.stdout || '').match(/data-mcp="(\w+)"/) || [])[1];
rmSync(dir, { recursive: true, force: true });

const m = output.match(/<script type="application\/json" id="check-results">([\s\S]*?)<\/script>/);
if (!m) {
  console.error('沒有拿到檢查結果。瀏覽器輸出（前 2000 字）：');
  console.error(output.slice(0, 2000));
  console.error(run.stderr ? run.stderr.slice(0, 1000) : '');
  process.exit(2);
}

const results = JSON.parse(m[1]);
results.push({
  name: 'runtime starts on a page that enforces Trusted Types',
  ok: ttState === 'object',
  detail: `typeof window.__mcp was ${JSON.stringify(ttState)} (expected "object"); runtime.js threw while starting up`,
});
let failed = 0;
for (const r of results) {
  if (r.ok) {
    console.log(`ok   ${r.name}`);
  } else {
    failed++;
    console.log(`FAIL ${r.name}\n     ${String(r.detail).replaceAll('\n', '\n     ')}`);
  }
}
console.log(`\n${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
