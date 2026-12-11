//! Deinterlacing of the movie frames (ADR 0098). The game's THP movies are interlaced: the two fields of a
//! frame are a 60th of a second apart, so moving edges comb (every other line shifted). The frame is all the
//! renderer has, so the filter is spatial: the odd lines are rebuilt from the even ones around them (along the
//! edge that runs through the pixel, so diagonals stay clean) wherever they comb. A line that sticks out the
//! same way from both of its neighbours, while those two agree, is a comb tooth; where a block of the picture
//! is full of teeth it is moving, and every odd line of it is rebuilt. A still picture keeps its full detail.

/// How far (in texels) the edge direction is searched for on each side.
const REACH: i32 = 3;
/// Comb size (in units of two grey levels, minus the difference of the neighbours) under which a line is left alone.
const COMB_MIN: i32 = 4;
/// Comb size over which a tooth is rebuilt entirely, blended in between.
const COMB_FULL: f32 = 24.0;
/// The block that decides a region moves: this many texels wide, this many odd lines high.
const BLOCK: (usize, usize) = (16, 3);
/// The share of teeth in a block over which the whole block is rebuilt (fully at twice this).
const BLOCK_SHARE: f32 = 0.18;


/// Deinterlace one plane in place (the odd lines are rebuilt where they comb). `px` is `w * h` texels of 4
/// bytes decoded from an intensity texture (all four channels equal, what `texture::decode` makes of I8); only
/// the first channel is read, all four written.
pub fn comb_filter(px: &mut [u8], w: usize, h: usize) {
    if w == 0 || h < 3 || px.len() < w * h * 4 {
        return;
    }
    let src: Vec<u8> = px.chunks_exact(4).take(w * h).map(|p| p[0]).collect();
    // only the lines of one field are rewritten (the odd ones, from the even ones around them): rewriting
    // every line from its neighbours would just swap the two fields
    let rows: Vec<usize> = (1..h - 1).step_by(2).collect();
    let nr = rows.len();
    let mut comb = vec![0i32; nr * w];
    let mut tooth = vec![0f32; nr * w];
    for (r, &y) in rows.iter().enumerate() {
        for x in 0..w {
            let (a, c, b) = (
                src[(y - 1) * w + x] as i32,
                src[y * w + x] as i32,
                src[(y + 1) * w + x] as i32,
            );
            // how far the line is from the mean of its neighbours (doubled), against how far apart they are
            let k = (2 * c - (a + b)).abs() - 2 * (a - b).abs() - COMB_MIN;
            comb[r * w + x] = k;
            tooth[r * w + x] = if k > 0 { 1.0 } else { 0.0 };
        }
    }
    // the share of teeth around each pixel: a box (BLOCK.0 across, BLOCK.1 lines high), separable
    let (bw, bh) = BLOCK;
    let mut across = vec![0f32; nr * w];
    for r in 0..nr {
        let line = &tooth[r * w..(r + 1) * w];
        let mut prefix = vec![0f32; w + 1];
        for x in 0..w {
            prefix[x + 1] = prefix[x] + line[x];
        }
        for x in 0..w {
            let (lo, hi) = (x.saturating_sub(bw / 2), (x + bw / 2).min(w));
            across[r * w + x] = (prefix[hi] - prefix[lo]) / (hi - lo) as f32;
        }
    }
    for (r, &y) in rows.iter().enumerate() {
        let (r0, r1) = (r.saturating_sub(bh / 2), (r + bh / 2 + 1).min(nr));
        for x in 0..w {
            let share = (r0..r1).map(|q| across[q * w + x]).sum::<f32>() / (r1 - r0) as f32;
            let k = comb[r * w + x];
            let own = (k as f32 / COMB_FULL).clamp(0.0, 1.0);
            let block = ((share - BLOCK_SHARE) / BLOCK_SHARE).clamp(0.0, 1.0);
            let t = own.max(block);
            if t <= 0.0 {
                continue;
            }
            let (above, below) = (&src[(y - 1) * w..y * w], &src[(y + 1) * w..(y + 2) * w]);
            let v = edge_mean(above, below, x);
            let c = src[y * w + x] as f32;
            let v = (c + t * (v - c)).round().clamp(0.0, 255.0) as u8;
            let at = (y * w + x) * 4;
            px[at..at + 4].fill(v);
        }
    }
}

/// The mean of the texels above and below `x` along the direction (within `REACH`) in which they differ least:
/// the centre first, so that a flat area is the plain mean.
fn edge_mean(above: &[u8], below: &[u8], x: usize) -> f32 {
    let w = above.len() as i32;
    let at = |row: &[u8], i: i32| row[i.clamp(0, w - 1) as usize] as i32;
    let x = x as i32;
    let mut best = ((at(above, x) - at(below, x)).abs(), at(above, x) + at(below, x));
    for d in 1..=REACH {
        for s in [-d, d] {
            let (p, q) = (at(above, x + s), at(below, x - s));
            let cost = (p - q).abs();
            if cost < best.0 {
                best = (cost, p + q);
            }
        }
    }
    best.1 as f32 / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(w: usize, h: usize, f: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        (0..w * h).flat_map(|i| [f(i % w, i / w); 4]).collect()
    }

    #[test]
    fn a_comb_becomes_smooth_and_a_still_picture_is_untouched() {
        // a vertical edge shifted by 8 texels on every other line: the comb of a moving object
        let mut moving = plane(32, 16, |x, y| if x < 12 + 8 * (y % 2) { 40 } else { 200 });
        let before = moving.clone();
        comb_filter(&mut moving, 32, 16);
        assert_ne!(moving, before);
        // the teeth are gone: the lines now agree with their neighbours across the combed columns
        let at = |p: &[u8], x: usize, y: usize| p[(y * 32 + x) * 4];
        for y in 1..14 {
            assert_eq!(at(&moving, 16, y), at(&moving, 16, y + 1), "line {y}");
        }
        // a gradient, a soft edge and a flat area do not comb
        for f in [
            (|x: usize, _y: usize| (x * 6) as u8) as fn(usize, usize) -> u8,
            |_x, y| (y * 12) as u8,
            |_x, _y| 90,
        ] {
            let mut still = plane(32, 16, f);
            let before = still.clone();
            comb_filter(&mut still, 32, 16);
            assert_eq!(still, before);
        }
    }

    #[test]
    fn a_one_line_spike_counts_as_a_comb_tooth_and_the_plane_edges_are_safe() {
        // a bright line on a dark ground sticks out of both neighbours: the filter takes it for a comb tooth,
        // which is the price of working on one frame (it is how single-frame deinterlacers behave)
        let mut p = plane(8, 7, |_, y| if y == 3 { 255 } else { 0 });
        comb_filter(&mut p, 8, 7);
        assert_eq!(p[(3 * 8) * 4], 0);
        // the edges of the plane are never read outside it
        let mut tiny = plane(4, 2, |_, y| y as u8 * 100);
        comb_filter(&mut tiny, 4, 2);
    }
}
