//! The launcher's small sums, with no drawing and nothing of Windows in them: which result Quick Look goes to next, how a
//! scroll moves, and where a caret is in text that runs over several lines.

/// The next result Quick Look can show, from row `at` of `n` (`up`: the one before). None: there is none that way.
pub fn look_next(n: usize, at: usize, up: bool, can: impl Fn(usize) -> bool) -> Option<usize> {
    if up {
        (0..at.min(n)).rev().find(|&i| can(i))
    } else {
        (at + 1..n).find(|&i| can(i))
    }
}
