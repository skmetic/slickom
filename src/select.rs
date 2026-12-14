//! Selecting output text with the mouse.
//!
//! A selection is kept in content positions (a logical line id and a cell
//! index), not screen positions, so it stays on the same text while the view
//! scrolls or new data arrives. Wrapped rows of one logical line are copied
//! as one line.

use unicode_width::UnicodeWidthChar;

use crate::scrollback::{Cell, RowRef, Scrollback};

/// A cell in the scrollback. Ordering is top-to-bottom, left-to-right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: u64,
    pub col: usize,
}

/// What a drag extends the selection by: cells after a single click, whole
/// words after a double click, whole lines after a triple click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Char,
    Word,
    Line,
}

pub struct Selection {
    /// Where the selection started.
    pub anchor: Point,
    /// The other end, which follows the mouse while dragging.
    pub head: Point,
    /// The left button is still held.
    pub dragging: bool,
    /// The mouse moved while the button was held.
    pub moved: bool,
    /// What a drag extends the selection by.
    pub unit: Unit,
    /// The first and the last cell of what the click selected (the word or
    /// the line). A drag never shrinks the selection below this.
    origin: (Point, Point),
}

impl Selection {
    pub fn new(anchor: Point, head: Point) -> Self {
        Selection {
            anchor,
            head,
            dragging: false,
            moved: false,
            unit: Unit::Char,
            origin: (anchor, anchor),
        }
    }

    /// A selection of the cells `start` to `end` (both included) that a drag
    /// extends by `unit`.
    pub fn expanded(start: Point, end: Point, unit: Unit) -> Self {
        Selection {
            unit,
            origin: (start, end),
            ..Selection::new(start, end)
        }
    }

    /// Moves the free end to `p`, rounded out to a whole word or line, so
    /// the selection covers the clicked word or line and everything up to
    /// the word or line under `p`.
    pub fn extend_to(&mut self, p: Point, sb: &Scrollback) {
        let cells = sb.get(p.line).map_or(&[][..], |l| &l.cells[..]);
        let at = |col| Point { line: p.line, col };
        let (start, end) = match self.unit {
            Unit::Char => (p, p),
            Unit::Word => {
                let (s, e) = word_at(cells, p.col);
                (at(s), at(e))
            }
            Unit::Line => (at(0), at(cells.len().saturating_sub(1))),
        };
        let (os, oe) = self.origin;
        if start < os {
            self.anchor = oe;
            self.head = start;
        } else {
            self.anchor = os;
            self.head = end.max(oe);
        }
    }

    /// The first and the last selected cell (both included).
    fn range(&self) -> (Point, Point) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn contains(&self, line: u64, col: usize) -> bool {
        let (start, end) = self.range();
        (start..=end).contains(&Point { line, col })
    }

    /// The selected text: one line per logical line, trailing spaces removed.
    pub fn text(&self, sb: &Scrollback) -> String {
        let (start, end) = self.range();
        let mut lines = Vec::new();
        for id in start.line..=end.line {
            let Some(line) = sb.get(id) else { continue };
            let len = line.cells.len();
            let from = if id == start.line { start.col } else { 0 }.min(len);
            let to = if id == end.line {
                end.col.saturating_add(1)
            } else {
                len
            }
            .min(len);
            let s: String = line.cells[from..to.max(from)]
                .iter()
                .map(|c| c.ch)
                .collect();
            lines.push(s.trim_end().to_string());
        }
        lines.join("\n")
    }
}

/// The cell under screen column `x` of row `y` in the shown `rows`. Columns
/// in the timestamp prefix give the row's first cell; columns past the end of
/// the text give the row's last cell, or the end of the line on its last row.
/// Rows below the last shown one count as the last one.
pub fn point_at(
    sb: &Scrollback,
    rows: &[RowRef],
    prefix: usize,
    x: usize,
    y: usize,
) -> Option<Point> {
    let r = rows.get(y.min(rows.len().checked_sub(1)?))?;
    let cells = sb.get(r.line).map_or(&[][..], |l| &l.cells[..]);
    let point = |col| Some(Point { line: r.line, col });
    let Some(x) = x.checked_sub(prefix) else {
        return point(r.start);
    };
    let mut used = 0;
    for (i, c) in cells[r.start..r.end].iter().enumerate() {
        used += c.ch.width().unwrap_or(1).max(1);
        if x < used {
            return point(r.start + i);
        }
    }
    if r.end < cells.len() {
        point(r.end - 1)
    } else {
        point(cells.len())
    }
}

/// The first and the last cell (both included) of the word around `col`: a
/// run of word characters, of spaces, or of other characters.
pub fn word_at(cells: &[Cell], col: usize) -> (usize, usize) {
    if col >= cells.len() {
        return (col, col);
    }
    let class = |c: &Cell| {
        if c.ch.is_whitespace() {
            0
        } else if c.ch.is_alphanumeric() || "_-.:/@~+%#=".contains(c.ch) {
            1
        } else {
            2
        }
    };
    let k = class(&cells[col]);
    let start = cells[..col]
        .iter()
        .rposition(|c| class(c) != k)
        .map_or(0, |i| i + 1);
    let end = cells[col..]
        .iter()
        .position(|c| class(c) != k)
        .map_or(cells.len(), |i| col + i)
        - 1;
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sb(text: &str) -> Scrollback {
        let mut sb = Scrollback::new(100);
        sb.feed(text.as_bytes());
        sb
    }

    #[test]
    fn text_joins_wrapped_rows_and_splits_logical_lines() {
        let sb = sb("hello world\r\nsecond line   \r\nthird\r\n");
        let first = sb.first_id();
        let p = |line, col| Point {
            line: first + line,
            col,
        };
        // From "world" to "sec", dragged backwards.
        let s = Selection::new(p(1, 2), p(0, 6));
        assert_eq!(s.text(&sb), "world\nsec");
        // A whole line with trailing spaces, and past the end of the line.
        let s = Selection::new(p(1, 0), p(1, 99));
        assert_eq!(s.text(&sb), "second line");
        assert!(s.contains(first + 1, 5));
        assert!(!s.contains(first + 2, 0));
    }

    #[test]
    fn drags_extend_by_whole_words_and_lines() {
        let sb = sb("one two three\r\nfour five\r\nsix\r\n");
        let first = sb.first_id();
        let p = |line, col| Point {
            line: first + line,
            col,
        };
        // Double click on "five", drag forward into "six" and back into "two".
        let mut s = Selection::expanded(p(1, 5), p(1, 8), Unit::Word);
        s.extend_to(p(2, 1), &sb);
        assert_eq!(s.text(&sb), "five\nsix");
        s.extend_to(p(0, 5), &sb);
        assert_eq!(s.text(&sb), "two three\nfour five");
        // Back inside the word: just the word.
        s.extend_to(p(1, 6), &sb);
        assert_eq!(s.text(&sb), "five");

        // Triple click on the middle line, drag down and then up.
        let mut s = Selection::expanded(p(1, 0), p(1, 8), Unit::Line);
        s.extend_to(p(2, 0), &sb);
        assert_eq!(s.text(&sb), "four five\nsix");
        s.extend_to(p(0, 9), &sb);
        assert_eq!(s.text(&sb), "one two three\nfour five");

        // A plain drag goes cell by cell.
        let mut s = Selection::new(p(0, 4), p(0, 4));
        s.extend_to(p(0, 5), &sb);
        assert_eq!(s.text(&sb), "tw");
        s.extend_to(p(0, 2), &sb);
        assert_eq!(s.text(&sb), "e t");
    }

    #[test]
    fn points_follow_the_wrapped_rows() {
        let sb = sb("abcdefghij\r\n");
        // Width 4: "abcd" "efgh" "ij", then the empty active line.
        let rows = sb.visible(None, 4, 10);
        let id = sb.first_id();
        let at = |x, y| point_at(&sb, &rows, 0, x, y).unwrap();
        assert_eq!(at(0, 0), Point { line: id, col: 0 });
        assert_eq!(at(2, 1), Point { line: id, col: 6 });
        // Past the end of the last row: the end of the line.
        assert_eq!(at(3, 2), Point { line: id, col: 10 });
        // With a timestamp prefix, the prefix maps to the row's first cell.
        let at = |x, y| point_at(&sb, &rows, 3, x, y).unwrap();
        assert_eq!(at(1, 1), Point { line: id, col: 4 });
        assert_eq!(at(4, 1), Point { line: id, col: 5 });
    }

    #[test]
    fn words() {
        let sb = sb("ver: v3.2_rc1 (ok)\r\n");
        let cells = &sb.get(sb.first_id()).unwrap().cells;
        let word = |col| {
            let (s, e) = word_at(cells, col);
            cells[s..=e].iter().map(|c| c.ch).collect::<String>()
        };
        assert_eq!(word(0), "ver:");
        assert_eq!(word(7), "v3.2_rc1");
        assert_eq!(word(15), "ok");
        assert_eq!(word(14), "(");
    }
}
