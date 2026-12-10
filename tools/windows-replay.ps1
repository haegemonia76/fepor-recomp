<#
.SYNOPSIS
  Windows: plays a recorded pad file back (FEPOR_PAD_REPLAY, see tools/README.md) with the audio trace on, takes
  screenshots of the game window at the given seconds, and copies the game log next to them.

.EXAMPLE
  .\windows-replay.ps1 -Data C:\fepor-data -Pad acte1.pad -Seconds 600
  .\windows-replay.ps1 -Data C:\fepor-data -Pad acte1.pad -Seconds 80 -Shots 55,60,65,70
  (start it in the user's desktop session: a program started from an SSH session has no window)
#>
param(
    [string]$Data = "C:\fepor-data",
    [string]$Exe = (Join-Path $PSScriptRoot "fepor-recomp.exe"),
    [Parameter(Mandatory)][string]$Pad,
    [int]$Seconds = 600,
    [int[]]$Shots = @(),
    [string]$Trace = "audio",
    [string]$Out = (Join-Path $Data ("replay-" + (Get-Date -Format "yyyyMMdd-HHmmss")))
)
$ErrorActionPreference = "Continue"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
Add-Type -AssemblyName System.Drawing
Add-Type -Namespace Fepor -Name Native -MemberDefinition @"
[System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
public struct RECT { public int Left, Top, Right, Bottom; }
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr h, out RECT r);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool PrintWindow(System.IntPtr h, System.IntPtr hdc, uint flags);
"@
[void][Fepor.Native]::SetProcessDPIAware()
function Save-Shot($proc, $path) {
    $proc.Refresh(); $h = $proc.MainWindowHandle
    if ($h -eq [System.IntPtr]::Zero) { return }
    $r = New-Object Fepor.Native+RECT
    [void][Fepor.Native]::GetWindowRect($h, [ref]$r)
    $bmp = New-Object System.Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
    $g = [System.Drawing.Graphics]::FromImage($bmp); $hdc = $g.GetHdc()
    [void][Fepor.Native]::PrintWindow($h, $hdc, 2); $g.ReleaseHdc($hdc); $g.Dispose()
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
}
$log = Join-Path $Data "logs\fepor-game.log"
Remove-Item $log -ErrorAction SilentlyContinue
$env:FEPOR_TRACE = $Trace
$env:FEPOR_PAD_REPLAY = (Resolve-Path $Pad).Path
$p = Start-Process $Exe -ArgumentList "run", "--data", $Data -PassThru
$game = $null
$t0 = Get-Date
foreach ($s in ($Shots | Sort-Object)) {
    $wait = $s - ((Get-Date) - $t0).TotalSeconds
    if ($wait -gt 0) { Start-Sleep -Milliseconds ([int]($wait * 1000)) }
    if (-not $game -or $game.HasExited) { $game = Get-Process fepor-game -ErrorAction SilentlyContinue | Select-Object -First 1 }
    if ($game) { Save-Shot $game (Join-Path $Out ("shot-{0:D4}s.png" -f $s)) }
}
$wait = $Seconds - ((Get-Date) - $t0).TotalSeconds
if ($wait -gt 0) { Start-Sleep -Milliseconds ([int]($wait * 1000)) }
Get-Process fepor* -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep 1
Copy-Item $log $Out -ErrorAction SilentlyContinue
Write-Host "Replay report: $Out"
