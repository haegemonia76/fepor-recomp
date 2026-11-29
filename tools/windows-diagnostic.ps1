<#
.SYNOPSIS
  Plays fepor-recomp on Windows and collects everything needed to diagnose performance (audio crackle, slowdowns).

.DESCRIPTION
  Starts `fepor-recomp.exe run` with the audio/retrace traces on, lets you play, and while the game runs samples
  CPU, memory, per-thread CPU and GPU engine use every few seconds. When the game exits (quit from the F1 menu,
  close the window, or -MaxSeconds) it writes one zip with: the system description, the game log, the samples and a
  summary (audio buffers per second out of 200, GX desyncs, the GPU/API line).

  Run it from the folder holding fepor-recomp.exe and fepor-game.exe (or pass -Exe). Prepare the game first
  (`fepor-recomp.exe prepare --game <disc> --data C:\fepor-data`).

  Notes to write while playing: the script asks for them at the end and keeps them in the report
  (what scene, what you heard or saw, at roughly what time).

.EXAMPLE
  .\windows-diagnostic.ps1
  .\windows-diagnostic.ps1 -Backend vulkan -Label vulkan
  .\windows-diagnostic.ps1 -Backend dx12 -Label dx12
#>
param(
    [string]$Data = "C:\fepor-data",
    [string]$Exe = (Join-Path $PSScriptRoot "fepor-recomp.exe"),
    # graphics API for this run: default (the program's own choice), vulkan, dx12
    [ValidateSet("default", "vulkan", "dx12")][string]$Backend = "default",
    # name of this run, used in the report file name
    [string]$Label = "",
    # in-game statistics overlay: off, fps or full (it is also in the screenshots you take)
    [ValidateSet("off", "fps", "full")][string]$Stats = "full",
    # V-Sync for this run: default (the game's setting), on, off
    [ValidateSet("default", "on", "off")][string]$Vsync = "default",
    # seconds between samples
    [int]$Interval = 3,
    # stop the game after this many seconds (0 = play until you quit)
    [int]$MaxSeconds = 0
)

$ErrorActionPreference = "Continue"
if (-not (Test-Path $Exe)) { throw "fepor-recomp.exe not found at $Exe (use -Exe)" }
if (-not (Test-Path (Join-Path $Data "prepared.json"))) { throw "No prepared game in $Data (run fepor-recomp.exe prepare first)" }
if (-not $Label) { $Label = $Backend }
if ($Vsync -ne "default") { $Label = "$Label-vsync$Vsync" }
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$name = "fepor-diag-$Label-$stamp"
$out = Join-Path $Data "diagnostics\$name"
New-Item -ItemType Directory -Force -Path $out | Out-Null

# ---- system description -------------------------------------------------------------------------------------------
$sys = New-Object System.Collections.Generic.List[string]
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$sys.Add("Windows: $($os.Caption) $($os.Version) build $($os.BuildNumber)")
$sys.Add("CPU: $($cpu.Name) ($($cpu.NumberOfCores) cores, $($cpu.NumberOfLogicalProcessors) threads, max $($cpu.MaxClockSpeed) MHz)")
$sys.Add("RAM: $([math]::Round($os.TotalVisibleMemorySize / 1MB, 1)) GB, free $([math]::Round($os.FreePhysicalMemory / 1MB, 1)) GB")
foreach ($g in Get-CimInstance Win32_VideoController) {
    $sys.Add("GPU: $($g.Name), driver $($g.DriverVersion) ($($g.DriverDate)), $($g.CurrentHorizontalResolution)x$($g.CurrentVerticalResolution) @ $($g.CurrentRefreshRate) Hz")
}
$sys.Add("Power plan: " + ((powercfg /getactivescheme) -join " "))
$sys.Add("Backend asked: $Backend; vsync: $Vsync; stats overlay: $Stats; exe: $Exe")
$sys.Add("Exe built: $((Get-Item $Exe).LastWriteTime)")
$sys.Add("Game exe size: $((Get-Item (Join-Path (Split-Path $Exe) 'fepor-game.exe')).Length)")
# audio devices (the output device and its format matter for crackle)
foreach ($d in Get-CimInstance Win32_SoundDevice) { $sys.Add("Audio device: $($d.Name) [$($d.Status)]") }
$sys | Set-Content (Join-Path $out "system.txt")

# ---- run ----------------------------------------------------------------------------------------------------------
$env:FEPOR_TRACE = "audio,vi,pipe,surf"
switch ($Stats) { "full" { $env:FEPOR_STATS = "1" } "fps" { $env:FEPOR_STATS = "fps" } default { Remove-Item Env:FEPOR_STATS -ErrorAction SilentlyContinue } }
switch ($Vsync) { "on" { $env:FEPOR_VSYNC = "1" } "off" { $env:FEPOR_VSYNC = "0" } default { Remove-Item Env:FEPOR_VSYNC -ErrorAction SilentlyContinue } }
if ($Backend -eq "default") { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }

Write-Host "Starting the game ($Label). Play normally; quit from the F1 menu (Quit page) or close the window."
Write-Host "Report folder: $out"
$started = Get-Date
$launcher = Start-Process -FilePath $Exe -ArgumentList @("run", "--data", $Data) -PassThru

# ---- is the game window the foreground window? (the slowdowns were reported when it is not) ---------------------------
Add-Type -Namespace Fepor -Name Win -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern System.IntPtr GetForegroundWindow();
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint pid);
"@
function Get-ForegroundPid { $pid2 = [uint32]0; [void][Fepor.Win]::GetWindowThreadProcessId([Fepor.Win]::GetForegroundWindow(), [ref]$pid2); return [int]$pid2 }

# ---- sampling -----------------------------------------------------------------------------------------------------
$samples = New-Object System.Collections.Generic.List[object]
$prevTotal = $null; $prevThreads = @{}; $prevT = Get-Date
$game = $null
while ($true) {
    Start-Sleep -Seconds $Interval
    $game = Get-Process -Name "fepor-game" -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $game) {
        if ($launcher.HasExited) { break }
        continue
    }
    $now = Get-Date
    $dt = ($now - $prevT).TotalSeconds; $prevT = $now
    $total = $game.TotalProcessorTime.TotalSeconds
    $cpuPct = if ($prevTotal -ne $null -and $dt -gt 0) { [math]::Round(($total - $prevTotal) / $dt * 100, 1) } else { 0 }
    $prevTotal = $total
    # per-thread CPU: a thread near 100 % is the bottleneck (the guest thread runs the game and the rendering)
    $top = @()
    $cur = @{}
    foreach ($t in $game.Threads) {
        try { $cur[$t.Id] = $t.TotalProcessorTime.TotalSeconds } catch {}
    }
    foreach ($id in $cur.Keys) {
        if ($prevThreads.ContainsKey($id) -and $dt -gt 0) {
            $top += [pscustomobject]@{ Id = $id; Pct = [math]::Round(($cur[$id] - $prevThreads[$id]) / $dt * 100, 1) }
        }
    }
    $prevThreads = $cur
    $top3 = ($top | Sort-Object Pct -Descending | Select-Object -First 3 | ForEach-Object { "$($_.Id):$($_.Pct)" }) -join " "
    # GPU: sum of this process's engines, by engine type
    $gpu3d = ""; $gpuAll = ""
    try {
        $c = (Get-Counter "\GPU Engine(pid_$($game.Id)*)\Utilization Percentage" -ErrorAction Stop).CounterSamples
        $gpuAll = [math]::Round(($c | Measure-Object CookedValue -Sum).Sum, 1)
        $gpu3d = [math]::Round(($c | Where-Object { $_.InstanceName -like "*engtype_3D*" } | Measure-Object CookedValue -Sum).Sum, 1)
    } catch {}
    $samples.Add([pscustomobject]@{
        Seconds = [math]::Round(($now - $started).TotalSeconds)
        CpuPct = $cpuPct
        TopThreadsPct = $top3
        WorkingSetMB = [math]::Round($game.WorkingSet64 / 1MB)
        Threads = $game.Threads.Count
        Gpu3dPct = $gpu3d
        GpuAllPct = $gpuAll
        Foreground = [int]((Get-ForegroundPid) -eq $game.Id)
    })
    if ($MaxSeconds -gt 0 -and ($now - $started).TotalSeconds -ge $MaxSeconds) {
        Write-Host "MaxSeconds reached: stopping the game."
        Get-Process -Name "fepor-game", "fepor-recomp" -ErrorAction SilentlyContinue | Stop-Process -Force
        break
    }
}
$exit = if ($launcher.HasExited) { $launcher.ExitCode } else { "still running" }
$samples | Export-Csv -NoTypeInformation -Path (Join-Path $out "samples.csv")

# ---- the game log -------------------------------------------------------------------------------------------------
$logSrc = Join-Path $Data "logs\fepor-game.log"
$log = Join-Path $out "fepor-game.log"
if (Test-Path $logSrc) { Copy-Item $logSrc $log } else { "" | Set-Content $log }
$settings = Join-Path $Data "settings.toml"
if (Test-Path $settings) { Copy-Item $settings (Join-Path $out "settings.toml") }

# ---- summary ------------------------------------------------------------------------------------------------------
$lines = Get-Content $log
$sum = New-Object System.Collections.Generic.List[string]
$sum.Add("Run: $Label, started $started, lasted $([math]::Round(((Get-Date) - $started).TotalSeconds)) s, exit code $exit")
$v = $lines | Where-Object { $_ -like "video:*" } | Select-Object -First 1
$sum.Add("GPU/API line: " + $(if ($v) { $v } else { "(none: old build, or the video failed)" }))
$buf = @()
foreach ($l in $lines) { if ($l -match "(\d+) AI buffers/s pushed") { $buf += [int]$Matches[1] } }
# the first seconds are the boot, where the game does not play audio yet
$play = $buf | Where-Object { $_ -ge 100 }
if ($play.Count -gt 0) {
    $s = $play | Sort-Object
    $sum.Add(("Audio buffers/s (200 needed): {0} seconds measured, average {1:N1}, worst {2}, 5th percentile {3}; seconds under 190: {4} ({5:P0})" -f `
        $play.Count, ($play | Measure-Object -Average).Average, $s[0], $s[[math]::Floor($s.Count * 0.05)], ($play | Where-Object { $_ -lt 190 }).Count, (($play | Where-Object { $_ -lt 190 }).Count / $play.Count)))
} else { $sum.Add("Audio buffers/s: no measure in the log") }
# shaders/pipelines built on the game thread (each one stalls it; a frame is 16.7 ms)
$pipe = @()
foreach ($l in $lines) { if ($l -match "^pipe: #\d+ built in ([\d.]+) ms") { $pipe += [double]$Matches[1] } }
if ($pipe.Count -gt 0) {
    $ps = $pipe | Sort-Object
    $sum.Add(("Pipelines built on the game thread: {0}, total {1:N0} ms, median {2:N1} ms, worst {3:N1} ms, over 16 ms: {4}" -f `
        $pipe.Count, ($pipe | Measure-Object -Sum).Sum, $ps[[math]::Floor($ps.Count / 2)], $ps[-1], ($pipe | Where-Object { $_ -gt 16 }).Count))
} else { $sum.Add("Pipelines built on the game thread: none logged") }
# window resizes: every size change rebuilds the swapchain on the game thread
$surf = @()
foreach ($l in $lines) { if ($l -match "^surf: reconfigured to (\d+)x(\d+) in ([\d.]+) ms") { $surf += [double]$Matches[3] } }
if ($surf.Count -gt 0) {
    $ss = $surf | Sort-Object
    $sum.Add(("Window size changes (swapchain rebuilds): {0}, total {1:N0} ms, worst {2:N1} ms (the first one is the window opening)" -f $surf.Count, ($surf | Measure-Object -Sum).Sum, $ss[-1]))
} else { $sum.Add("Window size changes: none logged") }
$gx = ($lines | Where-Object { $_ -like "gx:*out of step*" }).Count
$sum.Add("GX stream desyncs logged (the game prints the first 8 per run): $gx")
$sw = $lines | Where-Object { $_ -like "vi:*" }
if ($sw.Count -ge 2) {
    $a = $sw | Select-Object -First 1; $b = $sw | Select-Object -Last 1
    if ($a -match "(\d+) retraces, (\d+) thread" ) { $r1 = [int64]$Matches[1]; $s1 = [int64]$Matches[2] }
    if ($b -match "(\d+) retraces, (\d+) thread" ) { $r2 = [int64]$Matches[1]; $s2 = [int64]$Matches[2] }
    if ($r2 -gt $r1) { $sum.Add(("Thread switches per retrace: {0:N0} (about {1:N0}/s at 60 Hz)" -f (($s2 - $s1) / ($r2 - $r1)), (($s2 - $s1) / ($r2 - $r1) * 60))) }
}
$bad = $lines | Where-Object { $_ -match "panick|error:|video disabled|Out of Memory" } | Select-Object -First 10
if ($bad) { $sum.Add("Errors in the log:"); $bad | ForEach-Object { $sum.Add("  $_") } }
if ($samples.Count -gt 0 -and $buf.Count -gt 0) {
    # audio seconds are numbered from the trace start, roughly the game's start: match each sample to the audio seconds before it
    $fg = @(); $bg = @()
    foreach ($smp in $samples) {
        $hi = [math]::Min([int]$smp.Seconds, $buf.Count); $lo = [math]::Max(0, $hi - $Interval)
        if ($hi -le $lo -or $smp.Seconds -lt 30) { continue }   # skip the boot and the intro
        $avg = ($buf[$lo..($hi - 1)] | Measure-Object -Average).Average
        $row = [pscustomobject]@{ Audio = $avg; Cpu = [double]$smp.CpuPct }
        if ($smp.Foreground -eq 1) { $fg += $row } else { $bg += $row }
    }
    foreach ($g in @(@("window in front", $fg), @("window NOT in front", $bg))) {
        if ($g[1].Count -gt 0) {
            $sum.Add(("After 30 s, {0}: {1} samples, audio buffers/s average {2:N0}, process CPU average {3:N0} %" -f $g[0], $g[1].Count, ($g[1] | Measure-Object Audio -Average).Average, ($g[1] | Measure-Object Cpu -Average).Average))
        }
    }
}
if ($samples.Count -gt 0) {
    $sum.Add(("Process CPU: average {0:N0} %, peak {1:N0} % (100 % = one core); working set peak {2} MB" -f `
        ($samples | Measure-Object CpuPct -Average).Average, ($samples | Measure-Object CpuPct -Maximum).Maximum, ($samples | Measure-Object WorkingSetMB -Maximum).Maximum))
}
$sum | Set-Content (Join-Path $out "summary.txt")

# ---- your notes ---------------------------------------------------------------------------------------------------
Write-Host ""
Write-Host "What did you hear or see, and when? (scene, rough time since launch; empty line to finish)"
$notes = New-Object System.Collections.Generic.List[string]
while ($true) { $n = Read-Host "note"; if (-not $n) { break }; $notes.Add($n) }
$notes | Set-Content (Join-Path $out "notes.txt")

$zip = Join-Path $Data "diagnostics\$name.zip"
Compress-Archive -Path (Join-Path $out "*") -DestinationPath $zip -Force
Write-Host ""
Get-Content (Join-Path $out "summary.txt") | ForEach-Object { Write-Host $_ }
Write-Host ""
Write-Host "Report: $zip"
