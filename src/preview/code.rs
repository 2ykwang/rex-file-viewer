use std::path::Path;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::parsing::{SyntaxReference, SyntaxSet};
use two_face::theme::{EmbeddedLazyThemeSet, EmbeddedThemeName};

use crate::text::{Spans, Wrap, lines_of, wrap};
use crate::theme::Theme;

/// Coloring a longer line, as in minified files, takes too long.
const LONGEST_COLORED: usize = 2000;
const FEWEST_DIGITS: usize = 4;

pub struct Highlighter {
    pub theme: Theme,
    syntaxes: SyntaxSet,
    themes: EmbeddedLazyThemeSet,
}

impl Highlighter {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            syntaxes: two_face::syntax::extra_newlines(),
            themes: two_face::theme::extra(),
        }
    }

    pub fn syntax_of(&self, path: &Path, first_line: &str) -> &SyntaxReference {
        let names = [path.file_name(), path.extension()].into_iter().flatten();
        names
            .filter_map(|name| self.syntaxes.find_syntax_by_extension(name.to_str()?))
            .next()
            .or_else(|| self.syntaxes.find_syntax_by_first_line(first_line))
            .unwrap_or_else(|| self.syntaxes.find_syntax_plain_text())
    }

    /// The syntax of a code block, by what it is marked with.
    pub fn syntax_named(&self, name: &str) -> &SyntaxReference {
        self.syntaxes
            .find_syntax_by_token(name)
            .unwrap_or_else(|| self.syntaxes.find_syntax_plain_text())
    }

    pub fn start(&self, syntax: &SyntaxReference) -> Colors<'_> {
        let name = if self.theme.is_dark {
            EmbeddedThemeName::OneHalfDark
        } else {
            EmbeddedThemeName::OneHalfLight
        };
        Colors {
            text: self.theme.text,
            lines: HighlightLines::new(syntax, self.themes.get(name)),
            syntaxes: &self.syntaxes,
        }
    }
}

/// Colors lines one after another, as a string or a comment may go on in the next one.
pub struct Colors<'a> {
    text: Color,
    lines: HighlightLines<'a>,
    syntaxes: &'a SyntaxSet,
}

impl Colors<'_> {
    pub fn line(&mut self, text: &str) -> Spans {
        let plain = || vec![Span::styled(text.to_owned(), self.text)];
        if text.len() > LONGEST_COLORED {
            return plain();
        }
        let line = format!("{text}\n");
        let Ok(parts) = self.lines.highlight_line(&line, self.syntaxes) else {
            return plain();
        };
        parts
            .into_iter()
            .map(|(style, part)| {
                let color = style.foreground;
                let color = Color::Rgb(color.r, color.g, color.b);
                Span::styled(
                    part.trim_end_matches('\n').to_owned(),
                    Style::new().fg(color),
                )
            })
            .filter(|span| !span.content.is_empty())
            .collect()
    }
}

/// A whole file with its line numbers.
pub fn draw(
    highlighter: &Highlighter,
    path: &Path,
    source: &str,
    columns: usize,
) -> Vec<Line<'static>> {
    let first_line = source.lines().next().unwrap_or("");
    let mut colors = highlighter.start(highlighter.syntax_of(path, first_line));
    let digits = source.lines().count().to_string().len().max(FEWEST_DIGITS);
    let room = columns.saturating_sub(digits + 2).max(1);
    let mut rows = Vec::new();
    for (index, line) in lines_of(source).enumerate() {
        let parts = wrap(&colors.line(&line), room, Wrap::Anywhere);
        for (part, mut row) in parts.into_iter().enumerate() {
            let number = match part {
                0 => (index + 1).to_string(),
                _ => String::new(),
            };
            let number = format!("{number:>digits$}  ");
            row.insert(0, Span::styled(number, highlighter.theme.ghost));
            rows.push(Line::from(row));
        }
    }
    rows
}
