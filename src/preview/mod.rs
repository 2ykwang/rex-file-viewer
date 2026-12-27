//! What a file looks like, or what changed in it. Drawn in other threads, so that the keys never
//! wait for a long one.

mod code;
mod diff;
mod markdown;
mod picture;

use std::any::Any;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::layout::Size;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use rayon::prelude::*;
use rayon::{ThreadPool, ThreadPoolBuilder};

use self::code::Highlighter;
use self::diff::{Diff, filled};
use self::picture::has_extension;
use crate::git;
use crate::text::{truncate_start, width};
use crate::theme::Theme;
use crate::wanted::Wanted;

const PICTURES: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];
const MARKDOWN: [&str; 2] = ["md", "markdown"];
/// Files that say more in their own app than as text.
const ELSEWHERE: [&str; 33] = [
    "html", "htm", "pdf", "heic", "avif", "ico", "bmp", "tif", "tiff", "mp4", "mov", "webm", "m4v",
    "mkv", "mp3", "wav", "m4a", "ogg", "flac", "xls", "xlsx", "doc", "docx", "ppt", "pptx", "odt",
    "ods", "odp", "key", "numbers", "pages", "epub", "rtf",
];

/// No more than this is read of a file or a patch.
const MOST_BYTES: usize = 256 * 1024;
/// A zero byte this early means that a file isn't text, as Git judges it.
const BINARY_CHECK_BYTES: usize = 8000;
/// A folder shows what changed in this many files, or fewer when they're long.
pub const MOST_FILES: usize = 60;
const MOST_FOLDER_LINES: usize = 10_000;

/// Two, so that one long preview doesn't keep the next one waiting.
const THREADS: usize = 2;
/// How many rows of previews are kept to come back to.
const MOST_KEPT: usize = 40_000;
/// A picture counts as this many. Terminals hold only so many of them.
const PICTURE_ROWS: usize = 4_000;

pub fn is_picture(path: &Path) -> bool {
    has_extension(path, &PICTURES)
}

pub fn opens_elsewhere(path: &Path) -> bool {
    has_extension(path, &ELSEWHERE)
}

/// A changed file, and what to compare it with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub repository: PathBuf,
    /// Relative to the repository.
    pub path: String,
    /// Its path before a rename, or "".
    pub from: String,
    pub since: String,
    pub is_untracked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    File(PathBuf),
    Change(Changed),
    /// What changed in several files, and how many more there are.
    Changes(Vec<Changed>, usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub subject: Subject,
    /// Changes when the files do.
    pub version: u64,
    pub size: Size,
}

impl Request {
    pub fn is_picture(&self) -> bool {
        matches!(&self.subject, Subject::File(path) if is_picture(path))
    }

    /// Whether what was drawn for another request still shows the same thing, maybe an older one.
    fn is_like(&self, other: &Self) -> bool {
        self.subject == other.subject
            && self.size.width == other.size.width
            && (self.size.height == other.size.height || !self.is_picture())
    }
}

pub enum Body {
    Rows(Vec<Line<'static>>),
    Picture(Box<Protocol>),
}

pub struct Content {
    pub body: Body,
    /// Shown next to the name.
    pub info: Vec<Span<'static>>,
}

impl Content {
    fn rows(rows: Vec<Line<'static>>) -> Self {
        Self {
            body: Body::Rows(rows),
            info: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        match &self.body {
            Body::Rows(rows) => rows.len(),
            Body::Picture(_) => 0,
        }
    }

    fn weight(&self) -> usize {
        match &self.body {
            Body::Rows(rows) => rows.len(),
            Body::Picture(_) => PICTURE_ROWS,
        }
    }
}

type Answer = (Request, Content);

pub struct Previews {
    wanted: Arc<Wanted<Request>>,
    answers: Receiver<Answer>,
    /// The one asked for last, until it's answered.
    asked: Option<Request>,
    /// The latest is at the end.
    kept: VecDeque<Answer>,
}

impl Previews {
    pub fn new(theme: Theme, picker: Picker) -> io::Result<Self> {
        let (send, answers) = mpsc::channel();
        let wanted = Arc::new(Wanted::new());
        let painter = Arc::new(Painter::new(theme, picker)?);
        for _ in 0..THREADS {
            let (wanted, painter, send) = (wanted.clone(), painter.clone(), send.clone());
            thread::Builder::new().spawn(move || answer(&wanted, &painter, &send))?;
        }
        Ok(Self {
            wanted,
            answers,
            asked: None,
            kept: VecDeque::new(),
        })
    }

    /// Has something drawn, unless it already is. Asking again on every frame is fine.
    pub fn ask(&mut self, request: &Request) {
        let is_kept = |(kept, _): &Answer| kept.version == request.version && kept.is_like(request);
        if self.asked.as_ref() == Some(request) || self.kept.iter().any(is_kept) {
            return;
        }
        self.asked = Some(request.clone());
        self.wanted.put(request.clone());
    }

    pub fn is_waiting(&self) -> bool {
        self.asked.is_some()
    }

    /// Takes in what was drawn, waiting a moment for what was asked for last.
    pub fn take(&mut self, patience: Duration) {
        let start = Instant::now();
        loop {
            let left = patience.saturating_sub(start.elapsed());
            let answer = if self.is_waiting() && !left.is_zero() {
                self.answers.recv_timeout(left).ok()
            } else {
                self.answers.try_recv().ok()
            };
            let Some(answer) = answer else {
                return;
            };
            if self.asked.as_ref() == Some(&answer.0) {
                self.asked = None;
            }
            self.kept.retain(|(kept, _)| !kept.is_like(&answer.0));
            self.kept.push_back(answer);
            let weight = |kept: &VecDeque<Answer>| -> usize {
                kept.iter().map(|(_, content)| content.weight()).sum()
            };
            while self.kept.len() > 1 && weight(&self.kept) > MOST_KEPT {
                self.kept.pop_front();
            }
        }
    }

    /// What was drawn, or an older version of it or one for another size while that is drawn again.
    pub fn get(&self, request: &Request) -> Option<&Content> {
        let is_like = |(kept, _): &&Answer| kept.is_like(request);
        let is_same = |(kept, _): &&Answer| kept.subject == request.subject;
        let kept = || self.kept.iter();
        let found = kept().find(is_like).or_else(|| kept().rfind(is_same));
        found.map(|(_, content)| content)
    }

    /// Forgets everything, as pictures are gone from a terminal that another program used.
    pub fn clear(&mut self) {
        self.asked = None;
        self.kept.clear();
    }
}

fn answer(wanted: &Wanted<Request>, painter: &Painter, send: &Sender<Answer>) {
    loop {
        let request = wanted.take();
        let content = catch_unwind(AssertUnwindSafe(|| painter.draw(&request)))
            .unwrap_or_else(|_: Box<dyn Any + Send>| painter.note("This can't be shown."));
        if send.send((request, content)).is_err() {
            return;
        }
    }
}

struct Painter {
    highlighter: Highlighter,
    picker: Picker,
    /// Not the shared one, where a search would wait for all the files of a folder.
    pool: ThreadPool,
}

/// Opens a file, and says how long it is. A pipe would be waited for, and a device may never end.
fn open(path: &Path) -> io::Result<(File, u64)> {
    let metadata = fs::metadata(path)?;
    if metadata.is_file() {
        Ok((File::open(path)?, metadata.len()))
    } else {
        Err(io::Error::other("it isn't a regular file"))
    }
}

/// The start of a file, and how many bytes are left.
fn read_start(path: &Path) -> io::Result<(Vec<u8>, u64)> {
    let (file, size) = open(path)?;
    let mut bytes = Vec::new();
    file.take(MOST_BYTES as u64).read_to_end(&mut bytes)?;
    let rest = size.saturating_sub(bytes.len() as u64);
    if rest > 0 {
        // A line or a letter that is cut would look like a mistake in the file.
        let end = bytes.iter().rposition(|&byte| byte == b'\n');
        bytes.truncate(end.map_or(bytes.len(), |end| end + 1));
    }
    Ok((bytes, rest))
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_CHECK_BYTES)].contains(&0)
}

fn size_of(bytes: u64) -> String {
    let units = ["KB", "MB", "GB"];
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1000.0 && unit + 1 < units.len() {
        size /= 1024.0;
        unit += 1;
    }
    let digits = usize::from(size < 10.0);
    format!("{size:.digits$} {}", units[unit])
}

impl Painter {
    fn new(theme: Theme, picker: Picker) -> io::Result<Self> {
        Ok(Self {
            highlighter: Highlighter::new(theme),
            picker,
            pool: ThreadPoolBuilder::new().build().map_err(io::Error::other)?,
        })
    }

    fn theme(&self) -> &Theme {
        &self.highlighter.theme
    }

    fn note(&self, text: impl Into<String>) -> Content {
        Content::rows(vec![Line::styled(text.into(), self.theme().faint)])
    }

    fn draw(&self, request: &Request) -> Content {
        let columns = usize::from(request.size.width).max(1);
        match &request.subject {
            Subject::File(path) => self.file(path, request.size),
            Subject::Change(file) => self.change(file, columns),
            Subject::Changes(files, more) => self.changes(files, *more, columns),
        }
    }

    fn file(&self, path: &Path, size: Size) -> Content {
        let columns = usize::from(size.width).max(1);
        if is_picture(path) {
            return match picture::draw(&self.picker, path, size) {
                Ok((picture, (width, height))) => Content {
                    body: Body::Picture(Box::new(picture)),
                    info: vec![Span::styled(
                        format!("{width}x{height}"),
                        self.theme().faint,
                    )],
                },
                Err(error) => self.note(format!("This picture can't be shown: {error}.")),
            };
        }
        let (bytes, rest) = match read_start(path) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return self.note("This file is gone.");
            }
            Err(error) => return self.note(format!("This file can't be read: {error}.")),
        };
        if is_binary(&bytes) {
            let what = if opens_elsewhere(path) {
                "Press enter to open this in its app."
            } else {
                "This isn't a text file."
            };
            return self.note(what);
        }
        let source = String::from_utf8_lossy(&bytes);
        if source.trim().is_empty() {
            return self.note("This file is empty.");
        }
        let mut rows = if has_extension(path, &MARKDOWN) {
            markdown::draw(&self.highlighter, &source, columns)
        } else {
            code::draw(&self.highlighter, path, &source, columns)
        };
        self.add_rest(&mut rows, rest);
        Content::rows(rows)
    }

    /// Says how much is left out at the end, if anything.
    fn add_rest(&self, rows: &mut Vec<Line>, bytes: u64) {
        if bytes > 0 {
            let more = format!("{} more isn't shown.", size_of(bytes));
            rows.extend([Line::default(), Line::styled(more, self.theme().faint)]);
        }
    }

    /// What changed in a file, or why that can't be shown.
    fn diff(&self, file: &Changed) -> Result<Diff, &'static str> {
        const BINARY: &str = "This isn't a text file.";
        if file.is_untracked {
            let path = file.repository.join(&file.path);
            // Git keeps where a link leads.
            if let Ok(target) = fs::read_link(&path) {
                return Ok(Diff::of_new(&target.to_string_lossy(), 0));
            }
            let (bytes, rest) = read_start(&path).map_err(|_| "This file can't be read.")?;
            if is_binary(&bytes) {
                return Err(BINARY);
            }
            let diff = Diff::of_new(&String::from_utf8_lossy(&bytes), rest);
            return if diff.is_empty() {
                Err("This file is empty.")
            } else {
                Ok(diff)
            };
        }
        let patch = git::patch(&file.repository, &file.since, &file.path, &file.from);
        let patch = patch.ok_or("Git can't compare this file.")?;
        let diff = Diff::of_patch(&patch, MOST_BYTES);
        if !diff.is_empty() {
            Ok(diff)
        } else if patch.contains("\nBinary files ") {
            Err(BINARY)
        } else {
            Err("Its text didn't change.")
        }
    }

    fn counts(&self, diff: &Diff) -> Vec<Span<'static>> {
        let Some((added, removed)) = diff.counts else {
            return Vec::new();
        };
        let added = Span::styled(format!("+{added}"), self.theme().added);
        let removed = Span::styled(format!(" -{removed}"), self.theme().removed);
        vec![added, removed]
    }

    fn change(&self, file: &Changed, columns: usize) -> Content {
        let mut content = match self.diff(file) {
            Ok(diff) => {
                let path = Path::new(&file.path);
                let mut rows = diff::draw(&self.highlighter, path, &diff, columns);
                self.add_rest(&mut rows, diff.rest);
                Content {
                    info: self.counts(&diff),
                    body: Body::Rows(rows),
                }
            }
            Err(why) => self.note(why),
        };
        if let (false, Body::Rows(rows)) = (file.from.is_empty(), &mut content.body) {
            let from = format!("Renamed from {}", file.from);
            rows.splice(
                0..0,
                [Line::styled(from, self.theme().faint), Line::default()],
            );
        }
        content
    }

    /// What changed in several files, one after another, each under its name.
    fn changes(&self, files: &[Changed], more: usize, columns: usize) -> Content {
        let changes = files
            .par_iter()
            .map(|file| (file, self.change(file, columns)));
        let drawn: Vec<_> = self.pool.install(|| changes.collect());
        let mut rows: Vec<Line> = Vec::new();
        let mut shown = 0;
        for (file, content) in drawn {
            let Body::Rows(inner) = content.body else {
                continue;
            };
            if shown > 0 && rows.len() + inner.len() > MOST_FOLDER_LINES {
                break;
            }
            if shown > 0 {
                rows.push(Line::default());
            }
            rows.push(self.heading(&file.path, content.info, columns));
            rows.extend(inner);
            shown += 1;
        }
        let more = more + files.len() - shown;
        if more > 0 {
            let more = match more {
                1 => "1 more file isn't shown.".to_owned(),
                _ => format!("{more} more files aren't shown."),
            };
            rows.extend([Line::default(), Line::styled(more, self.theme().faint)]);
        }
        Content::rows(rows)
    }

    /// A file's name and folder, with its counts at the end of the row.
    fn heading(&self, path: &str, info: Vec<Span<'static>>, columns: usize) -> Line<'static> {
        let theme = self.theme();
        let (folder, name) = path.split_at(path.rfind('/').map_or(0, |end| end + 1));
        let end = width(&info) + 1;
        let mut row = vec![Span::styled(format!(" {name}"), theme.strong).bold()];
        let room = columns.saturating_sub(width(&row) + end + 3);
        let folder = format!("  {}", truncate_start(folder, room));
        row.push(Span::styled(folder, theme.ghost));
        let mut row = filled(row, columns.saturating_sub(end), theme.raised);
        row.extend(info);
        row.push(Span::raw(" "));
        Line::from(row).style(Style::new().bg(theme.raised))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use super::*;
    use crate::theme::TerminalColors;

    fn theme() -> Theme {
        Theme::new(&TerminalColors::default(), true)
    }

    fn text(content: &Content) -> Vec<String> {
        match &content.body {
            Body::Rows(rows) => rows
                .iter()
                .map(|row| row.to_string().trim_end().to_owned())
                .collect(),
            Body::Picture(_) => vec!["a picture".to_owned()],
        }
    }

    fn drawn(subject: Subject) -> Vec<String> {
        let painter = Painter::new(theme(), Picker::halfblocks()).unwrap();
        text(&painter.draw(&Request {
            subject,
            version: 0,
            size: Size::new(60, 20),
        }))
    }

    #[test]
    fn what_cannot_be_shown_says_why() {
        let folder = tempfile::tempdir().unwrap();
        let shown = |name: &str, bytes: &[u8]| {
            let path = folder.path().join(name);
            fs::write(&path, bytes).unwrap();
            drawn(Subject::File(path))
        };
        assert_eq!(shown("a.bin", b"a\0b"), ["This isn't a text file."]);
        assert_eq!(
            shown("a.pdf", b"%PDF\0"),
            ["Press enter to open this in its app."]
        );
        assert_eq!(shown("a.txt", b" \n"), ["This file is empty."]);
        assert_eq!(shown("a.md", b""), ["This file is empty."]);
        assert!(shown("a.png", b"no")[0].starts_with("This picture can't be shown: "));
        assert_eq!(
            shown("b.txt", b"caf\xe9 \xea\xb0\x80"),
            ["   1  caf\u{fffd} 가"]
        );
        // Opening one waits until something is written to it.
        let pipe = folder.path().join("pipe.png");
        assert!(
            Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        assert!(drawn(Subject::File(pipe))[0].ends_with(" it isn't a regular file."));
        assert_eq!(
            drawn(Subject::File(folder.path().join("gone"))),
            ["This file is gone."]
        );
        let secret = folder.path().join("b.txt");
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        // The administrator can read everything.
        if fs::read(&secret).is_err() {
            assert!(drawn(Subject::File(secret))[0].starts_with("This file can't be read: "));
        }
    }

    #[test]
    fn a_new_link_is_shown_as_git_has_it() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("a.md"), "one\ntwo\n").unwrap();
        symlink("a.md", folder.path().join("b.md")).unwrap();
        let link = Changed {
            repository: folder.path().to_owned(),
            path: "b.md".to_owned(),
            from: String::new(),
            since: String::new(),
            is_untracked: true,
        };
        assert_eq!(drawn(Subject::Change(link)), ["        1  a.md"]);
    }

    #[test]
    fn a_long_file_is_cut_at_the_end_of_a_line() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.log");
        fs::write(&path, "0123456789\n".repeat(100_000)).unwrap();
        let rows = drawn(Subject::File(path.clone()));
        let [.., line, _, rest] = &rows[..] else {
            unreachable!("{rows:?}");
        };
        assert!(line.ends_with("  0123456789"), "{line}");
        assert!(rest.ends_with(" KB more isn't shown."), "{rest}");
        // One endless line has no better place.
        fs::write(&path, "가".repeat(MOST_BYTES)).unwrap();
        assert!(drawn(Subject::File(path)).len() > 1000);
    }

    #[test]
    fn the_changes_of_a_folder_are_under_the_name_of_each_file() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("src")).unwrap();
        let changed = |path: &str, text: &str| {
            fs::write(folder.path().join(path), text).unwrap();
            Changed {
                repository: folder.path().to_owned(),
                path: path.to_owned(),
                from: String::new(),
                since: String::new(),
                is_untracked: true,
            }
        };
        let files = vec![
            changed("src/a.txt", "one\n"),
            changed("b.txt", ""),
            changed("c", "x\0"),
        ];
        let rows = drawn(Subject::Changes(files, 2));
        let expected = [
            " a.txt  src/                                          +1 -0",
            "        1  one",
            "",
            " b.txt",
            "This file is empty.",
            "",
            " c",
            "This isn't a text file.",
            "",
            "2 more files aren't shown.",
        ];
        assert_eq!(rows, expected);
        let long = "x\n".repeat(MOST_FOLDER_LINES);
        let files = vec![changed("a", &long), changed("b", "x\n")];
        assert_eq!(
            drawn(Subject::Changes(files, 0)).last().unwrap(),
            "1 more file isn't shown."
        );
    }

    #[test]
    fn what_was_drawn_before_is_shown_until_it_is_drawn_again() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.txt");
        fs::write(&path, "one").unwrap();
        let mut previews = Previews::new(theme(), Picker::halfblocks()).unwrap();
        let subject = Subject::File(path.clone());
        let mut request = Request {
            subject,
            version: 1,
            size: Size::new(60, 20),
        };
        let patience = Duration::from_secs(20);
        assert!(previews.get(&request).is_none());
        previews.ask(&request);
        previews.take(patience);
        assert_eq!(text(previews.get(&request).unwrap()), ["   1  one"]);
        previews.ask(&request);
        assert!(!previews.is_waiting(), "it's kept");

        fs::write(&path, "two").unwrap();
        request.version = 2;
        previews.ask(&request);
        assert!(previews.is_waiting());
        assert_eq!(text(previews.get(&request).unwrap()), ["   1  one"]);
        previews.take(patience);
        assert_eq!(text(previews.get(&request).unwrap()), ["   1  two"]);
        request.size.height = 30;
        assert!(
            previews.get(&request).is_some(),
            "text doesn't depend on the height"
        );
        request.size.width = 30;
        previews.ask(&request);
        assert!(previews.is_waiting(), "but it does on the width");
        assert_eq!(text(previews.get(&request).unwrap()), ["   1  two"]);
    }
}
