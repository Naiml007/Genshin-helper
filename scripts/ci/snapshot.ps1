<#
.SYNOPSIS
Prints the commit that GitHub would check: HEAD, or with uncommitted changes a temporary commit that also holds them and
every new file that git does not ignore. Neither the working tree nor the index is touched.

.DESCRIPTION
The local CI checks build and test a copy of this commit, not the working folder: a file that git ignores, or that was
left out of the commit, is missing there exactly as it would be missing on GitHub.
#>
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
if (-not (& git -C $Repo status --porcelain --untracked-files=no)) {
    $new = @(& git -C $Repo ls-files --others --exclude-standard)
    if ($new.Count) { Write-Host "[ci] Not in the commit, so GitHub will not have them: $($new -join ', ')" }
    return (& git -C $Repo rev-parse HEAD)
}
$index = Join-Path ([System.IO.Path]::GetTempPath()) "gh-ci-index-$PID"
Copy-Item -LiteralPath (& git -C $Repo rev-parse --path-format=absolute --git-path index) -Destination $index
try {
    $env:GIT_INDEX_FILE = $index
    & git -C $Repo add -A 2>$null
    $tree = & git -C $Repo write-tree
} finally {
    Remove-Item Env:GIT_INDEX_FILE
    Remove-Item -LiteralPath $index
}
if (-not $tree) { throw 'git could not make a temporary commit of the working folder' }
foreach ($who in 'AUTHOR', 'COMMITTER') { Set-Item "Env:GIT_${who}_NAME" 'local ci'; Set-Item "Env:GIT_${who}_EMAIL" 'ci@localhost' }
& git -C $Repo commit-tree $tree -p HEAD -m 'Uncommitted changes, for the local CI checks'
