import { difference, guidePhoto, startAtChests, untilReads } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { untilLeadsTo, untilRead } from '../lib/routes.mjs';

export const id = 'pin-guide';
export const title = 'Alt+H mở thẻ hướng dẫn: đúng ảnh và chữ của rương đang chỉ, phóng to, đóng; đổi rương thì thẻ đổi theo';
export const covers = ['hotkey:nav_guide', 'hotkey:nav_guide_next'];
export const world = { session: 'sess_20261127_011306' };

export async function run(w, t) {
  const { app } = w;
  const press = async (keys) => {
    const key = await app.press(keys);
    t.check(`the game never sees ${keys}`, key.swallowed && key.up_swallowed, key);
  };
  const size = async () => (await app.state()).surfaces.find((s) => s.name === 'nav_hud');
  const untilSize = (pred, ms = 1500) => waitUntil(async () => pred(await size()), ms, 40);
  const untilPhoto = (differsFrom) => waitUntil(async () => {
    const p = await guidePhoto(w, t.dir);
    return p && (!differsFrom || difference(p, differsFrom) > 0.3) && p;
  }, 8000, 80);

  await startAtChests(w);
  await untilRead(app, 'nav_hud', /batch of ship/i, 8000, 'the short hint for the near chest');

  // First press: the card with photo and text of this chest.
  await press('alt+h');
  t.check('the card opens at once', await untilSize((s) => s.h > 300 && s.w < 500), await size());
  await untilRead(app, 'nav_hud', /1\d\s?m[^]*batch of ship[^]*Alt \+ H/i, 8000, 'the card with the hint text and the key to press next');
  const shipment = await untilPhoto();
  t.check('the card shows a photo', shipment);
  await t.photo('card');

  // The card follows the target.
  await press('alt+e');
  await press('alt+e');
  await untilLeadsTo(app, '');
  await untilRead(app, 'nav_hud', /4\d\s?m[^]*behind containers[^]*Alt \+ H/i, 8000, 'the card of the other chest');
  const containers = await untilPhoto(shipment);
  t.check('the photo changes to the other chest', containers);
  t.check('nothing of the first chest is left', !/batch/i.test(await app.read('nav_hud')), await app.read('nav_hud'));
  await press('alt+f2');
  await untilRead(app, 'nav_hud', /1\d\s?m[^]*batch of ship/i, 8000, 'the card of the near chest again');
  const back = await waitUntil(async () => { const p = await guidePhoto(w, t.dir); return p && difference(p, shipment) < 0.05; }, 4000, 80);
  t.check('with its own photo', back);

  // HoYoLAB has one guide for a pin: Alt+N says so and keeps the card.
  await press('alt+n');
  t.check('Alt+N says there is no other guide', await untilReads(app, 'nav_hud', 'Ghim này không có gợi ý hướng dẫn khác'), await app.read('nav_hud'));
  t.check('the card stays', /batch of ship/i.test(await app.read('nav_hud')) && await guidePhoto(w, t.dir));

  // Second press enlarges, third closes.
  await press('alt+h');
  t.check('the photo grows', await untilSize((s) => s.w > 700 && s.h > 500), await size());
  await untilRead(app, 'nav_hud', /batch of ship/i, 3000, 'the hint text under the large photo');
  await t.photo('large');
  await press('alt+h');
  t.check('the card closes', await untilSize((s) => s.h < 250), await size());
  t.check('the HUD still leads to the chest', Math.abs(await untilLeadsTo(app, '') - 16) <= 2);
}
