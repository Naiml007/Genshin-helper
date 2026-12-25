import { copyFileSync, existsSync, readdirSync, readFileSync } from 'node:fs';
import { homedir, userInfo } from 'node:os';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { click, type, untilPage } from '../lib/pages.mjs';
import { closePopup, locale, openConnected, photographPopup, shown, textOf, untilSurface, waitReq } from '../lib/popup.mjs';
import { walkIntoView } from '../lib/pins.mjs';

export const id = 'popup-diagnostics';
export const title = 'Alt+F12 và nút Báo lỗi trong popup đều tạo thư mục + .zip đủ file, lưu ghi chú, sạch thông tin cá nhân, mở thư mục và xem trước minimap';
export const covers = ['hotkey:debug', 'popup:btn-diag-mm-refresh', 'popup:diag-note-input',
  'popup:toggle-diag-browser', 'popup:btn-trigger-diag', 'popup:btn-diag-open-folder',
  'popup:btn-diag-copy-template', 'route:POST /trigger_diagnostic', 'route:POST /save_diagnostic_note',
  'route:POST /open_diagnostics', 'route:GET /minimap_preview', 'event:DIAGNOSTIC_CAPTURED'];
export const world = { session: 'sess_20261127_011306', frames: 'full' };

/** Lists entry names inside a ZIP file by reading its central directory (no external tools). */
function listZipEntries(zipPath) {
  const buf = readFileSync(zipPath);
  let eocd = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 65558); i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) { eocd = i; break; }
  }
  if (eocd < 0) throw new Error(`not a valid zip: ${zipPath}`);
  const count = buf.readUInt16LE(eocd + 10);
  let p = buf.readUInt32LE(eocd + 16);
  const names = [];
  for (let i = 0; i < count; i++) {
    if (buf.readUInt32LE(p) !== 0x02014b50) break;
    const nameLen = buf.readUInt16LE(p + 28);
    const extraLen = buf.readUInt16LE(p + 30);
    const commentLen = buf.readUInt16LE(p + 32);
    names.push(buf.subarray(p + 46, p + 46 + nameLen).toString('utf8'));
    p += 46 + nameLen + extraLen + commentLen;
  }
  return names;
}

/** Checks text files in a bundle for any leaked personal data; returns kind labels only (never prints secrets). */
function findPersonalDataLeaks(dir, appHome) {
  const user = userInfo().username || '';
  const home = homedir() || '';
  const checks = [
    ['usersPath', /:[\\/]users[\\/]/i],
    ...(home.length >= 4 ? [['homedir', new RegExp(home.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\\/g, '[\\\\/]'), 'i')]] : []),
    ...(appHome.length >= 4 ? [['appHome', new RegExp(appHome.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\\/g, '[\\\\/]'), 'i')]] : []),
    ...(user.length >= 3 ? [['username', new RegExp(`\\b${user.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, 'i')]] : []),
  ];
  const leaks = [];
  for (const name of ['03_report.json', '05_user_note.txt', '06_app_log.txt']) {
    const full = join(dir, name);
    if (!existsSync(full)) continue;
    const text = readFileSync(full, 'utf8');
    for (const [label, rx] of checks) {
      if (rx.test(text)) leaks.push({ file: name, kind: label });
    }
  }
  return leaks;
}

const EXPECTED_FILES = ['01_game.png', '03_report.json', '04_cv_annotated.png', '05_user_note.txt', '06_app_log.txt'];

/** Verifies a saved 01_game.png is a real full-resolution game frame (not missing or blank). */
function inspectGamePng(pngPath) {
  if (!existsSync(pngPath)) return { ok: false, reason: 'missing' };
  const buf = readFileSync(pngPath);
  const sigOk = buf.length > 24 && buf.readUInt32BE(0) === 0x89504e47 && buf.readUInt32BE(4) === 0x0d0a1a0a;
  if (!sigOk) return { ok: false, reason: 'not png', bytes: buf.length };
  const width = buf.readUInt32BE(16);
  const height = buf.readUInt32BE(20);
  // A solid-black 2560x1440 PNG compresses to ~15 KB; a real 1440p game frame is >1 MB.
  return { ok: width === 2560 && height === 1440 && buf.length > 200000, width, height, bytes: buf.length };
}

export async function run(w, t) {
  const { app } = w;
  const diagRoot = join(app.roaming, 'diagnostics');
  const vi = locale('vi');
  const folders = () => (existsSync(diagRoot) ? readdirSync(diagRoot).filter((f) => /^diag_/.test(f) && !f.endsWith('.zip')) : []);

  await walkIntoView(w, 200, 220);
  await untilSurface(app, 'nav_hud', (o) => o, 8000, 'the Mini-HUD');

  // 1. Alt+F12 in game -> folder (lazy zip), toast + beep, web note modal -> save & zip.
  const beforeF12 = new Set(folders());
  let since = app.mark();
  const key = await app.press('alt+f12');
  t.check('Alt+F12 is taken from the game', key.swallowed && key.up_swallowed, key);
  const [f12Toast, f12Sound] = await Promise.all([
    app.waitEvent((e) => e.ev === 'shown' && e.surface === 'toast', 6000, 'diagnostic confirmation toast', since),
    app.waitEvent((e) => e.ev === 'sound', 6000, 'diagnostic confirmation sound', since),
  ]);
  t.check('Alt+F12 confirms in game with a toast and sound', Boolean(f12Toast) && Boolean(f12Sound), { f12Toast, f12Sound });

  await untilPage(w.page, `Boolean(document.querySelector('#gh-diag-note-modal'))`, 6000, 'the diagnostic note modal on HoYoLAB');
  const f12Folder = await waitUntil(() => folders().find((f) => !beforeF12.has(f)), 4000, 50);
  t.check('Alt+F12 creates a diagnostic folder without an eager zip', Boolean(f12Folder) && !existsSync(join(diagRoot, `${f12Folder}.zip`)), { f12Folder });

  const f12Note = 'Alt+F12 note: minimap drift test';
  await type(w.page, '#gh-diag-note-input', f12Note);
  since = app.mark();
  const saveReq = w.link.log.length;
  await click(w.page, '#gh-note-save');
  await waitReq(w, '/save_diagnostic_note', saveReq);
  const f12Zip = join(diagRoot, `${f12Folder}.zip`);
  t.check('Save & Open .zip writes the note and creates the zip',
    await waitUntil(() => existsSync(f12Zip) && existsSync(join(diagRoot, f12Folder, '05_user_note.txt')), 6000, 50)
    && readFileSync(join(diagRoot, f12Folder, '05_user_note.txt'), 'utf8').includes(f12Note),
    { zipExists: existsSync(f12Zip) });
  const f12Opened = await app.waitEvent((e) => e.ev === 'opened', 4000, 'Explorer open event for Alt+F12 zip', since);
  t.check('Save & Open .zip emits an opened event for the zip', f12Opened.target.endsWith(`${f12Folder}.zip`), f12Opened);
  const f12Files = readdirSync(join(diagRoot, f12Folder));
  const f12ZipEntries = listZipEntries(f12Zip);
  t.check('Alt+F12 folder and zip hold all expected files',
    EXPECTED_FILES.every((f) => f12Files.includes(f) && f12ZipEntries.some((z) => z.endsWith(`/${f}`) || z === f))
    && (!existsSync(join(diagRoot, f12Folder, '07_pre_lost_frames', 'index.json'))
      || f12ZipEntries.some((z) => z.endsWith('/07_pre_lost_frames/index.json'))),
    { f12Files, f12ZipEntries });
  const f12GamePng = inspectGamePng(join(diagRoot, f12Folder, '01_game.png'));
  if (f12GamePng.ok) copyFileSync(join(diagRoot, f12Folder, '01_game.png'), join(t.dir, '01_game_f12.png'));
  t.check('Alt+F12 01_game.png is a full-resolution non-blank game picture', f12GamePng.ok, f12GamePng);
  const f12Leaks = findPersonalDataLeaks(join(diagRoot, f12Folder), app.home);
  t.check('Alt+F12 bundle contains no personal data', !f12Leaks.length, f12Leaks);
  await click(w.page, '#gh-note-skip');
  await untilPage(w.page, `!document.querySelector('#gh-diag-note-modal')`, 2000, 'note modal closing');

  // 2. Popup Diagnostics drawer: minimap preview, refresh, browser toggle, capture button, open folder.
  const popup = await openConnected(w);
  const mmReq = w.link.log.length;
  await click(popup, '#btn-diag-toggle');
  await untilPage(popup, `document.querySelector('#diag-drawer').checkVisibility()`, 2000, 'the diagnostics drawer');
  await waitReq(w, '/minimap_preview', mmReq, 'GET');
  const previewOk = await untilPage(popup, `(() => {
    const img = document.querySelector('#diag-mm-img');
    return img && !img.hidden && img.complete && img.naturalWidth > 20 && img.naturalHeight > 20
      && img.src.startsWith('data:image/png;base64,') && { w: img.naturalWidth, h: img.naturalHeight };
  })()`, 5000, 'minimap preview picture');
  t.check('the minimap preview shows a PNG picture', Boolean(previewOk), previewOk);

  const mmRefresh = w.link.log.length;
  await click(popup, '#btn-diag-mm-refresh');
  await waitReq(w, '/minimap_preview', mmRefresh, 'GET');
  t.check('refreshing the minimap preview fetches a fresh picture', await untilPage(popup, `(() => {
    const img = document.querySelector('#diag-mm-img');
    return !document.querySelector('#btn-diag-mm-refresh').disabled && !img.hidden && img.complete && img.naturalWidth > 20;
  })()`, 3000, 'refreshed preview decoded'));

  await click(popup, '.diag-cat-chip[data-diag-cat="wrong_pos"]');
  const popupNote = 'Popup note: chest arrow offset check';
  await type(popup, '#diag-note-input', popupNote);
  // Toggle browser capture checkbox off and back on so the control is exercised while still capturing browser PNG.
  await click(popup, '#toggle-diag-browser');
  t.check('browser screenshot option toggles off', await popup.eval(`!document.querySelector('#toggle-diag-browser').checked`));
  await click(popup, '#toggle-diag-browser');
  t.check('browser screenshot option toggles back on', await popup.eval(`document.querySelector('#toggle-diag-browser').checked`));

  const beforePopup = new Set(folders());
  since = app.mark();
  const trigReq = w.link.log.length;
  await click(popup, '#btn-trigger-diag');
  await waitReq(w, '/trigger_diagnostic', trigReq, 'POST', 15000);
  await untilPage(popup, `document.querySelector('#diag-result-box').checkVisibility() && /^diag_.*\\.zip$/.test(document.querySelector('#diag-zip-name').textContent.trim())`, 10000, 'the popup diagnostic result');
  // #btn-trigger-diag also opens the folder automatically; wait for that before clicking "Open folder".
  await waitReq(w, '/open_diagnostics', trigReq, 'POST', 4000);
  await app.waitEvent((e) => e.ev === 'opened', 4000, 'auto-open event after trigger', since);
  const zipLabel = await textOf(popup, '#diag-zip-name');
  const popFolder = folders().find((f) => !beforePopup.has(f));
  const popZip = join(diagRoot, `${popFolder}.zip`);
  t.check('the popup button creates a folder and matching zip', Boolean(popFolder) && zipLabel === `${popFolder}.zip` && existsSync(popZip),
    { popFolder, zipLabel, zipExists: existsSync(popZip) });
  t.check('the popup note is saved in 05_user_note.txt',
    existsSync(join(diagRoot, popFolder, '05_user_note.txt'))
    && readFileSync(join(diagRoot, popFolder, '05_user_note.txt'), 'utf8').includes(popupNote));
  const popFiles = readdirSync(join(diagRoot, popFolder));
  const popZipEntries = listZipEntries(popZip);
  t.check('popup bundle folder and zip hold all expected files',
    EXPECTED_FILES.every((f) => popFiles.includes(f) && popZipEntries.some((z) => z.endsWith(`/${f}`) || z === f))
    && (!existsSync(join(diagRoot, popFolder, '07_pre_lost_frames', 'index.json'))
      || popZipEntries.some((z) => z.endsWith('/07_pre_lost_frames/index.json'))),
    { popFiles, popZipEntries });
  const popGamePng = inspectGamePng(join(diagRoot, popFolder, '01_game.png'));
  if (popGamePng.ok) copyFileSync(join(diagRoot, popFolder, '01_game.png'), join(t.dir, '01_game_popup.png'));
  t.check('popup 01_game.png is a full-resolution non-blank game picture', popGamePng.ok, popGamePng);
  const popLeaks = findPersonalDataLeaks(join(diagRoot, popFolder), app.home);
  t.check('popup bundle contains no personal data', !popLeaks.length, popLeaks);

  // Explicit "Open folder" button emits a fresh opened event.
  since = app.mark();
  const openReq = w.link.log.length;
  await click(popup, '#btn-diag-open-folder');
  await waitReq(w, '/open_diagnostics', openReq);
  const popOpened = await app.waitEvent((e) => e.ev === 'opened', 4000, 'opened event from Open folder button', since);
  t.check('"Open folder" gives an opened event for the bundle', popOpened.target.endsWith(`${popFolder}.zip`), popOpened);

  await click(popup, '#btn-diag-copy-template');
  t.check('Copy Discord template confirms copied', await untilPage(popup,
    `document.querySelector('#popup-feedback').textContent.includes(${JSON.stringify(vi['popup.diag.copied_discord'])})`,
    2500, 'copied Discord template feedback'));
  await photographPopup(popup, t.dir, 'diag_drawer');
  t.check('no script error in the popup', !popup.errors.length, popup.errors);
  await closePopup(w);
}
