import { CHESTS, difference, reticle, startAtChests, untilReads, untilTargeted, webPicture, zoomIn } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { untilPage } from '../lib/pages.mjs';
import { untilLeadsTo } from '../lib/routes.mjs';

export const id = 'mark-undo';
export const title = 'Alt+F ghim rương: bíp, HUD báo rồi dẫn tiếp, web và tài khoản đã ghim; Alt+T hoàn tác hết; máy chủ lỗi thì báo rõ';
export const covers = ['hotkey:nav_mark', 'hotkey:nav_undo', 'event:NAV_MARK_PIN', 'callback:on_action_feedback', 'route:POST /action_feedback'];
export const world = { session: 'sess_20261127_011306' };

const { shipment, containers } = CHESTS;

export async function run(w, t) {
  const { app } = w;
  const near = async (metres) => Math.abs(await untilLeadsTo(app, '', 3000) - metres) <= 2;
  const untilNear = (metres, ms) => waitUntil(() => near(metres), ms, 40);
  const marked = () => w.account.markedIds(2).map(String).join();
  const untilMarked = (ids, ms = 5000) => waitUntil(() => marked() === ids, ms, 40);
  const press = async (keys) => {
    const key = await app.press(keys);
    t.check(`the game never sees ${keys}`, key.swallowed && key.up_swallowed, key);
  };
  const beeps = (since) => app.events.slice(since).filter((e) => e.ev === 'sound').map((e) => e.kind).join();
  // The chest as the page draws it, without the target marker: that one is moved to the other chest.
  const chestPicture = async () => {
    await press('alt+e');
    await press('alt+e');
    const { off } = await untilTargeted(w, containers, true);
    const at = await reticlePlace(w, shipment);
    const pic = await webPicture(w, at.x, at.y - off, 20);
    await press('alt+f2');
    await untilTargeted(w, shipment, false);
    return pic;
  };

  await startAtChests(w);
  await zoomIn(w);
  await untilTargeted(w, shipment, false);
  const before = await chestPicture();

  // Mark the chest the player stands at.
  let since = app.mark();
  await press('alt+f');
  const sound = await app.waitEvent((e) => e.ev === 'sound', 1000, 'the mark beep', since);
  t.check('a success beep', sound.kind === 'success', sound);
  t.check('the HUD says what was marked and how to undo it', await untilReads(app, 'nav_hud', 'Đã ghim: Rương Thường • Alt + T hoàn tác'), await app.read('nav_hud'));
  t.check('the HUD leads on to the next chest', await untilNear(44, 1500), await app.read('nav_hud'));
  t.check('the HoYoLAB account holds the mark', await untilMarked(shipment.id), w.account.calls);
  await untilTargeted(w, containers, false);
  t.check('the web map counts one chest found', await counter(w, '1'));
  const at = await reticlePlace(w, shipment);
  t.check('the web map draws the chest as found', await waitUntil(async () => difference(before, await webPicture(w, at.x, at.y - 22, 20)) > 0.4, 4000, 100));
  t.check('the chest stays marked in the game', await near(44), await app.read('nav_hud'));
  t.check('one beep for one mark', beeps(since) === 'success', beeps(since));
  await t.photo('marked');

  // Alt+T takes all of it back.
  since = app.mark();
  await press('alt+t');
  t.check('the HUD says the mark is gone', await untilReads(app, 'nav_hud', 'Đã bỏ ghim: Rương Thường'), await app.read('nav_hud'));
  t.check('the HUD leads back to the chest', await untilNear(16, 1500), await app.read('nav_hud'));
  t.check('the account holds nothing again', await untilMarked(''), w.account.calls);
  t.check('the web map counts none found', await counter(w, ''));
  t.check('an undo beep', beeps(since) === 'info', beeps(since));
  await untilTargeted(w, shipment, false);
  const again = await chestPicture();
  t.check('the web map draws the chest as before', difference(before, again) < 0.1, difference(before, again));
  await press('alt+t');
  t.check('with nothing left to undo the HUD says so', await untilReads(app, 'nav_hud', 'Không có thao tác nào để hoàn tác'), await app.read('nav_hud'));

  // A chest 44 m away needs a second press after the player has time to read the question.
  await press('alt+e');
  await press('alt+e');
  await untilNear(44, 3000);
  since = app.mark();
  const askedAt = Date.now();
  await press('alt+f');
  t.check('a far chest asks for a second press', await untilReads(app, 'nav_hud', 'Còn 44m — nhấn Alt + F lần nữa để vẫn ghim'), await app.read('nav_hud'));
  t.check('the first press marks nothing', marked() === '' && beeps(since) === '', { marked: marked(), beeps: beeps(since) });
  await waitUntil(() => Date.now() - askedAt >= 550, 1000, 30);
  await press('alt+f');
  t.check('the second press marks it', await untilMarked(containers.id), w.account.calls);

  // The server refuses to take the mark away: the player is told to do it by hand.
  for (const e of ['new_del_mark_map_point', 'batch_mark_map_point']) w.account.failNext(e, { status: 500 });
  await untilTargeted(w, shipment, false);
  since = app.mark();
  await press('alt+t');
  await app.waitEvent((e) => e.ev === 'sound' && e.kind === 'warning', 10000, 'the warning beep for a failed undo', since);
  t.check('a failed undo says so', await untilReads(app, 'nav_hud', 'Web chưa bỏ ghim được — hãy bỏ tay trên HoYoLAB'), await app.read('nav_hud'));

  // The server refuses a mark: the HUD must not move on as if it were done.
  for (const e of ['add_mark_map_point', 'batch_mark_map_point']) w.account.failNext(e, { retcode: -500, message: 'busy' });
  t.check('the HUD still leads to the near chest', await untilNear(16, 3000), await app.read('nav_hud'));
  since = app.mark();
  await press('alt+f');
  await app.waitEvent((e) => e.ev === 'sound' && e.kind === 'warning', 10000, 'the warning beep for a failed mark', since);
  t.check('a failed mark says so', await untilReads(app, 'nav_hud', 'Web chưa ghim được — hãy ghim tay trên HoYoLAB'), await app.read('nav_hud'));
  t.check('the HUD leads to the unmarked chest again', await untilNear(16, 2000), await app.read('nav_hud'));
  t.check('the account did not take it', !marked().includes(shipment.id), marked());
  await t.photo('refused');
}

/** Where a pin lies on the page. */
const reticlePlace = (w, pin) => w.page.eval(`(() => {
  const map = window.__GH_BRIDGE__.getContext().map, box = map.getContainer().getBoundingClientRect();
  const p = map.latLngToContainerPoint([${pin.lat}, ${pin.lng}]);
  return { x: box.x + p.x, y: box.y + p.y };
})()`);

/** The "found / all" number under the chest in the filter panel; nothing before the slash when none is found. */
const counter = (w, found) => untilPage(w.page, `(() => {
  const e = [...document.querySelectorAll('.filter-item')].find((x) => x.textContent.includes('Rương Thường'));
  const n = e.textContent.match(/(?:(\\d+)\\s*\\/\\s*)?(\\d+)\\s*$/) || e.textContent.match(/(?:(\\d+)\\s*\\/\\s*)?(\\d+)/);
  return n && (n[1] || '0') === '${found || '0'}';
})()`, 5000, `${found || 'no'} chest found in the filter panel`);
