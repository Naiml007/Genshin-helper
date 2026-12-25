import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { ROOT } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { click } from '../lib/pages.mjs';
import {
  closePopup,
  locale,
  openConnected,
  openPopup,
  photographPopup,
  pick,
  popupIsOpen,
  shown,
  switchLanguage,
  textOf,
} from '../lib/popup.mjs';

export {
  closePopup,
  locale,
  openConnected,
  openPopup,
  photographPopup,
  pick,
  popupIsOpen,
  shown,
  switchLanguage,
  textOf,
};

export const id = 'popup-opens';
export const title = 'Bấm biểu tượng tiện ích: cửa sổ điều khiển hiện ra, báo đã kết nối, đúng phiên bản, đúng ngôn ngữ, không tràn khung';
export const covers = ['popup:btn-lang-toggle', 'popup:tab-btn-control', 'popup:tab-btn-tools', 'popup:tab-btn-wish',
  'popup:tab-btn-settings', 'popup:hk-mode-kb', 'popup:hk-mode-gp', 'popup:btn-diag-toggle', 'popup:btn-diag-close',
  'popup:btn-donate-toggle', 'popup:btn-donate-close', 'popup:version-badge', 'popup:btn-update-close',
  'route:GET /status', 'callback:get_status_overrides'];
export const world = { session: 'sess_20261127_011306' };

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
  t.note('openMs', `${popup.openMs} (${JSON.stringify(popup.openTimings)})`);
  t.check('the popup comes within 3 s of the click', popup.openMs < 3000, { openMs: popup.openMs, ...popup.openTimings });
  const initialStatus = await textOf(popup, '#status-text');
  // Reported 2026-12-25: the 2 s refreshFromBg() interval can call applyState() before GHI18n.init()
  // finishes loading locale bundles, briefly showing the raw key `popup.status.active`.
  t.known('it does not show raw key popup.status.active in its first moments', !RAW_KEY.test(initialStatus), initialStatus);
  const settledStatus = await waitUntil(async () => {
    const s = await textOf(popup, '#status-text');
    return s === locale('vi')['popup.status.active'] && s;
  }, 3000, 40);
  t.check('it says the app is running', settledStatus === locale('vi')['popup.status.active'], { initialStatus, now: await textOf(popup, '#status-text') });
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
  for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
    if (lang !== 'vi') await switchLanguage(popup, lang);
    const problems = [];
    for (const [open, view, close] of views) {
      await click(popup, open);
      await popup.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
      // The notes about key conflicts come from the app, a moment after the rest.
      let see;
      const foreign = (x) => lang !== 'vi' && VIETNAMESE.test(x.replaceAll('Tiếng Việt', ''));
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
  t.check('it opens again, in the language chosen last', await waitUntil(async () => await textOf(popup, '#tab-btn-control') === locale('zh-hans')['popup.tab.control'], 3000), await textOf(popup, '#tab-btn-control'));
}
