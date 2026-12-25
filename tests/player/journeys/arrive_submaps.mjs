import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-submaps';
export const title = 'Dịch chuyển trong bản đồ phụ 34 rồi sang bản đồ phụ 36';
export const covers = ['play:teleport', 'play:submap'];
export const world = { session: 'sess_20261127_081956', mapId: 34, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [308, 519]);
