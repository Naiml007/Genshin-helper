// Opt-in live check of the extension on Miyoushe, miHoYo's Chinese Interactive Map (Node >= 22, no deps).
//
// Loads extension/ unpacked into a throwaway headless browser profile as a guest, opens the real
// https://act.mihoyo.com map and mocks the desktop app, so a GenshinHelper that is really running is
// never contacted. Checks that page_main.js drives this site like HoYoLAB: it boots, reports itself as
// `miyoushe`, follows the player, sends pins with HoYoLAB's numeric ids and Chinese names, reads the
// marks from Miyoushe's API, opens the pin for Alt+F and says so when the player is signed out, and
// leaves pins of a HoYoLAB tab alone, and that a shared route link reaches the app. Nothing can be marked: the profile has no account.
//
// Usage: node tests/miyoushe_live_smoke.mjs   (GH_CHROME=<exe>: Chromium or Edge, else Playwright's)
// Exit code: 0 pass, 1 fail, 2 no browser found.
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { APP_ORIGIN, BLOCK_REAL_APP, findChrome, fulfillJson, launchChromium, waitUntil } from './player/lib/cdp.mjs';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const MAP_URL = 'https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2?shown_types=5&center=0.00,0.00&zoom=0.00';
const API = 'https://api-takumi.mihoyo.com/common/map_user/ys_obc';
const WATCHDOG_MS = 120000;

let failed = 0;
function check(name, ok, detail) {
  if (!ok) failed += 1;
  console.log(`  [${ok ? 'OK' : 'FAIL'}] ${name}${detail === undefined ? '' : `  -> ${JSON.stringify(detail)}`}`);
}

async function main() {
  if (!findChrome()) {
    console.log('[SKIP] no Chromium found (set GH_CHROME or install Playwright Chromium)');
    return 2;
  }

  // ---- mocked desktop app
  let seq = 1;
  const events = [];
  const posts = [];
  const emit = (ev) => { seq += 1; events.push({ ...ev, _seq: seq }); };
  const postsTo = (path) => posts.filter((p) => p.path === path).map((p) => p.body);
  const onWorker = async (worker) => {
    worker.on((method, p) => {
      if (method !== 'Fetch.requestPaused') return;
      const url = new URL(p.request.url);
      if (url.pathname === '/status') {
        fulfillJson(worker, p.requestId, { ok: true, engine_active: true, language: 'zh-hans', active_map_provider: 'miyoushe', latest_seq: seq });
      } else if (url.pathname === '/poll') {
        const since = Number(url.searchParams.get('since') || -1);
        const next = events.find((e) => e._seq > since);
        if (next) fulfillJson(worker, p.requestId, next);
        else setTimeout(() => fulfillJson(worker, p.requestId, { type: 'HEARTBEAT', _seq: seq }), 300);
      } else {
        let body = null;
        try { body = JSON.parse(p.request.postData || 'null'); } catch (e) { body = null; }
        posts.push({ path: url.pathname, body });
        fulfillJson(worker, p.requestId, { ok: true, is_owner: true });
      }
    });
    await worker.send('Fetch.enable', { patterns: [{ urlPattern: `${APP_ORIGIN}/*` }] });
  };

  const chrome = await launchChromium({ extDir: join(ROOT, 'extension'), lang: 'zh-CN', extraArgs: [BLOCK_REAL_APP], onWorker });
  const watchdog = setTimeout(() => {
    console.error(`[ERROR] exceeded the ${WATCHDOG_MS} ms watchdog`);
    process.exit(1); // launchChromium closes the browser when Node exits
  }, WATCHDOG_MS);
  try {
    const { page } = chrome;
    const exceptions = [];
    const apiCalls = [];
    page.on((method, p) => {
      if (method === 'Runtime.exceptionThrown') {
        const d = p.exceptionDetails;
        const text = `${(d.exception && d.exception.description) || d.text} @ ${d.url || ''}`;
        if (/chrome-extension:/.test(text)) exceptions.push(text.slice(0, 300));
      }
      if (method === 'Network.requestWillBeSent' && /map_user\/ys_obc/.test(p.request.url)) apiCalls.push(p.request.url.split('?')[0]);
    });
    await page.send('Runtime.enable');
    await page.send('Network.enable');
    await page.send('Page.enable');
    await page.send('Page.navigate', { url: MAP_URL });

    const site = await waitUntil(() => page.eval(`(() => {
      const b = window.__GH_BRIDGE__, ctx = b && b.getContext();
      return ctx && ctx.map ? { build: window.__gh_booted_build, title: document.title, mapId: b.getCurrentMapId(), lang: window.GHI18n && window.GHI18n.getLang() } : null;
    })()`), 45000, 250);
    check('page script boots on the Miyoushe map', site && site.mapId === 2, site);
    if (!site) return 1;
    check('tab title is the one the app looks for on Alt+Q', await waitUntil(() => page.eval(`document.title.includes(' - 观测枢')`), 10000), site.title);

    const vis = await waitUntil(() => postsTo('/tab_visibility').find((b) => b && b.provider_id), 10000);
    check('tab reports itself as miyoushe', vis && vis.provider_id === 'miyoushe', vis && vis.provider_id);

    // ---- pins
    const pin = await waitUntil(() => page.eval(`(() => {
      const b = window.__GH_BRIDGE__, c = b.getContext().map.getCenter();
      const list = b.queryNearbyUncollectedPins(c.lat, c.lng, 6000, 40) || [];
      const p = list.find((x) => /^[0-9]+$/.test(String(x.id)) && /[\\u4e00-\\u9fff]/.test(x.name || ''));
      return p ? { id: String(p.id), name: p.name, lat: p.lat, lng: p.lng, label: p.label_id } : null;
    })()`), 30000, 300);
    check('pins on the map have numeric ids and Chinese names', pin, pin);
    if (!pin) return 1;

    emit({ type: 'SYNC_POSITION_ONLY', detected: true, map_id: 2, lat: pin.lat + 12, lng: pin.lng + 9, heading: 90, has_world_coords: true, floor_short: 'G' });
    const player = await waitUntil(() => page.eval(`(() => {
      const p = window.__GH_BRIDGE__.getPlayerState(), el = document.querySelector('.gh-player-marker-wrap');
      if (!p || !el) return null;
      const map = window.__GH_BRIDGE__.getContext().map, box = map.getContainer().getBoundingClientRect(), r = el.getBoundingClientRect();
      const want = map.latLngToContainerPoint([${pin.lat + 12}, ${pin.lng + 9}]);
      const off = Math.hypot(r.left + r.width / 2 - box.left - want.x, r.top + r.height / 2 - box.top - want.y);
      return off < 12 ? { lat: p.lat, lng: p.lng, offPx: Math.round(off * 10) / 10 } : null;
    })()`), 15000, 200);
    check('player arrow is drawn at the synced position', player, player);

    const near = await waitUntil(() => postsTo('/nearby_pins').find((b) => b && Array.isArray(b.pins) && b.pins.some((x) => String(x.id) === pin.id)), 15000);
    check('pins near the player reach the app as miyoushe pins', near && near.provider_id === 'miyoushe', near && { provider: near.provider_id, pins: near.pins.length, first: near.pins[0].name });

    // ---- Alt+F of a signed-out player
    await page.eval(`(() => {
      const seen = window.__ghSeen = { buttons: [], navigate: false };
      new MutationObserver(() => {
        for (const b of document.querySelectorAll('.map-popup .map-popup__btn')) {
          const label = b.textContent.trim();
          if (label && !seen.buttons.includes(label)) seen.buttons.push(label);
        }
        seen.navigate = seen.navigate || Boolean(document.querySelector('#gh-popup-navigate-btn'));
      }).observe(document.body, { childList: true, subtree: true });
    })()`);
    const mark = { type: 'NAV_MARK_PIN', action: 'mark', pin_id: pin.id, name: pin.name, map_id: 2, lat: pin.lat, lng: pin.lng };
    emit({ ...mark, target_provider: 'hoyolab' });
    await new Promise((r) => setTimeout(r, 1500));
    const markFeedback = () => postsTo('/action_feedback').filter((b) => b && b.event_type === 'NAV_MARK');
    check('a pin of a HoYoLAB tab is left alone', markFeedback().length === 0, markFeedback());

    const markCallsBefore = apiCalls.length;
    emit({ ...mark, target_provider: 'miyoushe' });
    const fb = await waitUntil(() => markFeedback()[0], 12000);
    const popup = await page.eval('window.__ghSeen');
    check('Alt+F on a signed-out map answers with an error, not a false success', fb && fb.status === 'error' && fb.reason === 'not_logged_in', fb);
    check('pin popup has the mark button this script looks for, plus our own', popup.buttons.includes('标记') && popup.navigate, popup);
    const asked = [...new Set(apiCalls)];
    check('marks are only asked from Miyoushe', asked.includes(`${API}/v1/map/point/mark_map_point_list`) && asked.every((u) => new URL(u).hostname.endsWith('.mihoyo.com')),
      { afterMark: [...new Set(apiCalls.slice(markCallsBefore))].map((u) => u.replace(/^.*ys_obc/, '')), hosts: [...new Set(asked.map((u) => new URL(u).hostname))] });

    const exp = await page.eval(`window.__GH_BRIDGE__.exportMarkedPins('canonical')`, 40000);
    const hint = await page.eval(`(document.querySelector('#gh-mini-toast') || {}).textContent || ''`);
    check('a signed-out export says to sign in to 米游社', exp && exp.ok === false && /米游社/.test(exp.error), { exp, hint });
    // ---- a shared route link
    const routes = await fetch(`${API}/v2/map/get_recommend_path?map_id=2&app_sn=ys_obc&lang=zh-cn`, { signal: AbortSignal.timeout(15000) }).then((r) => r.json());
    const link = routes.data.list.find((r) => /share_id=/.test(r.url || ''));
    await page.send('Page.navigate', { url: link.url });
    const load = await waitUntil(() => postsTo('/route').find((b) => b && b.action === 'load'), 30000);
    const sections = load && JSON.stringify(load).match(/"system_points":\[\{/g);
    check('opening a shared route sends it to the app', sections && sections.length > 0, { route: link.path_name, sections: sections && sections.length });

    check('no exception in the extension scripts', exceptions.length === 0, exceptions);
    return failed ? 1 : 0;
  } finally {
    clearTimeout(watchdog);
    await chrome.close();
  }
}

main().then((code) => {
  console.log(code === 0 ? '[miyoushe-live] pass' : `[miyoushe-live] exit ${code}`);
  process.exit(code);
}, (err) => {
  console.error(`[ERROR] ${err && err.stack ? err.stack : err}`);
  process.exit(1);
});
