import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { waitUntil } from '../lib/cdp.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { closePopup, openConnected, photographPopup, pick, textOf } from '../lib/popup.mjs';

export const id = 'popup-hud-settings';
export const title = 'Bật, tắt, dời, chỉnh cỡ Mini-HUD, bật Radar, cho quay phim thấy HUD: trong game đổi theo và nhớ lại';
export const covers = ['popup:toggle-nav-hud', 'popup:select-hud-position', 'popup:btn-hud-edit', 'popup:toggle-hud-capture',
  'popup:toggle-hud-combat-fade', 'popup:toggle-radar-enabled', 'route:POST /set_nav_hud', 'route:POST /set_radar', 'callback:on_set_nav_hud', 'callback:on_set_radar'];
// Snezhnaya, nothing chosen on the web map: the Mini-HUD says so and its text never changes.
export const world = { session: 'sess_20261127_011306' };

/** Asks Windows which overlays a recorder (OBS, Win + Shift + S) sees: { hud, radar }. */
function recorder(app) {
  const ps = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `Add-Type -TypeDefinition 'using System;using System.Text;
using System.Runtime.InteropServices;public static class W{delegate bool P(IntPtr h,IntPtr l);[DllImport("user32")]static extern bool EnumWindows(P p,IntPtr l);
[DllImport("user32")]static extern uint GetWindowThreadProcessId(IntPtr h,out uint p);[DllImport("user32")]static extern bool GetWindowDisplayAffinity(IntPtr h,out uint a);
[DllImport("user32",CharSet=CharSet.Unicode)]static extern int GetClassName(IntPtr h,StringBuilder s,int n);
public static void Run(uint pid){while(Console.ReadLine()!=null){var o="";EnumWindows((h,l)=>{uint p,a;GetWindowThreadProcessId(h,out p);var s=new StringBuilder(99);GetClassName(h,s,99);
if(p==pid&&GetWindowDisplayAffinity(h,out a))o+=s+"="+a+" ";return true;},IntPtr.Zero);Console.WriteLine(o);}}}'; [W]::Run(${app.proc.pid})`], { windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'] });
  const lines = createInterface({ input: ps.stdout })[Symbol.asyncIterator]();
  return {
    async sees() {
      ps.stdin.write('\n');
      const { value } = await lines.next();
      const of = (name) => (value.match(new RegExp(`${name}\\w*=(\\d+)`)) || [])[1] === '0';
      return { hud: of('GenshinHelperNavMiniHud'), radar: of('GenshinHelperRadarMap') };
    },
    close: () => ps.stdin.end(),
  };
}

export async function run(w, t) {
  const { app } = w;
  let popup;
  const hud = async () => (await app.state()).surfaces.find((s) => s.name === 'nav_hud');
  /** Waits until an overlay looks right; `o` is null while it is hidden. */
  const until = (name, pred, ms, what) => app.until((s) => {
    const o = s.surfaces.find((x) => x.name === name);
    return pred(o && o.visible ? o : null) && (o || true);
  }, ms, what);
  const flip = (box) => click(popup, `label[for=${box}]`);
  /** One visit to the popup, then back to the game. */
  const visit = async (change) => { popup = await openConnected(w); await change(); await closePopup(w); };
  const walk = async (from, to) => {
    const since = app.mark();
    await app.play(from, to);
    await app.waitEvent((e) => e.ev === 'play_done', 20000, `the walk to frame ${to}`, since);
    return app.events.slice(since);
  };

  await app.play(200, 230);
  await w.untilWeb((s) => s.player && s, 15000, 'the player arrow');
  await until('nav_hud', (o) => o, 8000, 'the Mini-HUD');
  const start = await hud();
  t.check('the Mini-HUD starts under the minimap', start.x < 100 && start.y > 300, start);

  // On and off.
  await visit(async () => {
    await flip('toggle-nav-hud');
    await until('nav_hud', (o) => !o, 1500, 'the Mini-HUD going away');
  });
  const seen = await walk(231, 262);
  t.check('a switched off Mini-HUD stays away while walking', !seen.some((e) => e.ev === 'shown' && e.surface === 'nav_hud'), seen);
  await visit(() => flip('toggle-nav-hud'));
  await until('nav_hud', (o) => o, 4000, 'the Mini-HUD after it was switched on');
  await visit(async () => {
    await flip('toggle-nav-hud');
    await until('nav_hud', (o) => !o, 1500, 'the Mini-HUD going away');
    await flip('toggle-nav-hud');
  });
  const back = await waitUntil(async () => (await hud()).visible, 3000);
  t.check('switched off and on in one visit, the Mini-HUD is back when the player returns', back, await hud());
  if (!back) {
    await visit(() => flip('toggle-nav-hud'));
    await walk(263, 275);
    await visit(() => flip('toggle-nav-hud'));
    await until('nav_hud', (o) => o, 4000, 'the Mini-HUD after it was switched on');
  }

  // Where it sits. A second monitor shows the game while the popup is open, so it moves at once.
  const at = {};
  popup = await openConnected(w);
  for (const place of ['right_of_minimap', 'top_center', 'bottom_center', 'under_minimap']) {
    const before = await hud();
    await pick(popup, '#select-hud-position', place);
    at[place] = await until('nav_hud', (o) => o && (o.x !== before.x || o.y !== before.y), 2000, `the Mini-HUD moving to ${place}`);
  }
  await closePopup(w);
  const middle = (s) => Math.abs(s.x + s.w / 2 - 1280);
  t.check('it moves right of the minimap', at.right_of_minimap.x > 360 && at.right_of_minimap.y < 200, at.right_of_minimap);
  t.check('it moves to the top centre', middle(at.top_center) < 3 && at.top_center.y < 100, at.top_center);
  t.check('it moves to the bottom centre', middle(at.bottom_center) < 3 && at.bottom_center.y > 900 && at.bottom_center.y + at.bottom_center.h <= 1440, at.bottom_center);
  t.check('it moves back under the minimap', at.under_minimap.x < 100 && at.under_minimap.y > 300, at.under_minimap);

  // Radar, and whether a recording shows the overlays.
  const obs = recorder(app);
  t.check('a recording does not show the Mini-HUD by default', !(await obs.sees()).hud);
  await visit(async () => { await flip('toggle-radar-enabled'); await flip('toggle-hud-capture'); });
  const radar = await until('radar', (o) => o, 6000, 'the Radar');
  t.check('the Radar sits in the bottom right corner', radar.x > 1800 && radar.y > 900 && radar.x + radar.w <= 2560 && radar.y + radar.h <= 1440, radar);
  t.check('a recording shows Mini-HUD and Radar now', await waitUntil(async () => { const r = await obs.sees(); return r.hud && r.radar; }, 4000), await obs.sees());
  await t.photo('radar');
  await visit(async () => {
    await flip('toggle-hud-capture');
    await flip('toggle-radar-enabled');
    await until('radar', (o) => !o, 1500, 'the Radar going away');
  });
  t.check('a recording does not show the Mini-HUD any more', await waitUntil(async () => !(await obs.sees()).hud, 4000), await obs.sees());
  obs.close();

  // Edit mode: resize with the wheel, then save.
  const size = await hud();
  await visit(async () => {
    await click(popup, '#btn-hud-edit');
    await untilPage(popup, `document.querySelector('#popup-feedback').textContent.includes('giữ Alt')`, 2000, 'how to move the Mini-HUD');
  });
  t.check('the Mini-HUD in the game explains itself', await waitUntil(async () => /100%/.test(await app.read('nav_hud')), 3000), await app.read('nav_hud'));
  await t.photo('editing');
  for (let i = 0; i < 5; i++) await app.mouse(100, 360, 'wheel', 120);
  t.check('the wheel makes it bigger', await waitUntil(async () => /125%/.test(await app.read('nav_hud')), 3000), await app.read('nav_hud'));
  await visit(async () => {
    t.check('the button shows that editing is on', await untilPage(popup, `document.querySelector('#btn-hud-edit').classList.contains('is-active')`, 1500, 'active HUD edit button'));
    await click(popup, '#btn-hud-edit');
    const said = await waitUntil(async () => (await textOf(popup, '#popup-feedback')).includes('Đã lưu vị trí'), 2000, 40);
    t.check('it says that the place is saved', said, { says: await textOf(popup, '#popup-feedback'), asked: w.link.requests('/set_nav_hud').slice(-2), ui: (await app.state()).ui });
  });
  const bigger = await until('nav_hud', (o) => o && o.w > size.w * 1.15, 4000, 'the bigger Mini-HUD');
  t.check('its new size stays', Math.abs(bigger.w / size.w - 1.25) < 0.08, { size, bigger });

  await visit(async () => {
    await flip('toggle-hud-combat-fade');
    await untilPage(popup, `document.querySelector('#toggle-hud-combat-fade').checked === false`, 2000, 'combat auto-fade toggled off');
  });
  t.check('combat auto-fade off is written to config', app.config().combat_auto_fade === false, app.config().combat_auto_fade);
  await visit(async () => {
    await flip('toggle-hud-combat-fade');
    await untilPage(popup, `document.querySelector('#toggle-hud-combat-fade').checked === true`, 2000, 'combat auto-fade toggled back on');
  });
  t.check('combat auto-fade back on is written to config', app.config().combat_auto_fade === true, app.config().combat_auto_fade);

  // The popup remembers it all, and so does the settings file.
  popup = await openConnected(w);
  const saved = await popup.eval(`[...document.querySelectorAll('#toggle-nav-hud, #select-hud-position, #toggle-hud-capture, #toggle-hud-combat-fade, #toggle-radar-enabled')]
    .map((e) => (e.type === 'checkbox' ? e.checked : e.value)).join()`);
  t.check('the popup shows the chosen settings again', saved === 'true,under_minimap,false,true,false', saved);
  const { nav_hud_enabled, nav_hud_position, nav_hud_scale, nav_hud_capture_visible, combat_auto_fade, radar_enabled } = app.config();
  const file = { nav_hud_enabled, nav_hud_position, nav_hud_scale, nav_hud_capture_visible, combat_auto_fade, radar_enabled };
  t.check('the settings file holds the same', Object.values(file).join() === 'true,under_minimap,1.25,false,true,false', file);
  await photographPopup(popup, t.dir, 'popup');
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
}
