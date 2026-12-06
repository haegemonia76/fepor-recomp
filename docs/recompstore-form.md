# RecompStore form: fepor-recomp

Values to paste into the project's change form. Images are not changed.

## Name

```
FEPoR Recomp
```

## One-line summary (max 160)

```
A native PC port of Fire Emblem: Path of Radiance for GameCube, built from your own disc image.
```

## Description (max 8000)

```
The game's code is statically recompiled from your own disc. The launcher runs a setup step that analyses the game and copies its files next to your saves, which takes a few seconds.

A disc that isn't in the list of known versions still runs, with a warning.

The European release is the most tested version. The Linux x64 and Windows x64 builds have been run; the macOS and arm64 builds have not been tested yet.
```

## What's in it (max 1200, one per line)

```
Internal resolution up to 4x, or AMD FSR 1 upscaling
Real widescreen: 16:9, 21:9 or fitted to the window (menus stay at 4:3)
In-between frames (up to 8x) for smoother motion, game speed unchanged
CRT scanlines and colour filters
Fast-forward, slow motion, save states and rewind
Built-in cheats with a character stat table, plus Gecko and Action Replay codes from Dolphin
Mod manager for replacement files and memory patches
Text extraction and rebuild for translations
Full controller and keyboard remapping, per-controller profiles, hot-plug, rumble
Choice of GameCube, Xbox, Nintendo or PlayStation button icons
Text in English, German, French, Spanish or Italian
Dolphin-compatible memory card saves (.gci and .raw) with automatic backups
Screenshots and video recording
Playtime, Discord status and a one-click anonymised bug report
```

## Around the web (max 5000)

Leave empty (unchanged).

## What players need (max 200)

```
Your own copy of Fire Emblem: Path of Radiance for the GameCube, as an .iso, .rvz or .gcz image or an extracted folder. European (GFEP01), American (GFEE01) and Japanese (GFEJ01) releases are supported.
```

If the field refuses it (about 205 characters), drop "or an extracted folder".

## Credits (max 1000)

Unchanged:

```
Recompilation, runtime, tools and port: haegemonia76 (this project, GPL-2.0).
Built on: Cranelift (native code generation), wgpu (graphics), SDL3 (audio and controllers), winit (windows), egui (settings overlay), and the ppc750cl crate (instruction decoding).
References: Dolphin's source and documentation for the GameCube hardware behaviour (graphics command stream, memory cards, audio DSP, floating-point estimates); Unicorn and QEMU as oracles for the instruction tests.
Fire Emblem: Path of Radiance is © Nintendo / Intelligent Systems. This project is not affiliated with them and contains none of their data.
```

## Tags (max 8, comma separated)

```
Controller, Upscaling, High FPS, Widescreen, Cheats, Mods, Save States
```

## Setup steps

Leave empty. The launcher runs the setup by itself.

## How To Report Bugs (URL)

```
https://github.com/haegemonia76/fepor-recomp/issues
```

Assumed GitHub mirror URL (the repo does not state it). Check it opens, and that Issues are enabled on the mirror; otherwise leave the field empty.

## Project Status

`Active` (unchanged).

## Status Note (max 200)

```
In Development
```

Alternative: `Version 0.2.1. macOS and arm64 still need testing.`
