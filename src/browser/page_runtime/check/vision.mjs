// 在真實瀏覽器（Edge headless，和 WebView2 同一個引擎）裡檢查「截圖 + 座標點擊」用到的 DevTools 協定：
//
//   node src/browser/page_runtime/check/vision.mjs
//
// Rust 端（engine/navigation.rs 的 vision 流程）就是照這裡驗證過的步驟呼叫 CallDevToolsProtocolMethod：
//   1. Runtime.evaluate 取得 { w, h, dpr }（CSS 像素的視窗大小與螢幕縮放比例）
//   2. Page.captureScreenshot（JPEG，clip.scale 讓長邊不超過上限）
//   3. 從圖片檔頭讀出實際的像素大小，用「圖片像素 → CSS 像素」的比例換算座標
//   4. Input.dispatchMouseEvent（mouseMoved / mousePressed / mouseReleased）
//
// 這個腳本分別在螢幕縮放 100% / 150% / 200% 下驗證：圖片大小符合預期、換算後的座標點得到對的元素。
// 找不到 Edge 時，可以用環境變數 BROWSER_PATH 指定（Chrome 也可以）。

import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// 要跟 engine/navigation.rs 的常數一致。
const MAX_EDGE = 1280;
const QUALITY = 70;

function findBrowser() {
  const candidates = [
    process.env.BROWSER_PATH,
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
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

const PAGE = `<!doctype html><meta charset="utf-8"><title>vision</title>
<body style="margin:0;background:#fff">
<button id="a" style="position:absolute;left:100px;top:50px;width:120px;height:40px">A</button>
<button id="b" style="position:absolute;left:600px;top:300px;width:120px;height:40px">B</button>
<button id="c" style="position:absolute;left:40px;top:420px;width:120px;height:40px">C</button>
<script>
  window.clicked = [];
  document.querySelectorAll('button').forEach((b) =>
    b.addEventListener('click', (e) => clicked.push({ id: b.id, trusted: e.isTrusted })));
</script>`;

/** JPEG 檔頭的 SOF 區段裡有圖片的寬高。 */
function jpegSize(buf) {
  if (buf[0] !== 0xff || buf[1] !== 0xd8) throw new Error('not a jpeg');
  let i = 2;
  while (i + 9 < buf.length) {
    if (buf[i] !== 0xff) throw new Error(`bad marker at ${i}`);
    const marker = buf[i + 1];
    const len = buf.readUInt16BE(i + 2);
    const isSof = marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker);
    if (isSof) return { h: buf.readUInt16BE(i + 5), w: buf.readUInt16BE(i + 7) };
    i += 2 + len;
  }
  throw new Error('no SOF segment');
}

async function withBrowser(dpr, fn) {
  const dir = mkdtempSync(join(tmpdir(), 'vision-check-'));
  const port = 9400 + Math.floor(Math.random() * 400);
  const proc = spawn(
    findBrowser(),
    [
      '--headless=new',
      '--disable-gpu',
      '--no-first-run',
      '--no-default-browser-check',
      `--user-data-dir=${join(dir, 'profile')}`,
      `--force-device-scale-factor=${dpr}`,
      '--window-size=1000,700',
      `--remote-debugging-port=${port}`,
      'about:blank',
    ],
    { stdio: 'ignore' },
  );
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  try {
    let page;
    for (let i = 0; i < 150 && !page; i++) {
      try {
        const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
        page = list.find((t) => t.type === 'page');
      } catch {
        /* 還沒啟動 */
      }
      if (!page) await sleep(200);
    }
    if (!page) throw new Error('browser did not start');
    const ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((r) => (ws.onopen = r));
    let id = 0;
    const pending = new Map();
    ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.id && pending.has(m.id)) {
        pending.get(m.id)(m);
        pending.delete(m.id);
      }
    };
    const send = (method, params = {}) =>
      new Promise((resolve, reject) => {
        const i = ++id;
        pending.set(i, (m) => (m.error ? reject(new Error(`${method}: ${m.error.message}`)) : resolve(m.result)));
        ws.send(JSON.stringify({ id: i, method, params }));
      });
    await send('Page.enable');
    await send('Page.navigate', { url: 'data:text/html;charset=utf-8,' + encodeURIComponent(PAGE) });
    await sleep(500);
    await fn(send);
    ws.close();
  } finally {
    proc.kill();
    await sleep(300);
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      /* Windows 上資料夾可能還被占著，不影響結果 */
    }
  }
}

let failed = 0;
const check = (name, cond, detail = '') => {
  if (cond) console.log(`ok   ${name}`);
  else {
    failed++;
    console.log(`FAIL ${name}${detail ? '\n     ' + detail : ''}`);
  }
};

for (const dpr of [1, 1.5, 2]) {
  await withBrowser(dpr, async (send) => {
    const tag = `dpr ${dpr}`;

    // 1. 量視窗
    const m = await send('Runtime.evaluate', {
      expression: 'JSON.stringify({w:window.innerWidth,h:window.innerHeight,dpr:window.devicePixelRatio})',
      returnByValue: true,
    });
    const view = JSON.parse(m.result.value);
    check(`${tag}: devicePixelRatio is what the OS says`, Math.abs(view.dpr - dpr) < 0.01, JSON.stringify(view));

    // 2. 截圖：長邊限制在 MAX_EDGE 以內
    const scale = Math.min(1, MAX_EDGE / (Math.max(view.w, view.h) * view.dpr));
    const shot = await send('Page.captureScreenshot', {
      format: 'jpeg',
      quality: QUALITY,
      clip: { x: 0, y: 0, width: view.w, height: view.h, scale },
    });
    const bytes = Buffer.from(shot.data, 'base64');
    const img = jpegSize(bytes);
    const expectW = view.w * view.dpr * scale;
    check(
      `${tag}: image width is css width x dpr x scale (±2px)`,
      Math.abs(img.w - expectW) <= 2,
      `image ${img.w}x${img.h}, expected width ${expectW.toFixed(1)}, viewport ${view.w}x${view.h}`,
    );
    check(`${tag}: long edge stays within ${MAX_EDGE}px`, Math.max(img.w, img.h) <= MAX_EDGE + 1, `${img.w}x${img.h}`);
    check(`${tag}: encoded size is small enough to send (${Math.round(shot.data.length / 1024)} KB base64)`, shot.data.length < 1_400_000);

    // 3. 圖片像素 → CSS 像素，點三個按鈕的中心
    const toCss = (x, y) => ({ x: (x * view.w) / img.w, y: (y * view.h) / img.h });
    for (const target of ['a', 'b', 'c']) {
      const r = await send('Runtime.evaluate', {
        expression: `(() => { const r = document.getElementById('${target}').getBoundingClientRect(); return JSON.stringify({x:r.left+r.width/2, y:r.top+r.height/2}); })()`,
        returnByValue: true,
      });
      const center = JSON.parse(r.result.value);
      // 模型看到的是圖片，所以它給的座標是圖片像素。
      const imgX = (center.x * img.w) / view.w;
      const imgY = (center.y * img.h) / view.h;
      const css = toCss(imgX, imgY);
      for (const [type, extra] of [
        ['mouseMoved', {}],
        ['mousePressed', { button: 'left', clickCount: 1 }],
        ['mouseReleased', { button: 'left', clickCount: 1 }],
      ]) {
        await send('Input.dispatchMouseEvent', { type, x: css.x, y: css.y, ...extra });
      }
    }
    const log = await send('Runtime.evaluate', { expression: 'JSON.stringify(window.clicked)', returnByValue: true });
    const clicked = JSON.parse(log.result.value);
    check(
      `${tag}: clicking the image coordinates of A, B, C hits A, B, C in order, with real (trusted) events`,
      clicked.length === 3 && clicked.map((c) => c.id).join('') === 'abc' && clicked.every((c) => c.trusted),
      JSON.stringify(clicked),
    );

    // 4. 等待用的 Runtime.evaluate（awaitPromise）可以用
    const t0 = Date.now();
    await send('Runtime.evaluate', { expression: 'new Promise(r => setTimeout(r, 300))', awaitPromise: true });
    check(`${tag}: awaitPromise waits inside the page`, Date.now() - t0 >= 250, `${Date.now() - t0} ms`);
  });
}

console.log(failed ? `\n${failed} failed` : '\nall passed');
process.exit(failed ? 1 : 0);
