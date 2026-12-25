// The `ext-smoke` check: browser tests at once, each with its own browser, profile and port.
//
// They play videos in real time, so other work on the machine (a build at 100 % CPU) can fail one
// of them. A test that fails is therefore repeated alone, and that result counts: a real fault
// fails again, and a test that only passes alone is named in a [WARN] line.
//
//   node tests/ext_smoke.mjs     Exit code 0 = pass, 1 = fail.
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const TESTS = ['extension_dom_fixtures.mjs', 'guide_video_smoke.mjs', 'firefox_download_smoke.mjs', 'extension_browser_smoke.mjs', 'ext_faults_unit.test.mjs'];

function run(name) {
  return new Promise((done) => {
    const startedAt = Date.now();
    const output = [];
    const proc = spawn(process.execPath, [fileURLToPath(new URL(name, import.meta.url))], { stdio: ['ignore', 'pipe', 'pipe'] });
    proc.stdout.on('data', (d) => output.push(d));
    proc.stderr.on('data', (d) => output.push(d));
    proc.on('close', (code) => {
      process.stdout.write(`\n=== ${name}: ${code === 0 ? 'PASS' : `FAIL (exit code ${code})`}, ${((Date.now() - startedAt) / 1000).toFixed(1)} s\n${Buffer.concat(output)}`);
      done(code === 0);
    });
  });
}

const passed = await Promise.all(TESTS.map(run));
for (const name of TESTS.filter((_, i) => !passed[i])) {
  console.log(`\n${name} failed next to the others. Once more, alone:`);
  if (await run(name)) console.log(`[WARN] ${name} passed only alone: the machine was busy, or the fault comes and goes`);
  else process.exitCode = 1;
}
