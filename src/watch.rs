//! Notes what is written to while the window is open, so that nothing has to be read again to find
//! that out.

use std::collections::HashSet;
use std::mem;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use notify::{Config, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

use crate::scan::{is_skipped, name_of};

/// Changes that come together are handed over together.
const LATENCY: Duration = Duration::from_millis(200);
/// With more than this, everything is read again.
const MOST_PATHS: usize = 1000;

#[derive(Debug, Default, PartialEq)]
pub struct Written {
    /// Relative to the root.
    pub paths: HashSet<String>,
    /// There was more than could be noted.
    pub is_incomplete: bool,
}

#[derive(Default)]
struct Notes {
    written: Written,
    is_blind: bool,
}

pub struct Watch(Arc<Mutex<Notes>>);

impl Watch {
    pub fn start(root: &Path) -> Self {
        let notes = Arc::<Mutex<Notes>>::default();
        let watch = Self(notes.clone());
        let root = root.to_owned();
        // On Linux this visits every folder first.
        thread::spawn(move || match watcher(&root, notes.clone()) {
            // It works for as long as it's kept.
            Ok(_watcher) => loop {
                thread::park();
            },
            Err(_) => lock(&notes).is_blind = true,
        });
        watch
    }

    /// What was written since the last time this was asked.
    pub fn take(&self) -> Written {
        mem::take(&mut lock(&self.0).written)
    }

    /// Whether so much was written that everything has to be read again.
    pub fn is_incomplete(&self) -> bool {
        lock(&self.0).written.is_incomplete
    }

    /// Whether the system doesn't tell what is written, as when there are too many folders.
    pub fn is_blind(&self) -> bool {
        lock(&self.0).is_blind
    }
}

fn lock(notes: &Mutex<Notes>) -> MutexGuard<'_, Notes> {
    notes.lock().unwrap_or_else(PoisonError::into_inner)
}

fn watcher(root: &Path, notes: Arc<Mutex<Notes>>) -> notify::Result<RecommendedWatcher> {
    let kinds = EventKindMask::CREATE
        | EventKindMask::REMOVE
        | EventKindMask::MODIFY_DATA
        | EventKindMask::MODIFY_NAME;
    let config = Config::default()
        .with_event_kinds(kinds)
        .with_follow_symlinks(false)
        .with_fsevent_latency(LATENCY);
    let from = root.to_owned();
    let note = move |event| lock(&notes).add(&from, event);
    let mut watcher = RecommendedWatcher::new(note, config)?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    Ok(watcher)
}

impl Notes {
    fn add(&mut self, root: &Path, event: notify::Result<Event>) {
        let Ok(event) = event else {
            self.is_blind = true;
            return;
        };
        let written = &mut self.written;
        let paths = event
            .paths
            .iter()
            .filter_map(|path| path.strip_prefix(root).ok());
        let paths = paths.map(|path| name_of(path.as_os_str()));
        written.paths.extend(paths.filter(|path| matters(path)));
        if event.need_rescan() || written.paths.len() > MOST_PATHS {
            written.is_incomplete = true;
            written.paths.clear();
        }
    }
}

/// Whether a scan could find something else now.
fn matters(path: &str) -> bool {
    let mut names = path.split('/');
    if names.clone().any(|name| name == ".git") {
        // The rest changes with every `git status`, and these with commits, checkouts and pushes.
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        return path.ends_with("logs/HEAD")
            || path.ends_with("reftable/tables.list")
            || folder.ends_with(".git/refs/remotes/origin");
    }
    !path.is_empty() && !names.any(is_skipped)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_new_file_is_noted_wherever_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(root.join("a/node_modules")).unwrap();
        let watch = Watch::start(&root);
        let start = Instant::now();
        let mut paths = HashSet::new();
        // It takes a moment to begin.
        while !paths.contains("a/b/new.md") && start.elapsed() < Duration::from_secs(10) {
            fs::write(root.join("a/node_modules/x.js"), "").unwrap();
            fs::write(
                root.join("a/b/new.md"),
                start.elapsed().as_nanos().to_string(),
            )
            .unwrap();
            thread::sleep(Duration::from_millis(100));
            paths.extend(watch.take().paths);
        }
        assert!(paths.contains("a/b/new.md"), "{paths:?}");
        assert!(!paths.contains("a/node_modules/x.js"), "{paths:?}");
        assert!(!watch.is_blind());
    }

    #[test]
    fn only_what_a_scan_would_find_matters() {
        for path in [
            "a.md",
            "a/.github/x.yml",
            "a/.git/logs/HEAD",
            ".git/worktrees/b/logs/HEAD",
            ".git/refs/remotes/origin/main",
            "a/.git/reftable/tables.list",
        ] {
            assert!(matters(path), "{path}");
        }
        for path in [
            "",
            ".git/index.lock",
            "a/.git/FETCH_HEAD",
            "a/target/x",
            "a/.DS_Store",
        ] {
            assert!(!matters(path), "{path}");
        }
    }
}
