use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, HeadingLevel, MetadataBlockKind, Options, Parser, Tag, TagEnd,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::code::Highlighter;
use crate::text::{Spans, Wrap, lines_of, width, wrap};
use crate::theme::Theme;

/// Longer lines of prose are hard to follow back to the start of the next one.
const PROSE_COLUMNS: usize = 110;
/// Between the columns of a table.
const GAP: usize = 3;
/// A table column isn't made narrower than this while others have room to give.
const NARROWEST: usize = 6;

pub fn draw(highlighter: &Highlighter, source: &str, columns: usize) -> Vec<Line<'static>> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut page = Page {
        highlighter,
        columns,
        rows: Vec::new(),
        marks: Vec::new(),
        lists: Vec::new(),
        styles: vec![Style::new().fg(highlighter.theme.soft)],
        inline: Vec::new(),
        code: None,
        table: None,
    };
    for event in Parser::new_ext(source, options) {
        page.take(event);
    }
    page.rows
}

/// What stands in front of the rows of a list item or a quote.
struct Mark {
    first: Option<Span<'static>>,
    rest: Span<'static>,
}

#[derive(Default)]
struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<Spans>>,
}

struct Page<'a> {
    highlighter: &'a Highlighter,
    columns: usize,
    rows: Vec<Line<'static>>,
    marks: Vec<Mark>,
    /// The number of the next item, or `None` for bullets.
    lists: Vec<Option<u64>>,
    styles: Vec<Style>,
    inline: Spans,
    /// The language of the code block being read, and its text.
    code: Option<(String, String)>,
    table: Option<Table>,
}

impl<'a> Page<'a> {
    fn theme(&self) -> &'a Theme {
        &self.highlighter.theme
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.code {
                Some((_, code)) => code.push_str(&text),
                None => self.add(&text, self.style()),
            },
            Event::Code(text) => {
                self.add(
                    &text,
                    self.style().fg(self.theme().accent).bg(self.theme().raised),
                );
            }
            Event::Html(text) | Event::InlineHtml(text) => {
                self.add(
                    &text.replace('\n', " "),
                    Style::new().fg(self.theme().ghost),
                );
            }
            Event::SoftBreak => self.add(" ", self.style()),
            Event::HardBreak if self.table.is_some() => self.add(" ", self.style()),
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.gap();
                let columns = self.room().min(PROSE_COLUMNS);
                self.push(vec![Span::styled("─".repeat(columns), self.theme().line)]);
            }
            Event::TaskListMarker(done) => {
                let (mark, color) = if done {
                    ("✓ ", self.theme().added)
                } else {
                    ("☐ ", self.theme().faint)
                };
                self.add(mark, Style::new().fg(color));
            }
            Event::FootnoteReference(name) => {
                self.add(&format!("[{name}]"), Style::new().fg(self.theme().faint));
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => self.add(&text, self.style()),
        }
    }

    fn start(&mut self, tag: Tag) {
        let style = self.style();
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.gap(),
            Tag::Heading { level, .. } => {
                self.gap();
                let color = if level == HeadingLevel::H1 {
                    self.theme().accent
                } else {
                    self.theme().strong
                };
                self.styles
                    .push(Style::new().fg(color).add_modifier(Modifier::BOLD));
            }
            Tag::BlockQuote(_) => {
                self.gap();
                let bar = Span::styled("│ ", self.theme().ghost);
                self.indent(bar.clone(), bar);
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.gap();
                let name = match &kind {
                    CodeBlockKind::Fenced(info) => info.split([' ', ',']).next().unwrap_or(""),
                    CodeBlockKind::Indented => "",
                };
                self.code = Some((name.to_owned(), String::new()));
            }
            Tag::MetadataBlock(MetadataBlockKind::YamlStyle | MetadataBlockKind::PlusesStyle) => {
                self.code = Some(("yaml".to_owned(), String::new()));
            }
            Tag::List(number) => {
                self.flush();
                if self.lists.is_empty() {
                    self.gap();
                }
                self.lists.push(number);
            }
            Tag::Item => {
                let mark = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        format!("{}. ", *number - 1)
                    }
                    _ => "• ".to_owned(),
                };
                self.indent_after(mark);
            }
            Tag::FootnoteDefinition(name) => {
                self.gap();
                self.indent_after(format!("[{name}] "));
            }
            Tag::Table(alignments) => {
                self.gap();
                self.table = Some(Table {
                    alignments,
                    rows: Vec::new(),
                });
            }
            Tag::TableHead => {
                self.new_table_row();
                self.styles.push(
                    Style::new()
                        .fg(self.theme().strong)
                        .add_modifier(Modifier::BOLD),
                );
            }
            Tag::TableRow => self.new_table_row(),
            Tag::Emphasis => self.styles.push(style.add_modifier(Modifier::ITALIC)),
            Tag::Strong => {
                self.styles
                    .push(style.fg(self.theme().strong).add_modifier(Modifier::BOLD));
            }
            Tag::Strikethrough => self.styles.push(style.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { .. } | Tag::Image { .. } => {
                self.styles.push(
                    style
                        .fg(self.theme().accent)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition => {
                self.flush();
                self.marks.pop();
            }
            TagEnd::Item => {
                self.flush();
                if self.marks.last().is_some_and(|mark| mark.first.is_some()) {
                    self.push(Vec::new());
                }
                self.marks.pop();
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => self.draw_code(),
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                let most = self.most_columns();
                if let Some(row) = self.table.as_mut().and_then(|table| table.rows.last_mut())
                    && row.len() < most
                {
                    row.push(cell);
                }
            }
            TagEnd::TableHead
            | TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image => {
                self.styles.pop();
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.draw_table(table);
                }
            }
            _ => {}
        }
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn add(&mut self, text: &str, style: Style) {
        let lines: Vec<_> = lines_of(&text.replace('\t', " ")).collect();
        self.inline.push(Span::styled(lines.join(" "), style));
    }

    /// Puts something in front of the rows that follow, unless it leaves too little room for them.
    fn indent(&mut self, first: Span<'static>, rest: Span<'static>) {
        let (first, rest) = if self.room() >= first.width() + NARROWEST {
            (first, rest)
        } else {
            Default::default()
        };
        let first = Some(first);
        self.marks.push(Mark { first, rest });
    }

    /// The same with a mark that is only in front of the first row.
    fn indent_after(&mut self, mark: String) {
        let mark = Span::styled(mark, self.theme().faint);
        let rest = Span::raw(" ".repeat(mark.width()));
        self.indent(mark, rest);
    }

    fn new_table_row(&mut self) {
        if let Some(table) = &mut self.table {
            table.rows.push(Vec::new());
        }
    }

    /// The columns left of the marks in front.
    fn room(&self) -> usize {
        let marks: usize = self.marks.iter().map(|mark| mark.rest.width()).sum();
        self.columns.saturating_sub(marks).max(1)
    }

    /// The columns of a table that can be seen, and one that is cut. More of them would only take
    /// time.
    fn most_columns(&self) -> usize {
        self.room() / (1 + GAP) + 1
    }

    fn push(&mut self, row: Spans) {
        let next = |mark: &mut Mark| mark.first.take().unwrap_or_else(|| mark.rest.clone());
        let marks = self.marks.iter_mut().map(next);
        let mut spans: Spans = marks.filter(|mark| !mark.content.is_empty()).collect();
        spans.extend(row);
        self.rows.push(Line::from(spans));
    }

    /// An empty row before the next part, unless it is the first in the page, an item or a quote.
    fn gap(&mut self) {
        let begins = self.marks.last().is_some_and(|mark| mark.first.is_some());
        if !self.rows.is_empty() && !begins {
            self.push(Vec::new());
        }
    }

    fn flush(&mut self) {
        if !self.inline.is_empty() {
            let inline = std::mem::take(&mut self.inline);
            for row in wrap(&inline, self.room().min(PROSE_COLUMNS), Wrap::Words) {
                self.push(row);
            }
        }
    }

    fn draw_code(&mut self) {
        let Some((language, code)) = self.code.take() else {
            return;
        };
        let mut colors = self
            .highlighter
            .start(self.highlighter.syntax_named(&language));
        let room = self.room().min(PROSE_COLUMNS).saturating_sub(2).max(1);
        for line in lines_of(&code) {
            for mut row in wrap(&colors.line(&line), room, Wrap::Anywhere) {
                row.insert(0, Span::styled("▎ ", self.theme().line));
                self.push(row);
            }
        }
    }

    fn draw_table(&mut self, Table { alignments, rows }: Table) {
        let count = alignments.len().min(self.most_columns());
        let natural: Vec<usize> = (0..count)
            .map(|column| {
                let cells = rows.iter().filter_map(|row| row.get(column));
                cells.map(|cell| width(cell)).max().unwrap_or(0).max(1)
            })
            .collect();
        let room = self.room().saturating_sub(GAP * count.saturating_sub(1));
        let widths = fit(&natural, room);
        let line_color = self.theme().line;
        let rule = |join: &str| {
            let parts: Vec<_> = widths.iter().map(|&width| "─".repeat(width)).collect();
            vec![Span::styled(parts.join(join), line_color)]
        };
        // Without a rule, rows that take several lines run into each other.
        let tall = natural
            .iter()
            .zip(&widths)
            .any(|(natural, width)| natural > width);
        for (index, row) in rows.iter().enumerate() {
            if index == 1 || (index > 1 && tall) {
                self.push(rule("─┼─"));
            }
            let cells: Vec<Vec<Spans>> = widths
                .iter()
                .enumerate()
                .map(|(column, &width)| {
                    wrap(
                        row.get(column).map_or(&[], Vec::as_slice),
                        width,
                        Wrap::Words,
                    )
                })
                .collect();
            for part in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
                let mut line: Spans = Vec::new();
                for (column, cell) in cells.iter().enumerate() {
                    if column > 0 {
                        line.push(Span::styled(" │ ", self.theme().line));
                    }
                    let text = cell.get(part).cloned().unwrap_or_default();
                    let left = widths[column].saturating_sub(width(&text));
                    let before = match alignments[column] {
                        Alignment::Right => left,
                        Alignment::Center => left / 2,
                        Alignment::Left | Alignment::None => 0,
                    };
                    line.push(Span::raw(" ".repeat(before)));
                    line.extend(text);
                    line.push(Span::raw(" ".repeat(left - before)));
                }
                self.push(line);
            }
        }
    }
}

/// Column widths that fit in `room`. Narrow columns keep theirs, and wide ones share the rest
/// by how much they hold.
fn fit(natural: &[usize], room: usize) -> Vec<usize> {
    let mut widths = natural.to_vec();
    let mut open: Vec<usize> = (0..natural.len()).collect();
    let mut left = room;
    if natural.iter().sum::<usize>() <= room {
        return widths;
    }
    loop {
        let share = left / open.len().max(1);
        let (narrow, wide): (Vec<_>, Vec<_>) = open
            .iter()
            .copied()
            .partition(|&column| natural[column] <= share);
        if narrow.is_empty() || wide.is_empty() {
            break;
        }
        left -= narrow.iter().map(|&column| natural[column]).sum::<usize>();
        open = wide;
    }
    // The square root keeps one very long cell from starving the others.
    let weight = |column: usize| (natural[column] as f64).sqrt();
    let total: f64 = open.iter().map(|&column| weight(column)).sum();
    let least = NARROWEST.min(left / open.len().max(1)).max(1);
    for &column in &open {
        let width = (left as f64 * weight(column) / total) as usize;
        widths[column] = width.clamp(least, natural[column]);
    }
    widths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::TerminalColors;

    fn drawn(source: &str, columns: usize) -> Vec<String> {
        let theme = Theme::new(&TerminalColors::default(), true);
        let rows = draw(&Highlighter::new(theme), source, columns);
        rows.iter()
            .map(|row| row.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn table_columns_line_up_with_wide_characters() {
        let source = "| 이름 | n |\n|---|--:|\n| 가 | 1 |\n| `abcde` | 20 |\n";
        let expected = ["이름  │  n", "──────┼───", "가    │  1", "abcde │ 20"];
        assert_eq!(drawn(source, 40), expected);
    }

    #[test]
    fn a_table_too_wide_for_the_page_wraps_inside_its_cells() {
        let source = "| 위치 | 설정 |\n|---|---|\n| a | 하나 둘 셋 넷 다섯 |\n| b | 여섯 |\n";
        let expected = [
            "위치 │ 설정",
            "─────┼──────────",
            "a    │ 하나 둘",
            "     │ 셋 넷",
            "     │ 다섯",
            "─────┼──────────",
            "b    │ 여섯",
        ];
        assert_eq!(drawn(source, 16), expected);
    }

    #[test]
    fn lists_keep_their_marks_and_their_indent() {
        let source = "글\n\n1. 하나\n   - 안쪽 항목이 길다\n2. 둘\n";
        let expected = [
            "글",
            "",
            "1. 하나",
            "   • 안쪽 항목이",
            "     길다",
            "2. 둘",
        ];
        assert_eq!(drawn(source, 18), expected);
    }

    #[test]
    fn a_quote_has_its_bar_from_the_first_line_to_the_last() {
        let source = "a\n\n> b\n>\n> - c\n\nd\n";
        assert_eq!(drawn(source, 18), ["a", "", "│ b", "│", "│ • c", "", "d"]);
    }

    #[test]
    fn tabs_and_the_ends_of_lines_are_spaces() {
        assert_eq!(drawn("a:\tb `c\td`\n", 18), ["a: b c d"]);
        assert_eq!(
            drawn("a\nb\n\n<!-- c\nd -->\n", 18),
            ["a b", "", "<!-- c d -->"]
        );
    }
}
