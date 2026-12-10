# 0097 Pairing the draws of two frames for interpolation

Status: accepted (ticket #83, follow-up of the #43 spike; ADR 0019 describes the replay itself)

## Context

Interpolation (ADR 0019) replays frame N with each object moved part of the way from where frame N-1 had it,
so it has to know which draw of N-1 is the same object as a draw of N. The first matcher paired draw i with
draw i and only ran when both frames had the same number of draws, and it required the vertex colours and
texture coordinates to be byte-identical. On the map the draw count changes every two or three frames, and a
texture coordinate drifts by 1/1024 per frame, so whole frames and most draws were left unmoved.

## Decisions

- **Align on the signatures** (`crates/video/src/interp.rs`, `align`): the lists of signatures (shader, vertex
  and index counts, textures) are aligned with Myers' diff after trimming what they share at both ends, so that
  a draw added or removed shifts only its neighbours. A diff of more than 300 edits is given up on (another
  scene). In a run of draws that share one signature whose length changed (the trees of a map), the pairing
  is redone by position (`monotone`: order kept, a draw left out costs `MAX_MOVE / 2`, a pair costs its
  distance); a run of the same length stays paired in order, because a menu that slides in moves its glyphs
  by more than their spacing and a nearest-neighbour pairing put each one on its neighbour (seen on the
  play time label of the chapter list: "0 : 0 : 0").
- **Same object by tolerance** (`link`): same signature and vertex count, colours within 24/255 per channel,
  texture coordinates within 0.01 (a font cell is 1/16 of its texture: a glyph that changes is not the same
  object), and every vertex within 0.4 NDC of where it was (a cut is drawn where it is in N, as before).
  Still objects are recognised too, so the trace can say how much of a frame the interpolation holds in place.
- **Fades** (`Link::Fade`): a full-screen quad (at most 6 vertices covering the screen) that stays where it was
  while its vertex colours or TEV colours change by at most 0.4 per channel is a fade, or one half of a
  cross-fade (two quads with opposite alphas, each paired with its own). It is drawn with those colours the
  same part of the way, which is the plain blend of the two fade levels; a jump of more than 0.4 is a cut and
  is not blended. Other colour changes stay at the native rate, as in ADR 0019.
- **Once per frame**: the pairing is worked out when the frame is finished (`link_frames`), the images between
  frames reuse it (`Plan::links`); it takes 0.05 ms per frame on average, 0.24 ms with 1600 draws and
  `FEPOR_TRACE=interp` prints that cost.
- **Not done**: the motion-compensated pass for pan frames (third item of the ticket) is only worth studying
  after a real-window check of the first two; not started.

## Measured

`tools/interp-check.sh` (headless, `FEPOR_FPS_MULT=2`, the prologue and the first chapter's route) prints, every
120 frames, the shares below; `tools/interp-compare.py` measures dumps (`--dump DIR --every 1`) of the same
run. Over the same 926 frames (both matchers replayed from the same recorded frames) the share of the changed
pixels the interpolated image leaves identical to the real frame N went from 84.0 % to 82.4 %: small, because
most of what changes between two frames of these scenes is what interpolation does not touch (the THP movies
at 30 frames per second, text, colour and texture animations). What changed is that fades are blended (a
grey fade: 100 % to 0 % identical; the title fading in: the brightness of the interpolated image is within
0.13 of the midpoint instead of 0.71) and that frames whose draw count changed are interpolated at all: on
the chapter route the share of draws moved by the interpolation went from 8.9 % to 10.4 %, and 95 % of the
draws find a counterpart. The dumps show no new artifact on the title, the chapter list, the prologue field
and the dialogues; nothing was checked in a real window or at the 5800 draws per frame the ticket measured
on the chapter 1 map, which the route does not reach.

## Consequences

- x1 and the multiplier 1 are unchanged: nothing is recorded or paired without `frame_multiplier` above 1.
- `RecDraw::shape` is the only link between the renderer and the matcher, which works on bytes and hashes and
  has unit tests (alignment, tolerance, fades, tiles).

**Frame rate asked for (not a whole multiplier)**
- The Video page asks for a frame rate (ADR 0020); `video.frame_rate_target` with `frame_multiplier` give `Video::interpolation_target`. With one, the images of a plan are spaced `1 / (rate x game frame period)` guest frames apart (`Renderer::image_step`: 144 fps at 60 is 2.4 images per frame, so 2 or 3), `Plan::t` is the place of the next image between the previous frame (0) and this one (1), and what is left of the last step carries into the next plan (`carry`). The real frame is shown only when an image falls on t = 1. Without a target the spacing is 1 / multiplier as before.
