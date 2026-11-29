<#
.SYNOPSIS
  One command for a Windows test run: installs from the folder this script sits in, prepares the game, plays,
  then puts every log and report back in that folder.

.DESCRIPTION
  The folder holding this script (the "origin", e.g. a mounted share) must contain:
    - fepor-recomp-<version>-windows-x64.zip   (the program)
    - the disc image (.iso, .rvz or .gcz)
    - windows-diagnostic.ps1
  Everything runs from a work folder named `fepor-test` created in the folder you start the script from (the
  current folder; nothing goes to the Desktop): the program is extracted in
  `app`, the prepared game, saves and settings live in `data` and are kept between runs (the disc is only read
  from the origin by `prepare`, never copied). When you close the game, the logs and the diagnostic report are
  zipped and copied to `<origin>\resultats-<date-time>.zip`.

.EXAMPLE
  powershell -ep bypass -f Z:\fepor-test\windows-test.ps1
  powershell -ep bypass -f Z:\fepor-test\windows-test.ps1 -Backends default,vulkan,dx12
#>
param(
    # graphics APIs to test, one play session each: default, vulkan, dx12
    [string[]]$Backends = @("default"),
    # stop each session after this many seconds (0 = until you close the game)
    [int]$MaxSeconds = 0,
    # V-Sync for these sessions: default (the game's setting), on, off
    [ValidateSet("default", "on", "off")][string]$Vsync = "default",
    # disc image; default: the first .iso/.rvz/.gcz next to this script
    [string]$Disc = "",
    # prepare again even if the game is already prepared
    [switch]$ForcePrepare,
    # run the automatic checks (windows-check.ps1: window opens and renders, SDL and gamepads) instead of a play session
    [switch]$Check,
    # with -Check: also ask for button presses on a plugged-in gamepad (Steam Controller test)
    [switch]$Controller,
    # default: a fepor-test folder in the current folder (the .bat launchers start from their own folder)
    [string]$Work = (Join-Path (Get-Location).ProviderPath "fepor-test")
)

$ErrorActionPreference = "Stop"
# `powershell -File script.ps1 -Backends a,b` hands over the single string "a,b": split it
$Backends = @($Backends | ForEach-Object { $_ -split "," } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$origin = $PSScriptRoot
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$started = Get-Date
$app = Join-Path $Work "app"
$data = Join-Path $Work "data"
$runLog = Join-Path $Work "windows-test-$stamp.log"
$prepareLog = Join-Path $Work "prepare-$stamp.log"
New-Item -ItemType Directory -Force -Path $Work | Out-Null
Start-Transcript -Path $runLog | Out-Null

$failed = $null
try {
    # ---- what is in the origin ---------------------------------------------------------------------------------
    $zip = Get-ChildItem $origin -Filter "fepor-recomp-*-windows-x64.zip" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $zip) { throw "No fepor-recomp-*-windows-x64.zip in $origin" }
    if (-not $Disc) {
        $d = Get-ChildItem $origin -File | Where-Object { $_.Extension -in ".iso", ".rvz", ".gcz", ".gcm" } | Select-Object -First 1
        if (-not $d) { throw "No disc image (.iso/.rvz/.gcz) in $origin (use -Disc)" }
        $Disc = $d.FullName
    }
    $diag = Join-Path $origin $(if ($Check) { "windows-check.ps1" } else { "windows-diagnostic.ps1" })
    if (-not (Test-Path $diag)) { throw "$(Split-Path $diag -Leaf) not found in $origin" }
    Write-Host "Origin: $origin"
    Write-Host "Work folder: $Work"
    Write-Host "Program: $($zip.Name); disc: $Disc"

    # ---- install the program (always refreshed; the data folder is not touched) -----------------------------------
    Get-Process -Name "fepor-game", "fepor-recomp" -ErrorAction SilentlyContinue | Stop-Process -Force
    if (Test-Path $app) { Remove-Item $app -Recurse -Force }
    Expand-Archive -Path $zip.FullName -DestinationPath $app -Force
    $exe = Join-Path $app "fepor-recomp.exe"
    if (-not (Test-Path $exe)) { throw "fepor-recomp.exe is not in the archive" }
    Write-Host "Installed in $app"

    # ---- prepare -----------------------------------------------------------------------------------------------
    if ($ForcePrepare -or -not (Test-Path (Join-Path $data "prepared.json"))) {
        Write-Host "Preparing the game from the disc (about a minute)..."
        # prepare writes its log lines on stderr: with "Stop", Windows PowerShell 5.1 would turn the first into an error
        $ErrorActionPreference = "Continue"
        & $exe prepare --game $Disc --data $data 2>&1 | ForEach-Object {
            $line = "$_"
            Add-Content -Path $prepareLog -Value $line
            if ($line -match "^progress ([\d.]+) (.*)") {
                Write-Progress -Activity "Preparing the game" -Status $Matches[2] -PercentComplete ([double]$Matches[1] * 100)
            } else { Write-Host $line }
        }
        $code = $LASTEXITCODE
        $ErrorActionPreference = "Stop"
        Write-Progress -Activity "Preparing the game" -Completed
        if ($code -ne 0 -or -not (Test-Path (Join-Path $data "prepared.json"))) { throw "prepare failed (exit code $code); see $prepareLog" }
        Write-Host "Game prepared."
    } else {
        Write-Host "Game already prepared in $data (use -ForcePrepare to redo it)."
    }

    # ---- play, once per backend ------------------------------------------------------------------------------------
    foreach ($b in $Backends) {
        Write-Host ""
        if ($Check) {
            Write-Host "=== Automatic check: $b ==="
            $checkArgs = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $diag, "-Data", $data, "-Exe", $exe, "-Backend", $b, "-Label", $b)
            if ($Controller) { $checkArgs += "-Controller" }
            & powershell @checkArgs
            if ($LASTEXITCODE -ne 0) { $script:checkFailed = $true }
            continue
        }
        Write-Host "=== Session: $b ==="
        Write-Host "The game opens now. Play, then close it (F1 > Quit, or the window's close button)."
        & powershell -NoProfile -ExecutionPolicy Bypass -File $diag -Data $data -Exe $exe -Backend $b -Label $b -Vsync $Vsync -MaxSeconds $MaxSeconds
    }
} catch {
    $failed = $_
    Write-Host ""
    Write-Host "FAILED: $($_.Exception.Message)" -ForegroundColor Red
} finally {
    # ---- send everything back to the origin -----------------------------------------------------------------------
    # Gathered and zipped locally, then copied as ONE file: copying folders recursively onto a network share failed
    # ("could not find a part of the path") in testing.
    Stop-Transcript | Out-Null
    $stage = Join-Path $Work "resultats-$stamp"
    $zipOut = Join-Path $Work "resultats-$stamp.zip"
    try {
        New-Item -ItemType Directory -Force -Path $stage | Out-Null
        Copy-Item $runLog $stage -ErrorAction SilentlyContinue
        if (Test-Path $prepareLog) { Copy-Item $prepareLog $stage }
        $logs = Join-Path $data "logs"
        if (Test-Path $logs) { Copy-Item $logs (Join-Path $stage "logs") -Recurse -Force }
        foreach ($f in "settings.toml", "input.toml", "prepared.json") {
            $p = Join-Path $data $f
            if (Test-Path $p) { Copy-Item $p $stage }
        }
        $dd = Join-Path $data "diagnostics"
        if (Test-Path $dd) {
            # this run's reports only (the folders; the zips inside them are the same content)
            Get-ChildItem $dd -Directory | Where-Object { $_.LastWriteTime -ge $started } | ForEach-Object {
                Copy-Item $_.FullName (Join-Path $stage $_.Name) -Recurse -Force
            }
        }
        Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zipOut -Force
        Write-Host ""
        Write-Host "Results: $zipOut"
        Copy-Item $zipOut (Join-Path $origin (Split-Path $zipOut -Leaf)) -Force
        Write-Host "Copied to the origin: $(Join-Path $origin (Split-Path $zipOut -Leaf))"
    } catch {
        Write-Host "Could not copy the results to the origin: $($_.Exception.Message)" -ForegroundColor Yellow
        Write-Host "They are in $zipOut"
    }
}
if ($failed -or $checkFailed) { exit 1 }
