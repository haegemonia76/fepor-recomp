# 0072 American version (GFEE01)

Status: accepted (ticket #26, American part; closed: the three versions are validated, see the README)

Builds on ADR 0003 (version table), ADR 0071 (Japanese version, how the SDK functions are identified), ADR 0024, ADR 0033.

## Source

The American disc as a Dolphin RVZ (`Fire Emblem - Path of Radiance (USA).rvz`, 1.1 GB, game id `GFEE01`, "FIRE EMBLEM GC US"). The repo's disc readers open the RVZ directly (`ls`, `extract`, `prepare` and `fepor-game` all worked on it; no unzip of the image inside the tool, the zip around it was unzipped by hand).

## Table row

| | GFEE01 |
| --- | --- |
| main.dol SHA-1 | `9d00d7d4…8851`, 2 776 512 bytes |
| DOL entry, `.init` | `0x80003154`, `0x80003100` size `0x2500` (as EU) |
| DOL `.text` | `0x800056a0` size `0x2623e0` |
| DOL bss | `0x802a51c0` size `0xc7374` |
| files | 4 077 (EU 4 795, JP 4 005); one set of messages `Mess/c01.m`… plus `Fonts/system.cms` (as JP); `ending/*_en.tpl` |

The hash in the table is of the DOL only (ADR 0003): the table has no other Nintendo-derived content.

## How the two HLE functions were found

Same method as ADR 0071: by address per version, matching the EU functions in the American `main.dol`.

1. Parse both DOLs (sections, load addresses) and search the American text for the first 64 bytes of EU `OSSaveContext` (`0x8020e550`). One exact hit: `0x802059f8`, and the whole function (to its `blr`) is byte for byte equal.
2. `OSLoadContext` is `OSSaveContext + 0x80` in both versions. Compared word by word with `fepor-recomp disasm` on both (`0x8020e5d0` EU, `0x80205a78` US): the 56 instructions to `blr` are identical except four words, the `lis`/`addi` pairs loading the bounds of the context-switch range (`0x8021069c`/`0x802106a8` in EU, `0x80207b44`/`0x80207b50` in US: both are shifted by the same `0x8b58` as the function).
3. The two `[[exclude]]` ranges (the Metrowerks kernel string at `0x800034ac`, the ROM copy and BSS clear tables at `0x80005544..0x80005600`) are at the same addresses: the string is the same bytes, and the tables are the same triples with other section sizes.

So `crates/core/data/GFEE01.toml` has `OSSaveContext` at `0x802059f8` and `OSLoadContext` at `0x80205a78` (`unwinds`, `resumes_at` the save). No address is shared with the EU or JP tables (tested).

## What follows the game id and needed no new code

- **TV format**: `boot::video_mode` maps the fourth letter `P D F S I H U` to PAL 50 Hz; `E` falls in the default arm, NTSC 59.94 Hz. (`U` is Australia, PAL.)
- **Memory card**: `memcard::region_of` gives `USA`: `MemoryCardA.USA.raw` (Dolphin's naming), `card-import-raw --region USA`. The raw check refuses a Japanese-encoded card for it. The card is not interchangeable with the EU one.
- **SRAM**: the same default image for all regions; only the language byte is written (below).
- **Cheats and character table** (ADR 0033, 0065): shipped only for `GFEP01` and keyed by game id; the American game gets none. Tested (`crates/core/tests/usa_version.rs`). The American addresses are not invented; they need the memory watcher (ADR 0048) on an American run. A user `<data>/cheats/GFEE01.toml` works.
- Mods, patch sets, save states and play time are keyed by game id (ADR 0071).

## Language

The American disc has one message set (`Mess/c01.m`, no `d_`/`f_`/`s_`/`i_` files), like the Japanese one. The game reads the SRAM language byte when it starts. Run with `FEPOR_LANG=de` on GFEE01 (3 400 frames, same pad script): the title, the card notice, the difficulty menu and the prologue look the same as with English, so no visible effect of the byte was found in that stretch. What does depend on the setting is the Cheats page's name lookup (`Mess/d_common.m` does not exist on this disc: empty names), and what the game does with a language it has no text for elsewhere is unknown. So `Language::for_game` makes the setting count only for a disc whose game id ends in `P`; the others always get English, in the SRAM and for the names. The overlay's Language page says so. This also applies to the Japanese disc, where it only guarantees the default.

## What differs from the EU disc on screen (same pad script, headless)

- Warning: the American health and safety text (web address of Nintendo of America) instead of the European one; the screens before the title differ in sequence (the frame at the same count is a Nintendo logo in the American run, the fading warning in the EU one), so the PSNR between the two runs at equal frame numbers (5 to 25 dB) says nothing but that the timing differs.
- Title: the same layout and the same copyright line; the logo artwork differs between the discs.
- No memory card: the American game shows the notice with "Start without saving / Title Screen", then the question "If there is no Memory Card containing a Fire Emblem file in Slot A ... Start the game anyway?" with the cursor on No; the script's `LEFT@2000,A@2100` (Yes) goes through it. The EU run was not compared step by step here.
- Difficulty menu, prologue chapter card, the map and the dialogues: same layout as EU English; the wording is the American localization (not compared line by line).
- The same eight out-of-step GX commands per run appear on both discs (ADR 0013's follow-up).

## Checked

Headless, no audio, `FEPOR_MEMCARD_A=none`, RVZ read directly: warning, Nintendo logo, title, the card question, the difficulty menu, the prologue chapter card, the prologue field, its dialogues with Boyd's arrival, the map with the units placed, and Anna's tutorial notice (frame 11200 at the pad's rate of one A every 120 frames; no input to the map itself), scripted pad as `tools/regress.py`'s `new` script. `ls` and `extract` on the RVZ (4 077 files, 1.3 GB). `FEPOR_LANG=de` on the American disc (above).

Not checked: audio, a save made and loaded on a `MemoryCardA.USA.raw` card, a Dolphin USA card imported, control of a unit on the first map (the run stops at the tutorial notice), the prologue battle, chapter 1 onwards, the American text beyond what the frames show, other American builds (a different `main.dol` hash runs with a not-verified warning and the GFEE01 row, ADR 0096), the Japanese retail disc, the Wii/other regions.
