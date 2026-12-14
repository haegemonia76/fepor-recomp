# 0098 Giving the gamepad's buttons with the pad alone

Status: accepted

## Context

The "Gamepad buttons" section of the Controls page (ADR 0020) was a drawing of the pad: click an input, then pick
the GameCube button it stands for among twenty chips, or click a GameCube button and press the input. With the
pad alone it was long: the section was closed and below four others, the drawing's inputs were
focus stops in a two-dimensional layout, the chip row had twenty stops, and a capture could only be given up
with Esc on the keyboard.

## Decisions

- **By GameCube button** (`crates/overlay/src/buttons.rs`): the section is a list of the twenty buttons, each
  with the input of the pad that does it ("Not set" when none). Up / Down walk it, A listens for the next input
  of the pad (Enter on the focused row), X clears the button (Delete). The drawing beside it points at the focused
  row (the button on the GameCube drawing, its input on a gamepad's drawing) and takes clicks, not the pad's
  focus. The section comes right after "Gamepads and controller" and is open by default.
- **Capture that the pad can leave**: Back and Guide are the overlay's own buttons and are never taken as a
  binding. During a capture Back gives up; Guide gives up too when released. Waiting for one input also gives up
  after 10 s (`Controls::tick`, a bar under the row shows the time left). The keys the pad held when the capture
  started (the A that asked for it) are released, so they do not go on repeating.
- **Guided setup** (`Controls::start_setup`, "Set up every button", or Y in the list): asks for the twenty buttons
  in turn on a panel that replaces the tabs and the page (the drawing with the button asked, a step bar, the
  button's name). Back skips (keeps the current input), Guide goes to the button before, Guide held for one
  second stops and keeps what was done; Esc stops as before. An input the run already gave to another button is
  refused with a message (`Remapper` keeps what the run bound); an input that only the old profile gave to a later
  button is taken, and that button then shows "Not set".
- **Summary** when the run ends: what every button does, the buttons without an input named, Done (focused) and
  Set up again.
- **Not done**: a live "test the pad" view in the summary. The overlay takes the pad's inputs while it is open; showing
  them would need a mode that lets them through to the controls, and pressing the buttons in the game does the
  same job.

## Consequences

- `pad::show` draws a given family and a target; its inputs are `Sense::CLICK` without focus.
- `layout::Focus` has `Buttons` and `Capture` for the hint line.
- Pad X maps to Delete and Y to a Y key press in `nav_key`; both only do something on the list.
