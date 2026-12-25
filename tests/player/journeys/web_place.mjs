import { waitUntil } from '../lib/cdp.mjs';
import { click, clickAt, untilPage } from '../lib/pages.mjs';
import { metresTo, showPins, startAtChests, zoomIn } from '../lib/pins.mjs';
import { standsAt, walk } from '../lib/routes.mjs';
import { checkHoyolabRectOverlaps, checkHudLeadsTo, controlPixels, dragMap, hoyolabPinScreen, pixelsDiffer } from '../lib/webmap.mjs';

export const id = 'web-place';
export const title = 'Kéo bản đồ hiện nút Về nhân vật và đưa về theo dõi; Đặt vị trí thủ công + khóa tầng cập nhật mũi tên & HUD rồi mở lại; lọc sao, ngôn ngữ/giao diện trang nguyên vẹn, không che nút HoYoLAB';
export const covers = [
  'web:gh-recenter-btn', 'web:gh-manual-loc-btn', 'web:gh-manual-lock-badge',
  'web:gh-manual-lock-chk', 'web:gh-manual-banner-cancel',
  'web:gh-filter-star-btn', 'web:gh-focus-clear-btn',
  'route:POST /nav_command', 'callback:on_nav_command',
];
export const world = { session: 'sess_20261127_011306', account: {}, frames: 'full' };

export async function run(w, t) {
  const { app } = w;
  await startAtChests(w);
  await zoomIn(w);

  // Capture HoYoLAB's own language and theme baseline.
  const pageThemeBefore = await w.page.eval(`(() => ({
    langParam: new URLSearchParams(location.search).get('lang'),
    bodyBg: getComputedStyle(document.body).backgroundColor,
    htmlClass: document.documentElement.className,
    panel: getComputedStyle(document.querySelector('.filter-panel')).backgroundColor,
    hasViFilter: [...document.querySelectorAll('.filter-item')].some((e) => e.textContent.includes('Rương Thường')),
  }))()`);
  t.check('HoYoLAB opens in Vietnamese with its own filter panel intact',
    pageThemeBefore.langParam === 'vi-vn' && pageThemeBefore.hasViFilter, pageThemeBefore);

  // 1. Re-center button: hidden while following, appears on drag, brings map back to following.
  const recenterHiddenBefore = await w.page.eval(`(() => {
    const b = document.querySelector('#gh-recenter-btn');
    return !b || !b.classList.contains('gh-recenter-visible');
  })()`);
  t.check('re-center button is hidden while auto-following', recenterHiddenBefore);

  const webBefore = await w.web();
  await dragMap(w.page, 320, 180);
  await untilPage(w.page, `Boolean(document.querySelector('#gh-recenter-btn.gh-recenter-visible'))`, 5000, 're-center button after map drag');
  const webDragged = await w.web();
  const movedDist = Math.hypot(webDragged.center.lat - webBefore.center.lat, webDragged.center.lng - webBefore.center.lng);
  t.check('dragging the map away moves the view and shows #gh-recenter-btn', movedDist > 40, { movedDist, before: webBefore.center, after: webDragged.center });

  // Check rectangle non-overlap while re-center + manual dock are visible.
  const overlapDragged = await checkHoyolabRectOverlaps(w.page);
  t.check('no extension control overlaps HoYoLAB controls while re-center is shown',
    overlapDragged.native.length >= 6 && overlapDragged.gh.length >= 2 && overlapDragged.overlaps.length === 0, overlapDragged);
  await t.photo('recenter_shown');

  // Walk slightly while unpinned: map must stay unpinned until the player clicks re-center.
  await app.desktop({ focus: 'game' });
  await walk(app, 111, 116, 2);
  const stillUnpinned = await w.page.eval(`Boolean(document.querySelector('#gh-recenter-btn.gh-recenter-visible'))`);
  t.check('map stays unpinned during movement until player re-centers', stillUnpinned);

  // Click re-center -> hides button and centers view back onto the player.
  await click(w.page, '#gh-recenter-btn');
  await untilPage(w.page, `!document.querySelector('#gh-recenter-btn.gh-recenter-visible')`, 4000, 're-center button hiding');
  const recentered = await w.untilWeb(
    (wb) => wb.player && Math.hypot(wb.center.lat - wb.player.lat, wb.center.lng - wb.player.lng) < 35,
    5000,
    'map re-centered onto player',
  );
  t.check('clicking re-center brings the map back to following the player', Boolean(recentered), recentered && { center: recentered.center, player: recentered.player });

  // 2. Manual location ("Đặt vị trí") + banner cancel + floor lock checkbox + lock badge release.
  await click(w.page, '#gh-manual-loc-btn');
  await untilPage(w.page, `Boolean(document.querySelector('#gh-manual-loc-banner.is-visible'))`, 4000, 'manual pick banner');
  t.check('clicking Đặt vị trí opens the pick banner with floor-lock checkbox',
    await w.page.eval(`Boolean(document.querySelector('.gh-manual-lock-chk') && document.querySelector('.gh-manual-banner-cancel'))`));

  // Cancel button in the banner exits pick mode without changing position.
  await click(w.page, '.gh-manual-banner-cancel');
  await untilPage(w.page, `!document.querySelector('#gh-manual-loc-banner.is-visible')`, 3000, 'manual banner dismissed');
  t.check('banner cancel exits manual pick mode cleanly', await w.page.eval(`!document.body.classList.contains('gh-manual-pick-active')`));

  // Pick a point 26 m east of common chest 106871 (~210 m east of the real player: outside
  // search_radius_open_world = 96 m so the stationary tracker holds the manual anchor, and >20 m
  // from chest 106871 so the HUD draws a crisp directional dart rather than a close-range dot).
  // Unpin auto-pan first so a concurrent position tick cannot snap the view back before clickAt.
  const eastChest = { id: '106871', lat: -7188.9, lng: -4949.13 };
  const pickTarget = { lat: eastChest.lat, lng: eastChest.lng + 26 };
  await dragMap(w.page, -140, 0);
  await untilPage(w.page, `Boolean(document.querySelector('#gh-recenter-btn.gh-recenter-visible'))`, 4000, 'auto-pan unpinned before manual pick');
  const pt = await hoyolabPinScreen(w.page, pickTarget);
  if (!pt.inView) throw new Error('manual point outside the map after dragging');
  await w.page.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);

  // Re-enter pick mode, toggle floor-lock checkbox ON, and click pickTarget.
  await click(w.page, '#gh-manual-loc-btn');
  await untilPage(w.page, `Boolean(document.querySelector('#gh-manual-loc-banner.is-visible'))`, 4000, 'manual pick banner reopen');
  const chkInfo = await w.page.eval(`(() => {
    const c = document.querySelector('.gh-manual-lock-chk');
    if (!c) return null;
    const r = c.getBoundingClientRect();
    const st = getComputedStyle(c);
    return { w: Math.round(r.width), h: Math.round(r.height), display: st.display, appearance: st.appearance, checked: c.checked };
  })()`);
  // HoYoLAB's stylesheet collapses native checkboxes (0x0 / appearance:none), so the extension draws its
  // own: the player must see whether "lock floor" is on.
  t.check('floor-lock checkbox inside manual pick banner has a visible box (not collapsed by HoYoLAB CSS)',
    Boolean(chkInfo && chkInfo.w >= 10 && chkInfo.h >= 10), chkInfo);
  const lockLooks = (on) => controlPixels(w.page, '.gh-manual-lock-chk', { parkOn: '.gh-manual-banner-text', dir: t.dir, name: `lock_chk_${on ? 'on' : 'off'}` });
  const lockBefore = chkInfo.checked;
  const lookBefore = await lockLooks(lockBefore);
  const lockSel = chkInfo.w >= 10 && chkInfo.h >= 10 ? '.gh-manual-lock-chk' : '.gh-manual-lock-toggle';
  await click(w.page, lockSel);
  const lockMid = await w.page.eval(`document.querySelector('.gh-manual-lock-chk').checked`);
  const lookMid = await lockLooks(lockMid);
  if (!lockMid) await click(w.page, lockSel);
  const lockOn = await w.page.eval(`document.querySelector('.gh-manual-lock-chk').checked`);
  t.check('floor-lock checkbox toggles and can be set ON', lockMid !== lockBefore && lockOn, { lockBefore, lockMid, lockOn });
  const lockDiffer = pixelsDiffer(lookBefore.img, lookMid.img);
  t.check('floor-lock checkbox looks clearly different checked and unchecked', lockMid !== lockBefore && lockDiffer >= 0.15,
    { differ: Number(lockDiffer.toFixed(3)) });

  const pickPt = await hoyolabPinScreen(w.page, pickTarget);
  const manReq = w.link.log.length;
  await clickAt(w.page, pickPt.x, pickPt.y);
  await waitUntil(() => w.link.requests('/nav_command', manReq).some((r) => r.status === 200 && r.body && r.body.action === 'set_manual_location'), 6000, 50);

  // Verify the player arrow on web, HUD distance & direction, and manual lock badge all use the manual point.
  const arrowMoved = await w.untilWeb(
    (wb) => wb.player && metresTo(wb.player, pickTarget) < 12,
    6000,
    'web player arrow moving to manual location',
  );
  const badgeVisible = await untilPage(w.page, `(() => {
    const b = document.querySelector('#gh-manual-lock-badge');
    return b && getComputedStyle(b).display !== 'none' ? b.textContent.trim() : null;
  })()`, 5000, 'manual floor lock badge');
  t.check('manual location moves web arrow and shows floor lock badge',
    Boolean(arrowMoved && badgeVisible),
    { player: arrowMoved && arrowMoved.player, badgeVisible });
  await app.desktop({ focus: 'game' });
  // SYNC_POSITION_ONLY carries world coords without camera_heading, so pair the web arrow's
  // manual position with the recording's real camera heading at frame 116.
  const camHeading = standsAt(app, 116).camera_heading;
  await checkHudLeadsTo(w, t, eastChest, 'chest near manual location (106871)', async () => {
    const p = (await w.web()).player;
    return p ? { lat: p.lat, lng: p.lng, camera_heading: camHeading } : null;
  });

  // Check rectangle non-overlap again while manual lock badge is visible.
  const overlapLocked = await checkHoyolabRectOverlaps(w.page);
  t.check('no extension control overlaps HoYoLAB controls while floor lock badge is shown',
    overlapLocked.native.length >= 6 && overlapLocked.gh.length >= 2 && overlapLocked.overlaps.length === 0, overlapLocked);
  await t.photo('manual_placed');

  // Release floor lock by clicking #gh-manual-lock-badge -> badge hides and entering the cave resumes live tracking.
  const unlReq = w.link.log.length;
  await click(w.page, '#gh-manual-lock-badge');
  await waitUntil(() => w.link.requests('/nav_command', unlReq).some((r) => r.status === 200 && r.body && r.body.action === 'unlock_manual_floor'), 5000, 50);
  await untilPage(w.page, `(() => { const b = document.querySelector('#gh-manual-lock-badge'); return !b || getComputedStyle(b).display === 'none'; })()`, 4000, 'lock badge hidden');
  await app.desktop({ focus: 'game' });
  await walk(app, 531, 565, 1.5);
  const resumedLive = await app.until(
    (s) => s.last_pos && s.last_pos.world_y < -8000 && s.last_pos,
    10000,
    'live tracking resumed after releasing manual location and floor lock',
  );
  t.check('releasing floor lock hides badge and live tracking resumes into the cave', Boolean(resumedLive), resumedLive);

  // 3. Filter focus star (.gh-filter-star-btn) and clear button (#gh-focus-clear-btn).
  // Focus stars render only when 2+ categories are selected in HoYoLAB's filter panel.
  await showPins(w, 'Rương Cao Cấp');
  const starOk = await untilPage(w.page, `Boolean(document.querySelector('.filter-item--selected .gh-filter-star-btn'))`, 6000, 'filter star button');
  if (starOk) {
    await click(w.page, '.filter-item--selected .gh-filter-star-btn');
    const clearShown = await untilPage(w.page, `(() => {
      const b = document.querySelector('#gh-focus-clear-btn');
      return b && getComputedStyle(b).display !== 'none' ? b.textContent.trim() : null;
    })()`, 4000, 'focus clear button');
    t.check('clicking a category star activates focus and shows #gh-focus-clear-btn',
      Boolean(clearShown) && await w.page.eval(`document.querySelector('.filter-item--selected .gh-filter-star-btn').classList.contains('is-active')`),
      clearShown);
    await click(w.page, '#gh-focus-clear-btn');
    const clearGone = await untilPage(w.page, `(() => { const b = document.querySelector('#gh-focus-clear-btn'); return !b || getComputedStyle(b).display === 'none'; })()`, 4000, 'focus clear button hidden');
    t.check('clicking #gh-focus-clear-btn clears the starred category filter', Boolean(clearGone));
  } else {
    t.check('filter star button appeared on selected HoYoLAB category', false);
  }

  // 4. Verify page's own language & theme remained untouched throughout.
  const pageThemeAfter = await w.page.eval(`(() => ({
    langParam: new URLSearchParams(location.search).get('lang'),
    bodyBg: getComputedStyle(document.body).backgroundColor,
    htmlClass: document.documentElement.className,
    panel: getComputedStyle(document.querySelector('.filter-panel')).backgroundColor,
    hasViFilter: [...document.querySelectorAll('.filter-item')].some((e) => e.textContent.includes('Rương Thường')),
  }))()`);
  t.check('HoYoLAB language and theme stay intact after all web controls',
    pageThemeAfter.langParam === pageThemeBefore.langParam
      && pageThemeAfter.bodyBg === pageThemeBefore.bodyBg
      && pageThemeAfter.panel === pageThemeBefore.panel
      && pageThemeAfter.htmlClass === pageThemeBefore.htmlClass && pageThemeAfter.hasViFilter,
    { before: pageThemeBefore, after: pageThemeAfter });
}
