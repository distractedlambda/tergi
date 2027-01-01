//! How far a list with a selected row is scrolled.

/// The place that a list is scrolled to, for the lists that only find out
/// how many rows they have room for when they are drawn: the planner,
/// menus and dialogs.
///
/// The wheel scrolls the list freely, and can leave the selected row
/// behind. Moving the selection brings it back into view.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListScroll {
    /// The first row shown.
    offset: usize,
    /// How many rows the list had when it was last drawn, and how many it
    /// had room for. A list that was never drawn has neither.
    drawn: Option<(usize, usize)>,
}

impl ListScroll {
    /// The first row shown.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Scroll by `lines`, as the wheel does, up to the ends of the list.
    pub fn scroll_by(&mut self, lines: isize) {
        let (len, height) = self.drawn.unwrap_or_default();
        self.offset = self
            .offset
            .saturating_add_signed(lines)
            .min(len.saturating_sub(height));
    }

    /// Scroll as little as it takes to show row `selected`. Call this
    /// after the user moved the selection to it. A list that wasn't drawn
    /// yet shows its selected row in its first frame anyway.
    pub fn reveal(&mut self, selected: usize) {
        let Some((len, height)) = self.drawn else {
            return;
        };
        if selected >= len {
            return;
        }
        if selected < self.offset {
            self.offset = selected;
        } else if selected >= self.offset + height {
            self.offset = selected + 1 - height;
        }
    }

    /// Get ready to draw the list, with `len` rows and room for `height`
    /// of them, and return the first one to draw.
    ///
    /// When the size changes, a selected row that was on the screen stays
    /// there. In a dialog, `selected` can also be past the end of the
    /// list, on a row below it that is always shown.
    pub fn fit(&mut self, selected: usize, len: usize, height: usize) -> usize {
        // With room for no row at all, keep the place for when there is.
        let size = (len, height.max(1));
        if self.drawn != Some(size) {
            let shown = self.drawn.is_none_or(|(len, height)| {
                selected >= len || (self.offset..self.offset + height).contains(&selected)
            });
            self.drawn = Some(size);
            if shown {
                self.reveal(selected);
            }
        }
        self.scroll_by(0);
        self.offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_frame_shows_the_selected_row() {
        let mut s = ListScroll::default();
        // Nothing is known about the list yet.
        s.scroll_by(3);
        s.reveal(30);
        assert_eq!(s.fit(30, 40, 10), 21);
        assert_eq!(ListScroll::default().fit(5, 40, 10), 0);
    }

    #[test]
    fn scrolls_within_the_list_and_back_to_the_selection() {
        let mut s = ListScroll::default();
        s.fit(0, 40, 10);
        s.scroll_by(5);
        assert_eq!(s.fit(0, 40, 10), 5);
        s.scroll_by(100);
        s.scroll_by(-1);
        assert_eq!(s.fit(0, 40, 10), 29);
        s.reveal(1);
        assert_eq!(s.fit(1, 40, 10), 1);
        // A list that fits doesn't scroll.
        assert_eq!(s.fit(1, 8, 10), 0);
        s.scroll_by(3);
        assert_eq!(s.fit(1, 8, 10), 0);
    }

    #[test]
    fn a_new_size_keeps_the_selected_row_if_it_was_shown() {
        let mut s = ListScroll::default();
        assert_eq!(s.fit(9, 40, 10), 0);
        assert_eq!(s.fit(9, 40, 4), 6);
        assert_eq!(s.fit(9, 40, 0), 9);
        assert_eq!(s.fit(9, 40, 4), 9);
        s.scroll_by(8);
        assert_eq!(s.fit(9, 40, 3), 17);
        // The list got shorter.
        assert_eq!(s.fit(9, 15, 3), 12);
        // A row after the list is always shown, and here it joins it.
        assert_eq!(s.fit(16, 15, 3), 12);
        assert_eq!(s.fit(16, 17, 3), 14);
    }
}
