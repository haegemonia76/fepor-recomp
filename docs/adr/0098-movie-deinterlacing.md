# 0098 Movie deinterlacing

Status: accepted (extends ADR 0013, 0014, 0087)

**What**
- The game's THP movies are interlaced: the two fields of a frame are 1/60 s apart, so moving edges comb (every other line shifted). The lines are in the movie file itself (checked by playing `Movie/s01.thp` in VLC), not added by the renderer or the render filters (Scanlines, off by default).
- The Video page's "Deinterlace movies" (`video.deinterlace_movies`, default **on**; `FEPOR_DEINTERLACE=0` turns it off for a run) smooths them. Only movie planes are touched, never the game's own pictures.

**How**
- A draw with three or more 8-bit intensity textures and an orthographic projection (the THP player's Y, U and V planes, the same test as the `Movie` class of ADR 0087) decodes those textures through `deint::comb_filter` (`crates/video/src/deint.rs`); the texture cache key carries the flag, so switching it takes effect at once.
- The filter is spatial (the renderer has one frame): an odd line that sticks out the same way from both of its even neighbours, while those two agree, is a comb tooth. Where a block (16 texels x 3 odd lines) is full of teeth (over 18 %, fully at 36 %) the picture there moves and every odd line of the block is rebuilt, else only the teeth (blended in over a small range). A rebuilt texel is the mean of the texels above and below along the direction (within 3 texels) in which they differ least, so diagonal edges stay clean. Only one field is rewritten, otherwise the two fields would swap. Still parts keep their full vertical detail.

**Limits**
- ffmpeg's `yadif` (mode 1) also uses the neighbouring frames and shows each field as its own image (60 images a second): it is better on fast motion. This filter works on the one frame the game draws, so the movie keeps its 30 images a second. On a heavy-motion frame of the prologue movie the combing left (mean second difference of the lines) was about 3.7 against yadif's 2.8 and 29 for the original.
- A single-frame filter can still soften a thin horizontal line that is really there (a caption line, a hair).
- Checked headless on the prologue movie at matched moments: the jaggies of the moving collar and jaw disappear with the option on, menus are byte-identical with it on or off. Interpolated images replay the draws with the same textures.
