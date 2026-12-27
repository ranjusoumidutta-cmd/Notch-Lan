//! p614: whether a small picture has writing in it: the glass of the Control Center and of the menu bar's widgets blurs more
//! where there is text behind it, and only there.
//!
//! Writing is lines of quick light and dark changes from left to right (the stems of the letters) on an even background.
//! A photo has such changes too, but no even background; a window's edge or an icon has only a few.

/// How far the light has to go up or down again to count as a change (0 - 255).
const SWING: i32 = 16;
/// The farthest two changes may lie apart in a word (pixels of the half-size picture the glass is made of).
const NEAR: usize = 9;
/// The fewest changes that make a word, and the shortest one.
const CHANGES: usize = 5;
const SHORT: usize = 8;
/// The picture is looked at in squares of about this size, and in each this much of it has to be one shade (the page), with
/// the rest nearly all on one side of it: letters are darker than their page, or lighter, while the grain of a photo is both.
const SQUARE: usize = 24;
const EVEN: f32 = 0.28;
const BOTH: f32 = 0.35;

/// How much of the picture words cover (0 - 1): `luma` is its brightness, row by row, `w` wide.
pub fn share(luma: &[u8], w: usize) -> f32 {
    if w < SHORT || luma.len() < w * 3 {
        return 0.0;
    }
    let h = luma.len() / w;
    let (nx, ny) = ((w / SQUARE).max(1), (h / SQUARE).max(1));
    let even = backgrounds(luma, w, h, nx, ny);
    let (mut last, mut row) = (vec![false; w], vec![false; w]);
    let mut covered = 0usize;
    for y in 0..h {
        row.fill(false);
        changes(&luma[y * w..(y + 1) * w], |a, b| {
            for x in a..=b {
                row[x] = even[(y * ny / h) * nx + x * nx / w];
            }
        });
        // (a letter is a few rows tall: a single row of changes is a dotted line)
        covered += row.iter().zip(&last).filter(|(a, b)| **a && **b).count();
        std::mem::swap(&mut row, &mut last);
    }
    covered as f32 / (w * h) as f32
}

/// The stretches of a row with many changes close together, from the first of them to the last.
fn changes(row: &[u8], mut word: impl FnMut(usize, usize)) {
    // (the lightest and darkest since the last change, and where)
    let (mut lo, mut hi) = ((i32::from(row[0]), 0), (i32::from(row[0]), 0));
    let mut up: Option<bool> = None;
    let (mut from, mut to, mut n) = (0usize, 0usize, 0usize);
    let mut end = |from: usize, to: usize, n: usize| {
        if n >= CHANGES && to - from >= SHORT {
            word(from, to);
        }
    };
    for (x, v) in row.iter().enumerate() {
        let v = i32::from(*v);
        if v > hi.0 {
            hi = (v, x);
        }
        if v < lo.0 {
            lo = (v, x);
        }
        // (it turned: the last peak, or the last dip, was a change)
        let turn = if up != Some(false) && hi.0 - v >= SWING {
            up = Some(false);
            lo = (v, x);
            Some(hi.1)
        } else if up != Some(true) && v - lo.0 >= SWING {
            up = Some(true);
            hi = (v, x);
            Some(lo.1)
        } else {
            None
        };
        if let Some(at) = turn {
            if n > 0 && at.saturating_sub(to) > NEAR {
                end(from, to, n);
                n = 0;
            }
            if n == 0 {
                from = at;
            }
            to = at;
            n += 1;
        }
    }
    end(from, to, n);
}

/// Which squares have a page under them: see `SQUARE`.
fn backgrounds(luma: &[u8], w: usize, h: usize, nx: usize, ny: usize) -> Vec<bool> {
    let mut shades = vec![[0u32; 64]; nx * ny];
    for (y, row) in luma.chunks_exact(w).enumerate() {
        for (x, v) in row.iter().enumerate() {
            shades[(y * ny / h) * nx + x * nx / w][usize::from(v >> 2)] += 1;
        }
    }
    shades
        .iter()
        .map(|s| {
            let sum = |a: usize, b: usize| s[a.min(64)..b.min(64)].iter().sum::<u32>() as f32;
            // (the page: the two neighbouring shades most of it has)
            let page = (0..63).max_by_key(|&k| s[k] + s[k + 1]).unwrap_or(0);
            let (dark, light) = (sum(0, page.saturating_sub(2)), sum(page + 4, 64));
            sum(page, page + 2) >= EVEN * sum(0, 64) && dark.min(light) <= BOTH * dark.max(light)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::share;

    const W: usize = 80;
    const H: usize = 40;

    fn page(f: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        (0..W * H).map(|i| f(i % W, i / W)).collect()
    }

    /// Lines of writing: stems two or three pixels apart, words of nine to a dozen, four rows tall with four rows between.
    fn text(x: usize, y: usize, ink: u8, paper: u8) -> u8 {
        let gap = x % 14 > 10;
        let stem = [true, false, false, true, false, true, false, true, false, false, true][(x % 14).min(10)];
        if y % 8 < 4 && !gap && stem {
            ink
        } else {
            paper
        }
    }

    /// Always the same "random" numbers.
    fn grain(x: usize, y: usize) -> i32 {
        let h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
        let h = (h ^ (h >> 15)).wrapping_mul(0xC2B2_AE3D);
        ((h >> 16) % 256) as i32
    }

    #[test]
    fn writing_is_found_dark_or_light() {
        for (ink, paper) in [(20, 255), (120, 250), (230, 30), (110, 40)] {
            let s = share(&page(|x, y| text(x, y, ink, paper)), W);
            assert!(s > 0.10, "{ink} on {paper}: {s}");
        }
        // (one line of it is enough)
        let s = share(&page(|x, y| if (16..24).contains(&y) { text(x, y, 20, 255) } else { 255 }), W);
        assert!(s > 0.05, "one line: {s}");
    }

    #[test]
    fn what_is_no_writing_is_not_taken_for_it() {
        let none = |name: &str, v: Vec<u8>| assert!(share(&v, W) < 0.02, "{name}: {}", share(&v, W));
        none("an empty page", page(|_, _| 255));
        none("a soft wallpaper", page(|x, y| (x + y * 2) as u8));
        none("a window's edge", page(|x, _| if x < 40 { 30 } else { 240 }));
        none(
            "a button and its icon",
            page(|x, y| if (20..50).contains(&x) && (10..30).contains(&y) { 90 } else { 230 }),
        );
        none("grain", page(|x, y| (110 + grain(x, y) / 5) as u8));
        none("a busy photo", page(|x, y| grain(x / 2, y / 2) as u8));
        none("one dotted line", page(|x, y| if y == 20 && x % 4 < 2 { 0 } else { 255 }));
    }

    #[test]
    fn a_piece_too_small_to_tell_is_left_as_it_is() {
        assert_eq!(share(&[], 0), 0.0);
        assert_eq!(share(&[0, 255, 0, 255], 4), 0.0);
        assert_eq!(share(&[255; 20], 10), 0.0);
        // (any size is looked at without going past its end)
        for (w, h) in [(8, 3), (9, 47), (25, 49), (71, 23), (512, 5)] {
            share(&vec![7; w * h], w);
        }
    }
}
