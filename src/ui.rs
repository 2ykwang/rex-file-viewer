//! Draws the window: the views and the search at the top, the list, the preview and the keys.

use std::path::Path;
use std::time::SystemTime;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Widget};
use ratatui_image::Image;
use unicode_normalization::UnicodeNormalization;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::git::Change;
use crate::preview::{self, Body, Content};
use crate::query::comparable;
use crate::scan::{RECENT, millis};
use crate::text::{Spans, truncate, truncate_middle, truncate_start, width};
use crate::theme::Theme;
use crate::tree::{Kind, Row, View};

/// From this width the list and the preview fit side by side, unless the window looks taller than
/// wide.
const WIDE_FROM_COLUMNS: u16 = 96;
/// A cell is about twice as tall as it is wide.
const CELL_HEIGHT: u16 = 2;
/// From this height the preview fits under the list. Below it, one is shown at a time.
const TALL_FROM_ROWS: u16 = 28;
/// From this height there's room for an empty row over the keys.
const AIRY_FROM_ROWS: u16 = 24;
/// More rows of the list say less than more of the preview.
const MOST_LIST_ROWS: u16 = 30;
/// The list and the preview keep this much when the line between them is dragged.
const LEAST_COLUMNS: u16 = 24;
const LEAST_ROWS: u16 = 5;
const AGE_COLUMNS: usize = 5;
pub const WHEEL_ROWS: isize = 3;

/// How much of the window the list takes, from 0 to 1, or `None` until the user changes it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ListShare {
    /// Beside the preview.
    pub of_width: Option<f32>,
    /// Above the preview.
    pub of_height: Option<f32>,
}

/// The length of the list along one side of the window.
fn list_length(whole: u16, share: Option<f32>, usual: u16, least: u16) -> u16 {
    let length = share.map_or(usual, |share| (f32::from(whole) * share).round() as u16);
    length.clamp(least, whole.saturating_sub(least + 1).max(least))
}

/// Where everything is. An area that isn't shown is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Areas {
    pub bar: Rect,
    pub list: Rect,
    /// The line between the list and the preview.
    pub divider: Rect,
    pub preview: Rect,
    pub footer: Rect,
}

impl Areas {
    pub fn new(area: Rect, is_reading: bool, share: ListShare) -> Self {
        let Rect { width, height, .. } = area;
        let line = |y| Rect::new(2, y, width.saturating_sub(4), 1).intersection(area);
        let below = if height >= AIRY_FROM_ROWS { 2 } else { 1 };
        let main = Rect::new(
            1,
            2,
            width.saturating_sub(2),
            height.saturating_sub(2 + below),
        );
        let percent = |length: u16, percent: u32| (u32::from(length) * percent / 100) as u16;
        let split = |direction, length| {
            let lengths = [
                Constraint::Length(length),
                Constraint::Length(1),
                Constraint::Fill(1),
            ];
            Layout::new(direction, lengths).areas(main)
        };
        let nothing = Rect::default();
        let [list, divider, preview] = if is_reading {
            [nothing, nothing, main]
        } else if width >= WIDE_FROM_COLUMNS.max(height.saturating_mul(CELL_HEIGHT)) {
            let usual = percent(main.width, 38).clamp(40, 70);
            let columns = list_length(main.width, share.of_width, usual, LEAST_COLUMNS);
            split(Direction::Horizontal, columns)
        } else if main.height >= TALL_FROM_ROWS {
            let usual = percent(main.height, 40).min(MOST_LIST_ROWS);
            let rows = list_length(main.height, share.of_height, usual, LEAST_ROWS);
            split(Direction::Vertical, rows)
        } else {
            [main, nothing, nothing]
        };
        Self {
            bar: line(0),
            list,
            divider,
            preview,
            footer: if height > 2 {
                line(height - 1)
            } else {
                Rect::default()
            },
        }
    }

    /// The part of the preview under its heading.
    pub fn body(&self) -> Rect {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.preview;
        Rect {
            x: x + 2,
            y: y + 2,
            width: width.saturating_sub(4),
            height: height.saturating_sub(2),
        }
    }

    /// The names of the views, after the name of the folder.
    pub fn tabs(&self, root: &Path) -> [(View, Rect); 2] {
        let name = title(root, self.bar).width() as u16;
        let mut x = self.bar.x + name + 2;
        [View::Files, View::Changes].map(|view| {
            let width = label(view).width() as u16 + 4;
            let tab = Rect {
                x,
                width,
                ..self.bar
            }
            .intersection(self.bar);
            x += width;
            (view, tab)
        })
    }
}

fn label(view: View) -> &'static str {
    match view {
        View::Files => "Files",
        View::Changes => "Changes",
    }
}

fn title(root: &Path, bar: Rect) -> String {
    let name = root
        .file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy();
    truncate(
        &name.nfc().collect::<String>(),
        usize::from(bar.width).saturating_sub(34).max(8),
    )
}

/// The letters that Git and editors use.
fn letter(change: Change, theme: &Theme) -> (&'static str, Color) {
    match change {
        Change::Added => ("A", theme.added),
        Change::Untracked => ("U", theme.added),
        Change::Modified => ("M", theme.changed),
        Change::Renamed => ("R", theme.changed),
        Change::Deleted => ("D", theme.removed),
    }
}

fn age(milliseconds: u64) -> String {
    let minutes = milliseconds / 60_000;
    match (minutes, minutes / 60, minutes / 60 / 24) {
        (0, ..) => "now".to_owned(),
        (_, 0, _) => format!("{minutes}m"),
        (_, hours, 0) => format!("{hours}h"),
        (.., days) => format!("{days}d"),
    }
}

/// Text with the parts that match a search in the accent.
fn marked(text: &str, words: &[&str], style: Style, accent: Color) -> Spans {
    let lower = comparable(text);
    // Where letters change their length, their places can't be compared.
    let words = if lower.len() == text.len() {
        words
    } else {
        &[]
    };
    let is_hit = |at: usize| {
        words.iter().any(|word| {
            let near = lower.floor_char_boundary(at.saturating_sub(word.len()));
            lower[near..]
                .match_indices(word)
                .take(2)
                .any(|(start, _)| (near + start..near + start + word.len()).contains(&at))
        })
    };
    let mut spans = Spans::new();
    for (at, letter) in text.char_indices() {
        let style = if is_hit(at) {
            style.fg(accent).bold()
        } else {
            style
        };
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push(letter),
            _ => spans.push(Span::styled(letter.to_string(), style)),
        }
    }
    spans
}

/// Writes spans up to `right`, and returns where they end.
fn put(buffer: &mut Buffer, mut x: u16, y: u16, right: u16, spans: &[Span]) -> u16 {
    for span in spans {
        let room = usize::from(right.saturating_sub(x));
        let text = truncate(&span.content, room);
        (x, _) = buffer.set_stringn(x, y, &text, room, span.style);
        if text != span.content {
            break;
        }
    }
    x
}

fn fill(buffer: &mut Buffer, area: Rect, color: Color) {
    Block::new()
        .style(Style::new().bg(color))
        .render(area, buffer);
}

/// A thin mark of which part is in view, or nothing when all of it is.
fn scrollbar(buffer: &mut Buffer, area: Rect, offset: usize, count: usize, color: Color) {
    let height = usize::from(area.height);
    if count <= height || height < 2 {
        return;
    }
    let size = (height * height / count).max(1);
    let top = (height - size) * offset / (count - height);
    for row in area.rows().skip(top).take(size) {
        buffer.set_string(row.x, row.y, "▐", color);
    }
}

pub fn draw(frame: &mut Frame, app: &App, theme: &Theme, content: Option<&Content>) {
    let areas = &app.areas;
    let area = frame.area();
    if areas.bar.is_empty() {
        return;
    }
    fill(frame.buffer_mut(), area, theme.page);
    let cursor = draw_bar(frame.buffer_mut(), app, theme);
    if !app.is_reading {
        frame.set_cursor_position(cursor);
    }
    if !areas.list.is_empty() {
        draw_list(frame.buffer_mut(), app, theme);
    }
    let side = if areas.divider.width == 1 {
        Borders::LEFT
    } else {
        Borders::TOP
    };
    let color = if app.resizing.is_some() {
        theme.accent
    } else {
        theme.line
    };
    let line = Block::new().borders(side).border_style(color);
    frame.render_widget(line, areas.divider);
    if !areas.preview.is_empty() {
        draw_preview(frame.buffer_mut(), app, theme, content);
    }
    draw_footer(frame.buffer_mut(), app, theme);
}

/// Returns where the cursor goes, after the search.
fn draw_bar(buffer: &mut Buffer, app: &App, theme: &Theme) -> Position {
    let bar = app.areas.bar;
    let (y, right) = (bar.y, bar.right());
    let name = Span::styled(title(&app.root, bar), theme.strong).bold();
    put(buffer, bar.x, y, right, &[name]);
    let mut x = bar.x;
    for (view, tab) in app.areas.tabs(&app.root) {
        let style = if view == app.view {
            fill(buffer, tab, theme.chosen);
            Style::new().fg(theme.strong).bold()
        } else {
            Style::new().fg(theme.faint)
        };
        x = put(
            buffer,
            tab.x,
            y,
            tab.right(),
            &[Span::styled(format!("  {}  ", label(view)), style)],
        );
    }
    let lead = if app.query.is_empty() {
        theme.ghost
    } else {
        theme.accent
    };
    let search = [
        Span::styled("  › ", lead).bold(),
        Span::styled(app.query.clone(), theme.strong),
    ];
    let end = right.saturating_sub(2);
    x = put(buffer, x, y, end, &search);
    if app.query.is_empty() {
        put(buffer, x, y, end, &[Span::styled("Search", theme.ghost)]);
    }
    if app.is_scanning || app.is_searching {
        put(
            buffer,
            right.saturating_sub(1),
            y,
            right,
            &[Span::styled("↻", theme.ghost)],
        );
    }
    Position::new(x.min(right.saturating_sub(1)), y)
}

fn draw_list(buffer: &mut Buffer, app: &App, theme: &Theme) {
    let list = app.areas.list;
    let spot = app.spot();
    let query = comparable(&app.query);
    let words: Vec<_> = query.split_whitespace().collect();
    let rows = app.rows.iter().enumerate().skip(spot.offset);
    for ((index, row), area) in rows.zip(list.rows()) {
        let area = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        if index == spot.index {
            fill(buffer, area, theme.chosen);
        }
        draw_row(buffer, row, area, app.view, &words, theme);
    }
    let edge = Rect {
        x: list.right().saturating_sub(1),
        width: 1,
        ..list
    };
    scrollbar(buffer, edge, spot.offset, app.rows.len(), theme.line);
    if app.rows.is_empty() {
        let empty = match (app.problem, app.is_scanning, app.view) {
            (Some(problem), ..) => problem,
            (_, _, View::Files) if app.is_searching => "Searching…",
            (_, _, View::Files) if !app.query.is_empty() => "No file matches.",
            (_, false, View::Changes) if !app.query.is_empty() => "No change matches.",
            (_, true, View::Changes) => "Looking for changes…",
            (_, _, View::Changes) if app.tree.is_refused => "Git can't read this repository.",
            (_, _, View::Changes) => "Nothing changed.",
            (_, _, View::Files) => "This folder is empty.",
        };
        put(
            buffer,
            list.x + 1,
            list.y,
            list.right(),
            &[Span::styled(empty, theme.faint)],
        );
    }
}

fn draw_row(buffer: &mut Buffer, row: &Row, area: Rect, view: View, words: &[&str], theme: &Theme) {
    let age_of = millis(SystemTime::now()).saturating_sub(row.at);
    let is_recent = row.at > 0 && u128::from(age_of) < RECENT.as_millis();
    let is_change_view = view == View::Changes;
    // What is in an open folder has its own times.
    let has_age = row.at > 0 && !row.is_open && (is_recent || is_change_view);
    let age = if has_age { age(age_of) } else { String::new() };
    let change = row.change.map(|change| letter(change, theme));
    let mut end = vec![Span::styled(format!("{age:>AGE_COLUMNS$}"), theme.ghost)];
    if let Some((letter, color)) = change {
        end.insert(0, Span::styled(letter, color).bold());
    } else if row.kind == Kind::Repository {
        end.insert(0, Span::styled(row.count.to_string(), theme.faint));
    }
    let mark = match (row.kind, row.is_open) {
        (Kind::File, _) => "  ",
        (_, true) => "▾ ",
        (_, false) => "▸ ",
    };
    let lead = format!("{}{mark}", "  ".repeat(row.depth));
    let (left, right) = (area.x + 1, area.right().saturating_sub(1));
    let start = right.saturating_sub(width(&end) as u16).max(left);
    let room = usize::from(start.saturating_sub(left)).saturating_sub(lead.width() + 1);
    let full: String = row.name.nfc().collect();
    let (name, style) = match row.kind {
        Kind::Repository => (
            truncate_middle(&full, room),
            Style::new().fg(theme.strong).bold(),
        ),
        Kind::Folder => (truncate_middle(&full, room), Style::new().fg(theme.text)),
        Kind::File => (truncate(&full, room), Style::new().fg(theme.text)),
    };
    let style = match change {
        Some((_, color)) => style.fg(color),
        None if is_recent || is_change_view => style,
        None => style.fg(theme.faint),
    };
    let mut text = vec![Span::styled(lead, theme.ghost)];
    text.extend(marked(&name, words, style, theme.accent));
    put(buffer, left, area.y, start, &text);
    put(buffer, start, area.y, right, &end);
}

fn draw_preview(buffer: &mut Buffer, app: &App, theme: &Theme, content: Option<&Content>) {
    let preview = app.areas.preview;
    let body = app.areas.body();
    fill(buffer, preview, theme.panel);
    let Some(row) = app.current() else {
        return;
    };
    let heading = Rect {
        height: 1,
        ..preview
    };
    fill(buffer, heading, theme.raised);
    let info = content.map_or(&[][..], |content| &content.info);
    let start = body.right().saturating_sub(width(info) as u16).max(body.x);
    let path: String = row.path.nfc().collect();
    let cut = path
        .trim_end_matches('/')
        .rfind('/')
        .map_or(0, |end| end + 1);
    let (folder, name) = path.split_at(cut);
    let room = usize::from(start - body.x).saturating_sub(name.width() + 4);
    let title = [
        Span::styled(name, theme.strong).bold(),
        Span::styled(format!("  {}", truncate_start(folder, room)), theme.ghost),
    ];
    put(buffer, body.x, heading.y, start, &title);
    put(buffer, start, heading.y, body.right(), info);
    if row.kind != Kind::File && app.view == View::Files {
        for (row, area) in app.inside.iter().zip(body.rows()) {
            // The list has its rows one column to the right.
            let area = Rect {
                x: area.x.saturating_sub(1),
                width: area.width + 2,
                ..area
            };
            draw_row(buffer, row, area, app.view, &[], theme);
        }
        return;
    }
    match content.map(|content| &content.body) {
        Some(Body::Rows(rows)) => {
            for (row, area) in rows.iter().skip(app.scroll).zip(body.rows()) {
                row.render(area, buffer);
            }
            let edge = Rect {
                x: preview.right().saturating_sub(1),
                width: 1,
                ..body
            };
            scrollbar(buffer, edge, app.scroll, rows.len(), theme.line);
        }
        Some(Body::Picture(picture)) => {
            // It's larger than its place until it's fitted again.
            let picture = Image::new(picture).allow_clipping(true);
            picture.render(body, buffer);
        }
        None => {}
    }
}

/// Only the keys that can't be guessed.
fn hints(app: &App) -> Vec<(&'static str, &'static str)> {
    let mut keys = vec![match app.view {
        View::Files => ("tab", label(View::Changes)),
        View::Changes => ("tab", label(View::Files)),
    }];
    let Some(row) = app.current() else {
        return keys;
    };
    let path = Path::new(&row.path);
    let is_there = row.change != Some(Change::Deleted);
    if app.is_reading {
        keys.extend([("n p", "Next, previous"), ("esc", "Back")]);
    } else if row.kind == Kind::File {
        let is_elsewhere = is_there && preview::opens_elsewhere(path);
        keys.push(("enter", if is_elsewhere { "Open" } else { "Full view" }));
    }
    if is_there && preview::is_picture(path) {
        keys.push(("ctrl-o", "Open"));
    } else if is_there && app.has_editor {
        keys.push(("ctrl-o", "Edit"));
    }
    keys.push(("ctrl-y", "Copy path"));
    keys
}

fn draw_footer(buffer: &mut Buffer, app: &App, theme: &Theme) {
    let footer = app.areas.footer;
    if let Some(toast) = app.toast() {
        put(
            buffer,
            footer.x,
            footer.y,
            footer.right(),
            &[Span::styled(toast, theme.accent)],
        );
        return;
    }
    let mut x = footer.x;
    for (key, what) in hints(app) {
        let hint = [
            Span::styled(key, theme.soft).bold(),
            Span::styled(format!(" {what}"), theme.ghost),
        ];
        // Half of one would only be in the way.
        if usize::from(footer.right().saturating_sub(x)) < width(&hint) {
            break;
        }
        x = put(buffer, x, footer.y, footer.right(), &hint) + 3;
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::scan::{Found, Part, Source};
    use crate::theme::TerminalColors;

    fn app(root: &Path) -> App {
        let now = millis(SystemTime::now());
        let found = |path: &str, minutes: u64, change| Found {
            path: path.to_owned(),
            at: now - minutes * 60_000,
            change,
            from: String::new(),
        };
        let part = |source, files| Part {
            source,
            since: String::new(),
            files,
        };
        for path in ["notes/계획.md", "app/src/a.ts"] {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), "").unwrap();
        }
        let mut app = App::new(root.to_owned());
        let changes = vec![found("app/src/a.ts", 90, Some(Change::Modified))];
        app.update(
            vec![
                part(
                    Source::Folder(String::new()),
                    vec![found("notes/계획.md", 5, None)],
                ),
                part(Source::Repository("app/".to_owned()), changes),
            ],
            None,
        );
        app
    }

    fn drawn(app: &mut App, columns: u16, rows: u16) -> Vec<String> {
        let theme = Theme::new(&TerminalColors::default(), true);
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        app.prepare(Rect::new(0, 0, columns, rows));
        let text = ["one", "two"].map(ratatui::text::Line::raw).to_vec();
        let content = Content {
            body: Body::Rows(text),
            info: vec![Span::raw("+1 -0")],
        };
        terminal
            .draw(|frame| draw(frame, app, &theme, Some(&content)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| {
            let cells = (0..columns).map(|x| buffer[(x, y)].symbol());
            cells.collect::<String>().trim_end().to_owned()
        };
        (0..rows).map(row).collect()
    }

    #[test]
    fn the_window_says_where_a_file_is_and_what_happened_to_it() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("shop");
        let mut app = app(&root);
        app.query = "a.ts".to_owned();
        app.update(Vec::new(), None);
        let rows = drawn(&mut app, 60, 12);
        let expected = [
            "  shop    Files    Changes    › a.ts",
            "",
            "  ▾ app                                            1",
            "    ▾ src",
            "        a.ts                                       M   1h",
        ];
        assert_eq!(rows[..5], expected);
        assert_eq!(
            rows[11],
            "  tab Changes   enter Full view   ctrl-y Copy path"
        );
    }

    #[test]
    fn the_file_is_under_the_list_in_a_tall_window_and_beside_it_in_a_wide_one() {
        let folder = tempfile::tempdir().unwrap();
        let mut app = app(folder.path());
        let mut places = |columns, rows| {
            let lines = drawn(&mut app, columns, rows);
            let lines: Vec<_> = lines.iter().enumerate().collect();
            let with = |text: &str| {
                let found = lines.iter().find(|(_, line)| line.contains(text));
                found.map(|(row, line)| (*row, line.find(text).unwrap_or(0)))
            };
            (with("5m"), with("one"))
        };
        let (Some(list), Some(file)) = places(126, 116) else {
            unreachable!("both are shown");
        };
        assert!(file.0 > list.0 + 20 && file.1 < 10, "{list:?} {file:?}");
        let (Some(list), Some(file)) = places(180, 46) else {
            unreachable!("both are shown");
        };
        assert!(file.0 < list.0 + 3 && file.1 > 60, "{list:?} {file:?}");
        assert!(
            matches!(places(60, 20), (Some(_), None)),
            "no room for both"
        );
    }

    #[test]
    fn every_size_can_be_drawn() {
        let folder = tempfile::tempdir().unwrap();
        let mut app = app(folder.path());
        for is_reading in [false, true] {
            for columns in (0..40).chain([95, 96, 97, 200]) {
                for rows in (0..40).chain([100]) {
                    app.is_reading = is_reading;
                    app.scroll = 1;
                    drawn(&mut app, columns, rows);
                }
            }
        }
    }

    #[test]
    fn words_of_a_search_are_marked_wherever_they_are() {
        let marks = |text: &str, words: &[&str]| -> Vec<String> {
            let spans = marked(text, words, Style::new(), Color::Red);
            let hits = spans
                .into_iter()
                .filter(|span| span.style.fg == Some(Color::Red));
            hits.map(|span| span.content.into_owned()).collect()
        };
        assert_eq!(marks("CartSummary.tsx", &["cart", "sum"]), ["CartSum"]);
        assert_eq!(marks("계획-계산.md", &["계"]), ["계", "계"]);
        assert_eq!(marks("aXa", &["b"]), [""; 0]);
    }
}
