// Proves tests/player/lib/fake_hoyolab.mjs: the extension's real mark / unmark flow runs on the real
// HoYoLAB Interactive Map (map 2) with an invented account, in a throwaway headless Chromium profile.
//
//   node tests/player/fake_hoyolab_selftest.mjs [--lang en-us]
//
// The desktop app is mocked inside the extension's service worker, so a running GenshinHelper is never
// contacted. Needs network access to HoYoLAB. Exit code 0 = pass, 1 = fail, 2 = skipped (no Chromium).
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { APP_ORIGIN, BLOCK_REAL_APP, findChrome, fulfillJson, launchChromium, waitUntil } from './lib/cdp.mjs';
import { installFakeAccount } from './lib/fake_hoyolab.mjs';

const EXT_DIR = resolve(process.env.GH_EXTENSION_DIR || join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'extension'));
const LANG = process.argv.includes('--lang') ? process.argv[process.argv.indexOf('--lang') + 1] : 'en-us';
const MAP_ID = 2;
const MAP_URL = `https://act.hoyolab.com/ys/app/interactive-map/index.html?lang=${LANG}#/map/${MAP_ID}?shown_types=5`;
const SCRIPT_BUILD = readFileSync(join(EXT_DIR, 'page_main.js'), 'utf8').match(/const SCRIPT_BUILD = '([^']+)'/)[1];
const WATCHDOG_MS = 180000;

let failed = 0;
let total = 0;
function check(name, ok, detail) {
  total += 1;
  if (!ok) failed += 1;
  console.log(`  [${ok ? 'OK' : 'FAIL'}] ${name}${ok && detail === undefined ? '' : `  -> ${JSON.stringify(detail)}`}`);
  return ok;
}

// Mocked desktop app: /poll waits for a queued event (as the real server does), /action_feedback is kept.
function mockApp() {
  let seq = 0;
  let waiting = null;
  const queue = [];
  const feedback = [];
  const flush = () => {
    const event = waiting && queue.find((e) => e._seq > waiting.since);
    if (event) { waiting.reply(event); waiting = null; }
  };
  return {
    async onWorker(session) {
      session.on((method, { requestId, request }) => {
        if (method !== 'Fetch.requestPaused') return;
        const url = new URL(request.url);
        const reply = (body) => fulfillJson(session, requestId, body);
        if (url.pathname === '/poll') {
          waiting = { since: Number(url.searchParams.get('since')), reply };
          const mine = waiting;
          setTimeout(() => { if (waiting === mine) { waiting = null; reply({ type: 'HEARTBEAT', _seq: seq }); } }, 5000);
          flush();
          return;
        }
        if (url.pathname === '/action_feedback') feedback.push(JSON.parse(request.postData));
        reply(url.pathname === '/status'
          ? { ok: true, language: LANG.startsWith('vi') ? 'vi' : 'en', engine_active: true, latest_seq: seq } : { ok: true });
      });
      await session.send('Fetch.enable', { patterns: [{ urlPattern: `${APP_ORIGIN}/*` }] });
    },
    // Sends NAV_MARK_PIN and returns the status the extension reports back for it.
    async navMark(action, pin, mapId = MAP_ID) {
      const event = { type: 'NAV_MARK_PIN', _seq: ++seq, action, pin_id: pin.id, lat: pin.lat, lng: pin.lng, map_id: mapId, name: 'fake-account-test' };
      queue.push(event);
      flush();
      const fb = await waitUntil(() => feedback.find((f) => f.event_type === 'NAV_MARK' && f.seq === event._seq), 30000, 50);
      return fb ? fb.status : 'timeout';
    },
  };
}

async function main() {
  if (!findChrome()) { console.log('[SKIP] no Chromium found (set GH_CHROME or install Playwright Chromium)'); return 2; }
  const app = mockApp();
  const { page, close } = await launchChromium({ extDir: EXT_DIR, lang: LANG, extraArgs: [BLOCK_REAL_APP], onWorker: app.onWorker });
  try {
    const account = await installFakeAccount(page);
    await page.send('Page.navigate', { url: MAP_URL });

    console.log(`[1] extension ${SCRIPT_BUILD} on the live map (${LANG}) with the fake account`);
    const booted = await waitUntil(() => page.eval(`window.__gh_booted_build === ${JSON.stringify(SCRIPT_BUILD)} && !!(window.__GH_BRIDGE__?.getContext() || {}).map`), 60000);
    if (!check('extension booted with a map context', booted)) return 1;
    const loggedIn = await waitUntil(() => page.eval(`Boolean(document.querySelector('.mhy-game-gis').__vue__.$store.getters.loggedIn)`), 30000);
    if (!check('the page believes it is signed in', loggedIn)) return 1;
    const pin = await waitUntil(() => page.eval(`(() => {
      const c = __GH_BRIDGE__.getContext().map.getCenter();
      const p = __GH_BRIDGE__.queryNearbyUncollectedPins(c.lat, c.lng, 600, 60).find((x) => /^[0-9]+$/.test(String(x.id)));
      return p && { id: String(p.id), lat: p.lat, lng: p.lng };
    })()`), 60000);
    if (!check('found an unmarked pin near the map center', pin, pin ? `pin ${pin.id}` : 'none')) return 1;

    // Clicks the pin on the map with a real mouse event, as a player would, and returns the label of
    // the popup's main button (the last one of the footer).
    const popupLabel = () => page.eval(`(() => {
      const btn = [...document.querySelectorAll('.map-popup .map-popup__btn:not(.map-popup__btn--batch)')].filter((b) => b.offsetWidth && b.id !== 'gh-popup-navigate-btn').pop();
      return btn ? btn.textContent.trim() : null;
    })()`);
    const labelAfterClick = async () => {
      await waitUntil(async () => !(await popupLabel()), 5000); // the extension closes its own popup last
      // Retried: the page may still be fading in, or the extension restoring the view it changed.
      return waitUntil(async () => {
        const at = await page.eval(`(() => {
          const map = __GH_BRIDGE__.getContext().map;
          map.setView([${pin.lat}, ${pin.lng}], map.getMaxZoom(), { animate: false });
          const p = map.latLngToContainerPoint([${pin.lat}, ${pin.lng}]);
          const r = map.getContainer().getBoundingClientRect();
          return { x: r.left + p.x, y: r.top + p.y - 15 }; // the icon stands on its map point
        })()`);
        for (const [type, button] of [['mouseMoved', 'none'], ['mousePressed', 'left'], ['mouseReleased', 'left']]) {
          await page.send('Input.dispatchMouseEvent', { type, button, ...at, clickCount: 1 });
        }
        return waitUntil(popupLabel, 1000, 50);
      }, 15000);
    };
    const labels = await page.eval(`(({ mark, unmark }) => ({ mark, unmark }))(document.querySelector('.mhy-game-gis').__vue__.$MI18N.WORD)`);
    let label = await labelAfterClick();
    check('clicking the pin opens the popup with the real mark button', label === labels.mark, label);

    console.log('[2] the server refuses the mark');
    account.failNext('add_mark_map_point', { status: 500 });
    account.failNext('batch_mark_map_point', { status: 500 });
    let status = await app.navMark('mark', pin);
    check('the extension reports an error, not "marked"', status === 'error', status);
    check('the popup button was tried first, then the direct API', account.calls.map((c) => `${c.endpoint}:${c.ok}`).join() === 'add_mark_map_point:false,batch_mark_map_point:false', account.calls);
    check('nothing is marked', account.markedIds(MAP_ID).length === 0, account.markedIds(MAP_ID));

    console.log(`[3] mark pin ${pin.id}`);
    account.calls.length = 0;
    status = await app.navMark('mark', pin);
    check('the extension reports "marked"', status === 'marked', status);
    check('the account holds exactly this pin', account.markedIds(MAP_ID).join() === pin.id, account.markedIds(MAP_ID));
    label = await labelAfterClick();
    check('the page shows the pin as marked', label === labels.unmark, label);

    console.log(`[4] unmark pin ${pin.id}`);
    status = await app.navMark('unmark', pin);
    check('the extension reports "unmarked"', status === 'unmarked', status);
    check('the account is empty again', account.markedIds(MAP_ID).length === 0, account.markedIds(MAP_ID));
    label = await labelAfterClick();
    check('the page shows the pin as unmarked', label === labels.mark, label);
    check('exactly one mark and one unmark, both through the popup button',
      account.calls.map((c) => `${c.endpoint}:${c.ids}`).join() === `add_mark_map_point:${pin.id},new_del_mark_map_point:${pin.id}`, account.calls);

    console.log('[5] mark a pin of another map (no popup: direct API)');
    status = await app.navMark('mark', pin, 7);
    check('the extension reports "marked"', status === 'marked', status);
    check('only map 7 holds the pin', account.markedIds(7).join() === pin.id && account.markedIds(MAP_ID).length === 0, { map7: account.markedIds(7), map2: account.markedIds(MAP_ID) });
  } finally {
    close();
  }
  console.log(failed ? `FAKE HOYOLAB: FAILED ${failed}/${total}` : `FAKE HOYOLAB: ALL ${total} CHECKS PASSED`);
  return failed ? 1 : 0;
}

setTimeout(() => { console.error(`[ERROR] exceeded the ${WATCHDOG_MS} ms watchdog`); process.exit(1); }, WATCHDOG_MS);
main().then((code) => process.exit(code), (err) => { console.error('[ERROR]', err); process.exit(1); });
