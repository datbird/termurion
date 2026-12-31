//! Grid resize and reflow.

use std::cmp::{Ordering, max, min};
use std::mem;

use crate::index::{Boundary, Column, Line};
use crate::term::cell::{Flags, ResetDiscriminant};

use crate::grid::row::Row;
use crate::grid::{Dimensions, Grid, GridCell};

impl<T: GridCell + Default + PartialEq + Clone> Grid<T> {
    /// Resize the grid's width and/or height.
    pub fn resize<D>(&mut self, reflow: bool, lines: usize, columns: usize)
    where
        T: ResetDiscriminant<D>,
        D: PartialEq,
    {
        let _ = self.resize_with_reflow_delta(reflow, lines, columns);
    }

    /// Termurion patch: resize returning the `abs_base` delta caused strictly by column reflow
    /// (`grow_columns`/`shrink_columns`), excluding `resize_lines`.
    pub fn resize_with_reflow_delta<D>(&mut self, reflow: bool, lines: usize, columns: usize) -> i64
    where
        T: ResetDiscriminant<D>,
        D: PartialEq,
    {
        // Use a blank template carrying only the current background (including dual-mode dark bg)
        // for cells created during resize.
        let blank = T::blank_from(&self.cursor.template);
        let template = mem::replace(&mut self.cursor.template, blank);

        // Termurion patch 34: ConPTY reflows the old screen into the new size in one step, so
        // with fewer rows the columns change first (at the old height, where the text still
        // fits) and the rows after; otherwise the rows come first, as upstream does.
        let columns_first = self.grow_keeps_rows && reflow && lines < self.lines;
        if !columns_first {
            self.resize_lines(lines);
        }

        let abs_before_cols = self.dropped as i64 + self.history_size() as i64;
        match self.columns.cmp(&columns) {
            Ordering::Less => self.grow_columns(reflow, columns),
            Ordering::Greater => self.shrink_columns(reflow, columns),
            Ordering::Equal => (),
        }
        let reflow_delta = (self.dropped as i64 + self.history_size() as i64) - abs_before_cols;

        if columns_first {
            self.resize_lines(lines);
        }

        // Restore template cell.
        self.cursor.template = template;
        reflow_delta
    }

    fn resize_lines<D>(&mut self, lines: usize)
    where
        T: ResetDiscriminant<D>,
        D: PartialEq,
    {
        match self.lines.cmp(&lines) {
            Ordering::Less => self.grow_lines(lines),
            Ordering::Greater => self.shrink_lines(lines),
            Ordering::Equal => (),
        }
    }

    /// Add lines to the visible area.
    ///
    /// Alacritty keeps the cursor at the bottom of the terminal as long as there
    /// is scrollback available. Once scrollback is exhausted, new lines are
    /// simply added to the bottom of the screen.
    fn grow_lines<D>(&mut self, target: usize)
    where
        T: ResetDiscriminant<D>,
        D: PartialEq,
    {
        let lines_added = target - self.lines;

        // Need to resize before updating buffer.
        self.raw.grow_visible_lines_with(target, &self.cursor.template);
        self.lines = target;

        let history_size = self.history_size();
        let mut from_history = if self.grow_keeps_rows { 0 } else { min(history_size, lines_added) };
        // Termurion patch 66.
        let capped = self.pull_cap.filter(|&cap| cap < from_history);
        if let Some(cap) = capped {
            from_history = cap;
        }

        // Move existing lines up for every line that couldn't be pulled from history.
        let dropped = self.dropped;
        if from_history != lines_added {
            let delta = lines_added - from_history;
            self.scroll_up(&(Line(0)..Line(target as i32)), delta);
        }

        // Move cursor down for every line pulled from history.
        self.saved_cursor.point.line += from_history;
        self.cursor.point.line += from_history;

        self.display_offset = self.display_offset.saturating_sub(lines_added);
        if capped.is_some() {
            // Termurion patch 66: the rows left in history stay, a full one too: what the
            // scroll above pushed out there was the blank rows the growth added.
            self.dropped = dropped;
            self.decrease_scroll_limit(self.history_size().saturating_sub(history_size - from_history));
        } else {
            self.decrease_scroll_limit(lines_added);
        }
    }

    /// Remove lines from the visible area.
    ///
    /// The behavior in Terminal.app and iTerm.app is to keep the cursor at the
    /// bottom of the screen. This is achieved by pushing history "out the top"
    /// of the terminal window.
    ///
    /// Alacritty takes the same approach.
    fn shrink_lines<D>(&mut self, target: usize)
    where
        T: ResetDiscriminant<D>,
        D: PartialEq,
    {
        // Scroll up to keep content inside the window.
        let required_scrolling = (self.cursor.point.line.0 as usize + 1).saturating_sub(target);
        if required_scrolling > 0 {
            self.scroll_up(&(Line(0)..Line(self.lines as i32)), required_scrolling);

            // Clamp cursors to the new viewport size.
            self.cursor.point.line = min(self.cursor.point.line, Line(target as i32 - 1));
        }

        // Clamp saved cursor, since only primary cursor is scrolled into viewport.
        self.saved_cursor.point.line = min(self.saved_cursor.point.line, Line(target as i32 - 1));

        self.raw.rotate((self.lines - target) as isize);
        self.raw.shrink_visible_lines(target);
        self.lines = target;
    }

    /// Termurion patch: removes every row from `line` to the bottom of the screen, scrollback
    /// included when `line` is in it. Blank rows fill the screen from there down; the rows
    /// above keep their places.
    pub fn cut_from(&mut self, line: Line) {
        let (lines, columns) = (self.lines, self.columns);
        // Raw storage is bottom first: the bottom screen row is index 0.
        let mut rows = self.raw.take_all();
        let remove = ((lines as i64 - line.0 as i64).max(0) as usize).min(rows.len());
        rows.drain(..remove);
        let blanks = remove.min(lines).max(lines.saturating_sub(rows.len()));
        let mut new_raw: Vec<Row<T>> = (0..blanks).map(|_| Row::new(columns)).collect();
        new_raw.append(&mut rows);
        self.raw.replace_inner(new_raw);
        self.display_offset = min(self.display_offset, self.history_size());
    }

    /// Termurion patch: replaces rows `first..=last` with `with` (top first) and returns the
    /// removed rows, top first. Rows above slide down (pulled from history) when fewer
    /// come back, and up into history when more come back; a cursor below the range keeps
    /// its row, and one above it moves with its row.
    pub fn splice(&mut self, first: Line, last: Line, with: Vec<Row<T>>) -> Vec<Row<T>> {
        self.splice_counted(first, last, with).0
    }

    /// Termurion patch: `splice` returning `(removed_rows, added_fitted_row_count)`.
    pub fn splice_counted(&mut self, first: Line, last: Line, with: Vec<Row<T>>) -> (Vec<Row<T>>, usize) {
        let (lines, columns) = (self.lines, self.columns);
        // Raw storage is bottom first: the bottom screen row is index 0.
        let mut rows = self.raw.take_all();
        let top = rows.len() as i64 - 1;
        let index = |l: Line| (lines as i64 - 1 - l.0 as i64).clamp(0, top) as usize;
        let (lo, hi) = (index(last), index(first));
        // Rows saved at another width (a fold, before a resize) take the current width: a
        // narrower row grows, a wider one wraps onto more rows.
        let mut fitted: Vec<Row<T>> = Vec::with_capacity(with.len());
        for mut row in with {
            if row.len() < columns {
                row.grow_with(columns, &T::default());
            }
            while row.len() > columns {
                let (time, block, porthole, alt, rtl, bidi_dir) = (row.time, row.block, row.porthole, row.alt, row.rtl, row.bidi_dir);
                let Some(mut rest) = row.shrink(columns) else { break };
                if let Some(cell) = row.last_mut() {
                    cell.flags_mut().insert(Flags::WRAPLINE);
                }
                fitted.push(row);
                let occ = rest.len();
                if occ < columns {
                    rest.resize_with(columns, T::default);
                }
                row = Row::from_vec(rest, occ);
                row.time = time;
                row.block = block;
                row.porthole = porthole;
                row.alt = alt;
                row.rtl = rtl;
                row.bidi_dir = bidi_dir;
            }
            fitted.push(row);
        }
        let (taken, added) = (hi - lo + 1, fitted.len());
        let mut removed: Vec<Row<T>> = rows.splice(lo..=hi, fitted.into_iter().rev()).collect();
        removed.reverse();
        if self.cursor.point.line < first {
            let line = self.cursor.point.line.0 as i64 + taken as i64 - added as i64;
            self.cursor.point.line = Line(line.clamp(0, lines as i64 - 1) as i32);
        }
        while rows.len() < lines {
            rows.push(Row::new(columns));
        }
        // Termurion patch: rows past the history limit are lost.
        self.add_dropped(rows.len().saturating_sub(self.max_scroll_limit + lines));
        rows.truncate(self.max_scroll_limit + lines);
        self.raw.replace_inner(rows);
        self.display_offset = min(self.display_offset, self.history_size());
        (removed, added)
    }

    /// Grow number of columns in each row, reflowing if necessary.
    fn grow_columns(&mut self, reflow: bool, columns: usize) {
        // Check if a row needs to be wrapped.
        let should_reflow = |row: &Row<T>| -> bool {
            let len = Column(row.len());
            reflow && len.0 > 0 && len < columns && row[len - 1].flags().contains(Flags::WRAPLINE)
        };

        self.columns = columns;

        let mut reversed: Vec<Row<T>> = Vec::with_capacity(self.raw.len());
        let mut cursor_line_delta = 0;
        // Termurion patch 34: rows of the screen merged away, and rows the viewport had to
        // pad because the history ran out. The difference was pulled down from history.
        let mut removed_visible = 0usize;
        let mut padded = 0usize;

        // Remove the linewrap special case, by moving the cursor outside of the grid.
        if self.cursor.input_needs_wrap && reflow {
            self.cursor.input_needs_wrap = false;
            self.cursor.point.column += 1;
        }

        let mut rows = self.raw.take_all();

        for (i, mut row) in rows.drain(..).enumerate().rev() {
            // Check if reflowing should be performed.
            // Termurion patch 34: ConPTY has no history, so the top row of the screen is the
            // start of its text there even when it continues a line above the screen.
            let at_top_of_screen = self.grow_keeps_rows && reflow && i + 1 == self.lines;
            let last_row = match reversed.last_mut() {
                // Termurion patch 36: an alternate screen row never merges with a main one. The row
                // keeps its wrap on its last column, so its line still reads as going on.
                Some(last_row) if should_reflow(last_row) && last_row.alt != row.alt => {
                    let end = last_row.len() - 1;
                    last_row[Column(end)].flags_mut().remove(Flags::WRAPLINE);
                    last_row.grow_with(columns, &self.cursor.template);
                    last_row[Column(columns - 1)].flags_mut().insert(Flags::WRAPLINE);
                    reversed.push(row);
                    continue;
                },
                Some(last_row) if should_reflow(last_row) && !at_top_of_screen => last_row,
                _ => {
                    reversed.push(row);
                    continue;
                },
            };

            // Remove wrap flag before appending additional cells.
            if let Some(cell) = last_row.last_mut() {
                cell.flags_mut().remove(Flags::WRAPLINE);
            }

            // Remove leading spacers when reflowing wide char to the previous line.
            let mut last_len = last_row.len();
            if last_len >= 1
                && last_row[Column(last_len - 1)].flags().contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                last_row.shrink(last_len - 1);
                last_len -= 1;
            }

            // Don't try to pull more cells from the next line than available.
            let mut num_wrapped = columns - last_len;
            let len = min(row.len(), num_wrapped);

            // Insert leading spacer when there's not enough room for reflowing wide char.
            let mut cells = if row[Column(len - 1)].flags().contains(Flags::WIDE_CHAR) {
                num_wrapped -= 1;

                let mut cells = row.front_split_off(len - 1);

                let mut spacer = T::default();
                spacer.flags_mut().insert(Flags::LEADING_WIDE_CHAR_SPACER);
                cells.push(spacer);

                cells
            } else {
                row.front_split_off(len)
            };

            // Add removed cells to previous row and reflow content.
            last_row.append(&mut cells);

            let cursor_buffer_line = self.lines - self.cursor.point.line.0 as usize - 1;

            if i == cursor_buffer_line && reflow {
                // Resize cursor's line and reflow the cursor if necessary.
                let mut target = self.cursor.point.sub(self, Boundary::Cursor, num_wrapped);

                // Clamp to the last column, if no content was reflown with the cursor.
                if target.column.0 == 0 && row.is_clear() {
                    self.cursor.input_needs_wrap = true;
                    target = target.sub(self, Boundary::Cursor, 1);
                }
                self.cursor.point.column = target.column;

                // Get required cursor line changes. Since `num_wrapped` is smaller than `columns`
                // this will always be either `0` or `1`.
                let line_delta = self.cursor.point.line - target.line;

                if line_delta != 0 && row.is_clear() {
                    // Termurion patch: a merged-away continuation row's ids and time move up.
                    last_row.absorb_tags(&row);
                    removed_visible += usize::from(i < self.lines);
                    continue;
                }

                cursor_line_delta += line_delta.0 as usize;
            } else if row.is_clear() {
                // Termurion patch: a merged-away continuation row's ids and time move up.
                last_row.absorb_tags(&row);
                if i < self.display_offset {
                    // Since we removed a line, rotate down the viewport.
                    self.display_offset = self.display_offset.saturating_sub(1);
                }

                // Rotate cursor down if content below them was pulled from history.
                if i < cursor_buffer_line {
                    self.cursor.point.line += 1;
                }
                removed_visible += usize::from(i < self.lines);

                // Don't push line into the new buffer.
                continue;
            }

            if let Some(cell) = last_row.last_mut() {
                // Set wrap flag if next line still has cells.
                cell.flags_mut().insert(Flags::WRAPLINE);
            }

            reversed.push(row);
        }

        // Make sure we have at least the viewport filled.
        if reversed.len() < self.lines {
            let delta = (self.lines - reversed.len()) as i32;
            padded = delta as usize;
            self.cursor.point.line = max(self.cursor.point.line - delta, Line(0));
            reversed.resize_with(self.lines, || Row::filled(columns, &self.cursor.template));
        }

        // Pull content down to put cursor in correct position, or move cursor up if there's no
        // more lines to delete below the cursor.
        if cursor_line_delta != 0 {
            let cursor_buffer_line = self.lines - self.cursor.point.line.0 as usize - 1;
            let available = min(cursor_buffer_line, reversed.len() - self.lines);
            let overflow = cursor_line_delta.saturating_sub(available);
            reversed.truncate(reversed.len() + overflow - cursor_line_delta);
            self.cursor.point.line = max(self.cursor.point.line - overflow, Line(0));
        }

        // Reverse iterator and fill all rows that are still too short.
        let mut new_raw = Vec::with_capacity(reversed.len());
        for mut row in reversed.drain(..).rev() {
            if row.len() < columns {
                row.grow_with(columns, &self.cursor.template);
            }
            new_raw.push(row);
        }

        // Termurion patch 34: ConPTY keeps the top of its screen where it is when lines merge,
        // so the rows the reflow pulled down from history go back up into it, and blank rows
        // take their place below; the cursor stays with its text.
        let pulled = removed_visible.saturating_sub(padded);
        if self.grow_keeps_rows && reflow && pulled > 0 {
            new_raw.splice(0..0, (0..pulled).map(|_| Row::filled(columns, &self.cursor.template)));
            self.cursor.point.line = max(self.cursor.point.line - pulled, Line(0));
        }

        self.raw.replace_inner(new_raw);

        // Clamp display offset in case lines above it got merged.
        self.display_offset = min(self.display_offset, self.history_size());
    }

    /// Shrink number of columns in each row, reflowing if necessary.
    fn shrink_columns(&mut self, reflow: bool, columns: usize) {
        self.columns = columns;

        // Remove the linewrap special case, by moving the cursor outside of the grid.
        if self.cursor.input_needs_wrap && reflow {
            self.cursor.input_needs_wrap = false;
            self.cursor.point.column += 1;
        }

        let mut new_raw = Vec::with_capacity(self.raw.len());
        let mut buffered: Option<Vec<T>> = None;
        // Termurion patch 34: rows the wrapping added above the cursor, on the screen.
        let mut added_above_cursor = 0usize;

        let mut rows = self.raw.take_all();
        // Termurion patch 36: which rows came from the alternate screen, so a wrap never carries
        // cells across between those and main rows.
        let alts: Vec<bool> = rows.iter().map(|r| r.alt).collect();
        for (i, mut row) in rows.drain(..).enumerate().rev() {
            let alt = row.alt;
            // Append lines left over from the previous row.
            if let Some(buffered) = buffered.take() {
                // Add a column for every cell added before the cursor, if it goes beyond the new
                // width it is then later reflown.
                let cursor_buffer_line = self.lines - self.cursor.point.line.0 as usize - 1;
                if i == cursor_buffer_line {
                    self.cursor.point.column += buffered.len();
                }

                row.append_front(buffered);
            }

            loop {
                // Remove all cells which require reflowing.
                let mut wrapped = match row.shrink(columns) {
                    Some(wrapped) if reflow => wrapped,
                    _ => {
                        let cursor_buffer_line = self.lines - self.cursor.point.line.0 as usize - 1;
                        if reflow && i == cursor_buffer_line && self.cursor.point.column > columns {
                            // If there are empty cells before the cursor, we assume it is explicit
                            // whitespace and need to wrap it like normal content.
                            Vec::new()
                        } else {
                            // Since it fits, just push the existing line without any reflow.
                            new_raw.push(row);
                            break;
                        }
                    },
                };

                // Insert spacer if a wide char would be wrapped into the last column.
                if row.len() >= columns
                    && row[Column(columns - 1)].flags().contains(Flags::WIDE_CHAR)
                {
                    let mut spacer = T::default();
                    spacer.flags_mut().insert(Flags::LEADING_WIDE_CHAR_SPACER);

                    let wide_char = mem::replace(&mut row[Column(columns - 1)], spacer);
                    wrapped.insert(0, wide_char);
                }

                // Remove wide char spacer before shrinking.
                let len = wrapped.len();
                if len > 0 && wrapped[len - 1].flags().contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    if len == 1 {
                        row[Column(columns - 1)].flags_mut().insert(Flags::WRAPLINE);
                        new_raw.push(row);
                        break;
                    } else {
                        // Remove the leading spacer from the end of the wrapped row.
                        wrapped[len - 2].flags_mut().insert(Flags::WRAPLINE);
                        wrapped.truncate(len - 1);
                    }
                }

                new_raw.push(row);

                // Set line as wrapped if cells got removed.
                if let Some(cell) = new_raw.last_mut().and_then(|r| r.last_mut()) {
                    cell.flags_mut().insert(Flags::WRAPLINE);
                }

                if wrapped
                    .last()
                    .map(|c| c.flags().contains(Flags::WRAPLINE) && i >= 1)
                    .unwrap_or(false)
                    && wrapped.len() < columns
                    && alts[i - 1] == alt
                {
                    // Make sure previous wrap flag doesn't linger around.
                    if let Some(cell) = wrapped.last_mut() {
                        cell.flags_mut().remove(Flags::WRAPLINE);
                    }

                    // Add removed cells to start of next row.
                    buffered = Some(wrapped);
                    break;
                } else {
                    // Reflow cursor if a line below it is deleted.
                    let cursor_buffer_line = self.lines - self.cursor.point.line.0 as usize - 1;
                    if (i == cursor_buffer_line && self.cursor.point.column < columns)
                        || i < cursor_buffer_line
                    {
                        self.cursor.point.line = max(self.cursor.point.line - 1, Line(0));
                    }
                    added_above_cursor += usize::from(i > cursor_buffer_line && i < self.lines);

                    // Reflow the cursor if it is on this line beyond the width.
                    if i == cursor_buffer_line && self.cursor.point.column >= columns {
                        // Since only a single new line is created, we subtract only `columns`
                        // from the cursor instead of reflowing it completely.
                        self.cursor.point.column -= columns;
                    }

                    // Make sure new row is at least as long as new width.
                    let occ = wrapped.len();
                    // Termurion patch 36: cells that wrapped toward a row of the other kind keep
                    // the wrap on the new row's last column.
                    let wraps_on = i >= 1 && alts[i - 1] != alt && wrapped.last().is_some_and(|c| c.flags().contains(Flags::WRAPLINE));
                    if occ < columns {
                        if wraps_on && let Some(c) = wrapped.last_mut() {
                            c.flags_mut().remove(Flags::WRAPLINE);
                        }
                        wrapped.resize_with(columns, || self.cursor.template.clone());
                        if wraps_on && let Some(c) = wrapped.last_mut() {
                            c.flags_mut().insert(Flags::WRAPLINE);
                        }
                    }
                    // Termurion patch: the split-off part keeps the line's time.
                    let time = new_raw.last().map_or(0, |r: &Row<T>| r.time);
                    let block = new_raw.last().map_or(0, |r: &Row<T>| r.block);
                    let porthole = new_raw.last().map_or(0, |r: &Row<T>| r.porthole);
                    let alt = new_raw.last().is_some_and(|r: &Row<T>| r.alt);
                    let rtl = new_raw.last().is_some_and(|r: &Row<T>| r.rtl);
                    let bidi_dir = new_raw.last().map_or(0, |r: &Row<T>| r.bidi_dir);
                    // A wrap moved to the last column counts as written, so a reset clears it.
                    row = Row::from_vec(wrapped, if wraps_on { columns } else { occ });
                    row.time = time;
                    row.block = block;
                    row.porthole = porthole;
                    row.alt = alt;
                    row.rtl = rtl;
                    row.bidi_dir = bidi_dir;

                    if i < self.display_offset {
                        // Since we added a new line, rotate up the viewport.
                        self.display_offset += 1;
                    }
                }
            }
        }

        // Reverse iterator and use it as the new grid storage.
        let mut reversed: Vec<Row<T>> = new_raw.drain(..).rev().collect();
        // Termurion patch 34: ConPTY keeps the top of its screen where it is when lines wrap,
        // so the text below the wrapped lines moves down into the blank rows under the cursor
        // before anything is pushed into history, and the cursor goes with it.
        if self.grow_keeps_rows && reflow && added_above_cursor > 0 {
            let below = self.lines - 1 - (self.cursor.point.line.0 as usize).min(self.lines - 1);
            let mut moved = 0;
            while moved < added_above_cursor.min(below) && reversed.get(moved).is_some_and(|r| r.is_clear()) {
                moved += 1;
            }
            reversed.drain(..moved);
            self.cursor.point.line += moved;
        }
        // Termurion patch: rows past the history limit are lost.
        self.add_dropped(reversed.len().saturating_sub(self.max_scroll_limit + self.lines));
        reversed.truncate(self.max_scroll_limit + self.lines);
        self.raw.replace_inner(reversed);

        // Clamp display offset in case some lines went off.
        self.display_offset = min(self.display_offset, self.history_size());

        // Reflow the primary cursor, or clamp it if reflow is disabled.
        if !reflow {
            self.cursor.point.column = min(self.cursor.point.column, Column(columns - 1));
        } else if self.cursor.point.column == columns
            && !self[self.cursor.point.line][Column(columns - 1)].flags().contains(Flags::WRAPLINE)
        {
            self.cursor.input_needs_wrap = true;
            self.cursor.point.column -= 1;
        } else {
            self.cursor.point = self.cursor.point.grid_clamp(self, Boundary::Cursor);
        }

        // Clamp the saved cursor to the grid.
        self.saved_cursor.point.column = min(self.saved_cursor.point.column, Column(columns - 1));
    }
}
