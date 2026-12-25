import { CHESTS, startAtChests, untilReads, untilTargeted } from '../lib/pins.mjs';
import { waitUntil } from '../lib/cdp.mjs';

export const id = 'keys-in-chat';
export const title = 'Bấm Enter mở chat thì tạm chặn phím tắt 280 ms, Esc mở lại ngay; giữ Shift chạy (Alt+Shift+E) vẫn ăn; E thường và Ctrl+Alt+E vào game';
export const covers = ['hotkey:nav_next'];
export const world = { session: 'sess_20261127_011306' };

export async function run(w, t) {
  const { app } = w;
  const lockedId = async () => (await app.state()).nav.user_locked_id;
  await startAtChests(w);
  await untilTargeted(w, CHESTS.shipment, false);

  // Enter primes the 280 ms chat guard: send Enter and Alt+E back-to-back so Alt+E lands inside 280 ms.
  const tEnter = Date.now();
  const [enterKey, blocked] = await Promise.all([app.press('enter', 20), app.press('alt+e')]);
  t.check('Enter itself reaches the game', !enterKey.swallowed && !enterKey.up_swallowed, enterKey);
  t.check('right after Enter, Alt+E is not swallowed and reaches chat',
    !blocked.swallowed && !blocked.up_swallowed, blocked);
  t.check('the blocked Alt+E does not lock the chest', await lockedId() === null, (await app.state()).nav);

  // After the 280 ms prime window expires, Alt+E works and is swallowed again (catches key-reaches-game).
  let unlocked = null;
  let elapsed = 0;
  await waitUntil(async () => {
    const k = await app.press('alt+e');
    if (!k.swallowed) return false;
    unlocked = k;
    elapsed = Date.now() - tEnter;
    return true;
  }, 2000, 40);
  t.note('chat guard lifted after', `${elapsed} ms`);
  t.check('after the 280 ms guard ends, Alt+E works and is swallowed',
    Boolean(unlocked && unlocked.swallowed && unlocked.up_swallowed) && elapsed >= 220, { unlocked, elapsed });
  await untilTargeted(w, CHESTS.shipment, true);
  t.check('and it locks the chest', await lockedId() === CHESTS.shipment.id, (await app.state()).nav);
  const unl = await app.press('alt+f2');
  t.check('Alt+F2 unlocks and is swallowed', unl.swallowed && unl.up_swallowed, unl);
  await untilTargeted(w, CHESTS.shipment, false);

  // Enter followed immediately by Esc cancels the 280 ms guard so Alt+E works right away.
  const tEsc = Date.now();
  const [e2, escKey, afterEsc] = await Promise.all([
    app.press('enter', 10),
    app.press('esc', 10),
    app.press('alt+e', 20),
  ]);
  const escElapsed = Date.now() - tEsc;
  t.check('Enter and Esc both reach the game', !e2.swallowed && !escKey.swallowed, { e2, escKey });
  t.check('Enter then Esc frees Alt+E immediately (before 280 ms)',
    afterEsc.swallowed && afterEsc.up_swallowed && escElapsed < 280, { afterEsc, escElapsed });
  t.check('the freed Alt+E locks the chest',
    await untilReads(app, 'nav_hud', 'Đã khóa dẫn đường'), await app.read('nav_hud'));
  await untilTargeted(w, CHESTS.shipment, true);
  await app.press('alt+f2');
  await untilTargeted(w, CHESTS.shipment, false);

  // Holding Shift to sprint: Alt+Shift+E still triggers Alt+E and is swallowed before hitting Elemental Skill.
  const sprint = await app.press('alt+shift+e');
  t.check('Alt+Shift+E while sprinting is swallowed', sprint.swallowed && sprint.up_swallowed, sprint);
  t.check('Alt+Shift+E locks the chest shown on the HUD',
    await untilReads(app, 'nav_hud', 'Đã khóa dẫn đường'), await app.read('nav_hud'));
  await untilTargeted(w, CHESTS.shipment, true);
  await app.press('alt+f2');
  await untilTargeted(w, CHESTS.shipment, false);

  // Plain E and Ctrl+Alt+E are not bound: both reach the game untouched and do not lock.
  const plainE = await app.press('e');
  t.check('plain E reaches the game', !plainE.swallowed && !plainE.up_swallowed, plainE);
  const ctrlAltE = await app.press('ctrl+alt+e');
  t.check('Ctrl+Alt+E reaches the game', !ctrlAltE.swallowed && !ctrlAltE.up_swallowed, ctrlAltE);
  t.check('neither plain E nor Ctrl+Alt+E locked a chest', await lockedId() === null, (await app.state()).nav);
}
