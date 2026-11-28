# EXPERIMENTAL: spike/41-upscaling

Not for merging (ticket #41 spike). Prototype code to measure what upscaling could beat the existing
integer internal resolution (ADR 0019) and FSR 1 (ADR 0042). Everything is behind environment variables and
only affects frame dumps (headless) except the shader in `present.rs`, which is used by the window too only
when `SPIKE_MODE` is non-zero (it is never set outside the dump path).

| Variable | Effect |
| --- | --- |
| `FEPOR_SPIKE_MODES=0,1,..` | Dump every frame once per scaler through the scaling pass, as `frame_N_m<mode>.png`, and append `frame mode GPU-µs jitter-index` to `spike_times.txt` in the dump folder. 0 bilinear, 1 Catmull-Rom, 2 Lanczos3, 3 sharp bilinear, 4 bilinear + CAS, 5 diagonal edge-directed, 6 Catmull-Rom + CAS. With FSR on in `settings.toml` the scaler is FSR whatever the mode. |
| `FEPOR_SPIKE_OUT=n` | Dump output size = n x the GameCube frame (default 3; 1 gives the raw internal image). |
| `FEPOR_SPIKE_FRAMES=a,b,..` | Only dump these frames. |
| `FEPOR_SPIKE_JITTER=1` | Translate the viewport of every draw (UI included) by a sub-pixel offset from a 4x4 grid, one per frame (`frame % 16`). |
| `FEPOR_SPIKE_STATS=1` (with `FEPOR_FPS_MULT=2` and a dump) | Every 20 frames print the replay's draw matching: 3D vs 2D draws, bbox area, matched, moving, and why unmatched draws were rejected. |

`tools/spike-upscale-metrics.py` (PSNR, SSIM, zoomed crop sheets) and `tools/spike-taa-accumulate.py` (the
ideal static temporal accumulation of 16 jittered x1 dumps into the 4x grid) need `.venv-tools`.

Reproduce deterministically with save states (ADR 0035): save a state in a static scene
(`FEPOR_STATES=save1@9600`), then in every run `FEPOR_STATES=load1@150` and dump the same later frame at
each configuration. Two runs of the same configuration still differ by animations (about 28-29 dB PSNR).
