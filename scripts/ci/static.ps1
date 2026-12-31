<#
.SYNOPSIS
Everything GitHub CI checks without compiling the app: scripts, extension, versions, privacy, licences, Firefox package.

.DESCRIPTION
The `static` job of .github/workflows/ci.yml and `check.ps1 -Checks ci-static` run this same file, so a step cannot
exist in only one of the two places. The steps run at the same time, and all of them run even when one failed: one run
shows all problems. On GitHub the checkout is clean; elsewhere a clean copy is made first (scripts/ci/snapshot.ps1).

.PARAMETER Python
Python 3.12+ with only the standard library. Default: the project's .venv, else `python`.

.PARAMETER Skip
Step names to leave out (check.ps1 already runs some of them as checks of their own).

.PARAMETER Step
Runs one step by itself, in this folder.

.PARAMETER Here
Checks this folder itself instead of a clean copy.
#>
param([string]$Python = '', [string[]]$Skip = @(), [string]$Step = '', [switch]$Here)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
Set-Location -LiteralPath $Repo
$env:PYTHONUTF8 = '1'
if (-not $Python) {
    $venv = Join-Path $Repo '.venv/Scripts/python.exe'
    $Python = if (Test-Path -LiteralPath $venv) { $venv } else { 'python' }
}

if (-not $Here -and -not $Step) {
    $temp = [System.IO.Path]::GetTempPath()
    # Copies of runs that were killed (check.ps1 stops this check when another one fails).
    Get-ChildItem -LiteralPath $temp -Directory -Filter 'gh-ci-copy-*' | Where-Object { -not (Get-Process -Id ($_.Name -split '-')[-1] -ErrorAction SilentlyContinue) } | Remove-Item -Recurse -Force
    $copy = Join-Path $temp "gh-ci-copy-$PID"
    try {
        $commit = & (Join-Path $PSScriptRoot 'snapshot.ps1')
        & git clone -q --shared --no-checkout $Repo $copy
        & git -C $copy checkout -q --detach $commit
        if ($LASTEXITCODE -ne 0) { throw "could not make a clean copy of $commit" }
        & pwsh -NoProfile -File (Join-Path $copy 'scripts/ci/static.ps1') -Here -Python $Python -Skip ($Skip -join ',')
        $code = $LASTEXITCODE
    } finally {
        Remove-Item -LiteralPath $copy -Recurse -Force -ErrorAction SilentlyContinue
    }
    exit $code
}

$steps = [ordered]@{
    'python-syntax' = {
        # In memory: py_compile would leave __pycache__ behind.
        & $Python -c "import pathlib,sys; f=[p for d in ('scripts','tests') for p in pathlib.Path(d).rglob('*.py')]; [compile(p.read_bytes(), str(p), 'exec') for p in f]; print(len(f), 'Python files compile')"
    }
    'extension-syntax' = {
        $js = @(Get-ChildItem -Recurse -Filter *.js -Path extension)
        if ($js.Count -eq 0) { throw 'No .js files found under extension/' }
        foreach ($file in $js) { & node --check $file.FullName; if ($LASTEXITCODE -ne 0) { return } }
        "$($js.Count) extension files parse"
        & $Python -c "b=open('extension/page_main.js','rb').read(); assert b.count(b'\r\n') == b.count(b'\n'), 'extension/page_main.js must keep CRLF line ends'; assert b'setIcon(' not in b, 'page_main.js must not call setIcon()'"
    }
    'versions'  = { & $Python scripts/bump_version.py --check }
    'locales'   = { & $Python scripts/check_locale_keys.py }
    'coverage'  = { & $Python scripts/check_feature_coverage.py }
    'multimap'  = { & node tests/multimap_unit.mjs }
    'travel'    = { & node tests/travel_guide_import.test.mjs }
    'i18n'      = { & $Python tests/verify_i18n_and_ext_v5.py }
    'audit'     = { & $Python scripts/audit_release.py --strict-ip }
    'audit-rust' = { & $Python scripts/audit_release.py --dir rust --strict-ip }
    # Windows crates; the Linux ones are in scripts/ci/linux.sh.
    'licences'  = { & $Python scripts/collect_licenses.py --cargo-manifest rust/Cargo.toml --strict | Select-Object -Last 1 }
    'ci-watch'  = { & node scripts/ci_watch.mjs --self-test }
    'xpi-tests' = { & $Python -m unittest tests/test_build_firefox_xpi.py }
    # Mozilla's own linter. One warning stops the release, after the tag is already public.
    'firefox-lint' = {
        $zip = Join-Path ([System.IO.Path]::GetTempPath()) "gh-firefox-lint-$PID.zip"
        try { & $Python scripts/build_firefox_xpi.py --out $zip --lint } finally { Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue }
    }
}

if ($Step) {
    $global:LASTEXITCODE = 0
    & $steps[$Step]
    exit $LASTEXITCODE
}

$Skip = @($Skip | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$unknown = @($Skip | Where-Object { -not $steps.Contains($_) })
if ($unknown.Count) { Write-Host "error: no such step: $($unknown -join ', ')"; exit 1 }
$results = @($steps.Keys | Where-Object { $Skip -notcontains $_ } | ForEach-Object -ThrottleLimit 8 -Parallel {
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $text = & pwsh -NoProfile -File $using:PSCommandPath -Python $using:Python -Step $_ 2>&1 | ForEach-Object { "$_" } | Out-String
    [pscustomobject]@{ Name = $_; Code = $LASTEXITCODE; Text = $text.TrimEnd(); Seconds = $clock.Elapsed.TotalSeconds }
})
$failed = @()
# Failed steps last, next to the verdict, where a reader looks first.
foreach ($r in ($results | Sort-Object { $_.Code -ne 0 }, { @($steps.Keys).IndexOf($_.Name) })) {
    Write-Host ("=== {0} ({1:N1} s)" -f $r.Name, $r.Seconds)
    Write-Host $r.Text
    if ($r.Code -eq 0) { continue }
    $failed += $r.Name
    Write-Host "error: step $($r.Name) failed"
    if ($env:GITHUB_ACTIONS) { Write-Host "::error title=$($r.Name)::Reproduce with: pwsh -NoProfile -File scripts/ci/static.ps1 -Step $($r.Name)" }
}
if ($failed.Count) { Write-Host "STATIC CHECKS FAILED: $($failed -join ', ')"; exit 1 }
Write-Host 'STATIC CHECKS PASSED'
exit 0
