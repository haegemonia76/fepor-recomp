# 0098 Movie deinterlacing

Status: accepted (extends ADR 0013, 0014, 0087)

**What**
- The game's THP movies are interlaced: the two fields of a frame are 1/60 s apart, so moving edges comb (every other line shifted). The lines are in the movie file itself (checked by playing `Movie/s01.thp` in VLC), not added by the renderer or the render filters (Scanlines, off by default).
- The Video page's "Deinterlace movies" (`video.deinterlace_movies`, default **on**; `FEPOR_DEINTERLACE=0` turns it off for a run) smooths them. Only movie planes are touched, never the game's own pictures.

**How**
- A draw with three or more 8-bit intensity textures and an orthographic projection (the THP player's Y, U and V planes, the same test as the `Movie` class of ADR 0087) decodes those textures through `deint::comb_filter` (`crates/video/src/deint.rs`); the texture cache key carries the flag, so switching it takes effect at once.
- The filter is spatial and per pixel (the renderer has one frame): an odd line that sticks out the same way from both of its even neighbours, while those two agree, is a comb tooth and becomes their mean (blended in over a small range); a line that fits between them is left alone, so still parts keep their full vertical detail. Only one field is rewritten, otherwise the two fields would swap.

**Limits**
- Compared with ffmpeg's `yadif` (which also uses the neighbouring frames) on one frame of the prologue movie the result is close; a single-frame filter can still soften a thin horizontal line that is really there (a movie caption line, a hair).
- Checked headless on the prologue movie: the comb at a moving jaw line disappears with the option on. Interpolated images replay the draws with the same textures.
