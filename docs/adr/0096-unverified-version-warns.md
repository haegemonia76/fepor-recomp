# 0096 A disc outside the version table runs with a warning

Status: accepted (ticket #96; the maintainer validates the launcher and the game in a real window)

Builds on ADR 0003 (version table), 0010 (RecompLauncher contract), 0017 (launcher), 0033 (native cheats), 0047 (bug report), 0071 and 0072 (other regions).

## Decision

A game ID or `main.dol` hash that is not in the version table no longer stops anything. `version::check` returns a `Check` instead of an error:

- `Verified(row)`: game ID and hash are those of a row.
- `HashNotInTable { version, found }`: a known game ID with another DOL (a nearby revision, a patched or translated image, the retail Japanese disc of #26). That row's analysis and HLE addresses are used as they are.
- `UnknownGame { game_id, found }`: the default analysis config is used, with no per-version HLE entries, which will most likely not work.

Every front end continues and says the same thing once, in plain words (`Check::warning`):

> This build is not a verified version and may not work. Game ID GFEP01 (Europe), main.dol SHA-1 `<found>` is not the one known for it (`<expected>`). The analysis of GFEP01 is used as is; the built-in cheats and character table are off.

> This build is not a verified version and may not work. Game ID GXXX01 (unknown region) is not supported (supported: GFEP01, GFEJ01, GFEE01), main.dol SHA-1 `<found>`. The default analysis is used, without per-version fixes; the built-in cheats and character table are off.

| Front end | What it shows |
|---|---|
| `fepor-recomp` (every command that opens the disc) | `warning: <text>` on stderr instead of `verified: <name> (<id>)`; exit codes are unchanged. `prepare` still prints its `progress` lines on stdout, so RecompLauncher shows the warning as an ordinary log line. |
| Launcher GUI | an orange line under the game field (the green `GFEP01: ...` line stays for a verified build); Start stays enabled. |
| Game | `warning: <text>` in `fepor-game.log`, an on-screen notice for the first 15 s (counted from the first frame drawn) and the text at the top of the overlay's Help page. |
| Bug report | `version check:` in the `version` section of `report.txt` (`verified (<name>)` or `NOT VERIFIED: ...`). |

A verified build behaves exactly as before and gets no new message.

## Safety

Native cheats and the character table shipped in `crates/core/cheats/<id>.toml` (ADR 0033) are keyed by addresses of the verified EU build: they are loaded only when the hash is verified (`CheatStore::set_game(game, verified, code)`). The player's own `<data>/cheats/<id>.toml`, Gecko / Action Replay codes and mod patches are the player's choice and stay allowed (the patch engine accepts any game ID; mods keep their `game_id` check).

## Exit code 11

Code 11 ("unsupported game/version") of ADR 0010 is no longer returned and was removed from `exit_codes` in `packaging/recomplauncher.json`; 10, 20 and 30 are unchanged.

## `--no-verify`

Removed. Nothing used it: no script in `tools/`, no workflow, not the RecompLauncher profile; only prose in `tools/README.md` and ADRs 0071 and 0072 as the way round the refusal, which is gone. The alert cannot be silenced: a build that may not work should say so. (`--no-verify` now fails as an unknown argument.)
