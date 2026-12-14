# fepor-recomp

Static recompilation of *Fire Emblem: Path of Radiance* (GameCube, EU build `GFEP01`) into a native desktop program (Linux, Windows, macOS; x64 and arm64). The user supplies their own disc image; this repo ships only tooling and runtime, never Nintendo-derived content.

## Glossary

- **Guest**: the original GameCube software and hardware model (Gekko PPC, Flipper GPU, DSP). **Host**: the machine running the recomp.
- **Disc image**: user-supplied ISO/GCM, RVZ or GCZ (or extracted folder). Read through an abstract reader (`crates/core/src/image.rs`) so more formats can be added.
- **DOL**: `main.dol`, the single executable of the game. No `.rel` modules exist, so all guest code is at fixed addresses.
- **FST**: the disc file system table.
- **Lifter**: Rust component turning Gekko instructions into C++ (`crates/ppc-lift`).
- **Patch set**: `(address, bytes)` writes over guest RAM owned by one source (cheat, mod), enabled/reverted as a unit by `PatchEngine`, which also runs the once-per-frame hook (ADR 0025). Data only: recompiled code cannot be patched.
- **Mod**: folder `<data>/mods/<id>/` with `mod.toml`, replacement `files/` and `[[patch]]` memory patches; priority order and enabled state in `mods/mods.toml`; applied at the next start. File replacement is `ModdedDisc`: replaced files appended after the image end, FST rewritten (ADR 0034). Never contains Nintendo content.
- **Cheat**: a native cheat (below) or a Gecko / Action Replay code of a Dolphin game INI, run as a continuous patch set with source `cheat:<name>` by `CheatRunner`; only plain data writes are supported (ADR 0032). Enabled ones are saved in `<data>/cheats.toml`.
- **Native cheat**: a named cheat of one game ID written as TOML (`address`/`size`/`value` writes, optional `when` condition, `continuous`, `kind` = `hold` (held, reverted when turned off) / `add` / `set` (typed on the Cheats page, applied once by Apply, never reverted)), shipped in `crates/core/cheats/<game id>.toml` (addresses and values only) and extendable in `<data>/cheats/<game id>.toml`; listed on the same Cheats page and run by the same `CheatRunner` as the Gecko codes (ADR 0033).
- **Character table**: `[character]` of the cheat TOML: where the unit the game displays is (`0x8033B12C` in GFEP01) and, per stat, the *Base* (person record, the only part the Cheats page writes), *Class* (job record), *Other* (unit gains) and the cap; the page types a new Base and previews the total the sheet will show; also Wt, the class' Mv and the five item-use bytes; person and class names come from the player's own message file, never shipped (ADR 0033, `fepor_core::character`).
- **Overlay group / page / section**: the settings overlay is two levels of tabs (ADR 0020, ticket #70): seven *groups* on one line (Display, Sound, Controls, Saved data, Extras, Help, Quit), the *pages* of the chosen group as pills under them (Display: Video, Speed, Capture; Controls: Controls, Language; Saved data: Memory card, Save states; Extras: Mods, Cheats, Memory), and on a page collapsible *sections* whose open/closed state is kept in `[overlay.sections]` of `settings.toml`. `FEPOR_OVERLAY` names a page.
- **Memory watcher**: developer page of the overlay to read, write, watch and search guest RAM and export an address as a cheat entry or Gecko line (ADR 0048). The overlay never touches RAM: requests and copies pass through `memwatch::Link`, served in the per-frame hook.
- **Generated code**: C++ emitted by the lifter, grouped into configurable compilation units. Always regenerated locally, never committed.
- **Runtime**: hand-written C++ in `runtime/` (os, dvd, gx, ax, input, ui) that the generated code links against.
- **Context**: the guest CPU state struct (`runtime/include/fepor/ppc.h`). Generated functions copy registers into locals with `in()` and back with `out()` (ADR 0009).
- **Dispatch table**: runtime map from guest address to host function, used for indirect calls (`bctr`, `bctrl`, callbacks, vtables) that static analysis cannot resolve. A miss is an explicit error with the address logged.
- **HLE**: high-level emulation. Guest SDK functions (OS, DVD, PAD, CARD, AX, VI) replaced by native C++.
- **LLE**: low-level emulation. Used only for the GX FIFO: guest code writes to the write-gather pipe and the runtime parses the CP/XF/BP command stream.
- **GX backend**: renderer built on SDL_GPU consuming the parsed FIFO. Renders into a resizable virtual EFB.
- **EFB peek window**: the guest's `GXPeekZ` / `GXPeekARGB` / pokes at `0xC8000000 | x<<2 | y<<12 | type<<22` (type 0 colour, 1 depth), answered by `Hw` from the video backend's EFB (`Sink::peek_efb`; far Z when it cannot), pokes dropped, every odd access logged once instead of fatal. The game uses it for the sun's lens-flare occlusion test (ADR 0078, ticket #78).
- **Window focus gate**: while the game window has no focus, keyboard, mouse, gamepad, overlay and hotkeys are ignored (the guest sees a neutral pad), default on, `input.ignore_when_unfocused` in `settings.toml` and a checkbox on the Controls page. One shared flag pair (`fepor_input::Focus`); on loss everything held is released, on regain an input already held waits for its release before it counts; no window (headless) means no gating; the game does not pause and playtime still counts (ADR 0075, ticket #75).
- **Virtual pad**: GameCube controller abstraction fed by the input layer (remapping, glyph sets Xbox/Nintendo/PlayStation). Gamepads are hot-pluggable; each model has a **profile** (bindings and glyph set keyed by SDL GUID in `input.toml`), and the pad plugged in or pressed last feeds port 1 together with the keyboard (single-player game, port 1 only; ADR 0038).
- **Rumble**: the guest's motor command (`0x40` pad command, motor byte 1 = on, 0 or 2 = off) decoded by the SI emulation (`fepor_runtime::si::motor`, one atomic) and played on the pad that plays the game by the gamepad thread through a `Backend` trait (SDL `set_rumble` in the game, a recording fake in tests): re-sent every 200 ms while on, stopped by the guest, at focus loss, with the overlay open, at unplug and at exit. The game gates it itself with its option "Rumble Feature" (bit 1 of `0x8033a7a6`; EU). GameCube rumble is on or off: the strength is a per-profile setting (ADR 0085, ticket #85).
- **Gamepad buttons list / guided setup**: the Controls page's list of the twenty GameCube buttons with the pad input that does each (A listens for the next input, X clears, Back or 10 s gives up), and the guided setup that asks for them in turn on its own panel (Back skips, Guide goes back, Guide held stops) and ends on a summary; made to work with the pad alone (ADR 0098).
- **Controller tuning**: the per-profile finer settings `Profile.tuning` (`[profiles.<guid>.tuning]`): dead zone of each stick, trigger click point (0.85), stick gate shape (square = as before, circle, octagon), rumble on/off and strength; defaults reproduce the earlier behaviour and nothing is written until changed (ADR 0085).
- **Render filters**: post-process of the presented image only (scanlines, gamma, saturation/contrast/brightness, screen mask); `[video.filters]` in `settings.toml`, Video page of the overlay, never applied to the EFB or the overlay (ADR 0039).
- **FSR**: AMD FidelityFX Super Resolution 1 (EASU upscale, RCAS sharpening) in the presentation pass, before the render filters and never on the overlay; `[video.fsr]` in `settings.toml`, Video page of the overlay; while on it chooses the internal resolution from a quality preset (ADR 0042).
- **Widescreen picture**: a presented picture wider than the guest's 4:3, made by the renderer (Video page "Widescreen 16:9", "Widescreen 21:9", "Auto (window)", `FEPOR_ASPECT=wide:16:9|wide:21:9|auto`; the "Stretched" shapes keep stretching the 4:3 picture). The host EFB gets **pad** extra columns on each side of the guest's 640 (all guest coordinates move by pad); every draw is classified from the XF projection type (`RenderState::perspective`), viewport, scissor and vertices: a **Scene** (perspective over the whole picture) has its projection widened in x, a **Fill** (flat orthographic layer from edge to edge: fade, wipe, bar) is stretched over the whole width, a **Backdrop** (textured edge-to-edge image) is stretched with its texture continued past its edges (blended only: edge column repeated; opaque pictures and movies stay at 4:3 with black pillars), everything else (**UI**: HUD, menus, text, portraits) stays at its 4:3 place, clipped to it. A per-scene fallback ("Stretch this scene", not saved) stretches the 4:3 picture instead. `FEPOR_TRACE=wide` prints the classification (ADR 0087, ticket #87).
- **Fiber**: host stack backing one guest `OSThread`; switched by the cooperative deterministic scheduler. A fiber is not saved: a **save state** rebuilds it from the guest's own stack (ADR 0035).
- **Save state**: the whole machine (RAM, ARAM, hardware, GX and the video backend's EFB, threads as `Context`s, memory cards) as one byte string, taken and loaded at a poll point; kept in slots under `<data>/states/<game id>-v<version>`, and as a **rewind buffer** (a state every second, older ones as compressed differences).
- **Resume variant**: a second compilation of a guest function that enters at a call return address or a loop head instead of at its start (`Jit::resume_entry`): how a loaded thread's host frames are rebuilt.
- **Start / Origin**: a function start found by analysis and why (`Entry`, `Config`, `Call`, `TailCall`, `DataPointer`, `AddressLoad`, `Gap`). Untrusted origins are rejected when preceding code runs straight into them (mid-function labels).
- **Data folder**: the single directory (`--data`, `RECOMPLAUNCHER_DATA`) where generated code, the build, saves, config, cache and logs live (ADR 0010).
- **Playtime**: seconds the guest ran with the overlay closed, per game id, in `<data>/playtime.toml` (ADR 0045). **Presence**: opt-in Discord rich presence over local IPC (ADR 0045).
- **Prepare**: the setup step (`fepor-recomp prepare`) that builds the game from the player's copy; **profile**: `packaging/recomplauncher.json`, the RecompLauncher integration file.
- **Config**: shared TOML file read by CLI and GUI (disc path, output dir, function/jump-table overrides, runtime options).
- **Guest clock**: real time scaled by the game speed (`crates/runtime/src/clock.rs`, ADR 0036). The time base, the retrace, the audio DMA and the sample counter all read it, so fast-forward and slow motion change the speed of the whole machine, not just the pacing of the frames.
- **Trace**: opt-in (`FEPOR_TRACE`) log of guest calls, hardware register writes and GX commands, comparable with Dolphin.
- **Message file**: `Mess/*.m` on the disc, the game's text (names, dialogue, menus) per chapter and language. `text-extract` / `text-build` convert it to an editable form and to a mod file (ADR 0040).
- **Version table**: `crates/core/src/version.rs`, one row per known `main.dol` (game id, SHA-1, built-in analysis config with the HLE addresses and data ranges of that version; no byte patterns). Rows: GFEP01 (EU), GFEJ01 (the fan-translated JP disc) and GFEE01 (US, ADR 0072). Anything keyed by an address is keyed by game id (shipped cheats, mods, patch sets); the TV format and the memory card region follow the game id's fourth letter; only the EU disc follows the text language setting. `version::check` returns a `Check` (Verified, HashNotInTable, UnknownGame) and never refuses (ADR 0096): an unverified build runs with the alert "This build is not a verified version and may not work" in the CLI, launcher, game (log, notice, Help page) and bug report, and without the shipped native cheats and character table.

## Layout (planned)

```
crates/core      disc reading, DOL/FST parsing, analysis, config
crates/ppc-lift  Gekko decode (ppc750cl) + C++ emission
crates/cli       fepor-recomp subcommands: extract, analyze, generate (build, run later)
crates/gui       egui front-end over core
runtime/         C++/cmake runtime
docs/adr/        decisions
```

## Milestones

1. DOL/FST extraction, Gekko disassembly, generated C++ that compiles; instruction tests.
2. Minimal runtime boots (OS init, memory, VI retrace, black screen).
3. GX: FIFO, TEV, Nintendo logo.
4. DVD HLE, title menu (user's "milestone 1").
5. Audio (AX HLE) and input with remapping.
6. Extras (high fps, resolution) and first playable stage.
