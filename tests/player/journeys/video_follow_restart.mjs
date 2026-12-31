import { readFileSync, rmSync } from 'node:fs';
import { basename, join } from 'node:path';
import { App, ROOT } from '../lib/app.mjs';
import { launchChromium, waitUntil } from '../lib/cdp.mjs';
import { click } from '../lib/pages.mjs';
import { closePopup, openConnected } from '../lib/popup.mjs';
import { makePermittedExtensionCopy } from './video_follow_overlay.mjs';

export const id = 'video-follow-restart';
export const title = 'Đang bật cửa sổ video nổi thì tắt rồi mở lại app: khung tự hiện lại, bấm nút ăn ngay lần đầu; trình duyệt đã đóng thì không hiện khung trống';
export const covers = ['popup:btn-vf-overlay', 'event:VIDEO_FOLLOW_CMD', 'callback:on_video_follow_ws_message'];
export const world = {
  session: 'sess_20261127_011306',
  url: null,
  offline: true,
  account: false,
  config: { video_follow_enabled: true },
};

const ALT = 0x12;
const VIDEO_URL = 'https://www.youtube.com/watch?v=GHrestart01';

/** A YouTube watch page whose <video> plays a local clip, answered inside the browser. */
export async function openFakeWatchPage(chrome, file, { autoplay = true } = {}) {
  const clip = readFileSync(file).toString('base64');
  const html = `<!doctype html><title>Full chests - YouTube</title><body style="margin:0"><script>
    const v = document.createElement('video');
    v.muted = true; v.autoplay = ${autoplay}; v.loop = ${autoplay}; v.width = 1280; v.height = 720;
    v.src = URL.createObjectURL(new Blob([Uint8Array.from(atob('${clip}'), (c) => c.charCodeAt(0))], { type: 'video/mp4' }));
    document.body.appendChild(v);
  </script></body>`;
  const tab = await chrome.newPage();
  tab.on((method, p) => {
    if (method !== 'Fetch.requestPaused') return;
    tab.send('Fetch.fulfillRequest', {
      requestId: p.requestId,
      responseCode: 200,
      responseHeaders: [{ name: 'Content-Type', value: 'text/html; charset=utf-8' }],
      body: Buffer.from(html, 'utf8').toString('base64'),
    }).catch(() => {});
  });
  await tab.send('Fetch.enable', { patterns: [{ urlPattern: 'https://www.youtube.com/*' }] });
  await tab.send('Page.navigate', { url: VIDEO_URL });
  if (!await waitUntil(() => tab.eval('document.querySelector("video")?.readyState >= 2'), 10000)) throw new Error('the video page did not play');
  return tab;
}

const overlayOf = (s) => s.surfaces.find((x) => x.name === 'video_overlay' && x.visible);
const isPaused = (tab) => tab.eval('document.querySelector("video").paused');

/** Holds Alt and clicks Play/Pause on the floating bar once; true when the web video obeyed. */
async function clickPlayPause(app, tab) {
  const ov = await app.until(overlayOf, 3000, 'the floating video window');
  const before = await isPaused(tab);
  await app.send('key', { vk: ALT, down: true });
  try {
    await app.mouse(ov.x + 20, ov.y + ov.h - 19, 'move');
    await new Promise((r) => setTimeout(r, 120)); // a hand needs longer than this between Alt and the click
    for (const action of ['down', 'up']) await app.mouse(ov.x + 20, ov.y + ov.h - 19, action);
  } finally {
    await app.send('key', { vk: ALT, down: false });
  }
  return Boolean(await waitUntil(async () => (await isPaused(tab)) !== before, 2000, 40));
}

async function restartApp(w) {
  const { home, session } = w.app;
  await w.app.close({ keepHome: true });
  w.app = await App.start({ session: basename(session), home });
  w.link.pointTo(w.app);
  await w.app.play(200, 215);
  return w.app;
}

export async function run(w, t) {
  const ext = makePermittedExtensionCopy();
  const browser = () => launchChromium({
    extDir: ext.extDir,
    lang: 'vi',
    extraArgs: [`--host-resolver-rules=MAP 127.0.0.1:8765 127.0.0.1:${w.link.port},MAP * ~NOTFOUND`],
  });
  try {
    await w.chrome.close();
    w.chrome = await browser();
    w.page = w.chrome.page;
    const video = await openFakeWatchPage(w.chrome, join(ROOT, 'docs', 'media', 'guide', 'ingame-underground.mp4'));
    await w.app.play(200, 215);

    let popup = await openConnected(w);
    await waitUntil(() => popup.eval('!document.getElementById("btn-vf-overlay").hidden'), 4000, 50);
    await click(popup, '#btn-vf-overlay');
    await w.app.until(overlayOf, 8000, 'the floating video window');
    await closePopup(w);
    let obeyed = 0;
    for (let i = 0; i < 6; i++) obeyed += await clickPlayPause(w.app, video);
    t.check('every Alt+click on Play/Pause reaches the web video', obeyed === 6, { obeyed });

    // The player restarts the app while the browser keeps running.
    await restartApp(w);
    const back = await w.app.until(overlayOf, 8000, 'the floating video window after the restart').catch((e) => e.message);
    t.check('after an app restart the floating video window comes back by itself', typeof back === 'object', back);
    if (typeof back === 'object') {
      t.check('after an app restart the first Alt+click already reaches the web video', await clickPlayPause(w.app, video));
    }

    // Browser closed, app restarted: nothing to show, and the popup must offer to switch it on again.
    await w.chrome.close();
    w.chrome = null;
    await restartApp(w);
    await new Promise((r) => setTimeout(r, 2500));
    t.check('without a browser the restarted app shows no empty video window', !overlayOf(await w.app.state()));
    w.chrome = await browser();
    w.page = w.chrome.page;
    popup = await openConnected(w);
    const looksOn = await waitUntil(() => popup.eval(`(() => {
      const b = document.getElementById('btn-vf-overlay');
      return b.hidden ? null : { on: b.classList.contains('is-active') };
    })()`), 4000, 50);
    t.check('the popup button then looks switched off, so one click opens the window', looksOn && looksOn.on === false, looksOn);
    t.check('no script error in the popup', !popup.errors.length, popup.errors);
  } finally {
    rmSync(ext.dir, { recursive: true, force: true });
  }
}
