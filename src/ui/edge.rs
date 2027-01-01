//! Scrolling while a drag that selects something is held at an edge of
//! what it selects from, to select more than a screen.
//!
//! The terminal only says when the mouse moves to another cell. So the
//! scrolling goes by time instead: a line as the mouse gets to the edge,
//! and then another each `INTERVAL` while it's there, whether it moves
//! along the edge or stays where it is. The main loops wait for that with
//! `wait`.

use std::time::{Duration, Instant};

/// The time between two steps.
pub const INTERVAL: Duration = Duration::from_millis(40);

/// The edges that the mouse is at, as the way to scroll there: columns
/// and lines, each -1 for left or up, 1 for right or down, or 0.
pub type Edges = (isize, isize);

/// Says when a drag at an edge scrolls.
#[derive(Debug, Default)]
pub struct EdgeScroll {
    /// The edges that the drag started at and hasn't left yet. They don't
    /// scroll, so that the first line on screen can be selected from.
    from: Edges,
    /// When the next step is due, while the mouse is at an edge.
    due: Option<Instant>,
}

impl EdgeScroll {
    /// The button went down with the mouse at `edges`.
    pub fn start(&mut self, edges: Edges) {
        *self = EdgeScroll {
            from: edges,
            due: None,
        };
    }

    /// How far to scroll now, with the mouse held at `edges`.
    pub fn step(&mut self, edges: Edges, now: Instant) -> Edges {
        let armed = |from: &mut isize, edge: isize| {
            if *from == edge {
                return 0;
            }
            *from = 0;
            edge
        };
        let by = (
            armed(&mut self.from.0, edges.0),
            armed(&mut self.from.1, edges.1),
        );
        if by == (0, 0) {
            self.due = None;
            return by;
        }
        if self.due.is_some_and(|due| now < due) {
            return (0, 0);
        }
        // A step that comes late, after a slow frame, isn't made up for.
        self.due = Some(now + INTERVAL);
        by
    }

    /// Stop until the mouse moves again.
    pub fn stop(&mut self) {
        self.due = None;
    }

    /// When to scroll again if the mouse doesn't move until then.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }
}

/// Wait until `due`, or forever without one.
pub async fn wait(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_by_time_while_the_mouse_is_at_an_edge() {
        let mut e = EdgeScroll::default();
        let t = Instant::now();
        e.start((0, 0));
        assert_eq!(e.step((0, 0), t), (0, 0));
        assert_eq!(e.due(), None);
        // A step at once, and then none until the next is due, however
        // often the mouse moves.
        assert_eq!(e.step((0, 1), t), (0, 1));
        assert_eq!(e.due(), Some(t + INTERVAL));
        assert_eq!(e.step((0, 1), t + INTERVAL / 2), (0, 0));
        assert_eq!(e.step((1, 1), t + INTERVAL / 2), (0, 0));
        assert_eq!(e.due(), Some(t + INTERVAL));
        assert_eq!(e.step((1, 1), t + INTERVAL), (1, 1));
        // A late step is only one.
        assert_eq!(e.step((0, 1), t + INTERVAL * 9), (0, 1));
        assert_eq!(e.due(), Some(t + INTERVAL * 10));
        // Away from the edge, nothing is due.
        assert_eq!(e.step((0, 0), t + INTERVAL * 9), (0, 0));
        assert_eq!(e.due(), None);
    }

    #[test]
    fn an_edge_that_the_drag_started_at_scrolls_once_it_was_left() {
        let mut e = EdgeScroll::default();
        let t = Instant::now();
        e.start((-1, -1));
        assert_eq!(e.step((-1, -1), t), (0, 0));
        assert_eq!(e.due(), None);
        // Each way on its own.
        assert_eq!(e.step((0, -1), t), (0, 0));
        assert_eq!(e.step((-1, -1), t), (-1, 0));
        e.stop();
        assert_eq!(e.step((0, 1), t), (0, 1));
        e.stop();
        assert_eq!(e.step((0, -1), t), (0, -1));
    }
}
