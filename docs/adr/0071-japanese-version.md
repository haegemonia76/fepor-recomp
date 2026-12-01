# 0071 Japanese version (GFEJ01)

Status: accepted (ticket #26, Japanese part; the American disc GFEE01 is ADR 0072)

Builds on ADR 0003 (version table), ADR 0024 (native backend), ADR 0033 (native cheats), ADR 0034 (mods).

## How the SDK functions are identified

By **address, per version**, not by pattern. `analysis` in the version row (`crates/core/data/<game id>.toml`) lists code ranges that are data and the HLE entries (`[[hle]] addr/name`) that replace guest functions by runtime implementations (`fepor_runtime::hle`, looked up by name). There is no symbol table and no byte-pattern matching. Only two functions are replaced (OSSaveContext, OSLoadContext) and two data ranges are excluded (the `.init` kernel string and the ROM copy / BSS clear tables), so a new region costs two address lookups: the functions were found by matching the EU bytes in the Japanese `main.dol`, with `fepor-recomp find` / `disasm`. All other guest code, SDK included, is recompiled as is.

## What differs from the EU disc (GFEP01)

Measured on the one image available: the fan-translated disc "Souen no Kiseki, T-En v0.1 by Shadowofchaos" (a Dolphin RVZ).

| | GFEP01 | GFEJ01 (T-En v0.1) |
| --- | --- | --- |
| game id (boot.bin) | `GFEP01`, "FIRE EMBLEM GC EU" | `GFEJ01`, "FIRE EMBLEM GC" |
| main.dol SHA-1 | `1cf18d42…24e9`, 2 819 232 bytes | `9ef55736…ba88`, 2 769 056 bytes |
| DOL entry, `.init` | `0x80003154`, `0x80003100` size `0x2500` | same |
| DOL `.text` | `0x800056a0` size `0x26b140` | `0x800056a0` size `0x25c400` |
| DOL bss | `0x802af6a0` size `0xcb394` | `0x802a3380` size `0xc6c8c` |
| fst.bin | 125 236 bytes, 4 795 files | 105 400 bytes, 4 005 files |
| Message files | `Mess/*.m` per language, `d_c01.m`… (857 files only on EU: the German, French, Italian, Spanish and English variants) | one set of `c01.m`… plus `progressive.m`; `Fonts/system.cms`, `ending/*.tpl` and `ending/RectFinale.bin` only here |
| TV format | PAL 50 Hz (`video_mode`: fourth letter `P`) | NTSC 59.94 Hz (`J` falls in the default arm, no new code) |
| memory card file | `MemoryCardA.EUR.raw` | `MemoryCardA.JAP.raw` (`insert_cards`, Dolphin's naming) |
| HLE addresses | `OSSaveContext`/`OSLoadContext` at the EU addresses | `0x80200350`, `0x802003d0` |
| native cheats (ADR 0033) | `cheats/GFEP01.toml` | none shipped |

The save files are not exchangeable: the game rejects EU saves (ADR 0003 update).

## Per-version data must not leak across versions

- Shipped native cheats and the character table are a table keyed by game id (`native::SHIPPED`); there is only a `GFEP01` row, so the Japanese game gets none of them. Tested (`eu_shipped_addresses_are_not_applied_to_the_japanese_game`). The JP addresses are **not** invented: they need the memory watcher (ADR 0048) on a Japanese run; until then the Cheats page is just empty for it. A user `<data>/cheats/GFEJ01.toml` works.
- Mods carry `game_id` and are ignored for another game (`mods.rs`), as do patch sets (`PatchError::WrongGame`). A mod for GFEP01 does nothing on GFEJ01.
- Save states and playtime are keyed by game id.
- Built-in analysis per version is merged under the user's config; the EU HLE addresses are not valid for JP (tested: no address is shared).

## The patched image

`version::check` compares the `main.dol` hash with the row. The T-En patch ships a main.dol that this table knows (`9ef55736…`). The retail Japanese disc's main.dol was **not available** and its hash is not in the table; it is not refused (ADR 0096): it runs with a not-verified warning and the GFEJ01 row's analysis, which is only correct if the DOL has the same layout. Decision proposed in the pull request: keep the table row naming the fan-translated disc as a known variant, and add the retail hash as a second row for `GFEJ01` once someone with the disc provides it. The table has one row per game id: `lookup` finds by id, and `check` compares one hash. A second hash for `GFEJ01` needs `check` to try every row of the id; that was not done without a second hash to test it.

## Checked

Headless, no audio, the T-En image (RVZ read directly, `prepare`, `fepor-game`): warning, logos, title, the difficulty menu, the prologue map and its dialogues, with frame dumps (scripted pad like the EU run). Compared against the EU run of the same script: see the pull request.

Not checked: audio (the DSP/AX code is the SDK's and is shared), saving and loading on a Japanese card made by the recomp, chapter 1 onwards from a fresh start, battles, the Japanese text and font (`Fonts/*.gcf`, `system.cms`) beyond what the dumps show, the SRAM language byte for the Japanese game (the language setting is the EU one), the retail disc. The American disc: ADR 0072.

## Validated disc image (2026-12-02)

The plain ISO `Fire Emblem - Souen no Kiseki.iso` (1 459 978 240 bytes, ID `GFEJ01`, GameCube magic `c2339f3d`) is the validated Japanese disc. It is the fan-translated T-En v0.1 image: its `main.dol` is the row of the table (`9ef55736…`, "verified", no warning), so the table does not change and the retail disc is still not covered (ticket #103). It was run with release 0.3.0 (`prepare`, then `fepor-game` headless without audio or card, scripted pad of the EU run): logos, the card question, the difficulty menu, the prologue map and its dialogues with the Japanese text and the Japanese button prompts, 59.9 game frames per second, no warning in the log. A plain ISO is read as well as the RVZ of the first check.
