import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from '../lib/cdp.mjs';
import { click, type, untilPage } from '../lib/pages.mjs';
import { altDragSurface, walkIntoView } from '../lib/pins.mjs';
import { closePopup, openConnected, untilSurface, waitReq } from '../lib/popup.mjs';

export const id = 'note-and-radar-buttons';
export const title = 'Nút đặt lại vị trí Radar trong popup và 4 nút trên hộp thoại ghi chú chẩn đoán (sao chép Discord, mở Discord, mở thư mục, chỉ lưu không nén zip)';
export const covers = [
  'popup:btn-radar-reset',
  'web:gh-note-copy-discord',
  'web:gh-note-open-discord',
  'web:gh-note-open-folder',
  'web:gh-note-save-only',
];
export const world = { session: 'sess_20261127_011306', frames: 'full' };

function diagFolders(app) {
  const dir = join(app.roaming, 'diagnostics');
  return existsSync(dir) ? readdirSync(dir).filter((f) => /^diag_/.test(f) && !f.endsWith('.zip')) : [];
}

export async function run(w, t) {
  const { app } = w;
  await walkIntoView(w, 97, 110);
  await app.desktop({ focus: 'game', browser_open: true });

  // 1. Show Radar, move it in layout edit mode, then reset it back via #btn-radar-reset in popup.
  await app.press('alt+`');
  const defaultRadar = await untilSurface(app, 'radar', (s) => Boolean(s), 4000, 'Radar overlay shown');
  t.check('precondition: Radar overlay appears with Alt+`', Boolean(defaultRadar), defaultRadar);
  if (defaultRadar) {
    await app.press('alt+f3');
    await app.until((s) => s.ui && s.ui.nav_edit_mode === true, 3000, 'edit mode ON to move Radar');
    const rFrom = { x: defaultRadar.x + Math.round(defaultRadar.w / 2), y: defaultRadar.y + Math.round(defaultRadar.h / 2) };
    await altDragSurface(app, 'radar', rFrom, { x: rFrom.x - 240, y: rFrom.y - 180 }, 45);
    await app.press('alt+f3');
    await app.until((s) => s.ui && s.ui.nav_edit_mode === false, 3000, 'edit mode OFF after moving Radar');
    const movedRect = await waitUntil(() => {
      const rr = app.config().radar_rect;
      return Array.isArray(rr) && rr.length === 4 ? rr : null;
    }, 4000, 60);

    const popup = await openConnected(w);
    await untilPage(popup, `document.querySelector('#btn-radar-reset')?.checkVisibility()`, 3000, '#btn-radar-reset visible');
    const resetReqIdx = w.link.log.length;
    await click(popup, '#btn-radar-reset');
    await waitReq(w, '/set_radar', resetReqIdx, 'POST', 4000);
    const rectCleared = await waitUntil(() => app.config().radar_rect == null, 4000, 60);
    await closePopup(w);

    await app.desktop({ focus: 'game', browser_open: true });
    const resetRadar = await untilSurface(
      app,
      'radar',
      (s) => Boolean(s && Math.abs(s.x - defaultRadar.x) <= 6 && Math.abs(s.y - defaultRadar.y) <= 6),
      4000,
      'Radar reset to default position',
    );
    t.check('#btn-radar-reset resets a moved Radar back to default position and clears radar_rect',
      Boolean(movedRect && rectCleared && resetRadar),
      { defaultRadar, movedRect, resetRadar });
    await app.press('alt+`');
    await untilSurface(app, 'radar', (s) => !s, 3000, 'Radar overlay hidden');
  }

  // 2. Capture a diagnostic folder via Alt+F12 and exercise the 4 note-dialog buttons.
  const diagBefore = diagFolders(app);
  await app.press('alt+f12');
  const newDiagFolder = await waitUntil(() => diagFolders(app).find((f) => !diagBefore.includes(f)), 6000, 80);
  t.check('precondition: Alt+F12 creates a diagnostic snapshot folder', Boolean(newDiagFolder), diagFolders(app));
  if (!newDiagFolder) return;

  const diagDir = join(app.roaming, 'diagnostics');
  await w.page.send('Page.bringToFront');
  await untilPage(w.page, `Boolean(document.querySelector('#gh-diag-note-modal'))`, 6000, 'diagnostic note modal');
  const noteText = 'note dialog button check';
  await type(w.page, '#gh-diag-note-input', noteText);

  await click(w.page, '#gh-note-copy-discord');
  const copiedStatus = await untilPage(w.page, `(() => {
    const st = document.querySelector('#gh-note-status')?.textContent.trim() || '';
    const er = document.querySelector('#gh-note-error')?.textContent.trim() || '';
    return st.length > 0 && !er ? st : null;
  })()`, 3000, 'Discord template copied status');
  t.check('#gh-note-copy-discord confirms template copied in note modal', Boolean(copiedStatus), copiedStatus);

  const discordUrls = [];
  const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
  const knownTargets = new Set(targetInfos.map((x) => x.targetId));
  await w.chrome.browser.send('Target.setDiscoverTargets', { discover: true });
  const offOpen = w.page.on((method, p) => {
    if (method === 'Page.windowOpen' && p.url) discordUrls.push(p.url);
  });
  const offTarget = w.chrome.browser.on((method, p) => {
    if (method !== 'Target.targetCreated' && method !== 'Target.targetInfoChanged') return;
    const info = p.targetInfo;
    if (!info || info.type !== 'page' || knownTargets.has(info.targetId)) return;
    if (info.url && /discord\.(?:gg|com)/i.test(info.url)) {
      discordUrls.push(info.url);
      knownTargets.add(info.targetId);
      w.chrome.browser.send('Target.closeTarget', { targetId: info.targetId }).catch((err) => void err);
    }
  });
  try {
    await click(w.page, '#gh-note-open-discord');
    const openedDiscord = await waitUntil(() => discordUrls.find((u) => u === 'https://discord.gg/FSG2untYs5'), 4000, 50);
    t.check('#gh-note-open-discord opens the Discord invite URL', Boolean(openedDiscord), discordUrls);
  } finally {
    offOpen();
    offTarget();
    await w.chrome.browser.send('Target.setDiscoverTargets', { discover: false }).catch((err) => void err);
  }

  const openMark = app.mark();
  const openReqIdx = w.link.log.length;
  await click(w.page, '#gh-note-open-folder');
  await waitReq(w, '/open_diagnostics', openReqIdx, 'POST', 4000);
  const openedEv = await app.waitEvent((e) => e.ev === 'opened', 4000, 'opened event from note modal', openMark);
  t.check('#gh-note-open-folder requests /open_diagnostics and emits an opened event for the folder',
    Boolean(openedEv && openedEv.target && openedEv.target.endsWith(newDiagFolder)),
    { newDiagFolder, openedEv });

  const saveOnlyIdx = w.link.log.length;
  await click(w.page, '#gh-note-save-only');
  const saveOnlyReq = await waitUntil(
    () => w.link.requests('/save_diagnostic_note', saveOnlyIdx).find((r) => r.status === 200 && r.body && r.body.create_zip === false),
    5000,
    50,
  );
  const modalClosed = await untilPage(w.page, `!document.querySelector('#gh-diag-note-modal')`, 3000, 'note modal closed after save-only');
  const notePath = join(diagDir, newDiagFolder, '05_user_note.txt');
  const noteOk = existsSync(notePath) && readFileSync(notePath, 'utf8').includes(noteText);
  const zipAbsent = !existsSync(join(diagDir, `${newDiagFolder}.zip`));
  t.check('#gh-note-save-only saves the note without creating a zip and closes the modal',
    Boolean(saveOnlyReq && modalClosed && noteOk && zipAbsent),
    { saveOnlyReq: Boolean(saveOnlyReq), modalClosed, noteOk, zipAbsent });
}
