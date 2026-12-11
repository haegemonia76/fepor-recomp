# 0098 Movie deinterlacing

Status: accepted (extends ADR 0013, 0014, 0087)

**What**
- The game's THP movies are interlaced: the two fields of a frame are 1/60 s apart, so moving edges comb (every other line shifted). The lines are in the movie file itself (checked by playing `Movie/s01.thp` in VLC), not added by the renderer or the render filters (Scanlines, off by default).
- The Video page's "Deinterlace movies" (`video.deinterlace_movies`, default **on**; `FEPOR_DEINTERLACE=0` turns it off for a run) deinterlaces them with `yadif` (the algorithm of ffmpeg's filter, mode 1): one picture per field, 60 a second, the neighbouring frames used to tell what moves. Only movie planes are touched, never the game's own pictures.

**How**
- A draw with three or more 8-bit intensity textures and an orthographic projection (the THP player's Y, U and V planes, the same test as the `Movie` class of ADR 0087) goes through `Renderer::movie_key` / `movie_render`: each plane (by its order in the draw) keeps its last three decoded frames (`MovieHist`). A new frame is a new content hash; the same frame drawn by the next guest frames is its other field (the game draws a 30 images-a-second movie in two guest frames, the traced sequence is new, same, new, same...). The first guest frame of a frame shows its first field, the second the second (top field first: the field order was measured on `s01.thp` by the smoothness of motion, 2.8 against 4.4 for bottom first).
- `deint::yadif_field(prev, cur, next, first, tff)` rebuilds the lines of the other field from the kept lines around them (along the edge that runs through the pixel, up to two texels aside) and the same line in the fields before and after (prev and cur for the first field, cur and next for the second), held within what the temporal differences and the lines two above and below allow. Where nothing moves that is the line itself, so still parts keep their full detail. It is ported from ffmpeg's `filter_line_c` (borders reflected, columns clamped).
- `yadif` needs the frame after: the picture shown is the one before the newest, so the movie is shown 33 ms late (one movie frame). Audio is not delayed.
- The texture cache key carries a hash of the three frames and the field, so each guest frame is its own texture (a movie frame already was). A movie that stops for more than 4 guest frames, or changes size, starts its history again; with one frame in history the filter has nothing to compare and shows the frame itself.

**Limits**
- The last frame of a movie is not shown (it would be the newest, shown one frame later).
- Two identical consecutive movie frames count as one (a black fade): the field sequence of that frame is longer, harmless.
- Checked headless on the prologue movie: the traced field sequence is regular, the frames come out without combing (an original frame with a mean second difference of lines of 100 gives 2.9), and the filter takes under 10 ms a frame (no `FEPOR_TRACE=stall` span). Not compared byte for byte with ffmpeg's output (the dumps are scaled and cropped by the renderer); unit tests check the algorithm on synthetic motion (still picture unchanged, a moving edge sits where the kept lines put it in both fields).
