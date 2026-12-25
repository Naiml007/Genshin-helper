import { App } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';
import { click, pickFiles } from '../lib/pages.mjs';
import { walkIntoView } from '../lib/pins.mjs';
import { fixture, openTools, popupSays, untilBar, untilLeadsTo, untilRead, walk } from '../lib/routes.mjs';
import { closePopup } from './popup_opens.mjs';

export const id = 'route-restart';
export const title = 'Tuyến farm bền qua tắt mở lại app đột ngột và tiếp tục đúng điểm đang chạy';
export const covers = ['route:GET /route', 'route:POST /route', 'event:ROUTE_UPDATED', 'callback:on_route_command'];
export const world = { session: 'sess_20261127_012040' };

export async function run(w, t) {
  await walkIntoView(w, 120, 148);

  const popup = await openTools(w);
  await click(popup, '#btn-route-import');
  await pickFiles(popup, '#input-route-file', [fixture('mora_line.json')]);
  await popupSays(popup, /Đã nạp tuyến: Mora Line/);
  await closePopup(w);
  await untilLeadsTo(w.app, 'Spot One');

  // Reach 2 of 3 farm spots in section 1.
  await walk(w.app, 149, 214, 2);
  await untilBar(w, 'S1/2 2/3');

  // Even when the app is killed, opening it again goes on at the same place in the route.
  w.app.proc.kill();
  await w.app.exited;
  await w.app.close({ keepHome: true });
  w.app = await App.start({ session: world.session, home: w.app.home });
  const [since, opened] = [w.link.log.length, Date.now()];
  w.link.pointTo(w.app);
  if (!await waitUntil(() => w.link.requests('/poll', since).some((e) => e.status === 200), 40000, 20)) throw new Error('the web map never came back');
  const back = Date.now() - opened;
  t.check('the web map follows again within 5 s of reopening the app', back < 5000, `${back} ms`);
  await walk(w.app, 215, 232, 2);
  await untilBar(w, 'Mora Line S1/2 2/3');
  t.check('the route goes on where it was after a restart', await untilRead(w.app, 'nav_hud', /\]\s*L\S+\W+\d+\s?m/, 4000, 'the same waypoint'));
}
