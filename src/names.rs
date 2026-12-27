//! Finds files by their names in another thread, also those that a scan leaves out. Names are only
//! read for a search.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use rayon::ThreadPool;
use rayon::prelude::*;

use crate::app::App;
use crate::git;
use crate::query::Query;
use crate::scan::{self, is_place, is_skipped, worktrees_in};
use crate::tree::View;
use crate::wanted::{PATIENCE, Wanted};

/// Nobody looks through more, and the next letter leaves fewer.
const MOST_HITS: usize = 1000;
/// Names are read again after this many times as long as that took.
const REST: u32 = 20;

/// The files right in a folder, with their names in one string to save memory.
struct Names {
    /// Relative to the root and ending in "/". The root is "".
    folder: String,
    /// With "/" between the names, which can't be in one.
    files: String,
}

struct Answer {
    query: String,
    paths: Vec<String>,
    took: Duration,
}

pub struct Finder {
    wanted: Arc<Wanted<String>>,
    answers: Receiver<Answer>,
    /// The queries that were asked for and answered last.
    asked: String,
    answered: String,
    /// How long the last answer took, or at least that it wasn't quick.
    took: Duration,
}

impl Finder {
    pub fn new(root: PathBuf) -> Result<Self> {
        let (send, answers) = mpsc::channel();
        let wanted = Arc::new(Wanted::new());
        let theirs = wanted.clone();
        // Not the shared one, where the list would wait for all of the names.
        let pool = scan::pool()?;
        thread::Builder::new().spawn(move || answer(&root, &pool, &theirs, &send))?;
        Ok(Self {
            wanted,
            answers,
            asked: String::new(),
            answered: String::new(),
            took: Duration::ZERO,
        })
    }

    /// Looks again even if the search stays the same, as there may be other files by now.
    pub fn restart(&mut self) {
        self.asked.clear();
    }

    /// Has files looked for once the search changes, and hands those that were found to the app.
    /// When that isn't quick, or a scan is running, it waits until nobody is typing.
    pub fn turn(&mut self, app: &mut App, is_typing: bool, patience: Duration) {
        let is_needed = app.view == View::Files && app.problem.is_none() && !app.query.is_empty();
        if !is_needed {
            self.restart();
        }
        let is_quick = self.took < PATIENCE && !app.is_scanning;
        if is_quick || !is_typing {
            let is_new = is_needed && app.query != self.asked;
            if is_new {
                self.asked.clone_from(&app.query);
                self.wanted.put(self.asked.clone());
            }
            let patience = if is_new && is_quick {
                patience
            } else {
                Duration::ZERO
            };
            if let Some(paths) = self.take(patience) {
                app.add_others(paths);
            }
            if is_new && self.answered != self.asked {
                self.took = PATIENCE;
            }
        }
        app.is_searching = is_needed && app.query != self.answered;
    }

    fn take(&mut self, patience: Duration) -> Option<Vec<String>> {
        let start = Instant::now();
        let mut left = patience;
        let mut paths = None;
        while let Ok(answer) = self.answers.recv_timeout(left) {
            left = patience.saturating_sub(start.elapsed());
            if answer.query == self.asked {
                left = Duration::ZERO;
            }
            self.answered = answer.query;
            self.took = answer.took;
            paths = Some(answer.paths);
        }
        paths
    }
}

fn answer(root: &Path, pool: &ThreadPool, wanted: &Wanted<String>, send: &Sender<Answer>) {
    let mut names = Vec::new();
    // When they were read, and how long that took.
    let mut last: Option<(Instant, Duration)> = None;
    loop {
        let query = wanted.take();
        let send = |names: &[Names]| {
            let start = Instant::now();
            let paths = pool.install(|| {
                let paths = find(names, &Query::new(&query)).into_par_iter();
                paths.filter(|path| is_file(&root.join(path))).collect()
            });
            let took = start.elapsed();
            let query = query.clone();
            send.send(Answer { query, paths, took })
        };
        if last.is_some() && send(&names).is_err() {
            return;
        }
        if last.is_none_or(|(end, took)| end.elapsed() > took * REST) {
            // Before the new ones come, so that memory never holds both.
            names.clear();
            let start = Instant::now();
            names = pool.install(|| read(root));
            last = Some((Instant::now(), start.elapsed()));
            if send(&names).is_err() {
                return;
            }
        }
    }
}

/// Every file that Git tracks, and the others that aren't dependencies or build results. In
/// repositories more than one level below the root, only Git is asked.
///
/// A worktree inside its repository has the same files again, so it's left out.
fn read(root: &Path) -> Vec<Names> {
    let walked = scan::walk(root, "", 0, &|_, _| true);
    let files: Vec<_> = walked.files.iter().map(|file| &*file.path).collect();
    let mut names = by_folder("", &files);
    let repositories = walked.repositories.par_iter().map(|(repo, _)| repo);
    let copies = repositories
        .clone()
        .flat_map_iter(|repo| worktrees_in(root, repo));
    let copies: HashSet<_> = copies.collect();
    let originals = repositories.filter(|repo| !copies.contains(*repo));
    let tracked = originals.map(|repo| {
        let paths = git::tracked(&root.join(repo));
        let mut paths: Vec<_> = paths.split_terminator('\0').collect();
        if is_place(repo) {
            paths.retain(|path| path.split('/').any(is_skipped));
        }
        by_folder(repo, &paths)
    });
    names.extend(tracked.collect::<Vec<_>>().into_iter().flatten());
    names
}

/// Git also tracks a file that was just deleted, and another repository as if it were a file.
fn is_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok() && !path.is_dir()
}

fn by_folder(outer: &str, paths: &[&str]) -> Vec<Names> {
    fn split(path: &str) -> (&str, &str) {
        path.split_at(path.rfind('/').map_or(0, |end| end + 1))
    }
    let folders = paths.chunk_by(|one, two| split(one).0 == split(two).0);
    let names = folders.map(|paths| {
        let files: Vec<_> = paths.iter().map(|path| split(path).1).collect();
        Names {
            folder: format!("{outer}{}", split(paths[0]).0),
            files: files.join("/"),
        }
    });
    names.collect()
}

/// The files that a query finds, or the best of them when there are too many.
fn find(names: &[Names], query: &Query) -> Vec<String> {
    let mut hits = matching(names, query, |folder| query.typed_in(folder));
    if hits.is_empty() {
        hits = matching(names, query, |folder| query.joined_in(folder));
    }
    let paths = hits.into_iter();
    paths
        .map(|(_, _, folder, name)| format!("{folder}{name}"))
        .collect()
}

/// A folder and the name of a file in it, after what makes it better than others: a word of the
/// query in its own name, and then a short path.
type Hit<'a> = (Reverse<bool>, usize, &'a str, &'a str);

/// The best files that `is_hit_in` their folder says yes to.
fn matching<'a, F: Fn(&str) -> bool>(
    names: &'a [Names],
    query: &Query,
    is_hit_in: impl Fn(&'a str) -> F + Sync,
) -> Vec<Hit<'a>> {
    let keep_best = |mut hits: Vec<Hit<'a>>| {
        if hits.len() > MOST_HITS {
            hits.select_nth_unstable(MOST_HITS);
            hits.truncate(MOST_HITS);
        }
        hits
    };
    let add = |mut hits: Vec<Hit<'a>>, names: &'a Names| {
        let folder = &*names.folder;
        let is_hit = is_hit_in(folder);
        let files = names.files.split('/').filter(|name| is_hit(name));
        hits.extend(files.map(|name| {
            let is_named = Reverse(query.is_partly_in(name));
            (is_named, folder.len() + name.len(), folder, name)
        }));
        keep_best(hits)
    };
    let join = |one: Vec<Hit<'a>>, two| keep_best([one, two].concat());
    names.par_iter().fold(Vec::new, add).reduce(Vec::new, join)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::scan::tests::Folder;

    #[test]
    fn what_git_tracks_is_found_and_the_rest_without_dependencies_and_build_results() {
        let folder = Folder::new();
        let write = |paths: &[&str]| paths.iter().for_each(|path| folder.write(path, ""));
        let tracked = ["api/build/cart.sh", "api/src/cart.py", "teams/web/cart.js"];
        write(&tracked);
        folder.repository("api");
        folder.repository("teams/web");
        folder.git("api", "worktree add -q .claude/worktrees/tree");
        folder.git("teams/web", "worktree add -q .claude/worktrees/tree");
        let others = ["api/.env.cart", "cart.md", "teams/cart.md"];
        write(&others);
        write(&["api/build/cart.js", "api/node_modules/cart/index.js"]);
        let names = read(folder.0.path());
        let found = |query: &str| {
            let mut paths = find(&names, &Query::new(query));
            paths.sort();
            paths
        };
        let mut all = [tracked, others].concat();
        all.sort();
        assert_eq!(found("CART"), all);
        assert_eq!(found("web js"), tracked[2..]);
        assert_eq!(
            found("src/c"),
            tracked[1..2],
            "from the folder into the name"
        );
        assert_eq!(found("apisrccart"), tracked[1..2]);
        assert_eq!(found("cartapi"), [""; 0]);
    }

    #[test]
    fn a_search_lists_files_that_no_scan_found_unless_they_are_gone() {
        let folder = Folder::new();
        folder.repository("teams/web");
        let root = folder.0.path();
        fs::remove_file(root.join("teams/web/old.txt")).unwrap();
        let mut finder = Finder::new(root.to_owned()).unwrap();
        let mut app = App::new(root.to_owned());
        let mut search = |app: &mut App| {
            app.paste("txt");
            finder.turn(app, true, Duration::from_secs(10));
            let paths: Vec<_> = app.rows.iter().map(|row| row.path.clone()).collect();
            assert_eq!(paths, ["teams/web/", "teams/web/kept.txt"]);
            assert!(!app.is_searching);
            app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
            finder.turn(app, true, Duration::ZERO);
        };
        search(&mut app);
        let kept = root.join("teams/web/kept.txt");
        fs::remove_file(&kept).unwrap();
        app.update(Vec::new(), None);
        app.paste("txt");
        assert!(app.rows.is_empty());
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        fs::write(&kept, "").unwrap();
        search(&mut app);
    }

    #[test]
    fn of_too_many_files_those_with_the_word_in_their_own_name_are_kept() {
        let folder = |folder: &str, name: &str, count| Names {
            folder: folder.to_owned(),
            files: (0..count)
                .map(|index| format!("{name}{index}"))
                .collect::<Vec<_>>()
                .join("/"),
        };
        let names = [
            folder("cart/", "a", MOST_HITS),
            folder("projects/shop/web/src/", "cart", 2),
        ];
        let paths = find(&names, &Query::new("cart"));
        assert_eq!(paths.len(), MOST_HITS);
        let named = paths.iter().filter(|path| path.starts_with("projects/"));
        assert_eq!(named.count(), 2);
    }
}
