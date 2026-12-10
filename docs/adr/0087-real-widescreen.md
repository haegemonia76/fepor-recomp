# 0087 Real widescreen

Status: accepted (extends ADR 0013, 0019, 0035, 0039, 0042, 0044; implements ticket #87, split from #27)

**What**
- Video page "Picture shape" gains `Widescreen 16:9`, `Widescreen 21:9` and `Auto (window)` (4:3 to 21:9) next to `Original 4:3`, `Fill the window` and the kept `Stretched to 16:9/21:9`. `FEPOR_ASPECT=wide:16:9|wide:21:9|auto` (existing names unchanged). "Stretch this scene" (`video.stretch_scene`, not saved, `FEPOR_STRETCH_SCENE=1`) is the per-scene fallback: the 4:3 picture stretched to the same shape.
- The game has one perspective camera (FOV 30, viewport 640x480, aspect from its own viewport) and a 608x448 presented crop at the EFB's top left. A guest patch cannot widen it, so the renderer does.

**How**
- The host EFB is `640 + 2*pad` wide (`pad` a multiple of 8, 112 for 16:9, 240 for 21:9; 0 for 4:3, where nothing changes). All guest coordinates (viewport, scissor, copies, peeks) move by `pad`. `crates/video/src/wide.rs` holds the arithmetic (unit tested).
- `RenderState::perspective` (XF projection type) is new. Each draw is classified: **Scene** (perspective, viewport and scissor over the picture): clip x scaled and offset so every guest pixel keeps its place, viewport and scissor cover the whole width. **Fill** (orthographic, untextured, spanning the picture's 608 columns: fades, wipes, bars): edge vertices go to the EFB's edges. **Backdrop** (textured, *blended*, spanning the picture): same, texture coordinates continued at their slope, edge column repeated (bands, text on a transparent ground). **Movie** (three or more 8-bit intensity textures: the THP player's Y, U, V planes): never widened, kept at 4:3 between black pillars (maintainer's windowed test: mirrored movie frames looked wrong). Opaque edge-to-edge pictures (parchment, emblem, key art) are UI too: pillars, no mirroring; tileability cannot be told from the draw. **UI**: shifted only, scissor clamped to the 4:3 area, so slide-ins' off-screen starts stay hidden.
- The picture is the part of the EFB with the wanted shape centred on the guest's crop (`wide::visible`); frame dumps, captures, FSR, filters and the presenter use it (`Picture`). Interpolation replays the placed draws. Save states keep scale in the low byte of the old scale word and `pad` above it; a state taken at another shape or resolution is resampled and its columns moved (`wide::reframe`), old states read as pad 0.
- `FEPOR_TRACE=wide`: one line per distinct kind of draw with its class, one per frame with the picture rectangle and class counts.

**Movie pillars**: at the first `Movie` draw of a frame (and again after a clear) the columns outside the 4:3 picture (`wide::pillars`) are painted opaque black in their own pass, before the frame's other draws; replayed for interpolation (`Rec::Pillars`). Over such a frame Fill and Backdrop layers stay inside the 4:3 picture: the prologue's forest movie is followed by a white flat quad that had whitened the pillars (the guest's clear colour was black). Opaque pictures (title, parchment, emblem) keep the guest's clear colour on purpose: scenes choose it (white chapter intro, black title). `FEPOR_TRACE=wide` logs clear colours and, for movie frames, the order of draw classes. Reached: the opening movie (frame ~750-950) and the prologue forest movie (frame ~2470-2700+, new game, no card).

**Culling (maintainer's windowed test: trees and flowers vanished near the sides)**
- The guest builds the map camera's projection (`C_MTXPerspective` at `0x8020b5c4`, called at `0x800679ac`, `0x80067d20`, `0x80068390`) from the camera object's aspect field `+0x188` (= viewport w/h, computed at `0x80068330`), and culls map objects against that 4:3 view.
- With a widened picture the runtime writes `4/3 * k` (k = EFB width / 640) into that field once per retrace (`crates/runtime/src/widecam.rs`, from `intr::poll`; pure rule in `fepor_core::widecam::target_aspect`, unit tested): only the camera whose own viewport is 640x480-shaped, only when the field holds the 4:3 value or what we wrote, restored when the picture is 4:3 again. The guest's projection and its visibility tests then see the widened view. The renderer reads the factor the guest applied from the projection (`RenderState::proj_aspect`, `wide::guest_widening`) and widens only the remainder, so a camera it did not reach (other game versions) is still widened on the host. 4:3: nothing is written.
- Only GFEP01's camera pointer (`0x80375590`) is known; GFEE01/GFEJ01 keep the host widening without the cull fix (objects may still vanish at the sides there; use "Stretch this scene"). `FEPOR_WIDE_CULL=0` turns the camera write off (diagnosis), `FEPOR_TRACE=wide` prints it.
- Verified only that the write happens (camera `808f6720`, 1.3333 -> 1.8000 at 16:9) and that panned map frames at 21:9 look right; a before/after pixel proof of the culled objects is not done (`shots/87-trees-before|after.png` are two timings of a pan, not an aligned pair).

**Verified (headless, EU disc)**
- 4:3 mode: the 712 distinct pictures after loading one save state are byte-identical to main's (same state, both builds); EFB hash after load equal.
- 16:9 and 21:9: no side holes by a column test over ~1300 frames of map, dialogue, an in-engine cutscene (burning village), battle animations and a level-up screen; title, menus, unit sheet, fades and backgrounds visually checked. Interpolation x2 and FSR + filters ran and produced pictures of the right size (796x448 interpolated; 2388x1344 FSR/filters).

**Not done / limits**
- HUD anchored to the edges (option) is not implemented: per-draw anchoring tears multi-draw panels (portrait vs. box); HUD is centred.
- Culling: no cut objects seen in the reached scenes; not proven for every scene (other chapters, special battles). Use "Stretch this scene".
- The fallback matched 4:3 except for ~1 % of pixels in animated units (timing), not byte for byte.
- Opaque pictures (menu parchment, emblem) have black pillars; only blended full-width bands are extended. Movies reached headless: the opening movie (frame ~730-1000); other cutscene movies not reached.
- Real-window behaviour (Auto resize, overlay on the wide picture) not exercised: headless only.

**Side fill (2D pictures)**
- New class **Image**: an orthographic textured draw from edge to edge that is opaque, or blended from a texture of at least 256x192 (a background). It stays at 4:3 (no edge smear, no mirroring). Narrow blended bands and tiles stay **Backdrop**.
- Behind an Image the renderer paints the two pillars with a blurred, darkened (x0.55) enlargement of the picture: the 4:3 region is averaged into a 128x96 image, then blurred (5x5 taps) and spread over the whole EFB width, centred (`Renderer::side_fill_pass`, `SideFill`). The pass runs once the image is complete (before the next draw of another class, at a colour clear, or at the frame's end) and is recorded as `Rec::SideFill` for interpolation. Later draws keep their scissor inside the 4:3 area, fades and bars still stretch over it.
- Off for the frame once it has drawn a `Scene` (3D already fills the width), over a movie (black pillars) and with "Stretch this scene"; there an Image is treated as before (blended: Backdrop, opaque: Ui). `FEPOR_SIDE_FILL=0` turns the fill off (black pillars). `FEPOR_TRACE=wide` counts `image` draws (letter `i`).
- Checked headless at 21:9 (EU disc): title, memory-card question, difficulty screen show the blurred sides; no GPU validation errors. The chapter 1 dialogue backgrounds were not reached (no save here).
