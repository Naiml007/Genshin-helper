<#
.SYNOPSIS
Runs the Linux half of GitHub CI (scripts/ci/linux.sh) on this PC, in WSL, before a push.

.DESCRIPTION
GitHub checks a clean checkout, so this does too: the commit of scripts/ci/snapshot.ps1 is copied into the Linux box and
built there with the Rust version of rust-toolchain.toml.

Exit code: 0 pass, 1 fail, 3 when the Linux box is not set up (run with -Setup once; about 2 minutes, 3 GB).

.PARAMETER Setup
Creates the Linux box: the Ubuntu version of GitHub's ubuntu-latest, a C compiler, rustup and cargo-nextest.

.PARAMETER Location
Folder for the disk of the Linux box (only with -Setup).

.PARAMETER Jobs
Compiler processes at once. Default: all cores but four, and fewer when memory is short, so the PC stays usable.
#>
param([switch]$Setup, [string]$Location = '', [int]$Jobs = 0)
$ErrorActionPreference = 'Stop'
$Distro = 'gh-linux-ci'; $Ubuntu = 'Ubuntu-26.04'; $Nextest = '0.9.152'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$env:WSL_UTF8 = '1'

function Invoke-Linux([string]$Script) {
    # The script goes in through stdin: no quoting rules of two shells to satisfy. PowerShell ends the text with a
    # Windows line break, which the comment line at the end takes.
    ($Script.Replace("`r", '') + "`n#") | & wsl.exe -d $Distro -u root -- bash -s
}

$have = @(& wsl.exe --list --quiet 2>$null) -contains $Distro
if ($Setup) {
    if (-not $have) {
        if (-not $Location) { $Location = Join-Path $(if (Test-Path 'D:\Dev') { 'D:\Dev\WSL' } else { Join-Path $env:LOCALAPPDATA 'WSL' }) $Distro }
        & wsl.exe --install $Ubuntu --name $Distro --location $Location --no-launch
        if ($LASTEXITCODE -ne 0) { exit 1 }
    }
    Invoke-Linux @"
set -e
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends build-essential pkg-config git curl ca-certificates python3 >/dev/null
command -v ~/.cargo/bin/rustup >/dev/null || curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none --no-modify-path
curl -fsSL https://get.nexte.st/$Nextest/linux | tar zxf - -C ~/.cargo/bin
"@
    exit $LASTEXITCODE
}
if (-not $have) {
    Write-Host "[linux] SKIPPED: no Linux box on this PC. GitHub would be the first to compile this for Linux."
    Write-Host "[linux] Set it up once with: pwsh -NoProfile -File scripts/ci/linux_local.ps1 -Setup"
    exit 3
}

$head = & (Join-Path $PSScriptRoot 'snapshot.ps1')
# Refs of runs that were killed (check.ps1 stops this check when another one fails).
foreach ($old in @(& git -C $Repo for-each-ref '--format=%(refname)' refs/ci-local)) {
    if (-not (Get-Process -Id ($old -split '/')[-1] -ErrorAction SilentlyContinue)) { & git -C $Repo update-ref -d $old }
}
$ref = "refs/ci-local/$PID"
& git -C $Repo update-ref $ref $head
try {
    if ($Jobs -le 0) {
        $freeGB = (Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory / 1MB
        $Jobs = [int][Math]::Max(2, [Math]::Min([Environment]::ProcessorCount - 4, $freeGB / 2))
    }
    $common = (& git -C $Repo rev-parse --path-format=absolute --git-common-dir)
    $drive = '/mnt/' + $common.Substring(0, 1).ToLowerInvariant() + $common.Substring(2).Replace('\', '/')
    Invoke-Linux @"
set -euo pipefail
exec 2>&1  # one stream: two of them overwrite each other when the output goes to a file
# Without the Windows folders that WSL adds: GitHub has none of those programs.
export PATH="`$HOME/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" CARGO_TARGET_DIR="`$HOME/target" CARGO_BUILD_JOBS=$Jobs CARGO_TERM_COLOR=never
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'
exec 9>"`$HOME/lock"; flock 9
[ -d "`$HOME/repo/.git" ] || git init -q "`$HOME/repo"
cd "`$HOME/repo"
git fetch -q --no-tags --depth 1 "file://$drive" "+${ref}:refs/heads/check"
git -c advice.detachedHead=false checkout -q --force --detach refs/heads/check
git clean -q -ffdx
rustup toolchain install --no-self-update >/dev/null 2>&1 || rustup toolchain install --no-self-update
echo "[linux] `$(git log -1 --format=%h), $Jobs jobs, with `$(rustc --version) on `$(. /etc/os-release; echo "`$PRETTY_NAME")"
bash scripts/ci/linux.sh
"@
    $code = $LASTEXITCODE
} finally {
    & git -C $Repo update-ref -d $ref
}
exit $code
