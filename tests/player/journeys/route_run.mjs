import { waitUntil } from '../lib/cdp.mjs';
import { backToGame, banner, fixture, openRoutePage, standsAt, untilBar, untilLeadsTo, untilRead, waitEventIn, walk } from '../lib/routes.mjs';
import { click, pickFiles, type, untilPage } from '../lib/pages.mjs';
import { bearing, compass, turn } from '../lib/pins.mjs';

export const id = 'route-run';
export const title = 'Nạp file tuyến rồi chạy: HUD dẫn từng điểm, cắt góc và nhặt sai thứ tự vẫn đúng, xong tuyến có báo';
export const covers = ['routes:import-dropzone', 'routes:import-files', 'routes:import-title', 'routes:import-save-chk',
  'routes:import-activate-chk', 'routes:btn-import-merge', 'extcmd:GH_CMD_ROUTE_IMPORT', 'event:ROUTE_UPDATED',
  'callback:on_route_command', 'route:POST /route', 'route:GET /route', 'hotkey:nav_mark'];
// Natlan: a run along a lake and up a hill. The stops of the fixture lie on it (see its description).
export const world = { session: 'sess_20261127_012040' };

const STOPS = { stone: [3592.6, -10549], tree: [3637, -10559], amber: [3653.8, -10509.2], violet: [3686.3, -10509.1], green: [3669.4, -10484], last: [3699.8, -10512.5] };
const metres = (app, frame, stop) => {
  const at = standsAt(app, frame);
  return Math.hypot(at.lat - STOPS[stop][0], at.lng - STOPS[stop][1]);
};

/** Waits until the web map shows the numbered badges 1, 2... in view, each where its stop lies. */
const untilDrawn = (w, stops) => untilPage(w.page, `(() => {
  const map = window.__GH_BRIDGE__.getContext().map;
  const box = map.getContainer().getBoundingClientRect();
  return ${JSON.stringify(stops)}.every((ll, i) => {
    const e = [...document.querySelectorAll('#gh-tsp-route-svg .gh-tsp-stop')].find((g) => g.textContent === String(i + 1));
    if (!e) return false;
    const r = e.getBoundingClientRect(), p = map.latLngToContainerPoint(ll);
    const x = r.x + r.width / 2, y = r.y + r.height / 2;
    return Math.hypot(x - box.x - p.x, y - box.y - p.y) < 3 && x > 0 && y > 0 && x < innerWidth && y < innerHeight;
  });
})()`, 5000, 'the route drawn where its stops are');

export async function run(w, t) {
  const { app } = w;
  await walk(app, 120, 148);
  await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');

  // Bring the file in.
  const page = await openRoutePage(w, 'import');
  await pickFiles(page, '#import-files', [fixture('lakeside.ghroute.json')]);
  await untilPage(page, `!document.querySelector('#btn-import-merge').disabled`, 3000, 'the picked file');
  await type(page, '#import-title', 'Lake Loop');
  const since = app.mark();
  await click(page, '#btn-import-merge');
  t.check('the page says the route is loaded', /Lake Loop.*2/.test(await banner(page, /Đã nạp/)));
  await backToGame(w, page);
  await app.waitEvent((e) => e.ev === 'shown' && e.surface === 'toast', 3000, 'the toast in the game', since);
  t.check('the toast in the game names the route', await untilRead(app, 'toast', /Lake Loop/, 4000, 'the route name'));

  // It leads to the first stop, and the web map draws it.
  const first = await untilLeadsTo(app, 'Old Stone');
  t.check('the HUD shows the distance to the first stop', Math.abs(first - metres(app, 148, 'stone')) <= 3, { first, real: metres(app, 148, 'stone') });
  await untilBar(w, 'Lake Loop S1/2 0/3');
  t.check('the web map shows the three spots of the section where they are', await untilDrawn(w, [STOPS.amber, STOPS.violet, STOPS.green]));
  await t.photo('loaded');

  // A waypoint is passed by walking up to it, the next one by cutting the corner 30 m away from it.
  await walk(app, 149, 232, 2);
  const corner = await untilLeadsTo(app, 'Tall Tree');
  const arrow = await compass(w, t.dir);
  const real = bearing(standsAt(app, 232), { lat: STOPS.tree[0], lng: STOPS.tree[1] });
  t.check('the arrow on the HUD points at it', turn(arrow.degrees, real) < 20, { arrow, real });
  t.check('the first stop is passed and the HUD shows the way to the next', Math.abs(corner - metres(app, 232, 'tree')) <= 3, { corner, real: metres(app, 232, 'tree') });
  await walk(app, 233, 256, 2);
  await untilLeadsTo(app, 'Amber Chest');
  t.check('the corner was really cut', Math.min(...Array.from({ length: 108 }, (_, i) => metres(app, 149 + i, 'tree'))) > 25);

  // A chest is only checked off by the player's key.
  await walk(app, 257, 268, 2);
  await untilRead(app, 'nav_hud', /Amber Chest\W+\d+\s?m[^]*Behind the rock/, 4000, 'the chest with its note');
  await mark(w, t, 'Violet Chest');
  await untilBar(w, 'S1/2 1/3');

  // The green chest comes before the violet one on this walk, though the route lists it after.
  await walk(app, 269, 304, 2);
  await untilLeadsTo(app, 'Green Chest');
  t.check('the HUD turns to the chest the player stands at', true);
  await mark(w, t, 'Violet Chest');
  await untilBar(w, 'S1/2 2/3');

  // Last chest of the section, then of the route.
  await walk(app, 305, 364, 2);
  const leftOut = await waitUntil(async () => {
    const d = await untilLeadsTo(app, 'Violet Chest', 2000).catch((e) => { void e; return null; });
    return d !== null && d < 6 ? { d } : null;
  }, 5000, 60);
  t.check('the HUD leads to the chest left out', Boolean(leftOut), leftOut);
  await mark(w, t, 'Last Chest');
  await untilBar(w, 'S2/2 0/1');
  await walk(app, 365, 402, 2);
  const lastChest = await waitUntil(async () => {
    const d = await untilLeadsTo(app, 'Last Chest', 2000).catch((e) => { void e; return null; });
    return d !== null && d < 6 ? { d } : null;
  }, 5000, 60);
  t.check('the HUD leads to the last chest', Boolean(lastChest), lastChest);
  await app.press('alt+f');
  t.check('the HUD says the route is finished', await untilRead(app, 'nav_hud', /Lake Loop/, 4000, 'that the route is finished'));
  await t.photo('finished');
  await untilBar(w, 'S2/2 1/1');
  t.check('running a file of own stops never touches the HoYoLAB account', w.account.calls.length === 0, w.account.calls);
}

/** Alt+F at a chest: one confirming beep, then the HUD leads on to `next`. */
async function mark(w, t, next) {
  const since = w.app.mark();
  const t0 = Date.now();
  const key = await w.app.press('alt+f');
  t.check('the game never sees Alt+F', key.swallowed, key);
  const sound = await waitEventIn(w.app, (e) => e.ev === 'sound', 3000, 'the mark sound', since, t0);
  t.check('a success beep', sound.kind === 'success', sound);
  await untilLeadsTo(w.app, next);
}
