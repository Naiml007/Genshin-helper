#!/usr/bin/env node
// Waits for GitHub Actions and comes back the moment a job fails, with the reason, instead of when everything ended.
//
//   node scripts/ci_watch.mjs [target ...] [--all] [--timeout <minutes>] [--allow-none]
//
// target: a commit, branch, tag or run id. Default: HEAD, with every workflow that runs on it (CI, release, pages).
// Exit code: 0 all green, 1 a job failed, 2 gave up after --timeout, 3 something looks stuck, 4 GitHub started nothing.
//
// Run it in the background: it prints one line per change and ends by itself. Do not use `gh run watch` or a sleep
// loop: a run stays "in progress" until its slowest job ends, so on 2026-12-24 a job that failed after 3 minutes was
// noticed after 17.
import { execFile } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { promisify } from 'node:util';

const run = promisify(execFile), sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const POLL_MS = 10000, APPEAR_MS = 150000, QUEUE_WARN_MIN = 8;
const minutes = (from, to) => (Date.parse(to) - Date.parse(from)) / 60000;
const GOOD = new Set(['success', 'skipped', 'neutral']);

const plain = (log) => log.split(/\r?\n/).map((l) => l.replace(/^\uFEFF?\d{4}-\d\d-\d\dT[\d:.]+Z ?/, '').replace(/\x1b\[[0-9;]*m/g, '').trimEnd());

/** Tests that failed at first and passed when repeated (rust/.config/nextest.toml, profile ci). */
export const flaky = (log) => [...new Set(plain(log).map((l) => l.match(/^\s*FLAKY \d+\/\d+ .*?(\S+)$/)?.[1]).filter(Boolean))];

/** The lines of a job log that say why it failed: compiler errors, failed tests with their message, script errors. */
export function reasons(log, max = 40) {
  const lines = plain(log), later = flaky(log), passed = (l) => later.some((t) => l.includes(t)), out = [], seen = new Set();
  // The attempts of one failed test differ only in number, time and thread id.
  const same = (l) => l.replace(/TRY \d+|\[ *[\d.]+s\]|\([^)]*\)/g, '');
  const add = (i, n) => { for (let k = i; k < Math.min(lines.length, i + n); k++) { const l = lines[k]; if (k > i && !l.trim()) break; if (!seen.has(same(l)) && !passed(l)) { seen.add(same(l)); out.push(l.slice(0, 500)); } } };
  lines.forEach((l, i) => {
    if (passed(l)) return;
    if (/^error(\[E\d+\])?: (?!could not compile|test run failed|command )/.test(l)) add(i, 5);
    else if (/panicked at /.test(l)) add(i, 5);
    else if (/^\s*(FAIL|TIMEOUT|ABORT|SIGSEGV|TRY \d+ FAIL)\b.*\[/.test(l)) add(i, 1);
    else if (/^##\[error\](?!Process completed)/.test(l) || /^(\w*Error|Exception|AssertionError|\[FAIL\]|FAILED|STATIC CHECKS FAILED)\b/.test(l)) add(i, 2);
    else if (/Timed out waiting|throw "/.test(l) && !/^\s*(if|throw)/.test(l)) add(i, 1);
  });
  if (!out.length) { const end = lines.findLastIndex((l) => /^##\[error\]/.test(l)); add(Math.max(0, (end < 0 ? lines.length : end) - 12), 14); }
  return out.slice(0, max);
}

/**
 * One look at the jobs. Returns what is new to say and whether waiting still makes sense.
 * runs: [{ id, name, status, conclusion, jobs: [{ id, name, status, conclusion, created_at, started_at, completed_at, steps }] }]
 */
export function look(state, runs, now, usual = new Map(), all = false) {
  const say = [], failed = [], busy = []; let stuck = false;
  for (const r of runs) for (const j of r.jobs) {
    const key = `${r.id}/${j.id}`, was = state.get(key), label = `${r.name} / ${j.name}`;
    if (j.status === 'completed') {
      const bad = !GOOD.has(j.conclusion);
      if (was !== 'done') {
        const step = (j.steps || []).find((s) => s.conclusion === 'failure')?.name, took = j.started_at ? ` after ${minutes(j.started_at, j.completed_at).toFixed(1)} min` : '';
        say.push(`${bad ? 'FAILED' : 'ok    '} ${label}${j.conclusion === 'skipped' ? ' (not needed)' : took}${bad ? ` (${j.conclusion}${step ? `, step "${step}"` : ''})` : ''}`);
        state.set(key, 'done');
      }
      if (bad) failed.push({ run: r, job: j });
      continue;
    }
    busy.push(label);
    const usually = usual.get(j.name), since = j.status === 'in_progress' ? minutes(j.started_at, now) : minutes(j.created_at ?? now, now);
    if (j.status === 'in_progress') {
      if (was !== 'started' && was !== 'slow') { say.push(`start  ${label}${usually ? ` (usually ${usually.toFixed(0)} min)` : ''}`); state.set(key, 'started'); }
      if (usually && since > usually * 2 + 5 && was !== 'slow') { say.push(`SLOW   ${label}: ${since.toFixed(0)} min, usually ${usually.toFixed(0)}`); state.set(key, 'slow'); }
      if (usually && since > usually * 3 + 10) { say.push(`STUCK  ${label}: ${since.toFixed(0)} min, usually ${usually.toFixed(0)}`); stuck = true; }
    } else if (since > QUEUE_WARN_MIN && was !== 'waiting') { say.push(`WAIT   ${label}: no machine for ${since.toFixed(0)} min`); state.set(key, 'waiting'); }
  }
  // A run can end without a failed job: cancelled by a newer push, or refused before any job started.
  for (const r of runs) if (r.status === 'completed' && !GOOD.has(r.conclusion) && !failed.some((f) => f.run === r)) failed.push({ run: r, job: null });
  const open = busy.length > 0 || runs.some((r) => r.status !== 'completed');
  return { say, failed, busy, stuck, runs, end: (failed.length > 0 && !all) || !open || stuck };
}

const gh = async (path) => {
  for (let i = 1; ; i++) {
    try { return JSON.parse((await run('gh', ['api', path], { maxBuffer: 1 << 26, timeout: 30000, windowsHide: true })).stdout); } catch (err) {
      if (i >= 6 || /HTTP 4(0[0-9]|2[0-8])/.test(String(err.stderr))) throw new Error(`gh api ${path}: ${String(err.stderr || err.message).trim().split('\n')[0]}`);
      await sleep(3000 * i);
    }
  }
};
// gh refuses output with colour codes unless told; an older gh does not know the option.
const jobLog = async (id) => {
  for (const extra of [['--allow-escape-sequences'], []]) try { return (await run('gh', ['api', ...extra, `repos/{owner}/{repo}/actions/jobs/${id}/logs`], { maxBuffer: 1 << 28, timeout: 60000, windowsHide: true })).stdout; } catch { /* next way */ }
  return null;
};
const git = async (...a) => (await run('git', a, { windowsHide: true })).stdout.trim();

async function usualTimes(names) {
  const usual = new Map();
  await Promise.all([...names].map(async (file) => {
    const list = await gh(`repos/{owner}/{repo}/actions/workflows/${file}/runs?status=success&per_page=6`).catch(() => ({ workflow_runs: [] })), took = new Map();
    for (const jobs of await Promise.all(list.workflow_runs.map((r) => gh(`repos/{owner}/{repo}/actions/runs/${r.id}/jobs?per_page=50`).catch(() => ({ jobs: [] })))))
      for (const j of jobs.jobs) if (j.conclusion === 'success' && j.started_at) took.set(j.name, [...(took.get(j.name) || []), minutes(j.started_at, j.completed_at)]);
    for (const [name, v] of took) usual.set(name, v.sort((a, b) => a - b)[v.length >> 1]);
  }));
  return usual;
}

async function main() {
  const args = process.argv.slice(2), opt = (n) => { const i = args.indexOf(n); return i < 0 ? null : args.splice(i, 2)[1]; }, flag = (n) => { const i = args.indexOf(n); if (i >= 0) args.splice(i, 1); return i >= 0; };
  const limit = Number(opt('--timeout') ?? 60) * 60000, all = flag('--all'), allowNone = flag('--allow-none');
  const ids = args.filter((a) => /^\d{6,}$/.test(a)), refs = args.filter((a) => !/^\d{6,}$/.test(a));
  if (!ids.length && !refs.length) refs.push('HEAD');
  const shas = await Promise.all(refs.map((r) => git('rev-parse', `${r}^{commit}`))), t0 = Date.now(), state = new Map(), clock = () => { const s = Math.round((Date.now() - t0) / 1000); return `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`; };
  console.log(`[ci] watching ${[...ids, ...shas.map((s, i) => `${refs[i]} (${s.slice(0, 7)})`)].join(', ')}`);
  let usual = null, last = null;
  for (;;) {
    const found = [...await Promise.all(ids.map((id) => gh(`repos/{owner}/{repo}/actions/runs/${id}`))), ...(await Promise.all(shas.map((s) => gh(`repos/{owner}/{repo}/actions/runs?head_sha=${s}&per_page=30`)))).flatMap((l) => l.workflow_runs)];
    // Only the newest run of a workflow on a branch counts; an older one was replaced by it.
    const newest = new Map(); for (const r of found) { const k = ids.includes(String(r.id)) ? r.id : `${r.workflow_id}/${r.head_branch}/${r.event}`; if (!newest.has(k) || newest.get(k).run_number < r.run_number) newest.set(k, r); }
    if (!newest.size) {
      if (Date.now() - t0 > APPEAR_MS) { console.log('[ci] GitHub started nothing for this commit (a push that only changes documentation runs no CI; is it pushed?)'); process.exit(allowNone ? 0 : 4); }
      await sleep(5000); continue;
    }
    const runs = await Promise.all([...newest.values()].map(async (r) => ({ ...r, jobs: (await gh(`repos/{owner}/{repo}/actions/runs/${r.id}/jobs?per_page=50`)).jobs })));
    usual ??= await usualTimes(new Set(runs.filter((r) => r.status !== 'completed').map((r) => r.path.split('/').at(-1).split('@')[0])));
    last = look(state, runs, new Date().toISOString(), usual, all);
    for (const line of last.say) console.log(`${clock()} ${line}`);
    if (last.end) break;
    if (Date.now() - t0 > limit) { console.log(`[ci] gave up after ${limit / 60000} min; still running: ${last.busy.join(', ')}`); process.exit(2); }
    await sleep(POLL_MS);
  }
  for (const { run: r, job } of last.failed) {
    console.log(`\n=== why: ${r.name}${job ? ` / ${job.name}` : `: ${r.conclusion}`}  ${job?.html_url ?? r.html_url}`);
    if (!job) continue;
    let log = null;
    for (let i = 0; i < 8 && !log; i++) { if (i) await sleep(3000); log = await jobLog(job.id); } // it can come a little after the job
    if (log) for (const l of reasons(log)) console.log(`  ${l}`); else console.log('  (no log yet, open the link)');
  }
  if (last.failed.length && last.busy.length) console.log(`\n[ci] still running: ${last.busy.join(', ')}. Start fixing now; --all waits for them too.`);
  if (!last.failed.length && !last.stuck) for (const r of last.runs) for (const j of r.jobs) {
    if (j.conclusion !== 'success' || minutes(j.started_at, j.completed_at) < 1) continue;
    for (const t of flaky(await jobLog(j.id) ?? '')) console.log(`FLAKY  ${r.name} / ${j.name}: ${t} failed at first and passed when repeated. Fix it, or it will stop a push one day.`);
  }
  if (last.stuck) { console.log('\n[ci] looks stuck: look at the link, then `gh run cancel` and run it again.'); process.exit(3); }
  console.log(last.failed.length ? '\nCI FAILED' : `\nCI PASSED (${clock()})`);
  process.exit(last.failed.length ? 1 : 0);
}

/** Replays 2026-12-24 (Linux failed after 2.8 min, Windows ran for 17): the answer must come with the failure. */
function selfTest() {
  const ok = (c, what) => { if (!c) { console.log(`[FAIL] ci_watch: ${what}`); process.exitCode = 1; } };
  const T = Date.parse('2026-12-24T15:22:14Z'), at = (m) => new Date(T + m * 60000).toISOString();
  const jobs = (m) => [[1, 'Linux Verification', 0.1, 2.8, 'failure', 'Run cargo clippy'], [2, 'Windows Verification & Audit', 0.1, 17.1, 'success']].map(([id, name, s, e, c, step]) => ({ id, name, created_at: at(0), started_at: m >= s ? at(s) : null, completed_at: m >= e ? at(e) : null, status: m >= e ? 'completed' : m >= s ? 'in_progress' : 'queued', conclusion: m >= e ? c : null, steps: m >= e && step ? [{ name: step, conclusion: 'failure' }] : [] }));
  const play = (all, make = jobs, usual = new Map([['Windows Verification & Audit', 13]])) => { const st = new Map(); for (let m = 0; m < 90; m += 1 / 6) { const js = make(m), open = js.some((j) => j.status !== 'completed'), r = look(st, [{ id: 9, name: 'CI', status: open ? 'in_progress' : 'completed', conclusion: open ? null : js.every((j) => GOOD.has(j.conclusion)) ? 'success' : 'failure', jobs: js }], at(m), usual, all); if (r.end) return { m, ...r }; } return { m: Infinity, failed: [] }; };
  const first = play(false), whole = play(true);
  ok(first.m < 3.1 && first.failed[0]?.job.name === 'Linux Verification', `came back after ${first.m.toFixed(1)} min instead of 2.8`);
  ok(first.busy.length === 1, 'says what is still running');
  ok(whole.m > 17 && whole.failed.length === 1, '--all waits for the other job');
  const green = play(false, (m) => jobs(m).map((j) => (j.id === 1 && j.conclusion ? { ...j, conclusion: 'success', steps: [] } : j)));
  ok(green.m > 17 && !green.failed.length, 'a green run ends when the last job ends');
  const hung = play(false, (m) => jobs(m).filter((j) => j.id === 2).map((j) => ({ ...j, status: 'in_progress', completed_at: null, conclusion: null })));
  ok(hung.stuck && hung.m > 40 && hung.m < 60, `a hung job is reported (after ${hung.m.toFixed(0)} min)`);
  const cancelled = look(new Map(), [{ id: 1, name: 'CI', status: 'completed', conclusion: 'cancelled', jobs: [] }], at(1));
  ok(cancelled.end && cancelled.failed.length === 1, 'a run that ended without jobs is not green');
  const log = readFileSync(new URL('../tests/fixtures/ci_watch/linux_clippy.txt', import.meta.url), 'utf8'), test = readFileSync(new URL('../tests/fixtures/ci_watch/linux_test.txt', import.meta.url), 'utf8');
  ok(reasons(log).some((l) => l.includes('function `point_in_rect` is never used')) && reasons(log).some((l) => l.includes('nav_hud.rs:782')), 'names the compiler error and its line');
  ok(reasons(test).some((l) => l.includes('alt+f4 must report blocking error severity')) && reasons(test).some((l) => /FAIL .*world_map_wave5/.test(l)), 'names the failed test and its message');
  const again = "  TRY 1 FAIL [   0.020s] (---) gh-net a::slow_machine\n    thread 'a::slow_machine' (7) panicked at x.rs:1:1:\n    timing\n  TRY 1 FAIL [   0.014s] (---) gh-net a::broken\n    thread 'a::broken' (8) panicked at x.rs:9:9:\n    a real error\n  TRY 2 FAIL [   0.012s] (---) gh-net a::broken\n    thread 'a::broken' (9) panicked at x.rs:9:9:\n    a real error\n   FLAKY 2/3 [   0.014s] (1/2) gh-net a::slow_machine";
  ok(flaky(again).join() === 'a::slow_machine', 'lists the test that passed only when repeated');
  ok(reasons(again).filter((l) => l.includes('a::broken')).length === 2 && !reasons(again).some((l) => l.includes('slow_machine')), 'shows a failed test once, without the flaky one');
  if (!process.exitCode) console.log('ci_watch self-test passed');
}

if (process.argv.includes('--self-test')) selfTest();
else main().catch((err) => { console.log(`[ci] ${err.message}`); process.exit(2); });
