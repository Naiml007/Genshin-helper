import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { ROOT } from '../lib/app.mjs';
import { EXT_ID, waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';

export const id = 'popup-opens';
export const title = 'Bấm biểu tượng tiện ích: cửa sổ điều khiển hiện ra, báo đã kết nối, đúng phiên bản, đúng ngôn ngữ, không tràn khung';
export const covers = ['popup:tab-btn-control', 'popup:tab-btn-tools', 'popup:tab-btn-wish', 'popup:tab-btn-settings',
  'popup:hk-mode-kb', 'popup:hk-mode-gp', 'popup:btn-diag-toggle', 'popup:btn-diag-close', 'popup:btn-donate-toggle',
  'popup:btn-donate-close', 'popup:version-badge', 'popup:btn-update-close', 'route:GET /status', 'callback:get_status_overrides'];
export const world = { session: 'sess_20261127_011306' };

// ---- the popup, for this and the other popup journeys ----

const popupTarget = async (w) => (await w.chrome.browser.send('Target.getTargets')).targetInfos
  .find((x) => x.url === `chrome-extension://${EXT_ID}/popup.html`);

/** Leaves the game and opens the popup like a click on the extension's icon. Script errors go to `errors`. */
export async function openPopup(w) {
  await w.app.desktop({ focus: 'browser' });
  const worker = await waitUntil(() => w.chrome.worker(), 10000);
  const asked = Date.now();
  await worker.eval('chrome.action.openPopup()', 10000);
  const target = await waitUntil(() => popupTarget(w), 5000, 20);
  if (!target) throw new Error('clicking the extension icon shows no popup');
  const { sessionId } = await w.chrome.browser.send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  const tab = Object.assign(w.chrome.browser.session(sessionId), { errors: [] });
  tab.on((method, p) => {
    if (method === 'Runtime.exceptionThrown') tab.errors.push((p.exceptionDetails.exception || {}).description || p.exceptionDetails.text);
    if (method === 'Runtime.consoleAPICalled' && p.type === 'error') tab.errors.push(p.args.map((a) => a.value || a.description).join(' '));
  });
  await tab.send('Runtime.enable'); // also reports what went wrong before we were attached
  await tab.send('Page.enable');
  await untilPage(tab, 'document.readyState === "complete"', 5000, 'a loaded popup');
  tab.openMs = Date.now() - asked;
  return tab;
}

export const popupIsOpen = async (w) => Boolean(await popupTarget(w));

/** Goes back to the game, which closes the popup. */
export async function closePopup(w) {
  const target = await popupTarget(w);
  if (target) await w.chrome.browser.send('Target.closeTarget', { targetId: target.targetId });
  if (!await waitUntil(async () => !await popupIsOpen(w), 5000, 20)) throw new Error('the popup did not close');
  await w.app.desktop({ focus: 'game' });
}

/** Opens the popup and waits until it has filled itself in with the state of the running app. */
export async function openConnected(w) {
  const since = w.link.log.length;
  const tab = await openPopup(w);
  await untilPage(tab, '!document.querySelector("#status-pill.is-offline")', 3000, 'the popup saying the app is connected');
  // Its last question to the app. Before that it still redraws its lists, which shuts an open one.
  if (!await waitUntil(() => w.link.requests('/route', since).some((e) => e.method === 'GET' && e.status), 5000, 20)) throw new Error('the popup did not finish loading');
  return tab;
}

export const textOf = (tab, sel) => tab.eval(`document.querySelector(${JSON.stringify(sel)}).textContent.trim()`);

export const shown = (tab, sel) => tab.eval(`document.querySelector(${JSON.stringify(sel)}).checkVisibility()`);

/** Texts of the extension in one language, by key. */
export const locale = (lang) => JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', `${lang}.json`), 'utf8'));

/** Chooses the popup's language. The only place that knows how; a list may replace the buttons. */
export async function switchLanguage(tab, lang) {
  await click(tab, `[data-lang-opt=${lang}]`);
  await untilPage(tab, `document.querySelector('#tab-btn-control').textContent.trim() === ${JSON.stringify(locale(lang)['popup.tab.control'])}`, 2000, `the popup in ${lang}`);
}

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

export async function photographPopup(tab, dir, name) {
  const shot = await tab.send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(join(dir, `${name}.png`), Buffer.from(shot.data, 'base64'));
}

// ---- this journey ----

/** Everything a person could read on the popup now, and what does not fit in its frame. */
const LOOK = `(() => {
  const shown = (e) => e.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) && !e.closest('.sr-only, svg');
  const texts = [], outside = [], cut = [];
  for (const e of document.querySelectorAll('body *')) {
    if (!shown(e)) continue;
    for (const a of ['title', 'aria-label', 'placeholder']) if (e.getAttribute(a)) texts.push(e.getAttribute(a));
    const own = [...e.childNodes].filter((n) => n.nodeType === 3).map((n) => n.data.trim()).join(' ').trim();
    if (!own || e.tagName === 'OPTION' && !e.selected) continue;
    texts.push(own);
    const r = e.getBoundingClientRect();
    if (!r.width) continue;
    if (r.left < -1 || r.right > innerWidth + 1) outside.push(own);
    if (e.tagName === 'SELECT' || getComputedStyle(e).overflowX === 'visible') continue;
    // A tenth of a pixel too much already turns the end of a word into an ellipsis.
    const line = document.createRange();
    line.selectNodeContents(e);
    if (line.getBoundingClientRect().right > r.right + 0.05) cut.push(own);
  }
  return { texts, outside, cut, size: [innerWidth, innerHeight],
    scrolls: document.documentElement.scrollHeight > innerHeight || document.documentElement.scrollWidth > innerWidth };
})()`;

const RAW_KEY = new RegExp(`\\b(${[...new Set(Object.keys(locale('en')).map((k) => k.split('.')[0]))].join('|')})\\.(?!moe)[a-z]\\w*`); // not paimon.moe
const VIETNAMESE = /[ăđơưạảấầẩẫậắằẳẵặẹẻẽếềểễệỉịọỏốồổỗộớờởỡợụủứừửữựỳỵỷỹ]/i;

export async function run(w, t) {
  let popup = await openConnected(w);
  t.check('the popup comes within 3 s of the click', popup.openMs < 3000, popup.openMs);
  t.check('it says the app is running', await textOf(popup, '#status-text') === 'Active', await textOf(popup, '#status-text'));
  const { version } = JSON.parse(readFileSync(join(ROOT, 'extension', 'manifest.json'), 'utf8'));
  const app = await w.app.http('GET', '/status');
  const badge = await textOf(popup, '#version-badge');
  t.check('it shows the version of the app, which is the version of the extension', badge === `v${app.body.version}` && badge === `v${version}`, { badge, app: app.body.version, version });
  const tabs = locale('vi')['popup.footer.map_tabs'].replace('{count}', '1');
  t.check('it knows the open web map', (await textOf(popup, '#map-tab-status')).includes(tabs), await textOf(popup, '#map-tab-status'));

  const views = [ // what is clicked, what it shows, what closes it
    ['#tab-btn-control', '#tab-panel-control'], ['#tab-btn-tools', '#tab-panel-tools'], ['#tab-btn-wish', '#tab-panel-wish'],
    ['#tab-btn-settings', '#hk-kb-view'], ['#hk-mode-gp', '#hk-gp-view'], ['#hk-mode-kb', '#hk-kb-view'],
    ['#btn-diag-toggle', '#diag-drawer', '#btn-diag-close'], ['#btn-donate-toggle', '#donate-drawer', '#btn-donate-close'],
    ['#version-badge', '#update-drawer', '#btn-update-close'],
  ];
  const shortened = [];
  for (const lang of ['vi', 'en', 'ja', 'ru']) {
    if (lang !== 'vi') await switchLanguage(popup, lang);
    const problems = [];
    for (const [open, view, close] of views) {
      await click(popup, open);
      await popup.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
      // The notes about key conflicts come from the app, a moment after the rest.
      let see;
      const foreign = (x) => lang !== 'vi' && VIETNAMESE.test(x.replace('Tiếng Việt', ''));
      await waitUntil(async () => { see = await popup.eval(LOOK); return !see.texts.some(foreign); }, 3000);
      if (view === '#hk-gp-view') shortened.push(...see.cut.splice(0));
      if (!await shown(popup, view)) problems.push({ view, 'does not appear': open });
      if (see.scrolls || see.size.join() !== '520,580') problems.push({ view, 'does not fit': see.size });
      for (const [what, list] of [['raw key', see.texts.filter((x) => RAW_KEY.test(x))], ['outside the frame', see.outside], ['cut off', see.cut],
        ['left in Vietnamese', see.texts.filter(foreign)]]) {
        if (list.length) problems.push({ view, [what]: [...new Set(list)] });
      }
      await photographPopup(popup, t.dir, `popup_${lang}_${view.slice(1)}`);
      if (!close) continue;
      await click(popup, close);
      if (await shown(popup, view)) problems.push({ view, 'does not close': close });
    }
    t.check(`every page of the popup is readable in ${lang}`, !problems.length, problems);
  }
  // Reported 2026-12-25: one row reads "Chuyển nhanh Game ↔ M…" in Vietnamese, the same row in Russian.
  t.known('the controller list shows the whole name of every action', !shortened.length, shortened);
  t.check('no script error in the popup', !popup.errors.length, popup.errors);

  await closePopup(w);
  popup = await openPopup(w);
  t.check('it opens again, in the language chosen last', await waitUntil(async () => await textOf(popup, '#tab-btn-control') === locale('ru')['popup.tab.control'], 3000), await textOf(popup, '#tab-btn-control'));
}
