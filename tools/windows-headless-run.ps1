<#
.SYNOPSIS
  Run fepor-game.exe headless on a prepared Windows data folder with the traces on, dump frames and audio,
  and collect everything in one folder: for checking a build from a remote shell (ssh), without a desktop.

.DESCRIPTION
  Starts `fepor-game.exe --data <Data>` with FEPOR_HEADLESS=1, FEPOR_PAD (the button script), FEPOR_DUMP_FRAMES,
  FEPOR_DUMP_AUDIO and FEPOR_TRACE, lets it run for -Seconds, kills it, and leaves in <Out>\<Label>\:
  game.log (stdout+stderr), fepor-game.log (the game's own log), frames\*.png, audio.wav, system.txt
  (OS, GPU, CPU), summary.txt (counts of the warnings that matter). Nothing is written outside <Out>, <Data>\logs.

.EXAMPLE
  .\windows-headless-run.ps1 -Data C:\fepor-test\data -Out C:\fepor-test\runs -Label base -Seconds 100
  .\windows-headless-run.ps1 -Label wide -Env "FEPOR_ASPECT=wide:21:9;FEPOR_FPS_MULT=3"
#>
param(
    [string]$Data = "C:\fepor-test\data",
    [string]$Exe = "C:\fepor-test\app\fepor-game.exe",
    [string]$Out = "C:\fepor-test\runs",
    [string]$Label = "run",
    [int]$Seconds = 100,
    # button script, FEPOR_PAD syntax; default: through the warning, the title, the card question and the
    # difficulty into the prologue (its movie is skipped with START), as tools/regress.py's NEW_GAME
    [string]$Pad = "A@400+8,START@1000+8,START@1400+8,A@1800+6,LEFT@2000+6,A@2100+6,A@2500+6,START@3000+6,START@3600+6",
    [string]$Trace = "wide,stall,vi,audio",
    [int]$DumpEvery = 20,
    # extra environment, "KEY=value;KEY=value" (a hashtable cannot be passed through -File)
    [string]$Env = ""
)
$ErrorActionPreference = "Continue"
$dir = Join-Path $Out $Label
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $dir "frames") | Out-Null

$vars = @{
    FEPOR_HEADLESS = "1"; FEPOR_NO_AUDIO = "1"; FEPOR_MEMCARD_A = "none"
    FEPOR_PAD = $Pad; FEPOR_TRACE = $Trace
    FEPOR_DUMP_FRAMES = (Join-Path $dir "frames"); FEPOR_DUMP_EVERY = "$DumpEvery"
    FEPOR_DUMP_AUDIO = (Join-Path $dir "audio.wav")
}
foreach ($kv in ($Env -split ";" | Where-Object { $_ })) { $k, $v = $kv -split "=", 2; $vars[$k] = $v }
foreach ($k in $vars.Keys) { Set-Item -Path "Env:$k" -Value $vars[$k] }

# what the machine is
$gpu = (Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name) driver $($_.DriverVersion)" }) -join "; "
@(
    "date: $(Get-Date -Format s)", "os: $((Get-CimInstance Win32_OperatingSystem).Caption) $([Environment]::OSVersion.Version)",
    "cpu: $((Get-CimInstance Win32_Processor).Name)", "gpu: $gpu",
    "exe: $Exe ($((Get-Item $Exe).Length) bytes, $((Get-Item $Exe).LastWriteTime))",
    "env: " + (($vars.GetEnumerator() | Where-Object { $_.Key -notmatch "PAD" } | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join " ")
) | Set-Content (Join-Path $dir "system.txt")

$log = Join-Path $dir "game.log"
$p = Start-Process -FilePath $Exe -ArgumentList @("--data", $Data) -PassThru -NoNewWindow `
    -RedirectStandardOutput "$log.out" -RedirectStandardError $log
$exited = $p.WaitForExit($Seconds * 1000)
if (-not $exited) { Stop-Process -Id $p.Id -Force; $p.WaitForExit(5000) | Out-Null }
$code = if ($exited) { $p.ExitCode } else { "killed after ${Seconds}s" }
Get-Content "$log.out" -ErrorAction SilentlyContinue | Add-Content $log
Remove-Item "$log.out" -ErrorAction SilentlyContinue
Copy-Item (Join-Path $Data "logs\fepor-game.log") (Join-Path $dir "fepor-game.log") -ErrorAction SilentlyContinue

$text = Get-Content $log -Raw -ErrorAction SilentlyContinue
$count = { param($re) ([regex]::Matches($text, $re)).Count }
$frames = (Get-ChildItem (Join-Path $dir "frames") -Filter *.png -ErrorAction SilentlyContinue | Measure-Object).Count
@(
    "exit: $code", "frames dumped: $frames",
    "video line: " + (([regex]::Match($text, "video: [^\r\n]*(Vulkan|Dx12|DX12|Metal|Gl)[^\r\n]*")).Value),
    "gx out of step: " + (& $count "is not valid here"),
    "gx display list at 0 (reported once): " + (& $count "display list at address 0"),
    "panics: " + (& $count "panicked"),
    "validation errors: " + (& $count "(?i)validation error"),
    "audio underruns: " + (& $count "audio: underrun"),
    "stall lines: " + (& $count "(?m)^stall:")
) | Set-Content (Join-Path $dir "summary.txt")
Get-Content (Join-Path $dir "summary.txt")
