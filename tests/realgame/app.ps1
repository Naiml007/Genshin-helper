# Starts the app under test beside the game, with its own folders and port, until <HomeDir>\stop exists or $Secs pass.
param([string]$App, [string]$HomeDir, [int]$Port, [int]$Secs)
$env:LOCALAPPDATA = "$HomeDir\Local"; $env:APPDATA = "$HomeDir\Roaming"; $env:GH_NO_ELEVATE = "1"; $env:GH_MUTE_AUDIO = "1"; $env:GH_LAN_BIND_HOST = "127.0.0.1"
$env:GH_SINGLE_INSTANCE_MUTEX = "Local\GenshinHelper_RealGame_$Port"
$p = Start-Process -FilePath $App -ArgumentList "--no-elevate", "--no-tray", "--port", $Port, "--lan-port", ($Port + 1) -WorkingDirectory $HomeDir -PassThru
$end = (Get-Date).AddSeconds($Secs)
while ((Get-Date) -lt $end -and -not $p.HasExited -and -not (Test-Path "$HomeDir\stop")) { Start-Sleep -Milliseconds 200 }
if ($p.HasExited) { "CRASHED $($p.ExitCode)" } else { $p.Refresh(); "USED cpu_s=$([math]::Round($p.CPU, 1)) memory_mb=$([math]::Round($p.WorkingSet64 / 1MB))"; $p.Kill() }
