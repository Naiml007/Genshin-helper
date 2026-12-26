import { CHESTS, startAtChests, untilReads, untilTargeted, walkIntoView } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { walk } from '../lib/routes.mjs';

export const id = 'floors-detour';
export const title = 'Alt+V rẽ nhanh khóa rương gần ngoài tuyến; Alt+B đặt tầng thủ công và xoay qua các tầng trong hang rồi mở lại tự động';
export const covers = ['hotkey:nav_detour', 'hotkey:nav_floor', 'event:MANUAL_FLOOR_LOCK_UPDATED', 'event:SYNC_POSITION_ONLY'];
export const world = { session: 'sess_20261127_011306' };

const lockBadgeText = (w) => w.page.eval(`(() => {
  const b = document.querySelector('#gh-manual-lock-badge');
  return b && getComputedStyle(b).display !== 'none' ? b.textContent.trim() : '';
})()`);

export async function run(w, t) {
  const { app } = w;
  const press = async (keys) => {
    const key = await app.press(keys);
    t.check(`the game never sees ${keys}`, key.swallowed && key.up_swallowed, key);
  };

  // Part 1: Alt+V without a route — says none before filters, locks and cycles nearby chests once filters are on.
  await walkIntoView(w, 97, 110);
  await press('alt+v');
  t.check('without nearby pins, Alt+V says none are nearby',
    await untilReads(app, 'nav_hud', 'Không có ghim gần ngoài tuyến'), await app.read('nav_hud'));

  await startAtChests(w);
  let since = app.mark();
  await press('alt+v');
  await app.waitEvent((e) => e.ev === 'sound', 2000, 'the detour lock beep', since);
  t.check('Alt+V announces a quick detour to the nearest chest',
    await untilReads(app, 'nav_hud', 'Rẽ nhanh'), await app.read('nav_hud'));
  await untilTargeted(w, CHESTS.shipment, true);

  since = app.mark();
  await press('alt+v');
  await app.waitEvent((e) => e.ev === 'sound', 2000, 'the detour cycle beep', since);
  await untilTargeted(w, CHESTS.containers, true);
  t.check('a second Alt+V cycles the detour to the next nearby chest',
    (await app.state()).nav.target_id === CHESTS.containers.id, (await app.state()).nav);
  await t.photo('detour_locked');

  await press('alt+f2');
  await untilTargeted(w, CHESTS.shipment, false);

  // Part 2: enter the multi-layer cave via its M-map sync (531-550) then walk inside (551-610), and cycle floors with Alt+B.
  await walk(app, 531, 610);
  const cavePos = await app.until((s) => s.last_pos && s.last_pos.world_y < -8000 && s.last_pos, 8000, 'the player position inside the cave');
  t.check('the tracker follows the player inside the cave', Boolean(cavePos), cavePos);

  const seenFloors = [];
  let unlocked = false;
  // Around (-4647, -8211) there are 6 overlapping underground floors + surface (G), then auto unlock.
  for (let step = 0; step < 12; step++) {
    since = app.mark();
    await press('alt+b');
    await app.waitEvent((e) => e.ev === 'sound', 2000, `the Alt+B beep on step ${step + 1}`, since);
    const unlockedNow = await untilReads(app, 'nav_hud', 'Đã mở khóa tự động chuyển tầng', 1200);
    if (unlockedNow) {
      unlocked = true;
      break;
    }
    t.check(`Alt+B step ${step + 1} sets the floor manually on the HUD`,
      await untilReads(app, 'nav_hud', 'Đã đặt vị trí thủ công', 2000), await app.read('nav_hud'));
    const lp = (await app.state()).last_pos;
    const tag = lp.is_underground ? `ug:${lp.floor_id}` : 'surface:G';
    seenFloors.push({ tag, name: lp.floor_name });
    const badge = await waitUntil(async () => {
      const txt = await lockBadgeText(w);
      return txt && lp.floor_name && txt.includes(lp.floor_name) ? txt : null;
    }, 5000, 60);
    t.check(`the web map shows the manual floor lock badge for ${lp.floor_name}`, Boolean(badge), { badge, lp });
    if (step === 0) await t.photo('floor_locked');
  }

  const uniqueUg = new Set(seenFloors.filter((f) => f.tag.startsWith('ug:')).map((f) => f.tag));
  const sawSurface = seenFloors.some((f) => f.tag === 'surface:G');
  t.check('Alt+B cycled through multiple overlapping cave floors', uniqueUg.size >= 2, seenFloors);
  t.check('Alt+B also cycled through Surface (G)', sawSurface, seenFloors);
  t.check('a final Alt+B unlocks back to automatic floor switching', unlocked, seenFloors);
  const badgeGone = await waitUntil(async () => !(await lockBadgeText(w)), 5000, 60);
  t.check('the web map clears the manual floor lock badge after unlocking', Boolean(badgeGone), await lockBadgeText(w));
  await t.photo('floor_unlocked');
}
