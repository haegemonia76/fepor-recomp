<#
.SYNOPSIS
  Automatic Windows check of fepor-recomp: does the game open a window and render, and are gamepads (Steam
  Controller included) seen by SDL? Prints PASS / WARN / FAIL per check and writes one report.

.DESCRIPTION
  Starts `fepor-recomp.exe run` on an already prepared data folder, lets the game run for -Seconds, takes
  screenshots of its window, then reads the game log (`logs\fepor-game.log`) and decides:
    - the game did not stop early; exit code 40 means "no window surface / GPU" (the white-screen bug);
    - the log has the `video: <GPU> (<API>...)` line and no `video unavailable` / `surface refused` line
      (`surface refused` followed by a working game is a WARN: the Windows thread-check fallback was used);
    - SDL started (`input: SDL init failed` is a FAIL) and how many gamepads it saw (`input: gamepad found: <name>`);
    - the window screenshots are not one flat colour (a WARN: look at the PNGs, the start screens are mostly plain);
    - with -Controller: you are asked to press buttons until you close the game (or for -ControllerSeconds); the check passes when the game
      logged button presses (`FEPOR_TRACE=input`), and tells whether the pad's name contains "Steam".
  Nothing here needs you to play. Exit code 0 when no FAIL, 1 otherwise.

  Run it from the folder holding fepor-recomp.exe and fepor-game.exe (or pass -Exe), after `prepare`
  (windows-test.ps1 -Check does both and sends the report back).

.EXAMPLE
  .\windows-check.ps1 -Data C:\fepor-data
  .\windows-check.ps1 -Data C:\fepor-data -Controller          # plug the Steam Controller in first
  .\windows-check.ps1 -Data C:\fepor-data -Backend vulkan
#>
param(
    [string]$Data = "C:\fepor-data",
    [string]$Exe = (Join-Path $PSScriptRoot "fepor-recomp.exe"),
    # graphics API for this run: default (the program's own choice), vulkan, dx12
    [ValidateSet("default", "vulkan", "dx12")][string]$Backend = "default",
    # how long the game runs before the screenshots and the log are checked
    [int]$Seconds = 25,
    # also ask for button presses on a gamepad
    [switch]$Controller,
    # with -Controller: how long to wait for button presses; 0 = until you close the game
    [int]$ControllerSeconds = 0,
    [string]$Label = ""
)

$ErrorActionPreference = "Continue"
if (-not (Test-Path $Exe)) { throw "fepor-recomp.exe not found at $Exe (use -Exe)" }
if (-not (Test-Path (Join-Path $Data "prepared.json"))) { throw "No prepared game in $Data (run fepor-recomp.exe prepare first)" }
if (-not $Label) { $Label = $Backend }
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$name = "fepor-check-$Label-$stamp"
$out = Join-Path $Data "diagnostics\$name"
New-Item -ItemType Directory -Force -Path $out | Out-Null

$results = New-Object System.Collections.Generic.List[object]
function Add-Result([string]$Status, [string]$Check, [string]$Detail) {
    $results.Add([pscustomobject]@{ Status = $Status; Check = $Check; Detail = $Detail })
    $color = switch ($Status) { "PASS" { "Green" } "WARN" { "Yellow" } default { "Red" } }
    Write-Host ("[{0}] {1}: {2}" -f $Status, $Check, $Detail) -ForegroundColor $color
}

# ---- system description ---------------------------------------------------------------------------------------------
$sys = New-Object System.Collections.Generic.List[string]
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$sys.Add("Windows: $($os.Caption) $($os.Version) build $($os.BuildNumber)")
$sys.Add("CPU: $($cpu.Name)")
$sys.Add("RAM: $([math]::Round($os.TotalVisibleMemorySize / 1MB, 1)) GB")
foreach ($g in Get-CimInstance Win32_VideoController) { $sys.Add("GPU: $($g.Name), driver $($g.DriverVersion) ($($g.DriverDate))") }
# every HID game controller Windows sees: the Steam Controller shows up here even when the game does not see it
foreach ($d in Get-PnpDevice -Class HIDClass -PresentOnly -ErrorAction SilentlyContinue | Where-Object { $_.FriendlyName -match "game|controller|steam|xbox|gamepad|joystick" }) {
    $sys.Add("HID: $($d.FriendlyName) [$($d.Status)] $($d.InstanceId)")
}
$steam = Get-Process -Name "steam", "steamwebhelper" -ErrorAction SilentlyContinue
$sys.Add("Steam client running: " + $(if ($steam) { "yes (Steam Input may take over the controller)" } else { "no" }))
$sys.Add("Backend asked: $Backend; exe: $Exe; built: $((Get-Item $Exe).LastWriteTime)")
$sys | Set-Content (Join-Path $out "system.txt")

# ---- screenshots of the game window -----------------------------------------------------------------------------------
Add-Type -AssemblyName System.Drawing
Add-Type -Namespace Fepor -Name Native -MemberDefinition @"
[System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
public struct RECT { public int Left, Top, Right, Bottom; }
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr h, out RECT r);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool SetForegroundWindow(System.IntPtr h);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool PrintWindow(System.IntPtr h, System.IntPtr hdc, uint flags);
"@
[void][Fepor.Native]::SetProcessDPIAware()

# Returns the share of the dominant colour (1.0 = one flat colour), or $null when the window cannot be captured.
function Save-WindowShot([System.Diagnostics.Process]$Proc, [string]$Path) {
    $Proc.Refresh()
    $h = $Proc.MainWindowHandle
    if ($h -eq [System.IntPtr]::Zero) { return $null }
    [void][Fepor.Native]::SetForegroundWindow($h)
    Start-Sleep -Milliseconds 300
    $r = New-Object Fepor.Native+RECT
    if (-not [Fepor.Native]::GetWindowRect($h, [ref]$r)) { return $null }
    $w = $r.Right - $r.Left; $hgt = $r.Bottom - $r.Top
    if ($w -le 0 -or $hgt -le 0) { return $null }
    $bmp = New-Object System.Drawing.Bitmap $w, $hgt
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    # PrintWindow with PW_RENDERFULLCONTENT (2) asks the window manager for the window's own picture, so a console
    # or another window in front of the game does not end up in the capture; the screen copy is the fallback.
    $hdc = $g.GetHdc()
    $printed = [Fepor.Native]::PrintWindow($h, $hdc, 2)
    $g.ReleaseHdc($hdc)
    if (-not $printed) { $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size) }
    $g.Dispose()
    $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    $counts = @{}
    $n = 0
    for ($y = 0; $y -lt $hgt; $y += [math]::Max(1, [int]($hgt / 60))) {
        for ($x = 0; $x -lt $w; $x += [math]::Max(1, [int]($w / 80))) {
            $c = $bmp.GetPixel($x, $y)
            $k = ($c.R -shr 4) * 256 + ($c.G -shr 4) * 16 + ($c.B -shr 4)
            $counts[$k] = 1 + [int]$counts[$k]
            $n++
        }
    }
    $bmp.Dispose()
    return (($counts.Values | Measure-Object -Maximum).Maximum / $n)
}

# ---- run ------------------------------------------------------------------------------------------------------------
$env:FEPOR_TRACE = "input"
if ($Backend -eq "default") { Remove-Item Env:WGPU_BACKEND -ErrorAction SilentlyContinue } else { $env:WGPU_BACKEND = $Backend }
$logSrc = Join-Path $Data "logs\fepor-game.log"
Write-Host "Starting the game ($Label), checking after $Seconds s. Report folder: $out"
$started = Get-Date
$launcher = Start-Process -FilePath $Exe -ArgumentList @("run", "--data", $Data) -PassThru

$shots = @()
$game = $null
$earlyExit = $null
for ($t = 0; $t -lt $Seconds; $t++) {
    Start-Sleep -Seconds 1
    if ($launcher.HasExited) { $earlyExit = $launcher.ExitCode; break }
    if (-not $game -or $game.HasExited) { $game = Get-Process -Name "fepor-game" -ErrorAction SilentlyContinue | Select-Object -First 1 }
    # a shot at about 1/3 and 2/3 of the wait, and at the end
    if ($game -and ($t + 1) -in @([int]($Seconds / 3), [int]($Seconds * 2 / 3), $Seconds)) {
        $p = Join-Path $out ("window-{0:D2}s.png" -f ($t + 1))
        $dom = Save-WindowShot $game $p
        $shots += [pscustomobject]@{ File = $p; Dominant = $dom }
    }
}
if ($null -eq $earlyExit -and $launcher.HasExited) { $earlyExit = $launcher.ExitCode }

# ---- optional controller phase -----------------------------------------------------------------------------------------
# Runs until the player closes the game (F1 > Quit, or the window's close button), or for -ControllerSeconds when it
# is not 0. A clean exit (code 0) there is the expected end; any other code is a crash.
$controllerFrom = $null
$playerClosed = $false
$controllerSecs = 0
if ($Controller -and $null -eq $earlyExit) {
    $controllerFrom = (Get-Content $logSrc -ErrorAction SilentlyContinue | Measure-Object -Line).Lines
    Write-Host ""
    Write-Host "CONTROLLER TEST: press buttons (A, B, X, Y, the d-pad, both sticks, the triggers) on the controller now."
    if ($ControllerSeconds -gt 0) { Write-Host "Keep the game window in front. The check ends after $ControllerSeconds s." }
    else { Write-Host "Keep the game window in front. Play as long as you like, then close the game (F1 > Quit, or the window's close button) to get the result." }
    while ($ControllerSeconds -le 0 -or $controllerSecs -lt $ControllerSeconds) {
        Start-Sleep -Seconds 1
        $controllerSecs++
        if ($launcher.HasExited) {
            if ($launcher.ExitCode -eq 0) { $playerClosed = $true } else { $earlyExit = $launcher.ExitCode }
            break
        }
    }
}

# ---- stop the game and read the log ---------------------------------------------------------------------------------------
if ($null -eq $earlyExit -and -not $playerClosed) {
    Get-Process -Name "fepor-game", "fepor-recomp" -ErrorAction SilentlyContinue | Stop-Process -Force
}
Start-Sleep -Milliseconds 500
$log = Join-Path $out "fepor-game.log"
if (Test-Path $logSrc) { Copy-Item $logSrc $log } else { "" | Set-Content $log }
$lines = @(Get-Content $log)

Write-Host ""
# 1. the game stayed up
if ($null -ne $earlyExit) {
    if ($earlyExit -eq 40) { Add-Result "FAIL" "game running" "exit code 40: no window surface or GPU (see the video lines below)" }
    elseif ($controllerSecs -gt 0) { Add-Result "FAIL" "game running" "the game crashed with exit code $earlyExit after $($Seconds + $controllerSecs) s" }
    else { Add-Result "FAIL" "game running" "the game stopped by itself with exit code $earlyExit before $Seconds s" }
} elseif ($playerClosed) {
    Add-Result "PASS" "game running" "ran $($Seconds + $controllerSecs) s, closed by the player (exit code 0)"
} else {
    Add-Result "PASS" "game running" "still running after $Seconds s"
}

# 2. video
$videoLine = $lines | Where-Object { $_ -like "video: *(*" -and $_ -notlike "video: surface refused*" } | Select-Object -First 1
$refused = @($lines | Where-Object { $_ -like "video: surface refused*" })
$unavailable = @($lines | Where-Object { $_ -like "*video unavailable*" -or $_ -like "*video disabled*" })
if ($unavailable.Count -gt 0) { Add-Result "FAIL" "video" $unavailable[0] }
elseif (-not $videoLine) { Add-Result "FAIL" "video" "no 'video: <GPU> (<API>' line in the log" }
elseif ($refused.Count -gt 0) { Add-Result "WARN" "video" "works only through the thread-check fallback. $($refused[0]) | $videoLine" }
else { Add-Result "PASS" "video" $videoLine }

# 3. window contents
if ($shots.Count -eq 0) {
    Add-Result "WARN" "window contents" "no window captured (no window, or it was minimised)"
} else {
    $varied = @($shots | Where-Object { $null -ne $_.Dominant -and $_.Dominant -lt 0.995 })
    $detail = ($shots | ForEach-Object { "{0}: dominant colour {1:P1}" -f (Split-Path $_.File -Leaf), $_.Dominant }) -join "; "
    if ($varied.Count -gt 0) { Add-Result "PASS" "window contents" $detail }
    else { Add-Result "WARN" "window contents" "every capture is one flat colour (blank window?) - look at the PNGs. $detail" }
}

# 4. SDL and gamepads
$sdlFail = $lines | Where-Object { $_ -like "input: SDL * failed*" -or $_ -like "input: SDL event pump*" } | Select-Object -First 1
$pads = @($lines | Where-Object { $_ -like "input: gamepad found: *" -or $_ -like "input: gamepad connected: *" } | ForEach-Object { ($_ -split ": ", 3)[2] } | Sort-Object -Unique)
if ($sdlFail) { Add-Result "FAIL" "SDL gamepads" $sdlFail }
elseif ($pads.Count -eq 0) {
    $count = $lines | Where-Object { $_ -like "input: * gamepad(s) found at start" } | Select-Object -First 1
    if (-not $count) { Add-Result "WARN" "SDL gamepads" "no input line in the log (an older build?)" }
    elseif ($Controller) { Add-Result "FAIL" "SDL gamepads" "SDL started but saw no gamepad ($count). See system.txt for what Windows sees; Steam running? try with Steam closed, and with it open" }
    else { Add-Result "PASS" "SDL gamepads" "SDL started, no gamepad plugged in ($count)" }
} else {
    Add-Result "PASS" "SDL gamepads" ("seen: " + ($pads -join ", "))
}

# 5. button presses
if ($Controller) {
    $presses = @($lines | Select-Object -Skip ([int]$controllerFrom) | Where-Object { $_ -like "input: gamepad button * down" })
    $kinds = @($presses | Sort-Object -Unique)
    if ($kinds.Count -ge 4) { Add-Result "PASS" "controller buttons" ("$($presses.Count) presses, buttons: " + (($kinds | ForEach-Object { ($_ -split " ")[3] }) -join " ")) }
    elseif ($presses.Count -gt 0) { Add-Result "WARN" "controller buttons" "only $($kinds.Count) different button(s) pressed" }
    else { Add-Result "FAIL" "controller buttons" "no button press reached the game in $controllerSecs s" }
    # sticks and triggers: the game logs one line when an axis passes half travel (FEPOR_TRACE=input)
    $axisNames = @($lines | Select-Object -Skip ([int]$controllerFrom) | Where-Object { $_ -like "input: gamepad axis * on" } |
        ForEach-Object { (($_ -split " ")[3]) -replace '[+-]$', '' } | Sort-Object -Unique)
    $needed = @("leftx", "lefty", "rightx", "righty", "lefttrigger", "righttrigger")
    $missing = @($needed | Where-Object { $axisNames -notcontains $_ })
    if ($missing.Count -eq 0) { Add-Result "PASS" "controller sticks and triggers" "both sticks and both triggers reached half travel" }
    elseif ($axisNames.Count -gt 0) { Add-Result "WARN" "controller sticks and triggers" "seen: $($axisNames -join ' '); not moved far enough or not seen: $($missing -join ' ')" }
    else { Add-Result "WARN" "controller sticks and triggers" "no stick or trigger passed half travel (not moved far enough, or not seen by the game)" }
    $isSteam = @($pads | Where-Object { $_ -match "steam" })
    if ($pads.Count -gt 0) {
        if ($isSteam.Count -gt 0) { Add-Result "PASS" "Steam Controller" "seen by SDL as: $($isSteam -join ', ')" }
        else { Add-Result "WARN" "Steam Controller" "the pad SDL sees is not named Steam ($($pads -join ', ')): Steam Input is probably presenting it as an Xbox pad (fine if it works)" }
    }
}

# ---- report ---------------------------------------------------------------------------------------------------------------
$fails = @($results | Where-Object { $_.Status -eq "FAIL" }).Count
$warns = @($results | Where-Object { $_.Status -eq "WARN" }).Count
$sum = New-Object System.Collections.Generic.List[string]
$sum.Add("Check: $Label, started $started, exit code $(if ($null -ne $earlyExit) { $earlyExit } else { 'killed after the check' }), $fails FAIL, $warns WARN")
$results | ForEach-Object { $sum.Add(("[{0}] {1}: {2}" -f $_.Status, $_.Check, $_.Detail)) }
$sum.Add("")
$sum.Add("Log lines about video and input:")
$lines | Where-Object { $_ -match "^(video|input|error|gx:)" -or $_ -match "panick|Out of Memory" } | Where-Object { $_ -notlike "input: gamepad button*" -and $_ -notlike "input: gamepad axis*" } | Select-Object -First 40 | ForEach-Object { $sum.Add("  $_") }
$sum | Set-Content (Join-Path $out "summary.txt")

$zip = Join-Path $Data "diagnostics\$name.zip"
Compress-Archive -Path (Join-Path $out "*") -DestinationPath $zip -Force
Write-Host ""
Write-Host "Result: $fails FAIL, $warns WARN. Report: $zip"
if ($fails -gt 0) { exit 1 } else { exit 0 }
