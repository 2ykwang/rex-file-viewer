//! Keeps the list of files up to date from another thread.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::app::App;
use crate::cache::Cache;
use crate::scan::{self, Part, Seen, Source};
use crate::watch::{Watch, Written};

/// Files are found faster than the list is worth drawing again, so it waits at least this long.
const LIST_EVERY: Duration = Duration::from_millis(100);
/// After a scan, the next one waits this many times longer than it should take, or longer in a
/// window that isn't used.
const REST: u32 = 20;
const REST_IN_BACKGROUND: u32 = 100;
const SHORTEST_REST: Duration = Duration::from_secs(1);

/// The repositories that are known to have recent changes.
fn active(app: &App) -> impl Iterator<Item = String> {
    let oldest = scan::oldest_recent();
    let name = move |part: &Part| match &part.source {
        Source::Repository(path) if part.files.iter().any(|file| file.at > oldest) => {
            Some(path.clone())
        }
        _ => None,
    };
    app.tree.parts().filter_map(name)
}

struct Running {
    parts: Receiver<Part>,
    thread: JoinHandle<Result<Seen>>,
    is_full: bool,
    started: Instant,
    next_list: Instant,
}

pub struct Scanner {
    root: PathBuf,
    cache: Option<Cache>,
    watch: Watch,
    /// What the last scan saw. Without it, everything has to be read.
    seen: Option<Seen>,
    is_full_due: bool,
    /// The repositories that had recent changes, and every folder that something was written in, as
    /// a file that was moved or deleted has no recent time.
    active: HashSet<String>,
    running: Option<Running>,
    /// When the last scan ended.
    ended: Instant,
    /// How long it took last time to read everything, and to read only what was written in.
    full: Duration,
    partial: Duration,
}

impl Scanner {
    pub fn new(root: PathBuf, cache: Option<Cache>) -> Self {
        Self {
            // Before the first scan, so that nothing is missed between the two.
            watch: Watch::start(&root),
            root,
            cache,
            seen: None,
            is_full_due: true,
            active: HashSet::new(),
            running: None,
            ended: Instant::now(),
            full: Duration::ZERO,
            partial: Duration::ZERO,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Reads everything again, once a scan that is running is done.
    pub fn restart(&mut self) {
        self.is_full_due = true;
    }

    /// Makes up for what nobody told while the window wasn't used.
    pub fn come_back(&mut self) {
        self.is_full_due |= self.watch.is_blind() && self.has_rested(self.full);
    }

    fn has_rested(&self, rest: Duration) -> bool {
        self.ended.elapsed() > SHORTEST_REST.max(rest)
    }

    /// Hands what was found to the app unless someone is typing, and starts the next scan when
    /// there is a reason.
    pub fn turn(&mut self, app: &mut App, has_focus: bool, is_typing: bool) {
        if !is_typing {
            self.take(app);
        }
        if self.running.is_some() {
            return;
        }
        let times = if has_focus { REST } else { REST_IN_BACKGROUND };
        let next = if self.watch.is_incomplete() {
            self.full
        } else {
            self.partial
        };
        let mut written = Written::default();
        if !self.is_full_due && self.has_rested(next * times) {
            written = self.watch.take();
            let folders = written.paths.iter().flat_map(|path| scan::folders_of(path));
            self.active.extend(folders.map(str::to_owned));
        }
        let last = match self.seen.take() {
            Some(seen) if !self.is_full_due && !written.is_incomplete => {
                if written.paths.is_empty() {
                    self.seen = Some(seen);
                    return;
                }
                Some((seen, written.paths))
            }
            _ => None,
        };
        self.active.extend(active(app));
        self.start(last);
        app.is_scanning = self.running.as_ref().is_some_and(|running| running.is_full);
    }

    fn start(&mut self, last: Option<(Seen, HashSet<String>)>) {
        let (send, parts) = mpsc::channel();
        let (root, active) = (self.root.clone(), self.active.clone());
        let is_full = last.is_none();
        let thread = thread::spawn(move || {
            let last = last.as_ref().map(|(seen, paths)| (seen, paths));
            scan::run(&root, last, &active, |part| drop(send.send(part)))
        });
        self.is_full_due = false;
        self.running = Some(Running {
            parts,
            thread,
            is_full,
            started: Instant::now(),
            next_list: Instant::now() + LIST_EVERY,
        });
    }

    fn take(&mut self, app: &mut App) {
        let Some(running) = &mut self.running else {
            return;
        };
        if !running.thread.is_finished() {
            if Instant::now() > running.next_list {
                let start = Instant::now();
                let parts: Vec<_> = running.parts.try_iter().collect();
                if !parts.is_empty() {
                    app.update(parts, None);
                }
                // With very many files this takes a while, and the keys need their share.
                running.next_list = Instant::now() + LIST_EVERY.max(start.elapsed() * 10);
            }
            return;
        }
        let Some(running) = self.running.take() else {
            return;
        };
        let parts = running.parts.try_iter().collect();
        // A thread that crashed saw nothing, and the next scan is a full one.
        self.seen = running.thread.join().ok().and_then(Result::ok);
        app.is_scanning = false;
        app.update(parts, self.seen.as_ref());
        self.ended = Instant::now();
        let took = running.started.elapsed();
        if running.is_full {
            self.full = took;
        } else {
            self.partial = took;
        }
        if let (true, Some(cache), Some(_)) = (running.is_full, &self.cache, &self.seen) {
            // Without it the next start is slower, and nothing else is lost.
            let _ = cache.write(&self.root, app.tree.parts());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::tree::View;

    #[test]
    fn a_new_file_is_listed_soon_even_when_reading_everything_took_long() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        let mut app = App::new(root.clone());
        let mut scanner = Scanner::new(root.clone(), None);
        let start = Instant::now();
        let turn = |scanner: &mut Scanner, app: &mut App| {
            assert!(start.elapsed() < Duration::from_secs(10));
            scanner.turn(app, true, false);
            thread::sleep(Duration::from_millis(20));
        };
        while scanner.seen.is_none() {
            turn(&mut scanner, &mut app);
        }
        scanner.full = Duration::from_secs(60);
        while app.tree.latest(View::Files) != Some("new.md") {
            // It takes a moment until writes are noticed.
            let text = start.elapsed().as_nanos().to_string();
            fs::write(root.join("new.md"), text).unwrap();
            turn(&mut scanner, &mut app);
        }
    }
}
