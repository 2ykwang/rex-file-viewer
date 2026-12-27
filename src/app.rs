//! What is on the screen, and what the keys and the mouse do to it.

use std::collections::HashMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect, Size};

use crate::git::Change;
use crate::preview::{self, Changed, Request, Subject};
use crate::scan::{Part, Seen, folders_of, modified, name_of};
use crate::text::lines_of;
use crate::tree::{File, Kind, Row, Tree, View};
use crate::ui::{Areas, ListShare, WHEEL_ROWS};

const DOUBLE_CLICK: Duration = Duration::from_millis(400);
const TOAST: Duration = Duration::from_millis(2500);

/// What only the outside can do. Paths are absolute.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// Shows a file in the app the system has for it.
    Open(PathBuf),
    Edit(PathBuf),
    Copy(String),
    /// Keeps what changed in the size of the list for the next start.
    Keep(ListShare),
    /// Keeps which folders are open for the next start.
    KeepOpened(Opened),
    Scan,
    Quit,
}

/// Where the keys are in one of the views, kept while the other is shown.
#[derive(Default)]
pub struct Spot {
    /// `None` keeps to the latest file, or to the first one that a search finds.
    chosen: Option<String>,
    /// The file whose folders are open without having been opened by hand.
    start: Option<String>,
    opened: HashMap<String, bool>,
    /// Where the chosen row is in the list, and which one is at the top.
    pub index: usize,
    pub offset: usize,
    /// The chosen row stays in view, until the wheel goes elsewhere.
    is_followed: bool,
    /// The keys jumped, so what is around the chosen row should be in view too.
    has_jumped: bool,
}

/// Which folders are open and which are closed, in Files and in Changes.
pub type Opened = [HashMap<String, bool>; 2];

pub struct App {
    pub root: PathBuf,
    pub tree: Tree,
    pub view: View,
    pub query: String,
    pub rows: Vec<Row>,
    /// What is in the chosen folder of the file view.
    pub inside: Vec<Row>,
    /// The file has the whole window.
    pub is_reading: bool,
    /// How far the preview is scrolled.
    pub scroll: usize,
    pub is_scanning: bool,
    /// Files that match the search are still being looked for.
    pub is_searching: bool,
    /// Why there's nothing to show.
    pub problem: Option<&'static str>,
    /// Whether files can be opened in an editor.
    pub has_editor: bool,
    pub areas: Areas,
    pub list_share: ListShare,
    /// What dragging the line between the list and the preview has changed so far, or `None` while
    /// it isn't dragged.
    pub resizing: Option<ListShare>,
    files: Spot,
    changes: Spot,
    toast: Option<(String, Instant)>,
    last_click: Option<(Position, Instant)>,
    /// What the preview is scrolled in.
    scrolled: Option<(View, String)>,
}

impl App {
    pub fn new(root: PathBuf) -> Self {
        Self {
            tree: Tree::new(root.clone()),
            root,
            view: View::Files,
            query: String::new(),
            rows: Vec::new(),
            inside: Vec::new(),
            is_reading: false,
            scroll: 0,
            is_scanning: false,
            is_searching: false,
            problem: None,
            has_editor: false,
            areas: Areas::default(),
            list_share: ListShare::default(),
            resizing: None,
            files: Spot::default(),
            changes: Spot::default(),
            toast: None,
            last_click: None,
            scrolled: None,
        }
    }

    pub fn spot(&self) -> &Spot {
        match self.view {
            View::Files => &self.files,
            View::Changes => &self.changes,
        }
    }

    fn spot_mut(&mut self) -> &mut Spot {
        match self.view {
            View::Files => &mut self.files,
            View::Changes => &mut self.changes,
        }
    }

    pub fn current(&self) -> Option<&Row> {
        self.rows.get(self.spot().index)
    }

    /// What is looked at, as the title of the window. That's the root when there's nothing else.
    pub fn title(&self) -> String {
        let name = match self.current() {
            Some(row) => row.name.clone(),
            None => name_of(self.root.file_name().unwrap_or(self.root.as_os_str())),
        };
        lines_of(&name).collect()
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now() + TOAST));
    }

    pub fn toast(&self) -> Option<&str> {
        let (text, until) = self.toast.as_ref()?;
        (Instant::now() < *until).then_some(text)
    }

    fn path_of(&self, row: &Row) -> PathBuf {
        // Without the "/" at the end of a folder.
        self.root.join(&row.path).components().collect()
    }

    // The rows

    /// Takes in what a scan found. `seen` comes with its end.
    pub fn update(&mut self, parts: Vec<Part>, seen: Option<&Seen>) {
        self.tree.update(parts, seen);
        self.tree.forget_listed();
        self.list();
        if seen.is_some() {
            for view in [View::Files, View::Changes] {
                let latest = self.tree.latest(view).map(str::to_owned);
                let spot = match view {
                    View::Files => &mut self.files,
                    View::Changes => &mut self.changes,
                };
                spot.start = spot.start.take().or(latest);
            }
            if self.query.is_empty() {
                self.hold();
            }
        }
    }

    pub fn restore(&mut self, [files, changes]: Opened) {
        self.files.opened = files;
        self.changes.opened = changes;
    }

    /// Takes in files that may match the search, and that no scan found.
    pub fn add_others(&mut self, paths: Vec<String>) {
        self.tree.set_others(paths);
        if self.view == View::Files && !self.query.is_empty() {
            self.list();
        }
    }

    /// Lists the rows again, and finds the chosen one among them.
    fn list(&mut self) {
        let line = self.spot().index.saturating_sub(self.spot().offset);
        let start = match &self.spot().start {
            Some(start) => start.clone(),
            None => self.tree.latest(self.view).unwrap_or("").to_owned(),
        };
        self.rows = if self.problem.is_some() {
            Vec::new()
        } else if self.query.is_empty() {
            let opened = match self.view {
                View::Files => &self.files.opened,
                View::Changes => &self.changes.opened,
            };
            self.tree.rows(self.view, &start, opened)
        } else {
            self.tree.search(self.view, &self.query)
        };
        let find = |path: &str| self.rows.iter().position(|row| row.path == path);
        let last = self.rows.len().saturating_sub(1);
        let first = |is_it: fn(&Row) -> bool| self.rows.iter().position(is_it);
        let first_file = || first(|row| row.kind == Kind::File);
        // One that is neither new nor changed can be in a folder above it.
        let first_new = || first(|row| row.kind == Kind::File && row.at > 0);
        let spot = self.spot();
        let index = match &spot.chosen {
            // Where a file was that is gone.
            Some(path) => find(path).unwrap_or(spot.index.min(last)),
            None if self.query.is_empty() => find(&start)
                .or_else(|| folders_of(&start).rev().find_map(find))
                .or_else(first_file)
                .unwrap_or(0),
            None => first_new().or_else(first_file).unwrap_or(0),
        };
        let chosen = self.rows.get(index).map(|row| row.path.clone());
        let spot = self.spot_mut();
        spot.index = index;
        if spot.chosen.is_some() {
            spot.chosen = chosen;
            if spot.is_followed && !spot.has_jumped {
                spot.offset = index.saturating_sub(line);
            }
        } else {
            spot.has_jumped = true;
        }
    }

    /// Lays out the window, which has to come before each draw.
    pub fn prepare(&mut self, area: Rect) {
        self.areas = Areas::new(area, self.is_reading, self.list_share);
        if self.rows.is_empty() {
            self.list();
        }
        let (height, count) = (usize::from(self.areas.list.height), self.rows.len());
        let spot = self.spot_mut();
        let index = spot.index;
        if height > 0 {
            if spot.has_jumped {
                spot.has_jumped = false;
                spot.is_followed = true;
                if !(spot.offset..spot.offset + height).contains(&index) {
                    spot.offset = index.saturating_sub(height / 3);
                }
            } else if spot.is_followed {
                spot.offset = spot.offset.clamp((index + 1).saturating_sub(height), index);
            }
            spot.offset = spot.offset.min(count.saturating_sub(height));
        }
        let folder = self.current().filter(|row| row.kind != Kind::File);
        let folder = folder.map(|row| row.path.clone());
        self.inside = match (self.view, folder) {
            (View::Files, Some(folder)) => self.tree.inside(&folder),
            _ => Vec::new(),
        };
        let current = self.current().map(|row| (self.view, row.path.clone()));
        if self.scrolled != current {
            self.scrolled = current;
            self.scroll = 0;
        }
    }

    /// Keeps the end of the preview at the bottom of its area.
    pub fn limit_scroll(&mut self, count: usize) {
        let height = usize::from(self.areas.body().height);
        self.scroll = self.scroll.min(count.saturating_sub(height));
    }

    /// What the preview should show, or `None` for nothing.
    pub fn request(&self) -> Option<Request> {
        let row = self.current()?;
        let body = self.areas.body();
        if body.is_empty() {
            return None;
        }
        let size = Size::new(body.width, body.height);
        let request = |subject, version| {
            Some(Request {
                subject,
                version,
                size,
            })
        };
        if row.kind != Kind::File {
            if self.view == View::Files {
                return None;
            }
            let files = self.tree.changes_in(&row.path, &self.query);
            let more = files.len().saturating_sub(preview::MOST_FILES);
            let files = &files[..files.len() - more];
            let mut version = DefaultHasher::new();
            files.iter().for_each(|file| file.at.hash(&mut version));
            let files = files.iter().map(|file| self.changed(file)).collect();
            return request(Subject::Changes(files, more), version.finish());
        }
        let path = self.root.join(&row.path);
        let version = fs::metadata(&path).map_or(0, |file| modified(&file));
        let change = self
            .tree
            .file(&row.path)
            .filter(|file| file.change.is_some());
        match change {
            // A picture says more than that it changed.
            Some(file) if self.view == View::Changes && !(version > 0 && is_picture(file)) => {
                request(Subject::Change(self.changed(file)), version)
            }
            _ => request(Subject::File(path), version),
        }
    }

    fn changed(&self, file: &File) -> Changed {
        let repository = file.repository();
        Changed {
            repository: self.root.join(repository),
            path: file.path[repository.len()..].to_owned(),
            from: file.from.clone(),
            since: file.since().to_owned(),
            is_untracked: file.change == Some(Change::Untracked),
        }
    }

    // Moving

    fn choose(&mut self, index: usize) {
        let index = index.min(self.rows.len().saturating_sub(1));
        let chosen = self.rows.get(index).map(|row| row.path.clone());
        let latest = self.tree.latest(self.view).map(str::to_owned);
        let spot = self.spot_mut();
        spot.start = spot.start.take().or(latest);
        spot.chosen = chosen;
        spot.index = index;
        spot.is_followed = true;
    }

    /// From here on, a new file doesn't take the place of the one that is being read.
    fn hold(&mut self) {
        if self.spot().chosen.is_none() {
            self.choose(self.spot().index);
        }
    }

    fn step(&mut self, step: isize) {
        self.choose(self.spot().index.saturating_add_signed(step));
    }

    fn set_open(&mut self, is_open: bool) -> Option<Action> {
        self.choose(self.spot().index);
        let path = self.current()?.path.clone();
        self.spot_mut().opened.insert(path, is_open);
        self.list();
        let folders = self.rows.iter().filter(|row| row.kind != Kind::File);
        let listed: Vec<_> = folders.map(|row| (row.path.clone(), row.is_open)).collect();
        self.spot_mut().opened.extend(listed);
        let opened = [&self.files, &self.changes].map(|spot| spot.opened.clone());
        Some(Action::KeepOpened(opened))
    }

    /// Opens the folders that a file is in, so it can be seen.
    fn reveal(&mut self, path: &str) {
        let spot = self.spot_mut();
        for folder in folders_of(path) {
            if spot.opened.get(folder) == Some(&false) {
                spot.opened.remove(folder);
            }
        }
        spot.start = Some(path.to_owned());
        spot.chosen = Some(path.to_owned());
        spot.has_jumped = true;
        self.list();
    }

    fn search(&mut self, query: String) {
        let current = self.current().filter(|row| row.kind == Kind::File);
        let current = current.map(|row| row.path.clone());
        self.query = query;
        self.spot_mut().offset = 0;
        match current {
            Some(path) if self.query.is_empty() => self.reveal(&path),
            _ => {
                self.spot_mut().chosen = None;
                self.list();
            }
        }
    }

    /// Goes to the other view, on the same file or else on a change close to it.
    fn show(&mut self, view: View) {
        if view == self.view {
            return;
        }
        let row = self.current().cloned();
        let path = row.as_ref().map_or("", |row| &row.path);
        let change = self.tree.file(path).and_then(|file| file.change);
        let is_there = match view {
            View::Files => change != Some(Change::Deleted),
            View::Changes => change.is_some(),
        };
        self.view = view;
        if is_there && row.as_ref().is_some_and(|row| row.kind == Kind::File) {
            self.reveal(path);
            return;
        }
        self.is_reading = false;
        let near = match view {
            View::Changes if self.query.is_empty() => self.tree.change_near(path),
            _ => None,
        };
        match near.map(str::to_owned) {
            Some(near) => self.reveal(&near),
            None => self.list(),
        }
    }

    fn activate(&mut self) -> Option<Action> {
        let row = self.current()?;
        if row.kind != Kind::File {
            return self.set_open(!row.is_open);
        }
        let path = self.path_of(row);
        let is_there = row.change != Some(Change::Deleted);
        self.choose(self.spot().index);
        if is_there && preview::opens_elsewhere(&path) {
            return Some(Action::Open(path));
        }
        self.is_reading = true;
        None
    }

    // Input

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        self.hold();
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.control_key(key.code);
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.show(match self.view {
                    View::Files => View::Changes,
                    View::Changes => View::Files,
                });
                None
            }
            _ if self.is_reading => {
                self.reading_key(key.code);
                None
            }
            _ => self.list_key(key),
        }
    }

    fn control_key(&mut self, code: KeyCode) -> Option<Action> {
        let row = self.current();
        let is_there = row.is_some_and(|row| row.change != Some(Change::Deleted));
        let path = row.map(|row| self.path_of(row));
        match code {
            KeyCode::Char('c') => return Some(Action::Quit),
            KeyCode::Char('r') => return Some(Action::Scan),
            KeyCode::Char('y') => {
                return Some(Action::Copy(path?.to_string_lossy().into_owned()));
            }
            KeyCode::Char('o') if is_there => {
                let path = path?;
                let is_text = !preview::is_picture(&path);
                return Some(if is_text {
                    Action::Edit(path)
                } else {
                    Action::Open(path)
                });
            }
            KeyCode::Char('p') if !self.is_reading => self.step(-1),
            KeyCode::Char('n') if !self.is_reading => self.step(1),
            KeyCode::Char('u') if !self.is_reading => self.search(String::new()),
            _ => {}
        }
        None
    }

    fn page(&self) -> usize {
        usize::from(self.areas.body().height)
            .saturating_sub(2)
            .max(1)
    }

    fn reading_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc | KeyCode::Left | KeyCode::Enter | KeyCode::Char('q') => {
                self.is_reading = false;
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page()),
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.scroll = self.scroll.saturating_add(self.page());
            }
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = usize::MAX,
            KeyCode::Char('n') => self.next_file(true),
            KeyCode::Char('p') => self.next_file(false),
            _ => {}
        }
    }

    fn next_file(&mut self, is_forward: bool) {
        let is_file = |index: &usize| self.rows[*index].kind == Kind::File;
        let index = self.spot().index;
        let next = if is_forward {
            (index + 1..self.rows.len()).find(is_file)
        } else {
            (0..index).rev().find(is_file)
        };
        if let Some(next) = next {
            self.choose(next);
        }
    }

    /// Closes a folder, and then goes to the one around it.
    fn go_left(&mut self) -> Option<Action> {
        let row = self.current()?;
        if row.kind != Kind::File && row.is_open && self.query.is_empty() {
            return self.set_open(false);
        }
        let depth = row.depth;
        let index = self.spot().index;
        let outer = self.rows[..index].iter().rposition(|row| row.depth < depth);
        self.choose(outer.unwrap_or(index));
        None
    }

    fn list_key(&mut self, key: KeyEvent) -> Option<Action> {
        match key.code {
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::Home => self.choose(0),
            KeyCode::End => self.choose(usize::MAX),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page()),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(self.page()),
            KeyCode::Enter => return self.activate(),
            KeyCode::Right => match self.current() {
                Some(row) if row.kind != Kind::File && row.is_open => self.step(1),
                _ => return self.activate(),
            },
            KeyCode::Left => return self.go_left(),
            KeyCode::Esc if self.query.is_empty() => return Some(Action::Quit),
            KeyCode::Esc => self.search(String::new()),
            KeyCode::Backspace => {
                let mut query = self.query.clone();
                if query.pop().is_some() {
                    self.search(query);
                }
            }
            KeyCode::Char(letter) if !key.modifiers.contains(KeyModifiers::ALT) => {
                self.search(format!("{}{letter}", self.query));
            }
            _ => {}
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if !self.is_reading {
            let words: Vec<_> = text.split_whitespace().collect();
            self.search(format!("{}{}", self.query, words.join(" ")));
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Option<Action> {
        let place = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => return self.click(place),
            MouseEventKind::Drag(MouseButton::Left) => self.resize(place),
            MouseEventKind::Up(MouseButton::Left) => {
                let changed = self.resizing.take()?;
                return (changed != ListShare::default()).then_some(Action::Keep(changed));
            }
            MouseEventKind::ScrollUp => self.wheel(place, -WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.wheel(place, WHEEL_ROWS),
            _ => {}
        }
        None
    }

    fn click(&mut self, place: Position) -> Option<Action> {
        let now = Instant::now();
        let last = self.last_click.take();
        let is_double = last.is_some_and(|(last, at)| last == place && now - at < DOUBLE_CLICK);
        if !is_double {
            self.last_click = Some((place, now));
        }
        let tabs = self.areas.tabs(&self.root);
        if let Some((view, _)) = tabs.into_iter().find(|(_, tab)| tab.contains(place)) {
            self.show(view);
            return None;
        }
        // One column is hard to hit, and there's nothing in the next one.
        let line = self.areas.divider;
        let width = line.width.max(2);
        let is_on_line = Rect { width, ..line }.contains(place);
        self.resizing = is_on_line.then(ListShare::default);
        if !self.areas.list.contains(place) {
            return None;
        }
        let index = self.spot().offset + usize::from(place.y - self.areas.list.y);
        let row = self.rows.get(index)?;
        // A folder opens at once, as in an editor's tree.
        let is_activated = row.kind != Kind::File || is_double;
        self.choose(index);
        if is_activated { self.activate() } else { None }
    }

    /// Moves the line between the list and the preview to where the mouse is.
    fn resize(&mut self, place: Position) {
        let (list, preview) = (self.areas.list, self.areas.preview);
        let Some(changed) = &mut self.resizing else {
            return;
        };
        // The window may have become too small for both since the button went down.
        if self.areas.divider.is_empty() {
            return;
        }
        let share = |at: u16, start: u16, end: u16| {
            Some(f32::from(at.clamp(start, end) - start) / f32::from(end - start))
        };
        if list.y == preview.y {
            changed.of_width = share(place.x, list.x, preview.right());
            self.list_share.of_width = changed.of_width;
        } else {
            changed.of_height = share(place.y, list.y, preview.bottom());
            self.list_share.of_height = changed.of_height;
        }
    }

    fn wheel(&mut self, place: Position, step: isize) {
        self.hold();
        if self.areas.list.contains(place) {
            let spot = self.spot_mut();
            spot.is_followed = false;
            spot.offset = spot.offset.saturating_add_signed(step);
        } else {
            self.scroll = self.scroll.saturating_add_signed(step);
        }
    }
}

fn is_picture(file: &File) -> bool {
    preview::is_picture(Path::new(&file.path))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::scan::{Found, Source, millis};

    const PLAN: &str = "projects/x/docs/plan.md";
    const APP: &str = "projects/x/repos/app/a.ts";
    const WEB: &str = "projects/y/repos/web/b.ts";

    struct Screen {
        app: App,
        area: Rect,
        root: TempDir,
    }

    fn found(path: &str, minutes: u64, change: Option<Change>) -> Found {
        let now = millis(std::time::SystemTime::now());
        Found {
            path: path.to_owned(),
            at: now - minutes * 60_000,
            change,
            from: String::new(),
        }
    }

    fn part(source: Source, files: Vec<Found>) -> Part {
        Part {
            source,
            since: "abc".to_owned(),
            files,
        }
    }

    fn loose(files: Vec<Found>) -> Part {
        part(Source::Folder(String::new()), files)
    }

    fn repository(path: &str, files: Vec<Found>) -> Part {
        part(Source::Repository(path.to_owned()), files)
    }

    /// Two projects: a document written last in one, and a change in a repository of each.
    fn open(columns: u16, rows: u16) -> Screen {
        let root = tempfile::tempdir().unwrap();
        for path in [PLAN, APP, WEB] {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let mut app = App::new(root.path().to_owned());
        app.update(
            vec![
                loose(vec![found(PLAN, 1, None)]),
                repository(
                    "projects/x/repos/app/",
                    vec![found(APP, 120, Some(Change::Modified))],
                ),
                repository(
                    "projects/y/repos/web/",
                    vec![found(WEB, 60, Some(Change::Modified))],
                ),
            ],
            None,
        );
        let mut screen = Screen {
            app,
            area: Rect::new(0, 0, columns, rows),
            root,
        };
        screen.app.prepare(screen.area);
        screen
    }

    impl Screen {
        fn press(&mut self, keys: &str) -> Option<Action> {
            let mut action = None;
            for key in keys.split(' ') {
                let (code, modifiers) = match key {
                    "enter" => (KeyCode::Enter, KeyModifiers::NONE),
                    "esc" => (KeyCode::Esc, KeyModifiers::NONE),
                    "tab" => (KeyCode::Tab, KeyModifiers::NONE),
                    "left" => (KeyCode::Left, KeyModifiers::NONE),
                    "right" => (KeyCode::Right, KeyModifiers::NONE),
                    "up" => (KeyCode::Up, KeyModifiers::NONE),
                    "down" => (KeyCode::Down, KeyModifiers::NONE),
                    "home" => (KeyCode::Home, KeyModifiers::NONE),
                    "end" => (KeyCode::End, KeyModifiers::NONE),
                    "pgdn" => (KeyCode::PageDown, KeyModifiers::NONE),
                    _ => match key.strip_prefix("ctrl-") {
                        Some(key) => (KeyCode::Char(key.parse().unwrap()), KeyModifiers::CONTROL),
                        None => (KeyCode::Char(key.parse().unwrap()), KeyModifiers::NONE),
                    },
                };
                action = self.app.key(KeyEvent::new(code, modifiers));
                self.app.prepare(self.area);
            }
            action
        }

        fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> Option<Action> {
            let event = MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            let action = self.app.mouse(event);
            self.app.prepare(self.area);
            action
        }

        fn click(&mut self, path: &str) -> Option<Action> {
            let index = self
                .app
                .rows
                .iter()
                .position(|row| row.path == path)
                .unwrap();
            let row = self.app.areas.list.y + (index - self.app.spot().offset) as u16;
            self.mouse(MouseEventKind::Down(MouseButton::Left), 10, row)
        }

        fn scan(&mut self, parts: Vec<Part>) {
            self.app.update(parts, None);
            self.app.prepare(self.area);
        }

        /// What the preview is asked to show.
        fn shown(&self) -> String {
            let relative = |path: &Path| {
                let path = path.strip_prefix(self.root.path()).unwrap();
                path.to_string_lossy().into_owned()
            };
            let changed = |file: &Changed| relative(&file.repository.join(&file.path));
            match self.app.request().map(|request| request.subject) {
                None => String::new(),
                Some(Subject::File(path)) => format!("file {}", relative(&path)),
                Some(Subject::Change(file)) => format!("diff {}", changed(&file)),
                Some(Subject::Changes(files, _)) => {
                    let files: Vec<_> = files.iter().map(changed).collect();
                    format!("diffs {}", files.join(" "))
                }
            }
        }

        fn chosen(&self) -> &str {
            &self.app.current().unwrap().path
        }

        fn lists(&self, path: &str) -> bool {
            self.app.rows.iter().any(|row| row.path == path)
        }

        fn path(&self, path: &str) -> PathBuf {
            self.root.path().join(path)
        }
    }

    #[test]
    fn it_opens_at_the_latest_file_and_tab_goes_to_the_changes_near_it() {
        let mut screen = open(140, 30);
        assert_eq!(screen.shown(), format!("file {PLAN}"));
        screen.press("tab");
        assert_eq!(
            screen.shown(),
            format!("diff {APP}"),
            "not the later one in another project"
        );
        assert!(!screen.lists(WEB), "the other project stays closed");
        screen.press("tab");
        assert_eq!(
            screen.shown(),
            format!("file {APP}"),
            "the same file as it is"
        );
    }

    #[test]
    fn a_folder_in_the_change_view_shows_the_changes_of_every_file_in_it() {
        let mut screen = open(140, 30);
        screen.press("tab left");
        assert_eq!(screen.shown(), format!("diffs {APP}"));
        screen.press("home");
        assert_eq!(screen.shown(), format!("diffs {WEB} {APP}"));
        screen.press("b .");
        screen.press("home");
        assert_eq!(
            screen.shown(),
            format!("diffs {WEB}"),
            "only of those that match a search"
        );
    }

    #[test]
    fn a_file_found_by_a_search_is_still_chosen_once_the_search_is_cleared() {
        let mut screen = open(140, 30);
        screen.press("b . t s");
        assert_eq!(screen.shown(), format!("file {WEB}"));
        assert_eq!(screen.press("esc"), None);
        assert_eq!(screen.shown(), format!("file {WEB}"));
        let path = screen.path(WEB).to_string_lossy().into_owned();
        assert_eq!(screen.press("ctrl-y"), Some(Action::Copy(path)));
        assert_eq!(screen.press("esc"), Some(Action::Quit));
    }

    #[test]
    fn a_search_starts_at_a_new_file_and_stays_where_the_keys_went() {
        let mut screen = open(140, 30);
        let old = ["projects/x/docs/old/plan.md", "projects/x/docs/plan-b.md"];
        screen.press("p l a n");
        screen.app.add_others(old.map(str::to_owned).to_vec());
        assert_eq!(screen.app.rows[1].path, "projects/x/docs/old/");
        assert_eq!(screen.chosen(), PLAN, "though an older one is above it");
        screen.press("down");
        assert_eq!(screen.chosen(), old[1]);
        screen
            .app
            .add_others(old[1..].iter().map(|&path| path.to_owned()).collect());
        assert_eq!(screen.chosen(), old[1]);
    }

    #[test]
    fn the_title_is_the_chosen_file_without_what_a_terminal_would_act_on() {
        let mut screen = open(140, 30);
        assert_eq!(screen.app.title(), "plan.md");
        let odd = found("odd\u{1b}[2J\u{7}.md", 1, None);
        screen.app.update(vec![loose(vec![odd])], None);
        screen.press("o d d");
        assert_eq!(screen.app.title(), "odd.md");
    }

    #[test]
    fn left_closes_the_folder_a_file_is_in_and_enter_opens_it_again() {
        let mut screen = open(140, 30);
        screen.press("left");
        assert_eq!(screen.chosen(), "projects/x/docs/");
        screen.press("left");
        assert!(!screen.lists(PLAN));
        screen.press("enter");
        assert!(screen.lists(PLAN));
        screen.press("right");
        assert_eq!(screen.chosen(), PLAN);
    }

    #[test]
    fn enter_gives_a_file_the_whole_window_until_esc() {
        let mut screen = open(140, 30);
        screen.press("tab enter");
        assert!(screen.app.is_reading);
        assert!(screen.app.areas.list.is_empty());
        assert_eq!(screen.shown(), format!("diff {APP}"));
        screen.press("tab");
        assert!(screen.app.is_reading, "the same file in the other view");
        assert_eq!(screen.shown(), format!("file {APP}"));
        assert_eq!(screen.press("esc"), None);
        assert!(!screen.app.is_reading);
        screen.press("enter end j");
        assert_eq!(screen.app.scroll, usize::MAX, "until the next draw");
    }

    #[test]
    fn a_page_opens_in_a_browser_and_text_in_an_editor() {
        let mut screen = open(140, 30);
        let page = "projects/x/docs/page.html";
        fs::write(screen.path(page), "").unwrap();
        screen.scan(vec![loose(vec![
            found(page, 0, None),
            found(PLAN, 1, None),
        ])]);
        assert_eq!(screen.chosen(), page);
        assert_eq!(screen.press("enter"), Some(Action::Open(screen.path(page))));
        assert_eq!(
            screen.press("ctrl-o"),
            Some(Action::Edit(screen.path(page)))
        );
        assert_eq!(screen.press("down enter"), None);
        assert!(screen.app.is_reading);
    }

    #[test]
    fn the_latest_file_is_followed_until_it_is_scrolled_or_the_first_scan_ends() {
        let mut screen = open(140, 30);
        let new = "projects/y/new.md";
        fs::write(screen.path(new), "").unwrap();
        screen.scan(vec![loose(vec![found(new, 0, None), found(PLAN, 1, None)])]);
        assert_eq!(screen.chosen(), new);

        let ends: [fn(&mut Screen); 3] = [
            |screen| drop(screen.press("pgdn")),
            |screen| drop(screen.mouse(MouseEventKind::ScrollDown, 120, 10)),
            |screen| screen.app.update(Vec::new(), Some(&Seen::default())),
        ];
        for end in ends {
            let mut screen = open(140, 30);
            end(&mut screen);
            fs::write(screen.path(new), "").unwrap();
            screen.scan(vec![loose(vec![found(new, 0, None), found(PLAN, 1, None)])]);
            assert_eq!(screen.chosen(), PLAN);
            assert!(
                !screen.lists(new),
                "its folder is new at the top, but stays closed"
            );
            assert_eq!(screen.app.rows[1].path, "projects/y/");
        }
    }

    #[test]
    fn a_chosen_row_stays_where_it_is_on_the_screen_when_others_come_and_go() {
        let mut screen = open(140, 14);
        let docs = "projects/x/docs/";
        let paths: Vec<_> = (0..40)
            .map(|index| format!("{docs}{index:02}.md"))
            .collect();
        for path in &paths {
            fs::write(screen.path(path), "").unwrap();
        }
        screen.app.update(Vec::new(), None);
        screen.press("down down down down down down down down down down down down down");
        let chosen = screen.chosen().to_owned();
        let line = |screen: &Screen| screen.app.spot().index - screen.app.spot().offset;
        let before = line(&screen);
        fs::write(screen.path("projects/x/docs/00-new.md"), "").unwrap();
        fs::remove_file(screen.path(&paths[1])).unwrap();
        fs::remove_file(screen.path(&paths[2])).unwrap();
        screen.scan(Vec::new());
        assert_eq!((screen.chosen(), line(&screen)), (&*chosen, before));
        let below = screen.app.rows[screen.app.spot().index + 1].path.clone();
        fs::remove_file(screen.path(&chosen)).unwrap();
        screen.scan(Vec::new());
        assert_eq!(
            (screen.chosen(), line(&screen)),
            (&*below, before),
            "what took its place"
        );
    }

    #[test]
    fn the_mouse_chooses_a_file_opens_a_folder_and_scrolls_without_choosing() {
        let mut screen = open(140, 14);
        screen.click("projects/x/repos/");
        assert_eq!(screen.chosen(), "projects/x/repos/");
        assert!(screen.lists("projects/x/repos/app/"));
        screen.click(PLAN);
        assert_eq!(screen.shown(), format!("file {PLAN}"));
        assert!(!screen.app.is_reading);
        screen.click(PLAN);
        assert!(screen.app.is_reading, "a double click is like enter");
        screen.press("esc");
        for index in 0..40 {
            fs::write(screen.path(&format!("projects/x/docs/{index}.md")), "").unwrap();
        }
        screen.scan(Vec::new());
        for _ in 0..5 {
            screen.mouse(MouseEventKind::ScrollDown, 10, 5);
        }
        screen.app.update(Vec::new(), Some(&Seen::default()));
        screen.app.prepare(screen.area);
        assert_eq!((screen.app.spot().offset, screen.chosen()), (15, PLAN));
        screen.press("down");
        let spot = screen.app.spot();
        assert!(
            spot.offset <= spot.index,
            "a key brings the chosen row back"
        );
        let [_, (_, changes)] = screen.app.areas.tabs(&screen.app.root);
        screen.mouse(
            MouseEventKind::Down(MouseButton::Left),
            changes.x,
            changes.y,
        );
        assert_eq!(screen.app.view, View::Changes);
    }

    #[test]
    fn folders_are_at_the_next_start_as_they_were_left() {
        let folders = |screen: &Screen| {
            let rows = screen.app.rows.iter().filter(|row| row.kind != Kind::File);
            rows.map(|row| (row.path.clone(), row.is_open))
                .collect::<HashMap<_, _>>()
        };
        let mut screen = open(140, 30);
        screen.click("projects/x/docs/");
        let kept = screen.click("projects/y/");
        let left = folders(&screen);
        let opened = [&screen.app.files, &screen.app.changes].map(|spot| spot.opened.clone());
        assert_eq!(kept, Some(Action::KeepOpened(opened.clone())));

        screen.app = App::new(screen.root.path().to_owned());
        screen.app.restore(opened);
        screen.scan(vec![loose(vec![found(PLAN, 1, None), found(WEB, 0, None)])]);
        assert_eq!(folders(&screen), left);
        assert_eq!(
            screen.chosen(),
            "projects/y/repos/",
            "the latest file is in it"
        );
    }

    #[test]
    fn dragging_the_line_between_the_list_and_the_preview_moves_it() {
        let press = MouseEventKind::Down(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let release = MouseEventKind::Up(MouseButton::Left);

        let mut screen = open(140, 30);
        let before = screen.app.areas;
        screen.mouse(press, 10, 5);
        screen.mouse(drag, 80, 5);
        assert_eq!(screen.app.areas, before, "a drag that starts in the list");
        screen.mouse(press, before.divider.x, 5);
        screen.mouse(drag, 0, 5);
        assert!(screen.app.areas.list.width > 20, "the list stays usable");
        screen.mouse(drag, 139, 5);
        assert!(screen.app.areas.preview.width > 20, "and so does the file");
        screen.mouse(drag, 70, 9);
        assert_eq!(screen.app.areas.divider.x, 70);
        let kept = Action::Keep(screen.app.list_share);
        assert_eq!(screen.mouse(release, 70, 9), Some(kept));
        screen.mouse(drag, 90, 9);
        assert_eq!(screen.app.areas.divider.x, 70, "the button is up");
        screen.mouse(press, 70, 9);
        assert_eq!(screen.mouse(release, 70, 9), None, "nothing changed");

        screen.area.width = 280;
        screen.app.prepare(screen.area);
        assert_eq!(screen.app.areas.divider.x, 140, "still in the middle");
        screen.mouse(press, 140, 9);
        screen.area = Rect::new(0, 0, 60, 20);
        screen.app.prepare(screen.area);
        screen.mouse(drag, 30, 9);
        assert!(screen.app.areas.preview.is_empty(), "no room for both");

        screen.area = Rect::new(0, 0, 80, 60);
        screen.app.prepare(screen.area);
        screen.mouse(press, 10, screen.app.areas.divider.y);
        screen.mouse(drag, 12, 40);
        assert_eq!(screen.app.areas.divider.y, 40, "one above the other");
        let only_height = ListShare {
            of_width: None,
            ..screen.app.list_share
        };
        let kept = screen.mouse(release, 12, 40);
        assert_eq!(kept, Some(Action::Keep(only_height)));
    }

    #[test]
    fn a_deleted_file_is_only_in_the_change_view() {
        let mut screen = open(140, 30);
        fs::remove_file(screen.path(APP)).unwrap();
        let gone = Found {
            at: 0,
            ..found(APP, 0, Some(Change::Deleted))
        };
        screen.scan(vec![repository("projects/x/repos/app/", vec![gone])]);
        screen.press("a . t s");
        assert!(screen.app.rows.is_empty());
        screen.press("tab down down down");
        assert_eq!(screen.shown(), format!("diff {APP}"));
        assert_eq!(screen.press("ctrl-o"), None, "nothing is left to edit");
        assert_eq!(screen.press("enter"), None);
        assert!(screen.app.is_reading);
    }

    #[test]
    fn a_picture_that_changed_is_shown_as_it_is() {
        let mut screen = open(140, 30);
        let picture = "projects/x/repos/app/a.png";
        fs::write(screen.path(picture), "").unwrap();
        let files = vec![found(picture, 0, Some(Change::Modified))];
        screen.scan(vec![repository("projects/x/repos/app/", files)]);
        screen.press("tab");
        assert_eq!(screen.shown(), format!("file {picture}"));
        assert_eq!(
            screen.press("ctrl-o"),
            Some(Action::Open(screen.path(picture)))
        );
    }

    #[test]
    fn keys_do_nothing_in_an_empty_folder() {
        let root = tempfile::tempdir().unwrap();
        let app = App::new(root.path().to_owned());
        let mut screen = Screen {
            app,
            area: Rect::new(0, 0, 100, 30),
            root,
        };
        screen.app.prepare(screen.area);
        screen.press("up down left right enter home end tab enter ctrl-o ctrl-y ctrl-n x");
        assert_eq!(screen.shown(), "");
        assert_eq!(screen.press("esc"), None);
        assert_eq!(screen.press("esc"), Some(Action::Quit));
    }
}
