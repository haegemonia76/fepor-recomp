# 0078 EFB peek/poke window (0xC8000000..0xC8FFFFFF)

Status: accepted (extends ADR 0006 and ADR 0013, implements ticket #78)

**What**
- The guest reads and writes single pixels of the embedded framebuffer through an uncached window at `0xC8000000`: the SDK's `GXPeekZ` / `GXPeekARGB` (loads) and `GXPokeZ` / `GXPokeARGB` (stores). Before this ADR the bus knew only the `0xCC…` registers and the locked cache, so the first such load was a fatal "read of unmapped address 0xc8400344" (seen once, windowed, in the prologue map's tutorial popup).
- Address layout (as in Dolphin's `Memmap`): `0xC8000000 | x << 2 | y << 12 | type << 22`, x in bits 2..11, y in bits 12..21, type in bits 22..23: 0 colour, 1 depth, 2 and 3 unused by the SDK. `0xC8400344` is a depth peek at x = 209, y = 0.
- **What the game uses it for** (static reading of `0x802298a0`, the `GXPeekZ`, and its caller in the function at `0x80167718`): the **sun's lens flare occlusion test**. The function (strings `sky0`, `sun`, `lensflare`, `Rect`, `lensFade`, `flareNum`, `lens%d` next to the call) projects the sun to screen pixels, bounds-checks them against the 640x528 EFB, peeks the depth there and compares it with `0xFFC000`: a depth above that means the sky (far plane) is there, nothing hides the sun, and the flare fades one way; below it, an object is in front and it fades the other way. So the value feeds a visual effect only, no game state, picking or gameplay: a wrong answer shows or hides a lens flare.

**How**
- `fepor_runtime::hw::EfbAccess::decode` splits an address of the window (`EFB_WINDOW`) into x, y and `EfbKind`. `Hw::read` and `Hw::write` check the window first.
- **Peek** (32-bit loads of colour or depth): `Hw` asks the video backend through the new `Sink::peek_efb(x, y, depth) -> Option<u32>` (default `None`). `Renderer` (crates/video) flushes the pending draws, copies one texel of the real EFB (never the interpolation target) to a staging buffer and waits for it: depth is the `Depth32Float` value scaled to the pixel engine's 24 bits (`round(z * 0xFFFFFF)`), colour is ARGB from the RGBA8 target (alpha in the top byte). The depth texture gained `COPY_SRC`. Answers are cached per pixel and the cache is cleared at every draw, copy and resolution change, so the repeated peeks of one frame (the guest peeks a few pixels per frame at most) cost one readback each, not one per call.
- **Nothing to read** (no renderer, as in a run without video: the counting sink; or a pixel outside 640x528): depth answers `0xFFFFFF` (far: nothing in front, the flare shows), colour 0, logged once.
- **Poke** (any store to the window): accepted and ignored, logged once. The renderer cannot write single pixels cheaply; the SDK's pokes are for effects that only the game reads back, and no caller has been seen.
- **Any other access of the window** (not 32 bits, type 2 or 3): answered 0, logged once. A read or write **outside** the window and outside the registers stays the fatal error with registers (`0xC7000000`, `0xC9000000`, ...).
- `FEPOR_PEEK_EFB=x,y` (headless test hook): every 120 retraces, the next copy out of the EFB (the finished picture) is preceded by a peek of that pixel (depth and colour) through the renderer's `peek_efb`, printing the values and the time taken. (Peeking at a retrace instead showed only the cleared EFB: far Z, 0.)

**Tests**
- `crates/runtime` (`hw::efb_tests`): address decode (x, y, type, window edges), a peek reads a stub backend's pixel, no backend or pixel outside the EFB answers far Z / 0, odd accesses answer 0 and pokes are accepted without changing a peek, wild addresses outside the window stay fatal.
- `crates/jit/tests/efb_peek.rs`: compiled guest code (`lis`/`lwz` from `0xC8400344`, a colour peek and a poke) runs through the real `fepor_hw_read`/`fepor_hw_write` path without a fatal and reads far Z.

**Not tested / limits**
- Measured headless on this machine (GPU through wgpu, new-game script to the prologue map, pixel (320, 264)): real, varying values (e.g. depth `0xecb8d4` / colour `0x59671f`, depth `0xffffff` for sky) and 0.5 to 0.9 ms for the pair of a depth and a colour peek after the picture changed (so about 0.3 ms per pixel), no fatal.
- Colour alpha is whatever the RGBA8 target holds (often 0 with the RGB8 EFB format; real hardware reports 0xFF there); the lens-flare caller reads depth only.
- The windowed situation of the ticket (the popup that makes the guest reach the path) was not reproduced; the frame of the real renderer is read only in the headless `FEPOR_PEEK_EFB` run described in the pull request.
- Our depth buffer is not the Flipper's 24-bit integer Z: values agree up to the float's precision, which is plenty for the `0xFFC000` threshold but not bit-exact for a game that compares exact depths. EFB formats (RGB565/RGBA6) and the colour dither of real hardware are not modelled: colour peeks return the 8-bit target.
- Pokes are dropped.
- A peek costs a GPU round trip (flush, copy, wait) on the guest thread the first time a pixel is read after the picture changed.
