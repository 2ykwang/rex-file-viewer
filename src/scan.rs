//! Finds what changed lately under a folder: what Git says differs from the base branch, and
//! recent files that Git knows nothing about.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rayon::prelude::*;
use rayon::{ThreadPool, ThreadPoolBuilder};
use unicode_normalization::UnicodeNormalization;

use crate::git::{self, Change};

/// How long a file counts as recent.
pub const RECENT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Git's own files, and what nobody looks into.
const HIDDEN: [&str; 6] = [
    ".git",
    ".DS_Store",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
];
/// More caches and build results. Reading them takes long, and nobody wrote what is in them.
const SKIPPED: [&str; 13] = [
    "dist",
    "build",
    "target",
    ".next",
    ".cache",
    "Pods",
    "DerivedData",
    ".gradle",
    ".pnpm-store",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
    ".serena",
];
const MOST_THREADS: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Relative to the root.
    pub path: String,
    /// When it was written, in milliseconds since 1970, or 0 for a file that is gone.
    pub at: u64,
    /// `None` for a file that Git knows nothing about.
    pub change: Option<Change>,
    /// Its path before a rename, relative to the repository, or "".
    pub from: String,
}

/// What was found in one place. A later part with the same source takes its place.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub source: Source,
    /// The commit that a repository's files are compared with, or "" when Git can't read it.
    pub since: String,
    pub files: Vec<Found>,
}

/// The paths are relative to the root and end in "/", and the root's own is "".
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// What differs from the base branch.
    Repository(String),
    /// Recent files that no repository has.
    Folder(String),
}

/// The repositories a scan found, and when Git last wrote to each.
#[derive(Clone, Debug, Default)]
pub struct Seen(HashMap<String, u64>);

impl Seen {
    pub fn has(&self, source: &Source) -> bool {
        match source {
            Source::Repository(path) => self.0.contains_key(path),
            Source::Folder(path) => path.is_empty() || self.0.contains_key(path),
        }
    }

    /// The innermost repository that a path is in.
    fn repository_of<'a>(&self, path: &'a str) -> Option<&'a str> {
        let mut folders = folders_of(path).rev().chain([""]);
        folders.find(|folder| self.0.contains_key(*folder))
    }

    /// The repositories that were written to, or `None` when only walking the folder can tell.
    fn written(&self, paths: &HashSet<String>) -> Option<HashSet<String>> {
        let repository = |path: &String| {
            let repo = self.repository_of(path).filter(|repo| !is_place(repo))?;
            let rest = &path[repo.len()..];
            // Git also writes to the repository that a worktree belongs to, and to new ones.
            let is_its_own = !rest.contains(".git/")
                || rest == ".git/logs/HEAD"
                || rest.starts_with(".git/refs/")
                || rest.starts_with(".git/reftable/");
            is_its_own.then(|| repo.to_owned())
        };
        paths.iter().map(repository).collect()
    }
}

/// Files that were written before this aren't recent, in milliseconds since 1970.
pub fn oldest_recent() -> u64 {
    millis(SystemTime::now()).saturating_sub(RECENT.as_millis() as u64)
}

/// Every folder that a path is in, from the outermost.
pub fn folders_of(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    let ends = path.trim_end_matches('/').match_indices('/');
    ends.map(|(end, _)| &path[..=end])
}

/// Whether files that Git ignores count too, as in the root and in repositories right in it.
pub fn is_place(repo: &str) -> bool {
    repo.matches('/').count() < 2
}

pub fn is_hidden(name: &str) -> bool {
    HIDDEN.contains(&name)
}

pub fn is_skipped(name: &str) -> bool {
    is_hidden(name) || SKIPPED.contains(&name) || name.ends_with(".egg-info")
}

/// A name on the disk as Git has it. On a Mac, Git joins the parts that "é" and Hangul may be
/// kept in, and both names lead to the same file.
pub fn name_of(name: &OsStr) -> String {
    let name = name.to_string_lossy();
    if cfg!(target_os = "macos") && !name.is_ascii() {
        return name.nfc().collect();
    }
    name.into_owned()
}

pub fn millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

pub fn modified(metadata: &Metadata) -> u64 {
    metadata.modified().map_or(0, millis)
}

/// Threads for reading many folders.
pub fn pool() -> Result<ThreadPool> {
    let threads = thread::available_parallelism().map_or(MOST_THREADS, usize::from);
    let pool = ThreadPoolBuilder::new().num_threads(threads.min(MOST_THREADS));
    Ok(pool.build()?)
}

/// Reads the folder, and hands over each part as soon as it's known.
///
/// With what the last scan saw and the paths that were written to since, only the repositories they
/// are in are read again.
///
/// Of the repositories more than one level below the root, only some are read: those that Git wrote
/// to lately, and those in `active`, as Git doesn't write anything when a file is edited.
pub fn run(
    root: &Path,
    last: Option<(&Seen, &HashSet<String>)>,
    active: &HashSet<String>,
    send: impl Fn(Part) + Sync,
) -> Result<Seen> {
    pool()?.install(|| {
        if let Some((seen, paths)) = last
            && let Some(written) = seen.written(paths)
        {
            let mut seen = seen.clone();
            for repo in &written {
                seen.0.insert(repo.clone(), last_written(&root.join(repo)));
            }
            written
                .par_iter()
                .for_each(|repo| send(repository(root, repo)));
            return Ok(seen);
        }
        let oldest = oldest_recent();
        let is_active = |repo: &str, at| is_place(repo) || at > oldest || active.contains(repo);
        let mut walked = walk(root, "", oldest, &is_active);
        // The root first, as most of the recent files wait for it, and then the latest.
        walked
            .repositories
            .sort_by_key(|(repo, at)| (!repo.is_empty(), Reverse(*at)));
        let seen = Seen(walked.repositories.iter().cloned().collect());
        // What is right in the root, and in each repository there.
        let mut loose: HashMap<String, Vec<Found>> = HashMap::new();
        for file in walked.files {
            let place = file.path.find('/').map_or("", |end| &file.path[..=end]);
            let place = if seen.0.contains_key(place) {
                place
            } else {
                ""
            };
            loose.entry(place.to_owned()).or_default().push(file);
        }
        if !seen.0.contains_key("") {
            send(folder(String::new(), loose.remove("").unwrap_or_default()));
        }
        let is_due = |repo: &str, at| {
            last.is_none_or(|(last, paths)| {
                let mut written = paths.iter().filter_map(|path| seen.repository_of(path));
                last.0.get(repo) != Some(&at) || written.any(|written| written == repo)
            })
        };
        rayon::scope_fifo(|scope| {
            for (repo, at) in walked.repositories {
                if !is_due(&repo, at) {
                    continue;
                }
                let files = is_place(&repo).then(|| loose.remove(&repo).unwrap_or_default());
                let send = &send;
                scope.spawn_fifo(move |_| {
                    let part = repository(root, &repo);
                    if let Some(files) = files {
                        send(ignored(root, &repo, files, &part));
                    }
                    send(part);
                });
            }
        });
        Ok(seen)
    })
}

fn folder(path: String, files: Vec<Found>) -> Part {
    Part {
        source: Source::Folder(path),
        since: String::new(),
        files,
    }
}

/// The recent files in a repository that aren't Git's.
fn ignored(root: &Path, repo: &str, mut files: Vec<Found>, part: &Part) -> Part {
    let mut known: HashSet<&str> = part.files.iter().map(|file| &*file.path).collect();
    let tracked = git::tracked(&root.join(repo));
    let tracked = tracked.split_terminator('\0');
    let tracked: Vec<_> = tracked.map(|path| format!("{repo}{path}")).collect();
    known.extend(tracked.iter().map(String::as_str));
    files.retain(|file| !known.contains(&*file.path));
    folder(repo.to_owned(), files)
}

fn repository(root: &Path, path: &str) -> Part {
    let repo = root.join(path);
    let since = git::base(&repo);
    let (changed, untracked) =
        rayon::join(|| git::changed(&repo, &since), || git::untracked(&repo));
    let (Some(mut changed), Some(mut untracked)) = (changed, untracked) else {
        return Part {
            source: Source::Repository(path.to_owned()),
            since: String::new(),
            files: Vec::new(),
        };
    };
    untracked.retain(|path| !path.split('/').any(is_hidden));
    // A file that was deleted and then written again is in both.
    let new: HashSet<_> = untracked.iter().collect();
    changed.retain(|file| file.change != Change::Deleted || !new.contains(&file.path));
    let mut files: Vec<_> = changed
        .into_iter()
        .map(|file| (file.path, file.change, file.from))
        .collect();
    let new = |path| (path, Change::Untracked, String::new());
    files.extend(untracked.into_iter().map(new));
    let written = |name: &str| fs::symlink_metadata(repo.join(name)).map(|file| modified(&file));
    let found = files.into_par_iter().map(|(name, change, from)| Found {
        at: match change {
            Change::Deleted => 0,
            _ => written(&name).unwrap_or(0),
        },
        path: format!("{path}{name}"),
        change: Some(change),
        from,
    });
    let files = found.collect();
    Part {
        source: Source::Repository(path.to_owned()),
        since,
        files,
    }
}

#[derive(Default)]
pub struct Walked {
    pub files: Vec<Found>,
    /// Each with the time that Git last wrote to it.
    pub repositories: Vec<(String, u64)>,
}

/// The recent files under a folder. Those in repositories are left to Git, except in the root and
/// in repositories right in it, where files that Git ignores count too.
pub fn walk(
    root: &Path,
    prefix: &str,
    oldest: u64,
    is_active: &(impl Fn(&str, u64) -> bool + Sync),
) -> Walked {
    let mut walked = Walked::default();
    let folder = root.join(prefix);
    let Ok(entries) = fs::read_dir(&folder) else {
        return walked;
    };
    let entries: Vec<_> = entries.flatten().collect();
    if entries.iter().any(|entry| entry.file_name() == ".git") && git::is_repository(&folder) {
        let mut add = |path: String| {
            let at = last_written(&root.join(&path));
            if is_active(&path, at) {
                walked.repositories.push((path, at));
            }
        };
        add(prefix.to_owned());
        if !is_place(prefix) {
            worktrees_in(root, prefix).into_iter().for_each(add);
            return walked;
        }
    }
    let mut folders = Vec::new();
    for entry in entries {
        let name = name_of(&entry.file_name());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if is_skipped(&name) {
            continue;
        }
        if kind.is_dir() {
            folders.push(format!("{prefix}{name}/"));
        } else if kind.is_file() || kind.is_symlink() && !entry.path().is_dir() {
            let at = entry.metadata().map_or(0, |file| modified(&file));
            if at >= oldest {
                walked.files.push(Found {
                    path: format!("{prefix}{name}"),
                    at,
                    change: None,
                    from: String::new(),
                });
            }
        }
    }
    let inner = folders
        .par_iter()
        .map(|folder| walk(root, folder, oldest, is_active));
    for inner in inner.collect::<Vec<_>>() {
        walked.files.extend(inner.files);
        walked.repositories.extend(inner.repositories);
    }
    walked
}

/// The worktrees of a repository that are inside it.
pub fn worktrees_in(root: &Path, repo: &str) -> Vec<String> {
    let folder = root.join(repo);
    let as_on_disk = fs::canonicalize(&folder).unwrap_or(folder);
    let trees = git::worktrees(&as_on_disk).into_iter();
    let path = |tree: PathBuf| {
        let path = tree.strip_prefix(&as_on_disk).ok()?;
        Some(format!("{repo}{}/", name_of(path.as_os_str())))
    };
    trees.filter_map(path).collect()
}

/// When Git last wrote to a repository, which nearly all work in one makes it do.
fn last_written(repo: &Path) -> u64 {
    let mut folder = repo.join(".git");
    // In a worktree it's a file that says where the folder is.
    if let Ok(link) = fs::read_to_string(&folder) {
        folder = repo.join(link.trim_start_matches("gitdir:").trim());
    }
    let at = |name| fs::metadata(folder.join(name)).map_or(0, |file| modified(&file));
    // A new repository only has the first one.
    let names = ["HEAD", "index", "logs/HEAD", "reftable/tables.list"];
    names.map(at).into_iter().max().unwrap_or(0)
}

#[cfg(test)]
pub mod tests {
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::*;

    pub struct Folder(pub TempDir);

    impl Folder {
        pub fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        pub fn write(&self, path: &str, text: &str) {
            let path = self.0.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        /// Runs Git without the settings of whoever runs the tests.
        pub fn git(&self, repo: &str, args: &str) {
            let status = git::command(&self.0.path().join(repo))
                .args(args.split(' '))
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_NAME"), "test")))
                .envs(
                    ["AUTHOR", "COMMITTER"]
                        .map(|who| (format!("GIT_{who}_EMAIL"), "test@localhost")),
                )
                .status()
                .unwrap();
            assert!(status.success(), "git {args}");
        }

        /// A repository with one commit on main, on a branch of its own.
        pub fn repository(&self, repo: &str) {
            self.write(&format!("{repo}/old.txt"), "one\ntwo\nthree\nfour\n");
            self.write(&format!("{repo}/kept.txt"), "kept\n");
            self.git(repo, "init -q -b main");
            self.git(repo, "add -A");
            self.git(repo, "commit -q -m first");
            self.git(repo, "checkout -q -b work");
        }

        fn scan(&self, last: Option<(&Seen, &[&str])>) -> (Seen, Vec<Part>) {
            self.scan_with(last, &[])
        }

        fn scan_with(&self, last: Option<(&Seen, &[&str])>, active: &[&str]) -> (Seen, Vec<Part>) {
            let parts = Mutex::new(Vec::new());
            let active = active.iter().map(|&path| path.to_owned()).collect();
            let paths = last.map(|(_, paths)| paths.iter().map(|&path| path.to_owned()).collect());
            let last = last.map(|(seen, _)| seen).zip(paths.as_ref());
            let root = fs::canonicalize(self.0.path()).unwrap();
            let send = |part| parts.lock().unwrap().push(part);
            let seen = run(&root, last, &active, send).unwrap();
            let mut parts = parts.into_inner().unwrap();
            parts.sort_by(|one, two| one.source.cmp(&two.source));
            (seen, parts)
        }
    }

    fn listed(part: &Part) -> Vec<String> {
        let line = |file: &Found| match file.change {
            Some(change) => format!("{change:?} {} {}", file.path, file.from)
                .trim_end()
                .to_owned(),
            None => file.path.clone(),
        };
        let mut lines: Vec<_> = part.files.iter().map(line).collect();
        lines.sort();
        lines
    }

    fn sources(parts: &[Part]) -> Vec<&Source> {
        parts.iter().map(|part| &part.source).collect()
    }

    #[test]
    fn a_branch_is_compared_with_where_it_left_the_main_one() {
        let folder = Folder::new();
        folder.repository("app");
        folder.git("app", "checkout -q main");
        folder.write("app/later.txt", "");
        folder.git("app", "add -A");
        folder.git("app", "commit -q -m later");
        folder.git("app", "checkout -q work");
        folder.write("app/.gitignore", "*.log\n");
        folder.git("app", "add -A");
        folder.git("app", "commit -q -m second");
        folder.git("app", "mv old.txt 새.txt");
        folder.write("app/kept.txt", "changed\n");
        folder.write("app/new [1].txt", "");
        folder.write("app/run.log", "");
        folder.write("app/node_modules/x/index.js", "");
        folder.write("notes/plan.md", "");
        let (seen, parts) = folder.scan(None);
        let app = || "app/".to_owned();
        let expected = [
            &Source::Repository(app()),
            &Source::Folder(String::new()),
            &Source::Folder(app()),
        ];
        assert_eq!(sources(&parts), expected);
        assert_eq!(
            listed(&parts[0]),
            [
                "Added app/.gitignore",
                "Modified app/kept.txt",
                "Renamed app/새.txt old.txt",
                "Untracked app/new [1].txt",
            ]
        );
        assert_eq!(listed(&parts[1]), ["notes/plan.md"]);
        assert_eq!(
            listed(&parts[2]),
            ["app/run.log"],
            "what Git ignores is still recent"
        );
        assert!(expected.iter().all(|source| seen.has(source)));
        let repo = folder.0.path().join("app");
        let patch = git::patch(&repo, &parts[0].since, "새.txt", "old.txt").unwrap();
        assert!(
            patch.contains("rename from old.txt") && !patch.contains("\n@@"),
            "{patch}"
        );
        let patch = git::patch(&repo, &parts[0].since, "kept.txt", "").unwrap();
        assert!(patch.ends_with("-kept\n+changed\n"), "{patch}");
    }

    #[test]
    fn a_deleted_file_has_no_time_and_a_repository_without_commits_is_all_new() {
        let folder = Folder::new();
        folder.repository("app");
        fs::remove_file(folder.0.path().join("app/kept.txt")).unwrap();
        for format in ["sha1", "sha256"] {
            folder.write(&format!("{format}/a.txt"), "");
            folder.git(format, &format!("init -q -b main --object-format={format}"));
            folder.git(format, "add a.txt");
            folder.write(&format!("{format}/b.txt"), "");
        }
        let (_, parts) = folder.scan(None);
        assert_eq!(listed(&parts[0]), ["Deleted app/kept.txt"]);
        assert_eq!(parts[0].files[0].at, 0);
        assert_eq!(
            listed(&parts[1]),
            ["Added sha1/a.txt", "Untracked sha1/b.txt"]
        );
        assert_eq!(
            listed(&parts[2]),
            ["Added sha256/a.txt", "Untracked sha256/b.txt"]
        );
    }

    #[test]
    fn a_file_that_git_dropped_but_is_still_there_is_listed_once() {
        let folder = Folder::new();
        folder.write("app/node_modules/x.js", "");
        folder.repository("app");
        folder.git("app", "rm -q -r --cached old.txt kept.txt node_modules");
        folder.write("app/.gitignore", "kept.txt\n");
        let (_, parts) = folder.scan(None);
        assert_eq!(
            listed(&parts[0]),
            [
                "Deleted app/kept.txt",
                "Deleted app/node_modules/x.js",
                "Untracked app/.gitignore",
                "Untracked app/old.txt",
            ]
        );
        let deleted = |file: &&Found| file.change == Some(Change::Deleted);
        assert_eq!(parts[0].files.iter().find(deleted).unwrap().at, 0);
    }

    #[test]
    fn a_clone_without_the_older_files_still_lists_what_changed() {
        let folder = Folder::new();
        folder.repository("app");
        folder.git("app", "mv old.txt new.txt");
        folder.write("app/new.txt", "one\ntwo\nthree\nfive\n");
        let old = "app/.git/objects/f3/84549cbeb481e437091320de6d1f2e15e11b4a";
        fs::remove_file(folder.0.path().join(old)).unwrap();
        let (_, parts) = folder.scan(None);
        assert_eq!(
            listed(&parts[0]),
            ["Added app/new.txt", "Deleted app/old.txt"]
        );
    }

    #[test]
    fn only_the_repositories_that_were_written_to_are_read_again() {
        let folder = Folder::new();
        folder.repository("team/one");
        folder.repository("team/two");
        folder.git("team/two", "worktree add -q .claude/worktrees/tree");
        let (seen, parts) = folder.scan(None);
        let one = Source::Repository("team/one/".to_owned());
        let two = Source::Repository("team/two/".to_owned());
        let inner = Source::Repository("team/two/.claude/worktrees/tree/".to_owned());
        assert_eq!(
            sources(&parts),
            [&one, &two, &inner, &Source::Folder(String::new())]
        );
        assert_eq!(listed(&parts[1]), [""; 0], "a worktree isn't a file");

        folder.write("team/one/new.txt", "");
        let (seen, parts) = folder.scan(Some((&seen, &["team/one/new.txt"])));
        assert_eq!(sources(&parts), [&one]);
        assert_eq!(listed(&parts[0]), ["Untracked team/one/new.txt"]);
        assert!(seen.has(&inner));

        // What is in no repository takes a walk, and so does a new repository.
        folder.write("team/plan.md", "");
        folder.repository("team/three");
        let kept = "team/two/.claude/worktrees/tree/kept.txt";
        let written = ["team/plan.md", "team/three/.git/logs/HEAD", kept];
        let (seen, parts) = folder.scan(Some((&seen, &written)));
        let three = Source::Repository("team/three/".to_owned());
        assert_eq!(
            sources(&parts),
            [&three, &inner, &Source::Folder(String::new())]
        );
        assert_eq!(listed(&parts[2]), ["team/plan.md"]);
        assert!(seen.has(&three) && seen.has(&one));
    }

    #[test]
    fn a_repository_that_git_left_alone_for_long_is_read_once_something_is_written_in_it() {
        let folder = Folder::new();
        folder.repository("team/one");
        folder.write("team/new/a.txt", "");
        folder.git("team/new", "init -q");
        let old = SystemTime::now() - RECENT * 2;
        for path in ["HEAD", "index", "logs/HEAD"] {
            let path = folder.0.path().join("team/one/.git").join(path);
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(old).unwrap();
        }
        let [one, new] = ["team/one/", "team/new/"].map(|path| Source::Repository(path.to_owned()));
        let (seen, _) = folder.scan(None);
        assert!(!seen.has(&one) && seen.has(&new));
        folder.write("team/one/new.txt", "");
        let written = Some((&seen, ["team/one/new.txt"].as_slice()));
        let (seen, parts) = folder.scan_with(written, &["team/", "team/one/"]);
        assert!(seen.has(&one));
        assert_eq!(listed(&parts[0]), ["Untracked team/one/new.txt"]);
        assert!(!folder.scan(None).0.has(&one));
    }

    #[test]
    fn a_name_in_several_parts_is_listed_once() {
        let folder = Folder::new();
        folder.repository("app");
        folder.write("app/\u{1112}\u{1161}\u{11ab}.txt", "");
        let (_, parts) = folder.scan(None);
        let count: usize = parts.iter().map(|part| part.files.len()).sum();
        assert_eq!(count, 1, "{parts:?}");
    }

    #[test]
    fn a_repository_that_git_cannot_read_is_told_apart_from_one_without_changes() {
        let folder = Folder::new();
        folder.repository("app");
        folder.write("broken/.git/HEAD", "");
        let (_, parts) = folder.scan(None);
        assert!(!parts[0].since.is_empty() && parts[0].files.is_empty());
        assert!(parts[1].since.is_empty() && parts[1].files.is_empty());
    }

    #[test]
    fn a_worktree_is_read_again_after_a_commit_in_it() {
        let folder = Folder::new();
        folder.repository("team/one");
        folder.git("team/one", "worktree add -q ../tree");
        let (seen, _) = folder.scan(None);
        let tree = Source::Repository("team/tree/".to_owned());
        assert!(seen.has(&tree));
        folder.write("team/tree/new.txt", "");
        folder.git("team/tree", "add -A");
        folder.git("team/tree", "commit -q -m third");
        let written = ["team/one/.git/worktrees/tree/logs/HEAD"];
        let (_, parts) = folder.scan(Some((&seen, &written)));
        let part = parts.iter().find(|part| part.source == tree).unwrap();
        assert_eq!(listed(part), ["Added team/tree/new.txt"]);
    }
}
