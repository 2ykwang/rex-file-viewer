use std::ops::Range;

use ratatui::style::{Color, Style};
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub type Spans = Vec<Span<'static>>;

const TAB_COLUMNS: usize = 4;

/// The lines of a text as they can be shown: with spaces for tabs, and without control characters
/// and the sequences that color a log.
pub fn lines_of(source: &str) -> impl Iterator<Item = String> {
    source.trim_start_matches('\u{feff}').lines().map(clean)
}

fn clean(line: &str) -> String {
    if !line.contains(char::is_control) {
        return line.to_owned();
    }
    let mut shown = String::with_capacity(line.len());
    let mut columns = 0;
    let mut letters = line.chars();
    while let Some(letter) = letters.next() {
        match letter {
            '\t' => {
                let count = TAB_COLUMNS - columns % TAB_COLUMNS;
                shown.push_str(&" ".repeat(count));
                columns += count;
            }
            '\x1b' => match letters.next() {
                Some('[') => {
                    letters.find(|letter| ('@'..='~').contains(letter));
                }
                Some(']') => {
                    letters.find(|letter| matches!(letter, '\x07' | '\\'));
                }
                _ => {}
            },
            _ if letter.is_control() => {}
            _ => {
                shown.push(letter);
                columns += letter.width().unwrap_or(0);
            }
        }
    }
    shown
}

/// The start of a text that fits, with "…" where it's cut.
pub fn truncate(text: &str, columns: usize) -> String {
    if text.width() <= columns {
        return text.to_owned();
    }
    let mut cut = String::new();
    let mut used = 1;
    for letter in text.graphemes(true) {
        used += letter.width();
        if used > columns {
            break;
        }
        cut.push_str(letter);
    }
    if columns > 0 {
        cut.push('…');
    }
    cut
}

/// A folder without its first names when they don't fit, so that the end stays readable.
pub fn truncate_start(folder: &str, columns: usize) -> String {
    if folder.width() <= columns {
        return folder.to_owned();
    }
    let mut starts = folder.match_indices('/').map(|(at, _)| &folder[at + 1..]);
    let rest = starts.find(|rest| rest.width() + 2 <= columns);
    match rest {
        Some(rest) if !rest.is_empty() => format!("…/{rest}"),
        _ => String::new(),
    }
}

/// Joined folders without the names in the middle when they don't fit.
pub fn truncate_middle(name: &str, columns: usize) -> String {
    let (Some((first, rest)), true) = (name.split_once('/'), name.width() > columns) else {
        return truncate(name, columns);
    };
    let end = match rest.rsplit_once('/') {
        Some((_, last)) => format!("/…/{last}"),
        None => format!("/{rest}"),
    };
    let start = truncate(first, columns.saturating_sub(end.width()).max(6));
    truncate(&format!("{start}{end}"), columns)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Wrap {
    /// At spaces, and inside a word only when it is longer than a row.
    Words,
    /// Wherever the row is full, so that code keeps its spaces. The rest is indented as the line
    /// is.
    Anywhere,
}

pub fn width(spans: &[Span]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// Splits text into rows. There is always at least one.
pub fn wrap(spans: &[Span<'static>], columns: usize, how: Wrap) -> Vec<Spans> {
    let cells: Vec<(&str, Style, usize)> = spans
        .iter()
        .flat_map(|span| {
            let style = span.style;
            let cells = span.content.graphemes(true);
            cells.map(move |cell| (cell, style, cell.width()))
        })
        .collect();
    let spaces = cells.iter().take_while(|cell| cell.0 == " ").count();
    let indent = if how == Wrap::Anywhere && spaces * 2 <= columns {
        spaces
    } else {
        0
    };
    let mut rows = Vec::new();
    let mut room = columns;
    let (mut start, mut used, mut space) = (0, 0, None);
    for (index, &(cell, _, size)) in cells.iter().enumerate() {
        let is_space = how == Wrap::Words && cell == " ";
        if used + size > room && index > start {
            let (end, next) = match space {
                _ if is_space => (index, index + 1),
                Some(space) => (space, space + 1),
                None => (index, index),
            };
            rows.push(start..end);
            room = columns - indent;
            start = next;
            space = None;
            used = cells[start.min(index)..index]
                .iter()
                .map(|cell| cell.2)
                .sum();
        }
        if index >= start {
            used += size;
            if is_space && index > start {
                space = Some(index);
            }
        }
    }
    rows.push(start..cells.len());
    let mut rows: Vec<_> = rows.into_iter().map(|row| join(&cells[row])).collect();
    if indent > 0 {
        let blank = Span::styled(" ".repeat(indent), cells[0].1);
        for row in rows.iter_mut().skip(1) {
            row.insert(0, blank.clone());
        }
    }
    rows
}

fn join(cells: &[(&str, Style, usize)]) -> Spans {
    let mut spans: Spans = Vec::new();
    for &(cell, style, _) in cells {
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(cell),
            _ => spans.push(Span::styled(cell.to_owned(), style)),
        }
    }
    spans
}

/// Gives text a background, and the parts in `ranges`, counted in bytes, another one.
pub fn shade(spans: Spans, line: Color, ranges: &[Range<usize>], word: Color) -> Spans {
    let mut shaded = Vec::new();
    let mut offset = 0;
    for span in spans {
        let end = offset + span.content.len();
        let mut at = offset;
        while at < end {
            let inside = ranges.iter().find(|range| range.contains(&at));
            let until = match inside {
                Some(range) => range.end.min(end),
                None => {
                    let starts = ranges.iter().map(|range| range.start);
                    starts
                        .filter(|&start| start > at)
                        .min()
                        .map_or(end, |start| start.min(end))
                }
            };
            let part = span.content[at - offset..until - offset].to_owned();
            let color = if inside.is_some() { word } else { line };
            shaded.push(Span::styled(part, span.style.bg(color)));
            at = until;
        }
        offset = end;
    }
    shaded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str, columns: usize, how: Wrap) -> Vec<String> {
        let rows = wrap(&[Span::raw(text.to_owned())], columns, how);
        rows.iter()
            .map(|row| row.iter().map(|span| &*span.content).collect())
            .collect()
    }

    #[test]
    fn words_stay_whole_and_wide_characters_take_two_columns() {
        assert_eq!(
            rows("한 일과 결정을", 7, Wrap::Words),
            ["한 일과", "결정을"]
        );
        assert_eq!(
            rows("한 일과 결정을", 6, Wrap::Words),
            ["한", "일과", "결정을"]
        );
        assert_eq!(rows("가나다라 b", 4, Wrap::Words), ["가나", "다라", "b"]);
        assert_eq!(rows("", 4, Wrap::Words), [""]);
    }

    #[test]
    fn what_a_terminal_would_act_on_is_left_out() {
        let lines: Vec<_> = lines_of("\u{feff}a\tb\r\n\x1b[1;31mred\x1b[0m\x07\n\t\tx").collect();
        assert_eq!(lines, ["a   b", "red", "        x"]);
        assert_eq!(clean("\x1b]8;;http://x\x1b\\link\x1b]8;;\x07!"), "link!");
        assert_eq!(clean("cut\x1b["), "cut");
    }

    #[test]
    fn names_are_cut_where_they_say_the_least() {
        assert_eq!(truncate("파일.md", 7), "파일.md");
        assert_eq!(truncate("파일.md", 6), "파일.…");
        assert_eq!(truncate("파일", 0), "");
        assert_eq!(truncate_start("a/bb/ccc/", 9), "a/bb/ccc/");
        assert_eq!(truncate_start("a/bb/ccc/", 8), "…/ccc/");
        assert_eq!(truncate_start("a/bb/ccc/", 3), "");
        assert_eq!(
            truncate_middle("project/repos/app", 17),
            "project/repos/app"
        );
        assert_eq!(truncate_middle("project/repos/app", 13), "project/…/app");
        assert_eq!(truncate_middle("project/repos/app", 12), "proje…/…/app");
        assert_eq!(truncate_middle("project", 5), "proj…");
    }

    #[test]
    fn code_keeps_its_spaces_and_its_indent() {
        assert_eq!(rows("a  = 1", 3, Wrap::Anywhere), ["a  ", "= 1"]);
        assert_eq!(rows("  abcdefgh", 6, Wrap::Anywhere), ["  abcd", "  efgh"]);
        assert_eq!(
            rows("    abc", 6, Wrap::Anywhere),
            ["    ab", "c"],
            "too much of the room"
        );
        assert_eq!(rows("      ", 4, Wrap::Anywhere), ["    ", "  "]);
    }

    #[test]
    fn shading_splits_text_where_a_changed_word_starts_and_ends() {
        let spans = vec![Span::raw("let 값"), Span::raw(" = 1")];
        let shaded = shade(spans, Color::Red, &[4..7, 10..11], Color::Blue);
        let parts: Vec<_> = shaded
            .iter()
            .map(|span| (&*span.content, span.style.bg))
            .collect();
        let (line, word) = (Some(Color::Red), Some(Color::Blue));
        assert_eq!(
            parts,
            [("let ", line), ("값", word), (" = ", line), ("1", word)]
        );
    }
}
