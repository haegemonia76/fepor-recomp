# 0085 Rumble and finer controller settings

Status: accepted (implements ticket #85, from the investigation in ticket #27)

Builds on ADR 0016 (input), ADR 0020 (overlay layout), ADR 0038 (hot-plug and profiles), ADR 0075 (input ignored while unfocused).

## What the game does (traced)

`FEPOR_TRACE=rumble` (new) prints every call of the European game's motor functions with the retrace count and the game frame, and every change of the motor command the SI emulation sees (the latter works for every disc version: it does not need an address). It was run headless on the maintainer's chapter 1 save (a copy of the card), through the prologue, the chapter 1 introduction, the map, battles and the Options menu. The functions are those of ticket #27:

- the SDK's `PADControlMotor` (`0x8021ba1c`: `r3` port, `r4` command 0 stop, 1 rumble, 2 hard stop),
- the game's start wrapper `0x800257c4` (`r3` = a small object whose byte `+0x1c` is the port, `r4` = number of frames; it sends command 1 and stores the frame count at `+0x20`; **it does nothing when bit 1 of the byte at `0x8033a7a6` is set**),
- the per-frame tick `0x80025b10` (decrements that counter and sends command 0 at zero; reaches `PADControlMotor` with `lr = 0x80025c68`),
- a hard stop (command 2) from `0x80014948`, never seen in these runs.

### The Vibration option is verified

The game's Options screen (map menu: Unit, Guide, **Options**, Suspend, End) ends with the row **"Rumble Feature  On / Off"** ("Turn Rumble Feature on or off."). Turning it to Off in a headless run changed the word at `0x8033a7a4` from `08001100` to `08021100` while the row was edited and, when the screen was left with B, the byte at `0x8033a7a6` from `0x11` to `0x13`. A Shove after that called the start wrapper (the trace shows "tested bit: 1") and **nothing reached `PADControlMotor` and the SI**; the same Shove with the option On did. So the ticket's inference is confirmed: **bit 1 of `0x8033a7a6` set = Rumble Feature Off**, and the game gates the rumble itself: the emulation does not need to read the option.

### Which events rumble (EU disc, chapter 1)

Every pulse is one start of 8 frames (the pad runs for 8 retraces: the trace shows command 1 at retrace *N* and command 0 at *N + 8*). Frame numbers are the game's, retraces are the emulation's (the pad scripts count retraces; the same script gives the same retraces in every run, the game frames differ by the timing of the dumps).

| Event (seen in frames dumped around the pulse) | Start wrapper called from | Pulse | Runs |
| --- | --- | --- | --- |
| Combat: an attack **lands** (the sword or the axe connects, the damage number appears), at the moment of the impact, whoever strikes | `0x80115c00` | 8 frames | 4 to 7 pulses per run of the two combat scripts (5 runs): the bandit hits Boyd (30 to 23) and Boyd hits back (25 to 14); Ike hits the bandit (25 to 18, 18 to 11, 11 to 4) |
| Combat: the blow that **kills** (enemy at 0 HP) | same | 8 frames, the blow's own | nothing more at the death animation |
| Combat: an attack that **misses** ("MISS!") | none | none | two misses seen, no pulse |
| **Shove** (Ike pushes Boyd, flash at the push) | `0x801899c4` | 8 frames | one pulse per Shove (3 runs) |
| Experience bar after the fight (25 exp, no level-up) | none | none | |
| Map, cursor, unit and map menus, Base Data, End turn, Options and toggling its rows | none | none | runs of up to 25 000 frames, no pulse outside a combat or a Shove |
| New game: warning, title, difficulty, prologue dialogues and cutscene up to the prologue map (about 10 000 frames) | none | none | no pulse, no SI motor command |
| Chapter 1 introduction (dialogue and cutscenes up to the first map, 4 000 frames) | none | none | no pulse |
| Combat or Shove with the game's option Off | start wrapper called, **nothing sent** | none | the gate above |

Not reached in the headless runs: a **critical hit**, a **level-up**, a **staff or heal**, a **unit's death in the enemy phase** (the killing blow was the player's), the end-of-chapter. By the code: the other call sites of the wrapper (23 in all) are listed in ticket #27; their pulse is read from the `li r4,N` before each call: **4 frames** at `0x80099f54`, `0x8009a7bc`, `0x8009ab08`, `0x8009acf0`, `0x801154bc`, `0x8018e4b0`, `0x8019ccbc`; **8 frames** at `0x8005534c`, `0x8009a934`, `0x8009baa0`, `0x80115c00` (the hit), `0x8012abdc`, `0x801899c4` (the shove), `0x8019ce2c`, `0x801ad148`; **16 frames** at `0x8005536c`, `0x8009ba74`, `0x80115ac0`, `0x80115b58`, `0x80115bf0` (three 16-frame sites next to the hit's site in the combat code, which look like the critical and special-hit branches: [INFERENCE], not observed), `0x8018e4d0`, `0x8019c9f8`, `0x8019cdc4`. No site gives an intensity: the game only knows on and off, so the strength is the player's setting.

Addresses are European (GFEP01). No American or Japanese disc was available here, so their function addresses were not matched (ADR 0072's method applies); nothing in the implementation needs them, because it reads the motor command from the SI, which is the same for every version.

## Decision: the SI command is the source

- `si.rs` decodes the pad command: the poll command word `0x00CCAAMM` (`SIC0OUTBUF`, offset 0; command `0x40`, analog mode, motor) and the bytes of a one-shot transfer (`[0x40, mode, motor]`). Motor `1` = `Motor::Rumble`; `0` and `2` (hard stop) and the reserved `3` = off. The latest value is one static atomic, `fepor_runtime::si::motor()`, published from the guest thread (same pattern as `set_pad`): the input layer reads it without locking and without depending on the guest's timing. A save state brings the command back (`Si::load` decodes `regs[0]`), so loading a state during a pulse keeps it and loading one after it stops it.
- `FEPOR_TRACE=rumble` also prints each change of that command with the retrace count.

## Decision: the gamepad thread drives the motor through a mockable layer

`crates/input/src/rumble.rs`:

- `Link`: a handful of atomics the controls write and the gamepad thread reads: which pad plays the game (ADR 0038: the pad plugged in or pressed last, so keyboard-only play has none), the strength in percent (0 = rumble off), whether the **game's** rumble may play (window focused or input not ignored, ADR 0075, **and** the overlay closed) and whether a **test** may play (focused only: the overlay is open when its button is clicked), and a counter for the Test button (which pad, which strength).
- `Driver`: the rules, a pure state machine fed with the time: the pad runs while the guest asks, the strength is above 0, the game's rumble may play and a pad plays the game; or while a test pulse lasts 0.3 s. It sends `rumble(pad, low, high, 500 ms)` when it starts or the strength changes, **renews it every 200 ms while it lasts** (SDL stops a rumble by itself after the duration, so a lost stop command, or a guest that stalls, ends within 0.5 s) and sends one stop `rumble(pad, 0, 0, 0)` to the pad that was vibrating when it ends: the guest's stop, the focus lost, the overlay opened, the strength set to 0 or the rumble switched off, another pad becoming the active one (the old one is stopped, the new one starts), the pad unplugged (no active pad; the stop to a closed pad is a no-op), or the game ending. A test pulse of the Test button does not cut the game's own rumble when it ends.
- `Backend`: a one-method trait; `gamepad.rs` implements it with `Gamepad::set_rumble` on the pads it has open (an error is logged once per pad: a pad without a motor is no error for the game); tests use a recording fake.
- The motors: the GameCube's single motor maps to the pad's big (low-frequency) motor at the strength, with half of it on the small one.
- Game end: `applog::exit` runs registered hooks first (`applog::on_exit`); the gamepad thread registers one that sets `quit` and waits (at most 0.3 s) until the thread has stopped the pad. The Quit button now ends through `applog::exit` too (it called `process::exit`).

## Decision: finer settings per controller profile

`crates/input/src/tuning.rs`: `Tuning`, in `Profile.tuning` (`[profiles.<guid>.tuning]` in `input.toml`) and `InputConfig.tuning` (`[tuning]`: what a new profile starts from, and what applies while no pad is plugged in). All fields have defaults, the **file is unchanged until a value is changed** (the default tables are not written, old files load as before):

| Setting | Default (= the code before) | Notes |
| --- | --- | --- |
| `deadzone_left`, `deadzone_right` | absent: the file's global `deadzone` (0.15) | the two sticks separately, 0 to 0.9; the global value stays the dead zone of the triggers and of any other analog input |
| `trigger_click` | 0.85 | where L/R click, after the dead zone, 0.5 to 0.99; the analog value is untouched |
| `gate` | `square` | `square`: each direction on its own (a diagonal reaches the corner, as before); `circle`: the stick stays in the unit circle; `octagon`: the GameCube's gate, a regular octagon with a corner at each cardinal and diagonal (the diagonal reaches 0.707) |
| `rumble` | `true` | |
| `rumble_strength` | 1.0 | 0 to 1 (percent on the page) |

A test (`the_default_settings_give_the_pad_the_code_gave_before_they_existed`) compares the new pad maths to a copy of the old one over 600 combinations of sticks, triggers, keys and global dead zones, with and without a profile.

Controls page of the overlay (compact rows, ADR 0020): section **Sticks and triggers** (left and right dead zone sliders, the gate as three radios, the trigger click slider) and section **Rumble** (checkbox, strength slider, **Test rumble** button, which vibrates the pad being edited at its strength for 0.3 s; disabled without a pad or with the rumble off). They edit the profile of the pad picked in the list (the shared values without a pad) and apply at once. The existing "Stick dead zone" slider is replaced by the two sticks' sliders. All new widgets are reached with the pad alone: the walk-all-pages test passes, and a new test walks the Controls page with a pad plugged in and with the rumble turned off.

## Tests

- `crates/runtime`: the motor decode (command, motor values, other commands), the poll word and the one-shot transfer, a saved state restoring the motor.
- `crates/input`, with a **recording fake backend** (nothing reaches a pad): start, stop, one stop only, keep-alive every 200 ms and never later than the pad's 500 ms, strength change and 0, focus lost and regained, overlay open, pad unplugged and next pad, keyboard-only, quit, test pulse (0.3 s, with the overlay open, not twice, not without focus or at 0), a test pulse not cutting the game's rumble; the controls' publication to the link (active pad, per-profile strength, focus, overlay, test button); the tuning maths and the file. The SDL layer is tested with **SDL's virtual joystick and its rumble callback** in the existing reader test (a virtual pad is plugged, the guest's command is written through `Si::write`, the callback records the motors: start, stop, a test pulse that ends by itself, stop at the focus loss, the exit acknowledged). The test thread also opens a real pad if one is plugged in, as the reader always did, but only the virtual pad's id is ever named to the rumble.
- `crates/overlay`: walk-all-pages with the new rows; the Controls page with a pad.

## Limits and not verified

- **Nothing was validated on a real pad.** Whether SDL 3 reaches the force feedback of the 8BitDo Ultimate 2 Wireless (kernel `xpad`) is for the maintainer to check in a real window (Controls page, Test rumble; then a battle). No rumble was sent to any real pad during the development.
- Critical hits, level-ups, staves and the death of one's own unit were not reached headless (above); their sites and pulses are listed from the code.
- GameCube rumble is on or off: the strength is one global setting, not the game's; the pulse lengths are the game's (4, 8 or 16 frames) and are played as the game sends them.
- A pad that SDL reports as rumble-capable but whose driver ignores the effect looks like silence: the log says once when SDL refuses a rumble ("does not rumble").
- `FEPOR_TRACE=rumble` prints the game's functions on the European disc only; the SI lines are for every disc.
