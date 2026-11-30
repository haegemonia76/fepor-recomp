//! Pairing the draws of two consecutive frames for interpolation (ticket #83, ADR 0019 and 0097).
//!
//! The renderer records every frame as a list of draws. To show an image between frame N-1 and frame N it
//! replays N with each object moved part of the way from where N-1 had it, so it has to know which draw of
//! N-1 is the same object as a draw of N: first by aligning the two lists on the draws' signatures (shader,
//! counts, textures) with a diff, so that a draw added or removed shifts only its neighbours and not the
//! rest of the frame, then by comparing the paired draws' vertices with a tolerance on texture coordinates
//! and colours (a coordinate drifts by 1/1024 per frame on the map while the object is the same one).
//! Nothing here touches the GPU: the functions take bytes and hashes.

/// Largest per-frame movement (in NDC units; the screen is 2 wide) still treated as motion: more is a cut
/// or a teleport and the object is drawn where frame N has it.
pub const MAX_MOVE: f32 = 0.4;

/// Texture coordinates of the same object differ by at most this between two frames. A glyph of a text,
/// or a sprite of a sheet, differs from another by far more (a font cell is 1/16 of the texture).
pub const UV_TOL: f32 = 0.01;

/// Per-channel difference of the two vertex colours of the same object (of 255).
pub const COLOR_TOL: u8 = 24;

/// A full-screen quad whose colour changes by at most this per channel (of 1) between two frames is a fade
/// in progress; more is a cut (the screen goes black at once) and is not blended.
pub const FADE_STEP: f32 = 0.4;

/// A diff costing more edits than this is given up on: the frames are different scenes. The cost of the
/// diff grows with the number of edits (a few milliseconds at this limit with 6000 draws).
const MAX_EDITS: usize = 300;

/// What the matcher reads of a recorded draw.
#[derive(Clone, Copy)]
pub struct Shape<'a> {
    /// Same shader, vertex and index counts and textures (`Renderer::draw`).
    pub sig: u64,
    /// Bytes per vertex: position (4 f32), two colours (4 x u8 each), then 3 f32 per texture coordinate set.
    pub stride: usize,
    pub verts: &'a [u8],
    /// The TEV colour registers and konst colours (`fepor_gx::tev::uniforms`: 32 floats first), which carry
    /// a fade when the game fades with them instead of with the vertex colours.
    pub uniforms: &'a [f32],
}

/// How a draw of frame N relates to frame N-1.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    /// No counterpart in frame N-1 (new, or the lists could not be aligned there).
    Unpaired,
    /// Paired by the alignment but not the same object (other coordinates or colours, a cut): drawn as in N.
    Other,
    /// The same object, at the same place.
    Still,
    /// The same object, moved: drawn part of the way.
    Moving,
    /// A full-screen quad that stays put while its colours change: a fade (or one half of a cross-fade).
    /// Drawn with the colours part of the way, the picture behind it is what the other draws make of it.
    Fade,
}

/// Longest run of draws with the same signature whose pairing is redone by position (the cost is the
/// square of the run).
const MAX_RUN: usize = 128;

/// What leaving a draw of a run unpaired costs against pairing it with one that is `d` away (NDC): pairing
/// is preferred when the draw moved less than this.
const GAP: f32 = MAX_MOVE / 2.0;

/// For each draw of `cur`, the index in `prev` of the draw it is aligned with: the two lists are aligned on
/// the signatures with a diff (`diff`); then in each run of draws that share a signature (the trees of a
/// map, the tiles of a menu) whose length changed, the pairing is redone by position: the run keeps its
/// order but the draw that appeared or disappeared is the one that costs least, not the first or last, so
/// that the others do not each pair with their neighbour.
pub fn align(prev: &[Shape], cur: &[Shape]) -> Vec<Option<usize>> {
    let ps: Vec<u64> = prev.iter().map(|s| s.sig).collect();
    let cs: Vec<u64> = cur.iter().map(|s| s.sig).collect();
    let mut out = diff(&ps, &cs);
    refine(prev, cur, &mut out);
    out
}

/// The centre of a draw in NDC (mean of its vertices in front of the camera).
fn centre(s: &Shape) -> Option<[f32; 2]> {
    let (mut x, mut y, mut n) = (0.0f32, 0.0f32, 0u32);
    for v in s.verts.chunks_exact(s.stride) {
        if let Some([a, b]) = ndc(v) {
            (x, y, n) = (x + a, y + b, n + 1);
        }
    }
    (n > 0).then(|| [x / n as f32, y / n as f32])
}

fn refine(prev: &[Shape], cur: &[Shape], out: &mut [Option<usize>]) {
    let mut taken = vec![false; prev.len()];
    for i in out.iter().flatten() {
        taken[*i] = true;
    }
    let mut j = 0;
    while j < cur.len() {
        let sig = cur[j].sig;
        let mut e = j + 1;
        while e < cur.len() && cur[e].sig == sig {
            e += 1;
        }
        let paired: Vec<usize> = out[j..e].iter().flatten().copied().collect();
        if let (Some(&lo), Some(&hi)) = (paired.iter().min(), paired.iter().max()) {
            let mut a = lo;
            while a > 0 && prev[a - 1].sig == sig {
                a -= 1;
            }
            let mut b = hi + 1;
            while b < prev.len() && prev[b].sig == sig {
                b += 1;
            }
            // a run of the same length is paired in order already (a menu sliding in keeps its glyphs in
            // order however far they move); a run that grew or shrank is ambiguous
            if e - j != b - a && e - j <= MAX_RUN && b - a <= MAX_RUN {
                for i in &paired {
                    taken[*i] = false;
                }
                let cands: Vec<usize> = (a..b).filter(|i| !taken[*i]).collect();
                for slot in &mut out[j..e] {
                    *slot = None;
                }
                for (jj, i) in monotone(&cur[j..e], prev, &cands) {
                    out[j + jj] = Some(i);
                    taken[i] = true;
                }
            }
        }
        j = e;
    }
}

/// The order-keeping pairing of `cur` with `prev[cands[..]]` that costs least: a pair costs the distance
/// between the two draws' centres (and is not allowed beyond `MAX_MOVE`), a draw left out `GAP`.
/// Returns `(index in cur, index in prev)`.
fn monotone(cur: &[Shape], prev: &[Shape], cands: &[usize]) -> Vec<(usize, usize)> {
    let (m, n) = (cur.len(), cands.len());
    let cc: Vec<Option<[f32; 2]>> = cur.iter().map(centre).collect();
    let pc: Vec<Option<[f32; 2]>> = cands.iter().map(|&i| centre(&prev[i])).collect();
    let dist = |x: usize, y: usize| -> f32 {
        match (cc[x], pc[y]) {
            (Some(a), Some(b)) => {
                let d = (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
                if d <= MAX_MOVE {
                    d
                } else {
                    f32::INFINITY
                }
            }
            _ => f32::INFINITY,
        }
    };
    // cost[x][y]: the best cost of pairing the first x draws of cur with the first y candidates
    let mut cost = vec![0.0f32; (m + 1) * (n + 1)];
    let at = |x: usize, y: usize| x * (n + 1) + y;
    for x in 0..=m {
        for y in 0..=n {
            if x == 0 || y == 0 {
                cost[at(x, y)] = GAP * (x + y) as f32;
                continue;
            }
            let skip = (cost[at(x - 1, y)] + GAP).min(cost[at(x, y - 1)] + GAP);
            cost[at(x, y)] = skip.min(cost[at(x - 1, y - 1)] + dist(x - 1, y - 1));
        }
    }
    let (mut x, mut y) = (m, n);
    let mut pairs = Vec::new();
    while x > 0 && y > 0 {
        let d = dist(x - 1, y - 1);
        if d.is_finite() && cost[at(x, y)] == cost[at(x - 1, y - 1)] + d {
            pairs.push((x - 1, cands[y - 1]));
            x -= 1;
            y -= 1;
        } else if cost[at(x, y)] == cost[at(x - 1, y)] + GAP {
            x -= 1;
        } else {
            y -= 1;
        }
    }
    pairs.reverse();
    pairs
}

/// A longest common subsequence of the two signature lists, found with Myers' diff after trimming what they
/// share at both ends: for each element of `cur`, the element of `prev` it is paired with.
fn diff(prev: &[u64], cur: &[u64]) -> Vec<Option<usize>> {
    let mut out = vec![None; cur.len()];
    let head = prev.iter().zip(cur).take_while(|(a, b)| a == b).count();
    for (j, slot) in out.iter_mut().enumerate().take(head) {
        *slot = Some(j);
    }
    let tail = prev[head..]
        .iter()
        .rev()
        .zip(cur[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    for k in 0..tail {
        out[cur.len() - 1 - k] = Some(prev.len() - 1 - k);
    }
    let (a, b) = (&prev[head..prev.len() - tail], &cur[head..cur.len() - tail]);
    if !a.is_empty() && !b.is_empty() {
        if let Some(pairs) = myers(a, b) {
            for (i, j) in pairs {
                out[head + j] = Some(head + i);
            }
        }
    }
    out
}

/// The matching pairs `(index in a, index in b)` of a longest common subsequence, or `None` when it needs
/// more than `MAX_EDITS` insertions and deletions.
fn myers(a: &[u64], b: &[u64]) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = (MAX_EDITS as isize).min(n + m);
    let off = max + 1;
    let mut v = vec![0isize; 2 * max as usize + 3];
    let mut trace: Vec<Vec<i32>> = Vec::new();
    let mut found = None;
    'search: for d in 0..=max {
        trace.push(v.iter().map(|&x| x as i32).collect());
        let mut k = -d;
        while k <= d {
            let go_down =
                k == -d || (k != d && v[(k - 1 + off) as usize] < v[(k + 1 + off) as usize]);
            let mut x = if go_down {
                v[(k + 1 + off) as usize]
            } else {
                v[(k - 1 + off) as usize] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(k + off) as usize] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'search;
            }
            k += 2;
        }
    }
    let last = found?;
    let (mut x, mut y) = (n, m);
    let mut pairs = Vec::new();
    for d in (0..=last).rev() {
        let t = &trace[d as usize];
        let k = x - y;
        let at = |k: isize| t[(k + off) as usize] as isize;
        let go_down = k == -d || (k != d && at(k - 1) < at(k + 1));
        let prev_k = if go_down { k + 1 } else { k - 1 };
        let (px, py) = (at(prev_k), at(prev_k) - prev_k);
        while x > px && y > py && x > 0 && y > 0 {
            x -= 1;
            y -= 1;
            pairs.push((x as usize, y as usize));
        }
        if d > 0 {
            x = px;
            y = py;
        }
    }
    pairs.reverse();
    Some(pairs)
}

fn f32_at(v: &[u8], i: usize) -> f32 {
    f32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]])
}

/// The position of a vertex in NDC, or `None` for one behind the camera.
fn ndc(v: &[u8]) -> Option<[f32; 2]> {
    let w = f32_at(v, 12);
    (w > 0.0).then(|| [f32_at(v, 0) / w, f32_at(v, 4) / w])
}

/// Is `cur` the object `prev` was, and does it move? Same signature and vertex count; colours and texture
/// coordinates within tolerance; every vertex within `MAX_MOVE` of where it was.
pub fn link(prev: Shape, cur: Shape) -> Link {
    let s = cur.stride;
    if prev.sig != cur.sig || prev.stride != s || prev.verts.len() != cur.verts.len() {
        return Link::Other;
    }
    if is_full_screen(cur) && is_full_screen(prev) {
        return fade_link(prev, cur);
    }
    let tol = f32::from(COLOR_TOL);
    let mut still = true;
    for (a, b) in prev.verts.chunks_exact(s).zip(cur.verts.chunks_exact(s)) {
        if a[16..24]
            .iter()
            .zip(&b[16..24])
            .any(|(x, y)| (f32::from(*x) - f32::from(*y)).abs() > tol)
        {
            return Link::Other;
        }
        if (24..s)
            .step_by(4)
            .any(|i| (f32_at(a, i) - f32_at(b, i)).abs() > UV_TOL)
        {
            return Link::Other;
        }
        let (Some(p), Some(c)) = (ndc(a), ndc(b)) else {
            return Link::Other;
        };
        if (p[0] - c[0]).abs() > MAX_MOVE || (p[1] - c[1]).abs() > MAX_MOVE {
            return Link::Other;
        }
        still &= a[..16] == b[..16];
    }
    if still {
        Link::Still
    } else {
        Link::Moving
    }
}

/// A quad (or a triangle) that covers the whole screen: what a fade is drawn with.
fn is_full_screen(d: Shape) -> bool {
    let n = d.verts.len() / d.stride;
    if n == 0 || n > 6 {
        return false;
    }
    let (mut x0, mut x1, mut y0, mut y1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for v in d.verts.chunks_exact(d.stride) {
        let Some([x, y]) = ndc(v) else { return false };
        (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
    }
    x1 - x0 >= 1.8 && y1 - y0 >= 1.8
}

/// Two full-screen draws of the same signature: `Fade` when the quad is where it was and only its colours
/// moved, by a step a fade makes; `Still` when nothing changed.
fn fade_link(prev: Shape, cur: Shape) -> Link {
    let s = cur.stride;
    let mut same = true;
    let mut step = 0.0f32;
    for (a, b) in prev.verts.chunks_exact(s).zip(cur.verts.chunks_exact(s)) {
        if a[..16] != b[..16] || a[24..] != b[24..] {
            return Link::Other;
        }
        same &= a[16..24] == b[16..24];
        for (x, y) in a[16..24].iter().zip(&b[16..24]) {
            step = step.max((f32::from(*x) - f32::from(*y)).abs() / 255.0);
        }
    }
    let n = prev
        .uniforms
        .len()
        .min(cur.uniforms.len())
        .min(UNIFORM_COLOURS);
    same &= prev.uniforms[..n] == cur.uniforms[..n];
    for (x, y) in prev.uniforms[..n].iter().zip(&cur.uniforms[..n]) {
        step = step.max((x - y).abs());
    }
    if same {
        Link::Still
    } else if step <= FADE_STEP {
        Link::Fade
    } else {
        Link::Other
    }
}

/// How many of the uniforms are colours (TEV registers and konst colours): the rest are alpha test settings.
const UNIFORM_COLOURS: usize = 32;

/// The colours of a `Fade` pair `t` of the way from `prev` to `cur`: the vertex colours (bytes) and the
/// uniforms (the first 32 floats move, the alpha test settings are `cur`'s).
pub fn fade(prev: Shape, cur: Shape, t: f32) -> (Vec<u8>, Vec<f32>) {
    let s = cur.stride;
    let mut verts = cur.verts.to_vec();
    for (v, a) in verts.chunks_exact_mut(s).zip(prev.verts.chunks_exact(s)) {
        for k in 16..24 {
            let (p, c) = (f32::from(a[k]), f32::from(v[k]));
            v[k] = (p + (c - p) * t).round().clamp(0.0, 255.0) as u8;
        }
    }
    let mut uniforms = cur.uniforms.to_vec();
    let n = prev.uniforms.len().min(uniforms.len()).min(UNIFORM_COLOURS);
    for (u, p) in uniforms[..n].iter_mut().zip(&prev.uniforms[..n]) {
        *u = p + (*u - p) * t;
    }
    (verts, uniforms)
}

/// The vertices of `cur` with their clip-space positions moved `t` of the way from where `prev` had them
/// (only for a pair `link` called `Moving`); colours and texture coordinates stay those of `cur`.
pub fn lerp(prev: Shape, cur: Shape, t: f32) -> Vec<u8> {
    let s = cur.stride;
    let mut out = cur.verts.to_vec();
    for (v, a) in out.chunks_exact_mut(s).zip(prev.verts.chunks_exact(s)) {
        for k in 0..4 {
            let (p, c) = (f32_at(a, 4 * k), f32_at(v, 4 * k));
            v[4 * k..4 * k + 4].copy_from_slice(&(p + (c - p) * t).to_le_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-vertex draw at clip position `(x, y)` with w = 1, colour `c` and one texture coordinate set.
    fn vert(x: f32, y: f32, c: u8, u: f32) -> Vec<u8> {
        let mut v = Vec::new();
        for f in [x, y, 0.0, 1.0] {
            v.extend(f.to_le_bytes());
        }
        v.extend([c, c, c, 255, 0, 0, 0, 0]);
        for f in [u, 0.5, 1.0] {
            v.extend(f.to_le_bytes());
        }
        v
    }

    fn shape(sig: u64, verts: &[u8]) -> Shape<'_> {
        Shape {
            sig,
            stride: 36,
            verts,
            uniforms: &[],
        }
    }

    #[test]
    fn a_draw_added_in_the_middle_shifts_only_its_neighbours_into_place() {
        let prev = [1, 2, 3, 4, 5, 6, 7, 8];
        let cur = [1, 2, 3, 99, 4, 5, 6, 7, 8];
        let a = diff(&prev, &cur);
        assert_eq!(
            a,
            [
                Some(0),
                Some(1),
                Some(2),
                None,
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7)
            ]
        );
    }

    #[test]
    fn draws_removed_and_added_in_several_places_keep_the_common_ones_paired() {
        let prev: Vec<u64> = (0..200).collect();
        let mut cur = prev.clone();
        cur.remove(150);
        cur.remove(20);
        cur.insert(100, 1000);
        cur.insert(180, 1001);
        let a = diff(&prev, &cur);
        for (j, p) in a.iter().enumerate() {
            match p {
                Some(i) => assert_eq!(
                    prev[*i], cur[j],
                    "paired draws must have the same signature"
                ),
                None => assert!(
                    cur[j] >= 1000,
                    "only the new draws are unpaired, not {}",
                    cur[j]
                ),
            }
        }
        assert_eq!(a.iter().flatten().count(), 198);
    }

    #[test]
    fn repeated_signatures_pair_in_order_and_each_draw_is_used_once() {
        let prev = [7, 7, 7, 7];
        let cur = [7, 7, 7];
        let a = diff(&prev, &cur);
        let used: Vec<usize> = a.iter().flatten().copied().collect();
        assert_eq!(used.len(), 3);
        assert!(used.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn frames_that_share_nothing_pair_nothing() {
        let prev: Vec<u64> = (0..50).collect();
        let cur: Vec<u64> = (100..150).collect();
        assert!(diff(&prev, &cur).iter().all(Option::is_none));
    }

    /// A one-vertex draw standing for a tile at `x`, all tiles with the same signature.
    fn tile(x: f32) -> Vec<u8> {
        vert(x, 0.0, 100, 0.25)
    }

    #[test]
    fn tiles_of_one_signature_pair_with_the_nearest_tile_when_one_enters_the_list() {
        // ten tiles panning by 0.01; the camera moves and an eleventh tile appears first in the list
        let prev: Vec<Vec<u8>> = (0..10).map(|k| tile(k as f32 * 0.1)).collect();
        let mut cur: Vec<Vec<u8>> = (0..10).map(|k| tile(k as f32 * 0.1 + 0.01)).collect();
        cur.insert(0, tile(-0.09));
        let (ps, cs): (Vec<Shape>, Vec<Shape>) = (
            prev.iter().map(|v| shape(7, v)).collect(),
            cur.iter().map(|v| shape(7, v)).collect(),
        );
        let a = align(&ps, &cs);
        // the new tile at -0.09 has no counterpart nearer than 0.4 from tile 0 (at 0): it pairs with nothing
        // or with a tile that `link` will refuse; every other tile pairs with the one it moved from
        for k in 1..11 {
            assert_eq!(a[k], Some(k - 1), "tile {k} must pair with the tile it was");
        }
    }

    #[test]
    fn a_texture_coordinate_that_drifts_a_little_is_the_same_object_a_glyph_change_is_not() {
        let p = vert(0.0, 0.0, 100, 0.25);
        let drift = vert(0.1, 0.0, 100, 0.25 + 1.0 / 1024.0);
        let glyph = vert(0.1, 0.0, 100, 0.25 + 1.0 / 16.0);
        assert_eq!(link(shape(1, &p), shape(1, &drift)), Link::Moving);
        assert_eq!(link(shape(1, &p), shape(1, &glyph)), Link::Other);
    }

    #[test]
    fn a_cut_or_another_signature_is_not_moved_and_a_still_object_is_still() {
        let p = vert(0.0, 0.0, 100, 0.25);
        assert_eq!(
            link(shape(1, &p), shape(1, &vert(0.9, 0.0, 100, 0.25))),
            Link::Other
        );
        assert_eq!(link(shape(1, &p), shape(2, &p)), Link::Other);
        assert_eq!(link(shape(1, &p), shape(1, &p)), Link::Still);
        // a colour that changes a little keeps the object; a big change does not
        assert_eq!(
            link(shape(1, &p), shape(1, &vert(0.0, 0.0, 110, 0.25))),
            Link::Still
        );
        assert_eq!(
            link(shape(1, &p), shape(1, &vert(0.0, 0.0, 200, 0.25))),
            Link::Other
        );
    }

    #[test]
    fn the_interpolated_position_is_part_of_the_way_and_the_rest_comes_from_the_current_frame() {
        let p = vert(0.0, 0.0, 100, 0.25);
        let c = vert(0.2, -0.2, 110, 0.25 + 1.0 / 1024.0);
        let v = lerp(shape(1, &p), shape(1, &c), 0.5);
        assert!((f32_at(&v, 0) - 0.1).abs() < 1e-6);
        assert!((f32_at(&v, 4) + 0.1).abs() < 1e-6);
        assert_eq!(&v[16..], &c[16..]);
    }

    /// A full-screen black quad (4 vertices) with alpha `a`, and the uniforms `u`.
    fn screen(a: u8) -> Vec<u8> {
        let mut out = Vec::new();
        for (x, y) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            out.extend(
                vert(x, y, 0, 0.0)
                    .iter()
                    .enumerate()
                    .map(|(i, b)| if i == 19 { a } else { *b }),
            );
        }
        out
    }

    #[test]
    fn a_full_screen_quad_whose_alpha_moves_is_a_fade_and_its_halfway_alpha_is_the_mean() {
        let (p, c) = (screen(200), screen(160));
        let fade_of = |p: &[u8], c: &[u8]| link(shape(1, p), shape(1, c));
        assert_eq!(fade_of(&p, &c), Link::Fade);
        let (v, _) = fade(shape(1, &p), shape(1, &c), 0.5);
        assert_eq!(v[19], 180);
        assert_eq!(v[36 + 19], 180, "every vertex of the quad");
        // identical: still; a jump to black at once (a cut): not blended
        assert_eq!(fade_of(&p, &p), Link::Still);
        assert_eq!(fade_of(&screen(0), &screen(255)), Link::Other);
    }

    #[test]
    fn the_uniforms_of_a_fade_move_and_the_alpha_test_settings_stay() {
        let verts = screen(255);
        let (mut a, mut b) = ([0.0f32; 36], [0.0f32; 36]);
        a[3] = 1.0;
        b[3] = 0.8;
        a[33] = 7.0;
        b[33] = 9.0;
        let sp = Shape {
            sig: 1,
            stride: 36,
            verts: &verts,
            uniforms: &a,
        };
        let sc = Shape {
            sig: 1,
            stride: 36,
            verts: &verts,
            uniforms: &b,
        };
        assert_eq!(link(sp, sc), Link::Fade);
        let (_, u) = fade(sp, sc, 0.5);
        assert!((u[3] - 0.9).abs() < 1e-6);
        assert_eq!(u[33], 9.0);
    }

    #[test]
    fn a_small_quad_that_changes_colour_is_not_treated_as_a_fade() {
        let (p, c) = (vert(0.0, 0.0, 100, 0.25), vert(0.0, 0.0, 110, 0.25));
        assert_eq!(link(shape(1, &p), shape(1, &c)), Link::Still);
    }
}
