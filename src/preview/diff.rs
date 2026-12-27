use std::ops::Range;
use std::path::Path;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};
use unicode_segmentation::UnicodeSegmentation;

use super::code::Highlighter;
use crate::text::{Spans, Wrap, lines_of, shade, truncate, width, wrap};

/// The two line numbers in front of a line.
const NUMBERS: usize = 11;
/// Two lines are versions of the same one when they share this much of their text.
const ALIKE: f32 = 0.5;
/// Comparing every removed line with every added one is too slow in larger blocks.
const MOST_PAIRS: usize = 2500;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Same,
    Added,
    Removed,
}

#[derive(Debug, PartialEq)]
struct Changed {
    kind: Kind,
    old: usize,
    new: usize,
    text: String,
}

#[derive(Debug, PartialEq)]
struct Hunk {
    /// The function or section that the hunk is in, as Git names it.
    heading: String,
    lines: Vec<Changed>,
}

/// What changed in a file.
#[derive(Debug, Default, PartialEq)]
pub struct Diff {
    hunks: Vec<Hunk>,
    /// How many lines were added and removed, unless that isn't known.
    pub counts: Option<(usize, usize)>,
    /// How many bytes are left out of the hunks.
    pub rest: u64,
}

/// The numbers of the lines in a range such as `12,3`, or `12` for a single one.
fn lines_in(range: &str) -> Range<usize> {
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    let start = start.parse().unwrap_or(0);
    start..start + count.parse::<usize>().unwrap_or(0)
}

impl Diff {
    /// A new file, where every line is added. `rest` is how much of it is missing in `source`.
    pub fn of_new(source: &str, rest: u64) -> Self {
        let lines: Vec<_> = lines_of(source)
            .enumerate()
            .map(|(index, text)| Changed {
                kind: Kind::Added,
                old: 0,
                new: index + 1,
                text,
            })
            .collect();
        let counts = (rest == 0).then_some((lines.len(), 0));
        let hunk = Hunk {
            heading: String::new(),
            lines,
        };
        let hunks = if hunk.lines.is_empty() {
            Vec::new()
        } else {
            vec![hunk]
        };
        Self {
            hunks,
            counts,
            rest,
        }
    }

    /// Reads what Git prints for one file. The hunks get no more than `most` bytes of it.
    pub fn of_patch(patch: &str, most: usize) -> Self {
        let mut diff = Self::default();
        let (mut added, mut removed, mut kept) = (0, 0, 0);
        // The lines that the hunk still has. What follows them can look like changed lines too, as
        // in the second patch of a file that became a link.
        let (mut old, mut new) = (0..0, 0..0);
        for line in patch.lines() {
            if old.is_empty() && new.is_empty() {
                if let Some(rest) = line.strip_prefix("@@ -") {
                    let (ranges, heading) = rest.split_once(" @@").unwrap_or((rest, ""));
                    let (before, after) = ranges.split_once(" +").unwrap_or((ranges, ""));
                    (old, new) = (lines_in(before), lines_in(after));
                    diff.hunks.push(Hunk {
                        heading: lines_of(heading.trim()).next().unwrap_or_default(),
                        lines: Vec::new(),
                    });
                }
                continue;
            }
            let Some(hunk) = diff.hunks.last_mut() else {
                continue;
            };
            let kind = match line.as_bytes().first() {
                Some(b'+') => Kind::Added,
                Some(b'-') => Kind::Removed,
                // Git can be set to print nothing at all for an empty line.
                Some(b' ') | None => Kind::Same,
                _ => continue,
            };
            // A line that doesn't fit is left out with all that follow, unless it's the only one.
            let is_kept = kept == 0 || kept + line.len() <= most;
            let end = if is_kept {
                line.floor_char_boundary(most)
            } else {
                0
            };
            if is_kept {
                let text = lines_of(line.get(1..end).unwrap_or("")).next();
                hunk.lines.push(Changed {
                    kind,
                    old: old.start,
                    new: new.start,
                    text: text.unwrap_or_default(),
                });
            }
            diff.rest += (line.len() - end) as u64;
            kept = if end < line.len() {
                most + 1
            } else {
                kept + line.len() + 1
            };
            added += usize::from(kind == Kind::Added);
            removed += usize::from(kind == Kind::Removed);
            old.start += usize::from(kind != Kind::Added);
            new.start += usize::from(kind != Kind::Removed);
        }
        diff.hunks.retain(|hunk| !hunk.lines.is_empty());
        diff.counts = Some((added, removed));
        diff
    }

    pub fn is_empty(&self) -> bool {
        self.hunks.is_empty()
    }
}

type Words = Vec<Range<usize>>;

/// The words that differ between two versions of a line, or `None` for unrelated lines.
fn changed_words(old: &str, new: &str) -> Option<(Words, Words)> {
    let before: Vec<&str> = old.split_word_bounds().collect();
    let after: Vec<&str> = new.split_word_bounds().collect();
    let (mut removed, mut added): (Words, Words) = Default::default();
    let (mut at_old, mut at_new, mut shared) = (0, 0, 0);
    let mark = |words: &mut Words, at: &mut usize, size: usize| {
        match words.last_mut() {
            Some(last) if last.end == *at => last.end += size,
            _ => words.push(*at..*at + size),
        }
        *at += size;
    };
    for change in TextDiff::from_slices(&before, &after).iter_all_changes() {
        let size = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                at_old += size;
                at_new += size;
                shared += change.value().trim().len();
            }
            ChangeTag::Delete => mark(&mut removed, &mut at_old, size),
            ChangeTag::Insert => mark(&mut added, &mut at_new, size),
        }
    }
    let length = |text: &str| text.split_whitespace().map(str::len).sum::<usize>();
    let longest = length(old).max(length(new));
    (longest > 0 && shared as f32 >= longest as f32 * ALIKE).then_some((removed, added))
}

/// The words to point out in each line of a hunk.
fn words_of(lines: &[Changed]) -> Vec<Words> {
    let mut words = vec![Words::new(); lines.len()];
    let mut start = 0;
    let is_joined = |left: &Changed, right: &Changed| {
        left.kind == right.kind || (left.kind, right.kind) == (Kind::Removed, Kind::Added)
    };
    for block in lines.chunk_by(is_joined) {
        let is_removed = |line: &&Changed| line.kind == Kind::Removed;
        let removed = block.iter().take_while(is_removed).count();
        let mut next = removed;
        if removed * (block.len() - removed) <= MOST_PAIRS {
            for old in 0..removed {
                let found = (next..block.len()).find_map(|new| {
                    Some((new, changed_words(&block[old].text, &block[new].text)?))
                });
                if let Some((new, (before, after))) = found {
                    words[start + old] = before;
                    words[start + new] = after;
                    next = new + 1;
                }
            }
        }
        start += block.len();
    }
    words
}

pub fn draw(
    highlighter: &Highlighter,
    path: &Path,
    diff: &Diff,
    columns: usize,
) -> Vec<Line<'static>> {
    let theme = &highlighter.theme;
    let first = diff.hunks.first().and_then(|hunk| hunk.lines.first());
    let first_line = first
        .filter(|line| line.new == 1)
        .map_or("", |line| &line.text);
    let syntax = highlighter.syntax_of(path, first_line);
    let room = columns.saturating_sub(NUMBERS).max(1);
    let mut rows = Vec::new();
    for (index, hunk) in diff.hunks.iter().enumerate() {
        if index > 0 {
            rows.push(Line::default());
        }
        if !hunk.heading.is_empty() {
            let heading = format!("{}{}", " ".repeat(NUMBERS), hunk.heading);
            let style = Style::new().fg(theme.soft).bg(theme.raised);
            let heading = Span::styled(truncate(&heading, columns), style);
            rows.push(Line::from(filled(vec![heading], columns, theme.raised)));
        }
        let mut before = highlighter.start(syntax);
        let mut after = highlighter.start(syntax);
        for (line, words) in hunk.lines.iter().zip(words_of(&hunk.lines)) {
            let (old, new) = (line.old.to_string(), line.new.to_string());
            let (spans, numbers, number, surface) = match line.kind {
                Kind::Same => {
                    before.line(&line.text);
                    (after.line(&line.text), (old, new), theme.ghost, None)
                }
                Kind::Added => {
                    let spans = after.line(&line.text);
                    let spans = shade(spans, theme.added_line, &words, theme.added_word);
                    let numbers = (String::new(), new);
                    (spans, numbers, theme.added, Some(theme.added_line))
                }
                Kind::Removed => {
                    let spans = before.line(&line.text);
                    let spans = shade(spans, theme.removed_line, &words, theme.removed_word);
                    let numbers = (old, String::new());
                    (spans, numbers, theme.removed, Some(theme.removed_line))
                }
            };
            for (part, mut row) in wrap(&spans, room, Wrap::Anywhere).into_iter().enumerate() {
                if let Some(surface) = surface {
                    row = filled(row, room, surface);
                }
                let numbers = match part {
                    0 => format!("{:>4} {:>4}  ", numbers.0, numbers.1),
                    _ => " ".repeat(NUMBERS),
                };
                row.insert(0, Span::styled(numbers, number));
                rows.push(Line::from(row));
            }
        }
    }
    rows
}

/// A row with its background up to the edge.
pub fn filled(mut row: Spans, columns: usize, color: Color) -> Spans {
    let left = columns.saturating_sub(width(&row));
    row.push(Span::styled(" ".repeat(left), Style::new().bg(color)));
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n\
        @@ -9,3 +9,4 @@ def\tarea():\n     keep\n-    size = 10\n+    size = 20\n+    more\n     end\n\
        \\ No newline at end of file\n";

    #[test]
    fn lines_get_the_numbers_they_have_on_each_side() {
        let diff = Diff::of_patch(PATCH, 1000);
        assert_eq!(diff.counts, Some((2, 1)));
        assert_eq!(diff.hunks[0].heading, "def area():");
        let lines: Vec<_> = diff.hunks[0]
            .lines
            .iter()
            .map(|line| (line.kind, line.old, line.new))
            .collect();
        let expected = [
            (Kind::Same, 9, 9),
            (Kind::Removed, 10, 10),
            (Kind::Added, 11, 10),
            (Kind::Added, 11, 11),
            (Kind::Same, 11, 12),
        ];
        assert_eq!(lines, expected);
    }

    #[test]
    fn a_line_that_looks_like_a_header_is_still_a_line() {
        let patch = "diff --git a/x b/x\ndeleted file mode 100644\n--- a/x\n+++ /dev/null\n\
            @@ -1,2 +0,0 @@\n-one\n--- two\n\
            diff --git a/x b/x\nnew file mode 120000\n--- /dev/null\n+++ b/x\n\
            @@ -0,0 +1 @@\n+y\n\\ No newline at end of file\n";
        let diff = Diff::of_patch(patch, 1000);
        let lines = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
        let lines: Vec<_> = lines.map(|line| &*line.text).collect();
        assert_eq!(lines, ["one", "-- two", "y"]);
        assert_eq!(diff.counts, Some((1, 2)));
    }

    #[test]
    fn what_is_left_out_of_a_long_patch_is_still_counted() {
        let texts = |diff: &Diff| -> Vec<String> {
            let lines = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
            lines.map(|line| line.text.clone()).collect()
        };
        let diff = Diff::of_patch(PATCH, 30);
        assert_eq!(texts(&diff), ["    keep", "    size = 10"]);
        assert_eq!(diff.counts, Some((2, 1)));
        assert_eq!(diff.rest, 31);
        let diff = Diff::of_patch("@@ -1 +1 @@\n-가나다\n+라\n", 5);
        assert_eq!(texts(&diff), ["가"], "one long line is cut");
        assert_eq!((diff.counts, diff.rest), (Some((1, 1)), 10));
    }

    #[test]
    fn only_what_differs_between_two_versions_of_a_line_is_pointed_out() {
        let words = words_of(&Diff::of_patch(PATCH, 1000).hunks[0].lines);
        let marked: Vec<_> = words.iter().map(|words| format!("{words:?}")).collect();
        assert_eq!(marked, ["[]", "[11..13]", "[11..13]", "[]", "[]"]);
        assert_eq!(changed_words("return total", "import json"), None);
    }
}
