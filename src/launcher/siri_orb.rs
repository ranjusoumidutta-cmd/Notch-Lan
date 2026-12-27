//! p604: the second Siri orb style ("glass wave", chosen in Settings): a glass ball, dark above and clear below, with
//! one wave of white light rolling round inside it while you talk.
//!
//! Nothing here is painted in colour. There is one white light, and red, green and blue each see it at a slightly
//! different moment: blue a little ahead, red a little behind. Where the wave stands still (the top and the bottom of
//! its roll) the three agree and it is white; where it moves they part into a rainbow, and the glow, the ball's edge
//! and the dark pockets part with it. (Measured from a reference, fitted over 36 frames in a row.)
//! - The wave always rolls the same way round, from right to left; a louder voice makes it taller and quicker.
//! - The light is three ribbons, one behind the other in time: together where the wave stands still (one thick white
//!   body), apart where it moves (separate soft lines).
//! - The ball's edge lights up beside whichever side the wave has swung to, brighter the closer it is, and a thin film
//!   of light joins it to the surface, leaving rounded dark pockets between them.
//!
//! - The ball itself is never quite still: it drifts and breathes a little, on a slow round of about two seconds.
//!
//! The picture is only math (no drawing calls), so it can be checked anywhere.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

/// Whether the glass wave orb is chosen (set each frame from the launcher's settings).
pub(super) fn set_on(v: bool) {
    ON.store(v, Ordering::Relaxed);
}

pub(super) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Where the wave is: how far round it has rolled (radians), how far behind the last ribbon trails (radians), how
/// tall it is (of the ball's radius), and how much it is talking (0 - 1).
#[derive(Clone, Copy)]
pub(super) struct Motion {
    pub(super) roll: f32,
    pub(super) trail: f32,
    pub(super) amp: f32,
    pub(super) talk: f32,
    /// how far a loud word floods the ball with each colour (0 - 1): one leaps ahead, the others catch up
    pub(super) flood: [f32; 3],
    /// how far each colour has burst into the ball, above the wave and below it, from the left, the middle, the right (0 - 1)
    pub(super) burst: [[[f32; 3]; 2]; 3],
    /// how far the colours have come apart (0 - 1)
    pub(super) split: f32,
    /// where along the ball each colour swells from (-1 left, 1 right)
    pub(super) from: [f32; 3],
    /// and how far each has pushed out of it (0 - 1)
    pub(super) pulse: [f32; 3],
    /// where the ball has drifted to (right, up) and how much bigger it is, of its radius
    pub(super) drift: [f32; 3],
}

#[derive(Clone, Copy)]
struct Roll {
    roll: f32,
    speed: f32,
    amp: f32,
    talk: f32,
    slow: f32,
    flood: [f32; 3],
    /// which colour leads this word, and whether the word has been counted
    burst: [[[f32; 3]; 2]; 3],
    beat: f32,
    /// which spot the light swells from now, and where each colour is on its way there
    spot: f32,
    from: [f32; 3],
    pulse: [f32; 3],
    split: f32,
    lead: usize,
    struck: bool,
    voice: f32,
    loud: f32,
    /// p607: a very loud word's burst: how far it is out, how strong it is, and how long since it began (seconds)
    peak: f32,
    force: f32,
    since: f32,
    last_t: f32,
}

thread_local! {
    static ROLL: Cell<Roll> = const {
        Cell::new(Roll { roll: 1.9, speed: SPEED.0, amp: AMP.0, talk: 0.0, slow: 0.0, flood: [0.0; 3], burst: [[[0.0; 3]; 2]; 3], beat: 0.0, spot: 0.0, from: [0.0; 3], pulse: [0.0; 3], split: 0.0, lead: 0, struck: false, voice: 0.0, loud: 0.0, peak: 0.0, force: 0.0, since: 9.0, last_t: -1.0 })
    };
}

/// How tall the wave is, and how fast it rolls (radians a second): quiet, and at full voice.
/// (p608: 0.150 and 0.480 before: a thinner line in the pauses, a taller wave on a word)
const AMP: (f32, f32) = (0.100, 0.520);
const SPEED: (f32, f32) = (2.8, 14.0);
/// How far the last ribbon trails the first: at rest, and more with every step of speed.
const TRAIL: (f32, f32) = (0.050, 0.034);

/// Where the ball has drifted to at `t`: two slow rounds that never quite repeat, sideways, up and down, and in size.
/// (Measured: about 2 % of its radius each way and 3 % in size, once every two seconds, talking or not.)
fn drift(t: f32) -> [f32; 3] {
    let wave = |a: f32, b: f32| 0.78 * (3.05 * t + a).cos() + 0.22 * (1.83 * t + b).cos();
    [0.016 * wave(0.0, 0.7), 0.021 * wave(-2.4, 2.1), 0.015 * wave(0.8, 4.0)]
}

/// Rolls the wave on to time `t` (seconds) for the voice's loudness `level` (0 - about 2) and returns it. Everything
/// is eased, and the roll only ever goes forward, so no word can make it jump.
pub(super) fn motion(t: f32, level: f32) -> Motion {
    ROLL.with(|c| {
        let mut st = c.get();
        let mut left = if st.last_t < 0.0 { 0.0 } else { (t - st.last_t).clamp(0.0, 0.1) };
        st.last_t = t;
        let x = level / 1.6;
        let want = ss(0.18, 1.00, x);
        while left > 0.0 {
            let h = left.min(1.0 / 120.0);
            left -= h;
            let to = |v: &mut f32, goal: f32, up: f32, down: f32| {
                *v += (goal - *v) * (1.0 - (-h * if goal > *v { up } else { down }).exp());
            };
            // is somebody talking? it stays yes across the little gaps between words, and lets go only in silence
            to(&mut st.voice, ss(0.05, 0.16, x), 26.0, 2.6);
            let on = ss(0.12, 0.62, st.voice);
            // (and how loudly, over the last half second: a quiet voice keeps the ball calmer)
            to(&mut st.loud, x, 6.0, 2.2);
            to(&mut st.talk, want, 30.0, 9.0);
            to(&mut st.slow, st.talk, 3.0, 5.0);
            // (every word starts with a kick: what is louder than a moment ago goes further, then settles)
            let kick = (st.talk - st.slow).max(0.0);
            // p607: what the voice does goes into the one wave, word by word: it swells with each and falls back to the thin
            // line of light in the little gaps between them (it used to stay full for as long as anyone was talking)
            let k = on * (0.04 + 0.86 * st.talk + 0.46 * kick + 0.22 * st.peak);
            to(&mut st.speed, SPEED.0 + (SPEED.1 - SPEED.0) * on * (0.62 * st.talk + 0.9 * kick), 26.0, 8.0);
            if kick > 0.16 && !st.struck {
                st.lead = (st.lead + 1) % 3;
            }
            st.struck = if st.struck { kick > 0.07 } else { kick > 0.16 };
            // the ball fills with colour only for a split second, on a word much louder than those before it, and not again
            // for a while (Apple's does it about a third of a second; it used to go on all the time)
            st.since += h;
            if st.since > 0.85 && x > 0.62 && x > 1.22 * st.loud {
                st.since = 0.0;
                st.force = ss(0.45, 0.95, x);
            }
            to(&mut st.peak, if st.since < 0.20 { st.force } else { 0.0 }, 24.0, 10.0);
            let blast = 1.35 * st.peak;
            let full = 0.55 * st.peak * (1.0 - 0.72 * blast);
            for (c, f) in st.flood.iter_mut().enumerate() {
                let after = (c + 3 - st.lead) % 3;
                // (the leader also goes a little further than there is room for, so its colour stands alone out there)
                let goal = full * RISE.min(1.0) * [1.0 + 0.45 * kick, 1.0, 1.0 - 0.25 * kick][after];
                to(f, goal, [55.0, 24.0, 15.0][after], [12.0, 9.0, 7.0][after]);
            }
            // a loud word bursts: every colour takes a part of the ball for itself, above the wave or below it, and they
            // trade places about ten times a second for as long as it is loud
            st.beat = (st.beat + h * (6.0 + 6.5 * blast)) % PARTS.len() as f32;
            to(&mut st.split, 0.95 * st.peak, 30.0, 14.0);
            // (the light pushes out of one spot along the middle, lets go, and the next push comes from another: it sinks
            // back first and moves while it is thin, so it never slides; the colours follow each other out)
            st.spot = (st.spot + h * (6.0 + 6.5 * blast) * 0.26) % SPOTS.len() as f32;
            let spot = SPOTS[(st.spot as usize).min(SPOTS.len() - 1)];
            let since = st.spot.fract();
            for c in 0..3 {
                let late = 0.05 * ((c + st.spot as usize) % 3) as f32;
                let out = if since < 0.20 + late { 0.10 } else { 1.0 - 0.35 * (since - 0.20 - late) };
                to(&mut st.pulse[c], out, 34.0, 30.0);
                to(&mut st.from[c], st.split * (1.30 * spot[0] + 0.9 * spot[c + 1]), 30.0, 30.0);
            }
            let now = PARTS[(st.beat as usize).min(PARTS.len() - 1)];
            // (the light comes in from several places at once, and no two of them keep the same time)
            let step = st.beat as usize;
            for (c, (sides, parts)) in st.burst.iter_mut().zip(now).enumerate() {
                for (i, (places, part)) in sides.iter_mut().zip(parts).enumerate() {
                    for (j, (v, p)) in places.iter_mut().zip(part).enumerate() {
                        let pace = [1.0, 0.74, 0.52][(c + i + j + step) % 3];
                        to(v, (blast * p * RISE.powf(0.7)).min(1.0), 95.0 * pace, 42.0 * pace);
                    }
                }
            }
            // (the wave itself stays low while the ball fills: it is the light that bursts, not one tall peak)
            to(&mut st.amp, AMP.0 + (AMP.1 - AMP.0) * k * (1.0 - 0.25 * blast.min(1.0)) * RISE.powf(0.8), 32.0, 12.0);
            st.roll = (st.roll + st.speed * h) % std::f32::consts::TAU;
        }
        c.set(st);
        Motion {
            roll: st.roll,
            trail: TRAIL.0 + (st.speed - SPEED.0).max(0.0) * TRAIL.1,
            amp: st.amp,
            talk: st.talk,
            flood: st.flood,
            burst: st.burst,
            split: st.split,
            from: st.from,
            pulse: st.pulse,
            drift: drift(t),
        }
    })
}

/// How far a loud voice lifts the light (1 = the usual).
const RISE: f32 = 0.90;

/// The most columns the picture can have.
const MAXN: usize = 512;
/// How far red trails green and blue leads it (radians of the roll).
/// What each colour (red, green, blue) takes in a burst, one beat after another: above the wave, then below it, each
/// from the left, the middle and the right.
const PARTS: [[[[f32; 3]; 2]; 3]; 8] = [
    [
        [[0.7, 0.04, 0.0], [0.5, 0.57, 0.84]],
        [[1.0, 0.94, 1.0], [0.4, 0.37, 0.14]],
        [[0.0, 0.14, 0.85], [0.3, 0.27, 0.04]],
    ],
    [
        [[0.04, 0.24, 0.59], [0.55, 0.5, 0.44]],
        [[0.64, 0.24, 0.04], [0.5, 0.55, 0.44]],
        [[0.09, 0.04, 0.24], [0.0, 0.0, 0.04]],
    ],
    [
        [[0.29, 0.5, 0.84], [0.31, 0.3, 0.08]],
        [[0.19, 0.5, 0.44], [0.11, 0.3, 0.18]],
        [[0.69, 0.3, 0.04], [0.81, 0.4, 0.58]],
    ],
    [
        [[0.33, 0.88, 0.95], [0.04, 0.0, 0.0]],
        [[0.43, 0.78, 0.35], [0.44, 0.5, 0.6]],
        [[0.23, 0.08, 0.0], [0.94, 1.0, 1.0]],
    ],
    [
        [[0.28, 0.35, 0.04], [0.75, 0.2, 0.0]],
        [[0.28, 0.4, 0.24], [0.0, 0.55, 0.8]],
        [[0.08, 0.0, 0.54], [0.1, 0.0, 0.1]],
    ],
    [
        [[1.0, 0.7, 0.13], [0.08, 0.08, 0.11]],
        [[0.1, 0.2, 0.08], [0.33, 0.48, 0.61]],
        [[0.0, 0.0, 0.18], [0.48, 0.48, 0.71]],
    ],
    [
        [[0.0, 0.1, 0.18], [0.9, 0.08, 0.0]],
        [[0.4, 0.34, 0.18], [0.1, 0.08, 0.2]],
        [[0.8, 0.44, 0.13], [0.0, 0.08, 0.3]],
    ],
    [
        [[0.18, 0.15, 0.08], [0.0, 0.49, 1.0]],
        [[0.08, 0.25, 0.48], [0.5, 0.59, 0.4]],
        [[0.48, 0.15, 0.38], [0.8, 0.19, 0.0]],
    ],
];

/// Where along the ball the light swells from, one spot after another, and how far to the side of it each colour is.
const SPOTS: [[f32; 4]; 8] = [
    [0.30, -0.30, 0.06, 0.12],
    [-0.26, 0.08, -0.10, 0.28],
    [0.10, 0.24, -0.22, -0.04],
    [-0.36, -0.04, 0.22, 0.06],
    [0.36, 0.06, -0.24, -0.10],
    [-0.12, -0.26, 0.10, 0.20],
    [0.24, 0.10, 0.08, -0.32],
    [-0.32, 0.28, 0.04, -0.08],
];

const PART: [f32; 3] = [-0.346, 0.0, 0.333];

/// How bright the first, the last and the middle ribbon are, and what is between them.
const GAIN: (f32, f32, f32, f32) = (4.737, 2.6, 1.2, 0.5635);
/// Half a ribbon's width: at the ends, more in the middle, more where the wave stands still; and how long the middle is.
const WIDE: (f32, f32, f32, f32) = (0.0722, 0.0562, 0.023, 0.3793);
/// How far in from the light's edge a ribbon's middle lies (of its half width).
const INSET: f32 = 0.2254;
/// How far along the ball the light stays bright, and what is left of it at the ends.
const BAND: f32 = 0.3;
const ENDS: f32 = 0.0279;
/// How dark the glass is: at the bottom, more toward the surface, and how much of that in the middle.
const SMOKE: (f32, f32, f32) = (0.0954, 0.8458, 0.7264);

fn ss(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 0 to 1 over `w` either side of nothing (the soft edge of a ribbon).
#[inline(always)]
fn edge(x: f32, w: f32) -> f32 {
    let t = (x / w * 0.5 + 0.5).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// What is above nothing, with a soft start.
#[inline(always)]
fn pos(x: f32, soft: f32) -> f32 {
    0.5 * (x + (x * x + soft).sqrt())
}

/// The smaller of two distances, their corner rounded over `r`.
#[inline(always)]
fn smin(a: f32, b: f32, r: f32) -> f32 {
    let h = (r - (a - b).abs()).max(0.0) / r;
    a.min(b) - h * h * r * 0.25
}

/// One colour's view of the light down one column of the picture.
#[derive(Clone, Copy, Default)]
struct Col {
    /// the wave's first ribbon, and the light's top, middle and bottom
    y: f32,
    top: f32,
    mid: f32,
    bot: f32,
    /// how bright the solid body is, and the ribbon along its top and its bottom, the middle one and what is between
    solid: f32,
    edge: [f32; 2],
    inner: f32,
    fill: f32,
    /// how far in from the top and the bottom those ribbons lie, how wide they are, and where the middle one is
    wide: [f32; 2],
    core: f32,
    /// how much the glow leaves by the top (1) or by the bottom (0)
    up: f32,
    /// how brightly the ball's edge is lit above and below, and the film beside it
    rim: [f32; 2],
    film: [f32; 2],
    /// a loud word's flood: how far it swells from the wave, up and down, and from the ball's edge above and below
    swell: [f32; 2],
    edge_in: f32,
    /// how far this colour has burst, above and below
    burst: [f32; 2],
    /// and how fast the dark closes in here
    close: f32,
    /// how strongly it lights this column, and how softly it ends there
    pour: f32,
    /// how much of this colour is left here, away from the light's heart
    keep: f32,
    melt: f32,
    /// how brightly the surface catches on the ball's edge where it meets it, and how high
    catch: f32,
    at: f32,
}

/// A ribbon across: flat on top, falling quickly to nothing at its edges.
#[inline(always)]
fn ribbon(x: f32) -> f32 {
    let x2 = x * x;
    if x2 > 2.6 {
        0.0
    } else {
        (-x2 * x2).exp()
    }
}

/// Paints the orb into `px` (premultiplied BGRA, `n` x `n`; the ball's radius is `1 / ext` of half the picture, the
/// rest is room for its shadow). `m` is where the wave is (from `motion`), `s` how far the light has come in.
pub(super) fn pixels(px: &mut [u32], n: usize, ext: f32, m: &Motion, s: f32) {
    let n = n.min(MAXN);
    if px.len() < n * n || n < 4 {
        return;
    }
    let s = ss(0.0, 1.0, s);
    // the ball drifts and breathes, swells a little while it talks, and gives slightly as the wave passes
    let [dx, dy, breath] = m.drift;
    let grow = (1.0 + 0.020 * m.talk) * (1.0 + breath);
    let give = 0.008 * m.talk * (2.0 * m.roll).cos();
    let (sx, sy) = (1.0 / (grow * (1.0 + give)), 1.0 / (grow * (1.0 - give)));
    let step = 2.0 * ext / n as f32;
    let half = 0.5 * step;
    let px1 = step * sx;
    let amp = m.amp * s;
    let near1 = (amp / 0.25).min(1.0);
    // how strongly the wave lights the glass round it
    let big = (amp / 0.25).powf(1.547).min(2.032);
    let loud = ss(0.15, 0.42, amp);
    // (the light's edges: crisp, but never finer than the picture can show)
    let crisp = (0.034 + 0.010 * (1.0 - near1)).max(1.1 * px1);

    // p607: in a burst the three colours swell nearly together, so its body is white and they show along its edges only
    let mut m = *m;
    let was = m.burst;
    for (c, sides) in m.burst.iter_mut().enumerate() {
        for (i, places) in sides.iter_mut().enumerate() {
            for (j, v) in places.iter_mut().enumerate() {
                let all = (was[0][i][j] + was[1][i][j] + was[2][i][j]) / 3.0;
                // (and it swells in the middle: toward the ball's sides the light stays the wave's thin line)
                *v = (0.80 * all + 0.20 * was[c][i][j]) * if j == 1 { 1.0 } else { 0.45 };
            }
        }
    }
    let m = &m;
    let mut cols = [[Col::default(); 3]; MAXN];
    // (for each column: how bright the ribbons and the glow are, how soft the ribbons' edges, how near the ends)
    let mut along = [[0f32; 8]; MAXN];
    for x in 0..n {
        let u = (-ext + half + step * x as f32 - dx) * sx;
        if u.abs() >= 1.0 {
            continue;
        }
        let heart = (m.from[0] + m.from[1] + m.from[2]) / 3.0;
        let uh = u - heart;
        let gauss = |w: f32| (-(u / w) * (u / w)).exp();
        let near = |w: f32| (-(uh / w) * (uh / w)).exp();
        let env = (gauss(0.7875) * (1.0 - 0.8 * m.split) + 0.8 * m.split * near(0.46)) * (1.0 - u * u)
            + 0.4971 * ss(0.50, 1.0, u.abs());
        // (the light sinks a little before the ball's edge, and catches again on it)
        let dip = 1.0 - 0.3221 * ss(0.45, 0.70, u.abs()) * (1.0 - ss(0.80, 0.95, u.abs()));
        let am = ((-(uh.abs() / (BAND - 0.2248 * (1.0 - near1))).powf(2.3)).exp() + ENDS * (1.0 - gauss(0.60))) * dip;
        // (the coloured ribbons run on toward the ends, past the white middle)
        let ar = ((-(uh.abs() / (0.36 - 0.2248 * (1.0 - near1))).powf(2.3)).exp() + ENDS * (1.0 - gauss(0.60))) * dip;
        let clear = SMOKE.1 * (SMOKE.2 + (1.0 - SMOKE.2) * ss(0.05, 0.75, u.abs()));
        along[x] = [
            am,
            near(0.3715),
            crisp * (1.0 + 2.0 * ss(0.25, 0.80, u.abs())),
            0.0595 * s * dip,
            clear,
            ss(0.30, 0.72, u.abs()),
            gauss(0.5468),
            ar,
        ];
        // half the light's own thickness, and how wide its ribbons are: widest in the middle, narrow at the ends
        let own = 0.0726 * gauss(0.5121) * (amp / 0.3).powf(2.19) + 0.0019;
        let gu = gauss(WIDE.3) * amp / 0.35;
        for (c, part) in PART.iter().enumerate() {
            let fl = m.flood[c];
            // (this colour swells from its own spot)
            let uc = u - m.from[c];
            // (a round, liquid bump: broad on top, with soft feet)
            let round = 1.0 / (1.0 + (uc / 0.420).powi(4)) * (1.0 - 0.6 * ss(0.45, 0.95, uc.abs()));
            let own_at = |w: f32| (-(uc / w) * (uc / w)).exp();
            // (the ball's edge parts the colours a little more than the wave does)
            let far = part * 1.112;
            // (what this colour takes here, above and below: it comes in from the left, the middle and the right)
            let (left, right) = (ss(-0.02, 0.95, -u), ss(-0.02, 0.95, u));
            let burst = m.burst[c].map(|p| p[0] * left + p[1] * (1.0 - left - right) + p[2] * right);
            // (it closes in fastest in the middle and at the sides, so the dark between them holds on as two ovals)
            let near_it = (1.0 - m.split) + m.split * (0.40 + (1.15 - 0.40) * round * (0.4 + 0.6 * m.pulse[c]));
            let close =
                near_it * (1.25 - 0.6 * ss(0.0, 0.56, (u - 0.8 * m.from[c]).abs()) + 0.45 * ss(0.7, 0.98, u.abs()));
            // (the roll goes forward in time, and the last ribbon is where the wave was)
            let turn = m.roll + 1.426 * u;
            // (the colours spread a little further where a loud wave turns, so its top does not burn plain white)
            // (which way this colour swells while the ball is flooded: they do not swell together, so each shows)
            let wide_turn = 0.5 + 0.5 * (m.roll + part * 2.2 + 0.9 * u).cos();
            // (where the light runs out to the ball's edge: each side takes its turn, and each colour comes a little
            // before or after the others, so it joins at one place while it thins and lets go at another)
            // (what swells out of the white is coloured: here one colour holds back, there another)
            let tint = 0.5 - 0.5 * (m.roll + part * 4.2 - 1.6 * u).cos();
            let arm = (0.5 + 0.5 * (m.roll + part * 3.0 + 1.25 * u).cos()).powf(1.3);
            let lack = (0.5 - 0.5 * (m.roll + part * 5.6 + 2.2 * u).cos()).powi(2) * ss(0.16, 0.52, uh.abs()) * m.split;
            let keep = 1.0 - 0.80 * lack;
            let crest = loud * turn.cos() * turn.cos();
            let part = part * (1.0 + 0.32 * m.split) * (1.0 + 0.3 * crest * (1.0 - fl.min(1.0)));
            let ph = m.roll + part + 1.426 * u + 0.1501 * u * u;
            let (sin, cos) = ph.sin_cos();
            let lead = amp * cos;
            let (y0, y2) = (env * lead, env * amp * 0.965 * (ph - m.trail - 0.25 * crest * (1.0 - fl.min(1.0))).cos());
            let (dm, mid) = (y0 - y2, 0.5 * (y0 + y2));
            let h = 0.5 * (dm * dm + 0.0009).sqrt() + own;
            // solid where the wave stands still, parting into ribbons where it moves
            let moving = (ss(0.30, 1.0, sin.abs()) * (0.75 + 0.25 * loud)).max(0.55 * crest);
            let first = 0.5 - 0.5 * (sin / 0.25).tanh();
            let (w0, w2) = (WIDE.0 + gu * (WIDE.1 + WIDE.2 * cos * cos), WIDE.0 + gu * 0.035);
            let lit = |k: f32| {
                let reach = amp * (m.roll + far + k * u).cos();
                [pos(reach, 0.0163) / 0.38, pos(-reach, 0.0163) / 0.38]
            };
            let (ltop, lbot) = (GAIN.0 * first + GAIN.1 * (1.0 - first), GAIN.0 * (1.0 - first) + GAIN.1 * first);
            cols[x][c] = Col {
                y: y0,
                // (a tall crest rounds off under the glass, it never comes to a point)
                top: smin(mid + h, 0.66, 0.50),
                mid,
                bot: -smin(h - mid, 0.66, 0.50),
                solid: if c == 1 { 1.078 } else { 1.0 } * 4.8 * (1.0 - moving),
                edge: [moving * ltop, moving * lbot],
                inner: moving * GAIN.2,
                fill: moving * GAIN.3,
                wide: [w0 * first + w2 * (1.0 - first), w0 * (1.0 - first) + w2 * first],
                core: mid - 0.12 * dm,
                up: edge(lead, 0.9292),
                catch: 0.29 + 0.3355 * near1,
                at: 0.035 + 0.6951 * amp * (m.roll + part - 0.0736 + 0.7713 * u).cos(),
                rim: lit(0.6435).map(|l| (1.397 * big + 0.187) * l),
                swell: {
                    // (fullest in the middle, and gone before the sides)
                    let g = 0.32 * fl * (0.6 + 1.05 * fl * fl).min(2.2) * own_at(0.460);
                    // (and the wave lifts a little toward wherever this colour is coming in)
                    let lift = burst
                        .map(|b| RISE.sqrt() * (0.05 * b + 0.36 * m.pulse[c] * round * (0.45 * m.split + 0.55 * b)));
                    [
                        keep * lift[0] + g * (0.46 + (1.0 - 0.46) * wide_turn),
                        keep * lift[1] + g * (1.0 - (1.0 - 0.46) * wide_turn),
                    ]
                },
                edge_in: 0.085 * fl * arm,
                burst,
                close,
                keep,
                pour: keep * fl * (2.8 * own_at(0.440) * (1.0 - 0.55 * tint) + 1.5 * arm * ss(0.25, 0.75, u.abs())),
                melt: 0.042 + 0.085 * ss(0.15, 0.70, u.abs()) * (1.0 - 0.85 * arm),
                film: lit(1.345).map(|l| (0.0345 + 0.1155 * big.min(2.0)) * l),
            };
        }
    }

    // the ball's edge takes the colour of whatever stands highest beneath it: green over green, red over red, and white
    // only where all three stand level (or, for a hand's width, right above the crest, where it burns brightest)
    if m.split > 0.01 {
        for x in 0..n {
            let u = (-ext + half + step * x as f32 - dx) * sx;
            if u.abs() >= 1.0 {
                continue;
            }
            let from = (((u * 0.62 / sx + dx + ext) / step) as usize).min(n - 1);
            let hot = 0.38 * (-(u / 0.20) * (u / 0.20)).exp();
            for i in 0..2 {
                let high: [f32; 3] = std::array::from_fn(|c| {
                    let k = &cols[from][c];
                    if i == 0 {
                        k.top + k.swell[0] + 0.5 * k.burst[0]
                    } else {
                        k.swell[1] - k.bot + 0.5 * k.burst[1]
                    }
                });
                let best = high[0].max(high[1]).max(high[2]);
                for c in 0..3 {
                    let w = (-(best - high[c]) / 0.075).exp().max(0.07).max(hot);
                    let w = 1.0 + (w - 1.0) * m.split;
                    cols[x][c].rim[i] *= w;
                    cols[x][c].film[i] *= w;
                }
            }
        }
    }

    // (how high the light has risen above the wave, and below it)
    let high: [f32; 2] = std::array::from_fn(|i| ss(0.42, 0.80, m.burst.iter().flat_map(|c| c[i]).fold(0.0, f32::max)));
    let sway = [dx / 0.016, dy / 0.021];
    let edge_px = n as f32 * 0.5 / ext;
    let line_w = 0.012f32.max(0.7 * px1);
    // (the pockets sit close to the glass while it is quiet, and round off more as it talks)
    let (pocket, floor) = (0.9686 - 0.0504 * near1, 0.0455 + 0.104 * near1);
    let glow0 = 0.8009 + 1.432 * near1;
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    for y in 0..n {
        let ay = ext - half - step * y as f32;
        let v = (ay - dy) * sy;
        let row = &mut px[y * n..(y + 1) * n];
        for (x, o) in row.iter_mut().enumerate() {
            let ax = -ext + half + step * x as f32;
            let u = (ax - dx) * sx;
            let d = (u * u + v * v).sqrt();
            let cover = ((1.0 - d) * edge_px * grow + 0.5).clamp(0.0, 1.0);
            // the soft shadow round the ball, a little lower than it (gone before the picture's own edge)
            let shadow = if cover < 1.0 {
                let sd = (u * u + (v + 0.07) * (v + 0.07)).sqrt();
                let room = ss(0.0, 0.10, ext - ax.abs().max(ay.abs()));
                0.20 * (1.0 - ss(0.88, 1.22, sd)) * (1.0 - cover) * room
            } else {
                0.0
            };
            if cover <= 0.0 {
                *o = to8(shadow) << 24;
                continue;
            }
            let [am, ag, soft, hair, clear, side, far, ar] = along[x];
            // the glass: smoky black above the surface, clearing downward below it, clearest at the bottom
            let below = SMOKE.0 + clear * ss(-0.98, 0.15, v);
            // (the surface rides on the wave, so no dark seam is left under it)
            let over = edge(v - cols[x][1].mid, 0.155);
            let a = below + (0.962 - below) * over;
            // (the light on the ball's edge widens toward the surface: that is the curved outline of the dark pockets)
            let inside = (0.984 - d).max(0.0);
            let near_v = (-(v / 0.2093) * (v / 0.2093)).exp();
            // (a soft glow just inside the glass, and the crisp bright line of the edge itself: both die off quickly)
            let rad = if inside < 0.35 {
                0.8677 * (-inside / (0.0483 * (1.0 - 0.45 * m.split) * (1.0 + 0.9347 * near_v))).exp()
                    + 0.388 * (-inside / 0.01).exp()
            } else {
                0.0
            };
            let thin = (0.988 - d).max(0.0) / line_w;
            let line = (0.26 + 0.001 * v.max(0.0)) * (0.35 + 0.65 * s) / (1.0 + thin * thin);
            // (the room's own light, which stays put on the glass: upper left, and its echo lower right)
            let slant = (0.5 * v - 0.866 * u) / d.max(0.001);
            let line = line
                + 0.4342
                    * ss(0.4516, 0.98, slant.abs())
                    * rad
                    * (0.35 + 0.65 * s)
                    * (1.0 - 0.75 * m.split)
                    * if slant > 0.0 { 1.0 } else { 0.7811 };
            // the four dark ovals of a full ball: how far inside one this is (they lie along the ball's edge, and grow and
            // shrink a little against each other, so they never look like a face)
            let oval = if m.split > 0.01 {
                let (au, av) = (u.abs(), v.abs());
                let own = 1.0
                    + 0.36 * if u > 0.0 { sway[0] } else { -sway[0] }
                    + 0.14 * if u * v > 0.0 { sway[1] } else { -sway[1] };
                let (a, b) = ((0.66 * au + 0.75 * av - 0.70) / 0.105, (0.75 * au - 0.66 * av) / 0.20);
                0.105 * (own - (a * a + b * b).sqrt())
            } else {
                -1.0
            };
            let deep = if v < 0.0 && m.split > 0.01 {
                let b = cols[x].iter().map(|k| k.burst[1]).fold(0.0, f32::max);
                ss(0.0, 0.30, -v) * ss(0.35, 0.95, b)
            } else {
                0.0
            };
            let a = a + (0.78 - a).max(0.0) * 0.70 * deep;
            let mut lit = [0f32; 3];
            for (c, out) in lit.iter_mut().enumerate() {
                let k = &cols[x][c];
                let (dt, db) = (k.top - v, v - k.bot);
                let mut l = 0.0;
                if dt > -soft && db > -soft {
                    // inside the light: its solid body, or the ribbons it parts into
                    let cut = edge(dt - 0.005, soft) * edge(db - 0.005, soft);
                    let q = (v - k.core) / 0.045;
                    let ribbons =
                        k.edge[0] * ribbon(dt / k.wide[0] - INSET) + k.edge[1] * ribbon(db / k.wide[1] - INSET);
                    l += cut
                        * (ar * ribbons
                            + am * (k.solid
                                + k.fill
                                + if k.inner > 0.0 && q * q < 6.0 { k.inner * (-q * q).exp() } else { 0.0 }));
                }
                // the glow past the edge the wave leans to: a tight one, and a wide low one that reaches the glass
                // (neither may creep back into the light, or it would wash the colours out)
                // (which of the two it is changes over softly across the light's middle, so no crease shows there)
                let e = if v > k.mid { -dt } else { -db };
                let above = ss(-0.05, 0.05, v - k.mid);
                let lean = k.up * above + (1.0 - k.up) * (1.0 - above);
                let wide = 0.1872 * above + 0.3466 * (1.0 - above);
                let keep = if e >= 0.0 { 1.0 } else { (-(e / 0.05) * (e / 0.05)).exp() };
                let (t, w, b) = (e.max(0.0) / 0.065, e.max(0.0) / 0.896, e.max(0.0) / 0.108);
                l += keep
                    * (lean * (ag * glow0 / (1.0 + t * t) + far * wide * big * (1.0 - 0.7 * m.split) / (1.0 + w * w))
                        + 0.6282 * ag * s / (1.0 + b * b));
                // the surface, a hairline out to the glass
                let sl = (v - k.y) / 0.0133;
                l += hair / (1.0 + sl * sl);
                let near = (v - k.at) / 0.1;
                if rad > 0.01 {
                    l += k.catch * rad * (-near * near).exp();
                }
                // the ball's edge beside the wave, and the film of light joining it to the surface
                for (i, vv) in [v, -v].into_iter().enumerate() {
                    if vv > -0.16 || (rad > 0.01 && vv - if i == 0 { k.at } else { -k.at } > -0.06) {
                        l += k.rim[i] * rad * ss(-0.06, 0.1988, vv - if i == 0 { k.at } else { -k.at });
                        if side > 0.0 {
                            // (the pocket's wall: it leaves the ball's edge near the surface and curls into the wave)
                            let q = smin(pocket + 0.044 * ss(0.10, 0.50, vv) - d, vv - floor, 0.3433);
                            let wall = if q > 0.0 {
                                1.0 / (1.0 + (q / 0.0391) * (q / 0.0391))
                            } else {
                                0.555 + (1.0 - 0.555) / (1.0 + (q / 0.0594) * (q / 0.0594))
                            };
                            // (and a brighter line where it runs along the ball's edge)
                            let hook = (-(q / 0.030 + 0.4) * (q / 0.030 + 0.4)).exp() * ss(0.72, 0.92, d);
                            l += side * k.film[i] * (wall + 0.7279 * hook) * edge(vv + 0.01, 0.15);
                        }
                    }
                }
                let [bu, bd] = k.burst;
                if k.pour + bu + bd > 0.01 {
                    // (it hugs the ball's edge only beside the wave, and thins to nothing as it climbs, but for a burst)
                    // (the two halves hand over softly inside the light)
                    let top = ss(-0.26, 0.26, v - k.mid);
                    let mix = |a: [f32; 2]| a[0] * top + a[1] * (1.0 - top);
                    let burst = mix(k.burst);
                    let climb = 0.2 * ss(0.02, 0.5, v.abs()) * (1.0 - burst).max(0.0);
                    let wall = 0.99 - d - k.edge_in + climb;
                    let over = v - smin(k.top + k.swell[0], 0.84, 0.44);
                    let under = -smin(k.swell[1] - k.bot, 0.84, 0.44) - v;
                    // (the dark closes in from every side at once, till it pinches into small ovals)
                    let q =
                        smin(over.max(under), wall, 0.26 - 0.10 * m.split) - 0.42 * RISE.powf(0.8) * burst * k.close;
                    // (but four small dark ovals always stay open, each a little nearer or farther for each colour)
                    let q = -smin(-q, -(oval + 0.07 * PART[c] * if u * v > 0.0 { 1.0 } else { -1.0 }), 0.26);
                    let melt = (k.melt * (1.0 - 0.62 * burst.min(1.0))).max(1.2 * px1 - 0.03);
                    l += (k.pour * 0.7 + 2.8 * k.keep * k.keep * ss(0.0, 0.42, burst)) * (1.0 - ss(-0.03, melt, q));
                    // (and glows softly past its own edge)
                    let past = q.max(0.0) / 0.085;
                    if past < 5.0 {
                        l += 0.75 * ss(0.03, 0.5, burst + 0.6 * k.pour.min(1.0)) * (-past).exp();
                    }
                }
                *out = l * s + line;
            }
            // (each colour bleeds a very little into its neighbours, as light does)
            // (and where only red and blue cross they warm to white, not magenta)
            // where the light has risen high it draws a thin white line on the ball's very edge, which fades into the
            // colours beside it and lets go again as the light sinks
            let e = (0.985 - d).max(0.0) / 0.013f32.max(px1);
            if m.split > 0.01 && e < 5.0 {
                let i = usize::from(v < 0.0);
                let here = cols[x].iter().map(|k| k.burst[i]).fold(0.0, f32::max);
                let hot = 2.60 * high[i] * ss(0.25, 0.75, here) * ss(0.10, 0.60, v.abs()) * (-e).exp() * m.split;
                for l in lit.iter_mut() {
                    *l += hot;
                }
            }
            let [r, g, b] = lit;
            let g = g + 0.65 * (r.min(b) - g).max(0.0);
            // (and stands out from them a little)
            let mean = (r + g + b) / 3.0;
            let [r, g, b] = [r, g, b].map(|l| (l + (0.10 * m.split - 0.12 * (1.0 - m.split)) * (l - mean)).max(0.0));
            let shade = 0.0333 * over;
            let rgb =
                [0.975 * r + 0.015 * g + 0.01 * b, 0.012 * r + 0.976 * g + 0.012 * b, 0.03 * r + 0.015 * g + 0.955 * b]
                    .map(|l| 1.0 - (1.0 - shade) * (-l).exp());
            let mx = rgb[0].max(rgb[1]).max(rgb[2]);
            let a = a * (1.0 - mx) + mx;
            *o = (to8(a * cover + shadow) << 24)
                | (to8(rgb[0] * cover) << 16)
                | (to8(rgb[1] * cover) << 8)
                | to8(rgb[2] * cover);
        }
    }
}
