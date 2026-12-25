import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { App } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { click, pickFiles } from '../lib/pages.mjs';
import { walkIntoView } from '../lib/pins.mjs';
import { fixture, openTools, popupSays, untilBar, untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';
import { closePopup } from './popup_opens.mjs';

export const id = 'route-respawn';
export const title = 'Tuyến farm sau khi xong sẽ giữ trạng thái trước 24 giờ và tự hồi sinh sau 24 giờ';
export const covers = ['route:GET /route', 'route:POST /route', 'event:ROUTE_UPDATED', 'callback:on_route_command'];
export const world = { session: 'sess_20261127_012040' };

const HOUR = 3600000;

export async function run(w, t) {
  await walkIntoView(w, 120, 148);

  const popup = await openTools(w);
  await click(popup, '#btn-route-import');
  await pickFiles(popup, '#input-route-file', [fixture('mora_line.json')]);
  await popupSays(popup, /Đã nạp tuyến: Mora Line/);
  await closePopup(w);
  await untilLeadsTo(w.app, 'Spot One');

  // Finish both sections so respawn timestamps are written.
  await walk(w.app, 149, 364, 2);
  await untilBar(w, 'S2/2 2/2');

  // A Mora line respawns after 24 h: not before, then on its own.
  await restart(w, 23);
  await walk(w.app, 350, 364, 2);
  await untilBar(w, 'S2/2 2/2');
  t.check('the route stays finished before 24 h', true);

  await restart(w, 2);
  await w.app.play(350, 364, 2);
  t.check('the HUD says the spots are back', await untilRead(w.app, 'nav_hud', /0\s?%/, 6000, 'that the spots respawned'));
  await untilBar(w, 'S1/2 0/3');
  t.check('it leads back to the start of the line', await untilRead(w.app, 'nav_hud', /S[1l] #[1l]\S*\][^]*\d\s?m/, 4000, 'the start of the route'));
}

/**
 * Closes the app and opens it again, as if `hours` had gone by since the route was last run.
 * Returns how long (ms) the web map then took to listen to the new app.
 */
async function restart(w, hours = 0) {
  await w.app.close({ keepHome: true });
  const file = join(w.app.roaming, 'route_state.json');
  const state = JSON.parse(readFileSync(file, 'utf8'));
  for (const e of Object.values(state.progress_by_key)) {
    e.updated_at_ms -= hours * HOUR;
    for (const k of Object.keys(e.section_completed_at_ms || {})) e.section_completed_at_ms[k] -= hours * HOUR;
  }
  writeFileSync(file, JSON.stringify(state));
  w.app = await App.start({ session: world.session, home: w.app.home });
  const [since, opened] = [w.link.log.length, Date.now()];
  w.link.pointTo(w.app);
  if (!await waitUntil(() => w.link.requests('/poll', since).some((e) => e.status === 200), 40000, 20)) throw new Error('the web map never came back');
  return Date.now() - opened;
}
