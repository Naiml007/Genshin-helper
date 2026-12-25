import { playArrivals } from '../lib/arrivals.mjs';

export const id = 'arrive-caves';
export const title = 'Dịch chuyển xuống hang và sang Tháp Đá: HUD và web map tới đúng chỗ, không chờ lâu';
export const covers = ['play:teleport', 'play:cave', 'play:submap'];
export const world = { session: 'sess_20261127_011306', mapId: 2, frames: 'full' };

export const run = (w, t) => playArrivals(w, t, world.session, [510, 773, 1003]);
