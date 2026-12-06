# fepor-recomp

Static recompilation of *Fire Emblem: Path of Radiance* (GameCube; European `GFEP01`, American `GFEE01` and Japanese `GFEJ01` releases) into a native desktop program. You supply your own disc image; this project contains no Nintendo content.

**This GitHub repository is a read-only mirror.** Development, issues and review happen on [gitea.gerard-le-cloerec.fr/haegemonia76/fepor-recomp](https://gitea.gerard-le-cloerec.fr/haegemonia76/fepor-recomp); `main` and the tags are pushed here, and a `v*` tag builds the release archives that [RecompLauncher](https://recomplauncher.com) installs from.

## Playing

Install the release in RecompLauncher (it uses `recomplauncher.json` from the archive), point it at your disc image (`.iso`, `.rvz`, `.gcz`, or an extracted folder), and let it run the setup. Setup analyses the game and copies its files next to your saves; it takes a few seconds and needs no compiler.

Without the launcher: `fepor-recomp prepare --game <disc> --data <folder>`, then `fepor-recomp run --data <folder>`.

**arm64 is not tested.** The macOS arm64 archive is built by GitHub, but nobody on the project has arm64 hardware (any OS) to run it: it is published as is, untested. Linux and Windows arm64 are not built at all for the same reason (see ticket 28). Linux x64 is the only archive that has been run (headless, from the downloaded release).

## Supported versions

**The three versions of the game, European, American and Japanese, are tested and validated.** Each one was played on the disc below, and its game ID, `main.dol` and per-version data are in the version table (`crates/core/data`).

| Version | Game ID | Disc used | What was played |
| --- | --- | --- | --- |
| European | `GFEP01` | the reference disc | new game, chapter 1 with a save |
| American | `GFEE01` | USA RVZ | in a real window: boot, menus, English text, new game and a save |
| Japanese | `GFEJ01` | *Souen no Kiseki* ISO (T-En v0.1 translation) | boot to the prologue dialogues (checked again with 0.3.0) and chapter 1 from a save |

A disc of one of these versions whose `main.dol` is not in the table (another dump or revision) is not refused: it starts with a "not verified" warning.

## Building from source

```
cargo build --release -p fepor-recomp -p fepor-game
```

Design notes are in [`docs/adr`](docs/adr), the vocabulary in [`CONTEXT.md`](CONTEXT.md), the helper scripts in [`tools`](tools/README.md). Licence: GPL-2.0, see [`LICENSE`](LICENSE). The FSR 1 upscaler (`crates/video/src/fsr.rs`) is a port of AMD's MIT-licensed FidelityFX FSR 1.0; its notice is in that file.
