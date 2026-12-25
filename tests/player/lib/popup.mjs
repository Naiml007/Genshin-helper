// Shared helpers for driving and reading the extension's popup window.
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { ROOT } from './app.mjs';
import { EXT_ID, waitUntil } from './cdp.mjs';
import { click, untilPage } from './pages.mjs';

const popupTarget = async (w) => (await w.chrome.browser.send('Target.getTargets')).targetInfos
  .find((x) => x.url === `chrome-extension://${EXT_ID}/popup.html`);

/** Leaves the game and opens the popup like a click on the extension's icon. Script errors go to `errors`. */
export async function openPopup(w) {
  if (w.app && w.app.exitCode === undefined) await w.app.desktop({ focus: 'browser' });
  const worker = await waitUntil(async () => {
    const sw = w.chrome.worker();
    return sw && await sw.eval('Boolean(globalThis.chrome && chrome.action && chrome.action.openPopup)', 3000) && sw;
  }, 10000, 30);
  if (!worker) throw new Error('extension service worker is not ready to open the popup');
  const t0 = Date.now();
  await worker.eval('chrome.action.openPopup()', 15000);
  const tOpen = Date.now();
  const target = await waitUntil(() => popupTarget(w), 5000, 20);
  if (!target) throw new Error('clicking the extension icon shows no popup');
  const tTarget = Date.now();
  const { sessionId } = await w.chrome.browser.send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  const tab = Object.assign(w.chrome.browser.session(sessionId), { errors: [] });
  tab.on((method, p) => {
    if (method === 'Runtime.exceptionThrown') tab.errors.push((p.exceptionDetails.exception || {}).description || p.exceptionDetails.text);
    if (method === 'Runtime.consoleAPICalled' && p.type === 'error') tab.errors.push(p.args.map((a) => a.value || a.description).join(' '));
  });
  await tab.send('Runtime.enable'); // also reports what went wrong before we were attached
  await tab.send('Page.enable');
  await untilPage(tab, 'document.readyState === "complete"', 5000, 'a loaded popup');
  const tReady = Date.now();
  tab.openMs = tReady - t0;
  tab.openTimings = {
    actionMs: tOpen - t0,
    targetMs: tTarget - tOpen,
    readyMs: tReady - tTarget,
  };
  return tab;
}

export const popupIsOpen = async (w) => Boolean(await popupTarget(w));

/** Goes back to the game, which closes the popup. */
export async function closePopup(w) {
  const target = await popupTarget(w);
  if (target) await w.chrome.browser.send('Target.closeTarget', { targetId: target.targetId });
  if (!await waitUntil(async () => !await popupIsOpen(w), 5000, 20)) throw new Error('the popup did not close');
  if (w.app && w.app.exitCode === undefined) await w.app.desktop({ focus: 'game' });
}

/** Opens the popup and waits until it has filled itself in with the state of the running app. */
export async function openConnected(w) {
  const since = w.link.log.length;
  const tab = await openPopup(w);
  await untilPage(tab, '!document.querySelector("#status-pill.is-offline")', 3000, 'the popup saying the app is connected');
  // Its last question to the app. Before that it still redraws its lists, which shuts an open one.
  if (!await waitUntil(() => w.link.requests('/route', since).some((e) => e.method === 'GET' && e.status), 5000, 20)) {
    throw new Error('the popup did not finish loading');
  }
  return tab;
}

export const textOf = (tab, sel) => tab.eval(`document.querySelector(${JSON.stringify(sel)}).textContent.trim()`);

export const shown = (tab, sel) => tab.eval(`document.querySelector(${JSON.stringify(sel)}).checkVisibility()`);

/** Texts of the extension in one language, by key. */
export const locale = (lang) => JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', `${lang}.json`), 'utf8'));

const PRESS = { ArrowDown: 40, ArrowUp: 38, Enter: 13 };
/** Chooses an entry of a list with the mouse and the arrow keys. */
export async function pick(tab, sel, value) {
  const e = `document.querySelector(${JSON.stringify(sel)})`;
  await click(tab, sel);
  await untilPage(tab, `${e}.matches(':open')`, 2000, `the open list ${sel}`);
  const steps = await tab.eval(`[...${e}.options].findIndex((o) => o.value === ${JSON.stringify(value)}) - ${e}.selectedIndex`);
  const keys = [...Array(Math.abs(steps)).fill(steps > 0 ? 'ArrowDown' : 'ArrowUp'), 'Enter'];
  for (const key of keys) {
    for (const type of ['rawKeyDown', 'keyUp']) await tab.send('Input.dispatchKeyEvent', { type, key, code: key, windowsVirtualKeyCode: PRESS[key] });
  }
  await untilPage(tab, `${e}.value === ${JSON.stringify(value)}`, 2000, `${value} chosen in ${sel}`);
}

/** Chooses the popup's language from its language dropdown. */
export async function switchLanguage(tab, lang) {
  await pick(tab, '#btn-lang-toggle', lang);
  await untilPage(
    tab,
    `document.querySelector('#tab-btn-control').textContent.trim() === ${JSON.stringify(locale(lang)['popup.tab.control'])}`,
    2000,
    `the popup in ${lang}`,
  );
}

/** Clicks a toggle's label (not the hidden checkbox input). */
export const flip = (tab, id) => click(tab, `label[for=${id}]`);

/** Waits until the extension has sent a completed request to `path` after log index `since`. */
export async function waitReq(w, path, since, method = 'POST', timeoutMs = 4000) {
  const hit = await waitUntil(
    () => w.link.requests(path, since).find((e) => e.method === method && e.status > 0),
    timeoutMs,
    30,
  );
  if (!hit) throw new Error(`no completed ${method} ${path} within ${timeoutMs} ms`);
  return hit;
}

/** Waits until an overlay matches `pred`; `o` is null while it is hidden. */
export const untilSurface = (app, name, pred, ms, what) => app.until((s) => {
  const o = s.surfaces.find((x) => x.name === name);
  return pred(o && o.visible ? o : null) && (o || true);
}, ms, what);

export async function photographPopup(tab, dir, name) {
  const shot = await tab.send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(join(dir, `${name}.png`), Buffer.from(shot.data, 'base64'));
}
