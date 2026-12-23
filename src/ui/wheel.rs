//! The mouse wheel, and swipes on a trackpad, which come as its steps.

use std::time::{Duration, Instant};

use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

/// How long a scroll on one axis blocks scrolling on the other.
pub const SCROLL_LOCK: Duration = Duration::from_millis(100);

/// A step of the wheel, down or to the right, or if it's negative, up or
/// to the left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Lines(isize),
    Columns(isize),
}

/// Reads the steps of the wheel, and keeps a diagonal swipe on a trackpad
/// to one way.
#[derive(Debug, Default)]
pub struct Wheel {
    /// The way the last step scrolled, sideways or not, and when.
    last: Option<(bool, Instant)>,
}

impl Wheel {
    /// The step that a mouse event is, if it's one that should scroll.
    /// Shift with the wheel scrolls sideways.
    ///
    /// A diagonal swipe on a trackpad sends steps on both axes, but the
    /// user almost always means to scroll only one way. So we drop steps
    /// on one axis while the other axis has scrolled within
    /// `SCROLL_LOCK`. Dropped steps don't restart the clock. That lets
    /// the other axis take over soon after the first one stops.
    pub fn step(&mut self, m: &MouseEvent) -> Option<Step> {
        let shift = m.modifiers.contains(KeyModifiers::SHIFT);
        let (sideways, step) = match m.kind {
            MouseEventKind::ScrollDown => (shift, 1),
            MouseEventKind::ScrollUp => (shift, -1),
            MouseEventKind::ScrollRight => (true, 1),
            MouseEventKind::ScrollLeft => (true, -1),
            _ => return None,
        };
        let now = Instant::now();
        if let Some((axis, t)) = self.last
            && axis != sideways
            && now.duration_since(t) < SCROLL_LOCK
        {
            return None;
        }
        self.last = Some((sideways, now));
        Some(if sideways {
            Step::Columns(step)
        } else {
            Step::Lines(step)
        })
    }
}
