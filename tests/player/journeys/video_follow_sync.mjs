import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdirSync, renameSync, rmSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { PATHS } from '../lib/app.mjs';
import { launchChromium, waitUntil } from '../lib/cdp.mjs';
import { makePermittedExtensionCopy } from './video_follow_overlay.mjs';
import { openFakeWatchPage } from './video_follow_restart.mjs';

export const id = 'video-follow-sync';
export const title = 'Mở trình duyệt trước app khi Video Follow-Play đã bật từ hôm trước, xem video hướng dẫn quay từ game thật: đi cùng người trong video thì video chạy liền, đứng lại thì video tự dừng chờ, đuổi kịp thì tự phát tiếp';
export const covers = ['popup:toggle-video-follow', 'route:POST /video_follow_frame', 'callback:on_video_follow_frame'];
export const world = {
  session: 'sess_20261127_011306',
  url: null,
  offline: true,
  account: false,
  config: { video_follow_enabled: true },
};

// The guide video is the same recorded walk (82 m) the player's game shows, about 10.9 frames per second.
const FIRST = 100;
const LAST = 230;
const FPS = 10.9;

/** The clip as an MP4 a browser can play; made once per recording and kept with the player cache. */
async function guideVideo() {
  const source = join(PATHS.sessions, world.session, 'video.mkv');
  const { size, mtimeMs } = statSync(source);
  const dir = join(process.env.LOCALAPPDATA, 'GenshinHelperDev', 'player-cache');
  const file = join(dir, `guide_${world.session}_${FIRST}_${LAST}_${size}_${Math.round(mtimeMs)}.mp4`);
  if (existsSync(file)) return file;
  mkdirSync(dir, { recursive: true });
  const tmp = `${file}.${process.pid}.mp4`;
  const ff = spawn(PATHS.ffmpeg, ['-v', 'error', '-y', '-r', String(FPS), '-i', source,
    '-vf', `select=between(n\\,${FIRST}\\,${LAST}),setpts=N/${FPS}/TB,scale=1920:1080`, '-an', '-frames:v', String(LAST - FIRST + 1),
    '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '18', '-pix_fmt', 'yuv420p', tmp], { windowsHide: true, stdio: 'ignore' });
  const [code] = await once(ff, 'exit');
  if (code !== 0) throw new Error(`ffmpeg could not make the guide video (${code})`);
  renameSync(tmp, file);
  return file;
}

/** What the app answered for each picture: video time, matched or not, distance to the player, guide position. */
const answers = (w, since = 0) => w.link.requests('/video_follow_frame', since).filter((e) => e.done).map((e) => {
  const a = JSON.parse(e.reply);
  const at = a.streamer ? ` (${Math.round(a.streamer.world_x)}, ${Math.round(a.streamer.world_y)})` : '';
  return `${new URL(e.path, 'http://x').searchParams.get('t')}s ${a.locked ? 'match' : 'no match'} ${a.distance_m === null ? '-' : Math.round(a.distance_m)} m${at} ${a.reason}`;
});
const video = (tab, js) => tab.eval(`(() => { const v = document.querySelector('video'); ${js}; return { paused: v.paused, t: v.currentTime, ended: v.ended }; })()`);

export async function run(w, t) {
  const ext = makePermittedExtensionCopy();
  try {
    const file = await guideVideo();
    await w.chrome.close();
    // The browser starts while the app is not there yet; the app comes up before the video is opened.
    w.link.pointTo(null);
    w.chrome = await launchChromium({
      extDir: ext.extDir,
      lang: 'vi',
      extraArgs: [`--host-resolver-rules=MAP 127.0.0.1:8765 127.0.0.1:${w.link.port},MAP * ~NOTFOUND`],
    });
    w.page = w.chrome.page;
    await w.app.play(FIRST - 4, FIRST);
    await new Promise((r) => setTimeout(r, 3000));
    w.link.pointTo(w.app);
    const tab = await openFakeWatchPage(w.chrome, file, { autoplay: false });

    // The player walks along with the guide: the video must never stop.
    await video(tab, 'v.play()');
    await w.app.play(FIRST, LAST);
    const walked = await waitUntil(async () => { const s = await video(tab, ''); return (s.ended || s.paused) && s; }, 20000, 60);
    t.check('walking along with the guide never pauses the video', walked && walked.ended, { walked, answers: answers(w).slice(-12) });
    t.check('the video really was watched for the minimap', answers(w).length >= 20, answers(w).length);

    // The player goes back and stands still: the guide runs ahead, so the video waits.
    await w.app.play(FIRST - 4, FIRST);
    await new Promise((r) => setTimeout(r, 1500));
    const again = w.link.log.length;
    await video(tab, 'v.currentTime = 0; v.play()');
    const stopped = await waitUntil(async () => { const s = await video(tab, ''); return (s.ended || s.paused) && s; }, 20000, 60);
    t.check('standing still while the guide walks away pauses the video by itself', stopped && stopped.paused && !stopped.ended, { stopped, answers: answers(w, again).slice(-12) });
    t.note('paused at', `${stopped && stopped.t.toFixed(1)} s of the video`);
    await new Promise((r) => setTimeout(r, 6000));
    const waiting = await video(tab, '');
    t.check('the video keeps waiting while the player does not move', waiting.paused && Math.abs(waiting.t - stopped.t) < 0.5, waiting);

    // The player catches up: the video goes on.
    await w.app.play(FIRST, LAST);
    const resumed = await waitUntil(async () => { const s = await video(tab, ''); return !s.paused && s; }, 20000, 60);
    t.check('catching up with the guide starts the video again', Boolean(resumed), await video(tab, ''));
  } finally {
    rmSync(ext.dir, { recursive: true, force: true });
  }
}
