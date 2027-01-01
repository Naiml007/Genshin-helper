# Runs one command in the Windows session that shows the game, as the same user, through a one-time task. Never sends input.
param([int]$Session, [string]$Exe, [string]$Arguments, [string]$Out, [int]$Wait = 60, [string]$Name = "GH_realgame")
$s = New-Object -ComObject Schedule.Service; $s.Connect(); $f = $s.GetFolder("\")
$d = $s.NewTask(0); $d.Settings.ExecutionTimeLimit = "PT20M"; $d.Settings.DisallowStartIfOnBatteries = $false; $d.Settings.Priority = 5; $d.Principal.LogonType = 3
$a = $d.Actions.Create(0); $a.Path = "powershell.exe"; $a.Arguments = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -Command `"& '$Exe' $Arguments 2>&1 | Out-File -Encoding utf8 '$Out'; 'DONE' | Out-File -Append -Encoding utf8 '$Out'`""
Remove-Item $Out -EA SilentlyContinue
$t = $f.RegisterTaskDefinition($Name, $d, 6, $null, $null, 3)
try { $null = $t.RunEx($null, 4, $Session, $null); $end = (Get-Date).AddSeconds($Wait); while ((Get-Date) -lt $end) { Start-Sleep -Milliseconds 300; if ((Test-Path $Out) -and ((Get-Content $Out -Raw -EA SilentlyContinue) -match 'DONE')) { break } } }
finally { $f.DeleteTask($Name, 0) }
if (Test-Path $Out) { Get-Content $Out } else { "no output" }
