//! How a long menu fits on the screen: its height is capped at the room there is, and the rest of its rows scroll.
//! (Only numbers, no drawing, so it can be tested on its own.)

/// How much of a row the soft edge at the top or bottom covers.
pub const EDGE: f32 = 26.0;

/// Where the open list is scrolled to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scroll {
    /// The place shown now, on its way to `to`.
    pub at: f32,
    pub to: f32,
    /// The furthest it goes (0: everything fits).
    pub max: f32,
}

impl Scroll {
    /// The height the panel gets of the `full` one its rows ask for, with `room` on the screen.
    pub fn fit(&mut self, full: f32, room: f32) {
        self.max = (full - room.max(1.0)).max(0.0);
        self.to = self.to.clamp(0.0, self.max);
        self.at = self.at.clamp(0.0, self.max);
    }

    /// One frame of the glide.
    pub fn step(&mut self, dt: f32, still: bool) {
        self.at += (self.to - self.at) * (1.0 - (-18.0 * dt).exp());
        if still || (self.to - self.at).abs() < 0.4 {
            self.at = self.to;
        }
    }

    /// The wheel or a trackpad: `rows` (up is positive) of `row_h`. False when there is nothing to scroll.
    pub fn wheel(&mut self, rows: f32, row_h: f32) -> bool {
        if self.max <= 0.0 {
            return false;
        }
        self.to = (self.to - rows * row_h).clamp(0.0, self.max);
        true
    }

    /// Bring what lies from `top` to `bottom` (in the whole list) into the `view` high window, clear of the soft edges.
    pub fn reveal(&mut self, top: f32, bottom: f32, view: f32) {
        let mut to = self.to;
        if bottom + EDGE > to + view {
            to = bottom + EDGE - view;
        }
        if top - EDGE < to {
            to = top - EDGE;
        }
        self.to = to.clamp(0.0, self.max);
    }

    /// How deep the soft edges are: none at an end that is reached.
    pub fn edges(&self) -> (f32, f32) {
        (self.at.min(EDGE), (self.max - self.at).min(EDGE))
    }
}
