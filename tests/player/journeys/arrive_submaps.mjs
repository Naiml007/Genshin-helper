import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-submaps';
export const title = 'Dịch chuyển qua lại giữa các bản đồ phụ 34, 36, 9';
export const covers = ['play:teleport', 'play:submap'];
export const world = { session: 'sess_20261127_081956', mapId: 34, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [308, 519, 688, 908]);
