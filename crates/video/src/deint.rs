//! Deinterlacing of the movie frames (ADR 0098). The game's THP movies are interlaced: the two fields of a
//! frame are a 60th of a second apart, so moving edges comb (every other line shifted). The frame is all the
//! renderer has, so the filter is a spatial, per-pixel one: a line that sticks out the same way from both
//! of its neighbours, while those two agree, is a comb tooth and becomes their mean; a line that fits between
//! them (a static picture, a soft edge) is left alone, so a still frame keeps its full height of detail.

/// Deinterlace one plane in place (the odd lines are rebuilt where they comb). `px` is `w * h` texels of 4 bytes decoded from an intensity texture (all
/// four channels equal, what `texture::decode` makes of I8); only the first channel is read, all four written.
pub fn comb_filter(px: &mut [u8], w: usize, h: usize) {
    if w == 0 || h < 3 || px.len() < w * h * 4 {
        return;
    }
    let src: Vec<u8> = px.chunks_exact(4).take(w * h).map(|p| p[0]).collect();
    // only the lines of one field are rewritten (the odd ones, from the even ones around them): rewriting
    // every line from its neighbours would just swap the two fields
    for y in (1..h - 1).step_by(2) {
        for x in 0..w {
            let (a, c, b) = (
                src[(y - 1) * w + x] as i32,
                src[y * w + x] as i32,
                src[(y + 1) * w + x] as i32,
            );
            let mean2 = a + b;
            // how far the line is from the mean of its neighbours (doubled), against how far apart they are
            let off = (2 * c - mean2).abs();
            let apart = 2 * (a - b).abs();
            let comb = off - apart - 6;
            if comb <= 0 {
                continue;
            }
            // a full replacement from 40 over, blended in below that
            let t = (comb as f32 / 40.0).min(1.0);
            let v = c as f32 + t * (mean2 as f32 / 2.0 - c as f32);
            let v = v.round().clamp(0.0, 255.0) as u8;
            let at = (y * w + x) * 4;
            px[at..at + 4].fill(v);
        }
    }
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
