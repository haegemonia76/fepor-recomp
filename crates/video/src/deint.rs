//! Deinterlacing of the movie frames (ADR 0098): `yadif` ("yet another deinterlacing filter", the algorithm of
//! ffmpeg's filter of that name, mode 1: one picture per field). The game's THP movies are interlaced: the two
//! fields of a frame are a 60th of a second apart, so moving edges comb (every other line shifted). For one
//! field of a frame, its lines are kept and the lines of the other field are rebuilt from the lines around
//! them (along the edge that runs through the pixel) and from the same line in the fields just before and just
//! after (where the picture does not move, that is the line itself), the result held within what the
//! neighbouring frames allow.

/// A field of a frame as a whole picture: `prev`, `cur` and `next` are three consecutive frames (`w * h` grey
/// levels each); the field is the first one of `cur` in time (`first`) or the second; `tff` says the top line
/// belongs to the first field. Returns the `w * h` grey levels of the picture.
pub fn yadif_field(prev: &[u8], cur: &[u8], next: &[u8], w: usize, h: usize, first: bool, tff: bool) -> Vec<u8> {
    let mut out = cur.to_vec();
    if w < 8 || h < 3 || cur.len() < w * h || prev.len() < w * h || next.len() < w * h {
        return out;
    }
    // ffmpeg's `parity ^ tff`: the first field has the missing lines' earlier neighbour in the frame before and
    // the later one in this frame, the second field in this frame and the next one
    let parity = if first { !tff } else { tff } as usize;
    let (prev2, next2) = if first { (prev, cur) } else { (cur, next) };
    // the picture is rebuilt in bands of lines, one thread each (a plane is 640x480 at most: 4 ms on one core of
    // an i7-6700K, which a 60 a second movie in a game that also renders at x3 cannot spare)
    let threads = if w * h >= 100_000 { worker_count() } else { 1 };
    let band = (h + threads - 1) / threads;
    let band = band + (band & 1); // an even number of lines: every band starts on the same parity
    let args = Args { prev, cur, next, prev2, next2, w, h, parity };
    if threads <= 1 {
        rebuild(&args, 0, &mut out);
    } else {
        std::thread::scope(|sc| {
            for (i, chunk) in out.chunks_mut(band * w).enumerate() {
                let args = &args;
                sc.spawn(move || rebuild(args, i * band, chunk));
            }
        });
    }
    out
}

/// How many threads a big plane is split over: the cores, at most 4.
fn worker_count() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4))
}

struct Args<'a> {
    prev: &'a [u8],
    cur: &'a [u8],
    next: &'a [u8],
    prev2: &'a [u8],
    next2: &'a [u8],
    w: usize,
    h: usize,
    parity: usize,
}

/// Rebuild the missing lines among lines `y0..` of the picture, `out` holding those lines.
fn rebuild(a: &Args, y0: usize, out: &mut [u8]) {
    let (w, h) = (a.w, a.h);
    let reflect = |y: i32| -> usize {
        let h = h as i32;
        (if y < 0 { -y } else if y >= h { 2 * (h - 1) - y } else { y }).clamp(0, h - 1) as usize
    };
    for (k, dst) in out.chunks_mut(w).enumerate() {
        let y = y0 + k;
        if (y ^ a.parity) & 1 == 0 {
            continue;
        }
        let yi = y as i32;
        let (ym, yp) = (reflect(yi - 1), reflect(yi + 1));
        let (ym2, yp2) = (reflect(yi - 2), reflect(yi + 2));
        let rows = Rows {
            cm: row(a.cur, ym, w),
            ce: row(a.cur, yp, w),
            p2: row(a.prev2, y, w),
            n2: row(a.next2, y, w),
            pm: row(a.prev, ym, w),
            pe: row(a.prev, yp, w),
            nm: row(a.next, ym, w),
            ne: row(a.next, yp, w),
            p2m: row(a.prev2, ym2, w),
            n2m: row(a.next2, ym2, w),
            p2e: row(a.prev2, yp2, w),
            n2e: row(a.next2, yp2, w),
        };
        // the texels within 3 columns of the sides read clamped, the others straight
        for x in 0..3 {
            dst[x] = rows.pixel::<true>(x, w);
            dst[w - 1 - x] = rows.pixel::<true>(w - 1 - x, w);
        }
        for x in 3..w - 3 {
            dst[x] = rows.pixel::<false>(x, w);
        }
    }
}

fn row(buf: &[u8], r: usize, w: usize) -> &[u8] {
    &buf[r * w..(r + 1) * w]
}

/// The twelve lines one rebuilt line is made from (`m` the kept line above, `e` the one below, `2` the one two
/// further, `p2` and `n2` the earlier and later field, `p` and `n` the frames before and after).
struct Rows<'a> {
    cm: &'a [u8],
    ce: &'a [u8],
    p2: &'a [u8],
    n2: &'a [u8],
    pm: &'a [u8],
    pe: &'a [u8],
    nm: &'a [u8],
    ne: &'a [u8],
    p2m: &'a [u8],
    n2m: &'a [u8],
    p2e: &'a [u8],
    n2e: &'a [u8],
}

impl Rows<'_> {
    #[inline(always)]
    fn pixel<const EDGE: bool>(&self, x: usize, w: usize) -> u8 {
        let at = |row: &[u8], dx: i32| -> i32 {
            if EDGE {
                row[(x as i32 + dx).clamp(0, w as i32 - 1) as usize] as i32
            } else {
                row[(x as i32 + dx) as usize] as i32
            }
        };
        let c = at(self.cm, 0);
        let e = at(self.ce, 0);
        let (p2, n2) = (at(self.p2, 0), at(self.n2, 0));
        let d = (p2 + n2) >> 1;
        let temporal_diff0 = (p2 - n2).abs();
        let temporal_diff1 = ((at(self.pm, 0) - c).abs() + (at(self.pe, 0) - e).abs()) >> 1;
        let temporal_diff2 = ((at(self.nm, 0) - c).abs() + (at(self.ne, 0) - e).abs()) >> 1;
        let mut diff = (temporal_diff0 >> 1).max(temporal_diff1).max(temporal_diff2);
        let mut spatial_pred = (c + e) >> 1;
        let score_at = |j: i32| {
            (at(self.cm, -1 + j) - at(self.ce, -1 - j)).abs()
                + (at(self.cm, j) - at(self.ce, -j)).abs()
                + (at(self.cm, 1 + j) - at(self.ce, 1 - j)).abs()
        };
        let mut spatial_score =
            (at(self.cm, -1) - at(self.ce, -1)).abs() + (c - e).abs() + (at(self.cm, 1) - at(self.ce, 1)).abs() - 1;
        // the edge direction: one or two texels to either side, the second only when the first helped
        for dir in [-1i32, 1] {
            let s1 = score_at(dir);
            if s1 < spatial_score {
                spatial_score = s1;
                spatial_pred = (at(self.cm, dir) + at(self.ce, -dir)) >> 1;
                let s2 = score_at(2 * dir);
                if s2 < spatial_score {
                    spatial_score = s2;
                    spatial_pred = (at(self.cm, 2 * dir) + at(self.ce, -2 * dir)) >> 1;
                }
            }
        }
        // the spatial check: what the lines two above and two below say about the missing one
        let b = (at(self.p2m, 0) + at(self.n2m, 0)) >> 1;
        let f = (at(self.p2e, 0) + at(self.n2e, 0)) >> 1;
        let max = (d - e).max(d - c).max((b - c).min(f - e));
        let min = (d - e).min(d - c).min((b - c).max(f - e));
        diff = diff.max(min).max(-max);
        spatial_pred = spatial_pred.clamp(d - diff, d + diff);
        spatial_pred.clamp(0, 255) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(w: usize, h: usize, f: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        (0..w * h).map(|i| f(i % w, i / w)).collect()
    }

    #[test]
    fn a_still_picture_comes_out_unchanged_whatever_the_field() {
        let still = plane(32, 24, |x, y| (x * 5 + y * 3 + 20) as u8);
        for first in [true, false] {
            for tff in [true, false] {
                assert_eq!(yadif_field(&still, &still, &still, 32, 24, first, tff), still);
            }
        }
    }

    #[test]
    fn a_moving_edge_does_not_comb_and_the_kept_field_is_exact() {
        // an edge moving 3 texels a field: frame n has its top (even) lines at x = 12 and its bottom (odd)
        // lines at x = 15, the frame before 6 and 9, the next 18 and 21
        let frame = |top: usize, bottom: usize| plane(40, 24, move |x, y| if x < if y % 2 == 0 { top } else { bottom } { 30 } else { 220 });
        let (prev, cur, next) = (frame(6, 9), frame(12, 15), frame(18, 21));
        let first = yadif_field(&prev, &cur, &next, 40, 24, true, true);
        let second = yadif_field(&prev, &cur, &next, 40, 24, false, true);
        for y in 0..24 {
            // the kept lines are the frame's own
            let kept_first = y % 2 == 0;
            for x in 0..40 {
                if kept_first {
                    assert_eq!(first[y * 40 + x], cur[y * 40 + x]);
                } else {
                    assert_eq!(second[y * 40 + x], cur[y * 40 + x]);
                }
            }
        }
        // the first field is a picture of one moment: its rebuilt lines put the edge where the kept ones do
        // (within a texel), not 3 texels away as a plain weave of the frame would
        let edge = |p: &[u8], y: usize| (0..40).find(|x| p[y * 40 + x] > 100).unwrap() as i32;
        for y in 2..22 {
            assert!((edge(&first, y) - 12).abs() <= 1, "first field, line {y}: edge {}", edge(&first, y));
            assert!((edge(&second, y) - 15).abs() <= 1, "second field, line {y}: edge {}", edge(&second, y));
        }
    }

    #[test]
    fn a_big_plane_split_over_threads_equals_one_thread() {
        // 640x480 is split into bands; the bands must meet without a seam
        let mk = |s: usize| plane(640, 480, move |x, y| ((x * 3 + y * 7 + s * 11 + (x * y) / 97) % 251) as u8);
        let (a, b, c) = (mk(1), mk(2), mk(3));
        for first in [true, false] {
            let many = yadif_field(&a, &b, &c, 640, 480, first, true);
            let args = Args { prev: &a, cur: &b, next: &c, prev2: if first { &a } else { &b }, next2: if first { &b } else { &c }, w: 640, h: 480, parity: if first { 0 } else { 1 } };
            let mut one = b.clone();
            rebuild(&args, 0, &mut one);
            assert!(many == one, "first={first}");
        }
    }

    #[test]
    fn short_or_empty_planes_are_returned_as_they_are() {
        let tiny = plane(4, 2, |x, y| (x + y * 10) as u8);
        assert_eq!(yadif_field(&tiny, &tiny, &tiny, 4, 2, true, true), tiny);
        assert!(yadif_field(&[], &[], &[], 0, 0, true, true).is_empty());
    }
}

