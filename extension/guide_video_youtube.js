/*
 * Genshin Helper — Pin Video Guide: seek bridge in YouTube's own JS world.
 * YouTube never loads a position that is set through video.currentTime outside the buffered
 * range, so guide_video_player.js asks its player to jump.
 */
'use strict';

document.addEventListener('gh-guide-video-seek', (ev) => {
  const player = document.getElementById('movie_player');
  const secs = Number(ev.detail);
  if (player && typeof player.seekTo === 'function' && Number.isFinite(secs)) player.seekTo(secs, true);
});

document.addEventListener('gh-guide-video-rate', (ev) => {
  const player = document.getElementById('movie_player');
  const rate = Number(ev.detail);
  if (player && typeof player.setPlaybackRate === 'function' && Number.isFinite(rate)) {
    try { player.setPlaybackRate(rate); } catch (e) {}
  }
});
