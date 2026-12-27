use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What Git says happened to a file since the base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
}

#[derive(Debug, PartialEq)]
pub struct Changed {
    pub path: String,
    pub change: Change,
    /// Its path before a rename, or "".
    pub from: String,
}

/// Where a branch may have started, in the order they are tried.
const BASES: [&str; 5] = [
    "origin/HEAD",
    "origin/main",
    "origin/master",
    "main",
    "master",
];
const SETTINGS: [&str; 6] = [
    "-c",
    "core.quotePath=false",
    // A repository can name a program here for Git to run.
    "-c",
    "core.fsmonitor=false",
    // Several repositories are read at once, and more threads for each make all of them slower.
    "-c",
    "core.preloadIndex=false",
];

/// Git, for the repository that the folder is in.
pub fn command(folder: &Path) -> Command {
    let mut git = Command::new("git");
    git.arg("-C").arg(folder);
    // Git sets these for its hooks and aliases, and they win over the folder.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        git.env_remove(name);
    }
    git
}

/// What the command printed, or `None` when it failed.
fn run(folder: &Path, args: &[&str]) -> Option<String> {
    let output = command(folder)
        .args(SETTINGS)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        // A clone without all files would get them from its server.
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let printed = || String::from_utf8_lossy(&output.stdout).into_owned();
    output.status.success().then(printed)
}

fn line(folder: &Path, args: &[&str]) -> Option<String> {
    run(folder, args).map(|output| output.trim().to_owned())
}

/// An empty `.git` folder doesn't count. In a worktree it's a file.
pub fn is_repository(folder: &Path) -> bool {
    let git = folder.join(".git");
    git.is_file() || git.join("HEAD").exists()
}

pub fn ignores(folder: &Path) -> bool {
    run(folder, &["check-ignore", "-q", "."]).is_some()
}

/// The commit that the branch left the default one at. Without a default branch it is the last
/// commit, and without commits the tree that has no files.
pub fn base(repo: &Path) -> String {
    BASES
        .iter()
        .find_map(|branch| line(repo, &["merge-base", "HEAD", branch]))
        .or_else(|| line(repo, &["rev-parse", "--verify", "--quiet", "HEAD"]))
        .or_else(|| line(repo, &["hash-object", "-t", "tree", "/dev/null"]))
        .unwrap_or_default()
}

/// Every path that Git tracks, each with a zero byte after it.
pub fn tracked(repo: &Path) -> String {
    run(repo, &["ls-files", "-z"]).unwrap_or_default()
}

/// Every new file that Git neither tracks nor ignores, or `None` when Git can't read the
/// repository, as when it belongs to someone else.
pub fn untracked(repo: &Path) -> Option<Vec<String>> {
    let args = ["ls-files", "--others", "--exclude-standard", "-z"];
    let mut files = paths(run(repo, &args)?);
    // Another repository in this one is listed as a folder.
    files.retain(|path| !path.ends_with('/'));
    Some(files)
}

/// The folders of a repository's other worktrees.
pub fn worktrees(repo: &Path) -> Vec<PathBuf> {
    let known = fs::read_dir(repo.join(".git/worktrees"));
    let folder = |entry: DirEntry| {
        let link = fs::read_to_string(entry.path().join("gitdir")).ok()?;
        // Git can be set to write a relative path here.
        let file = fs::canonicalize(entry.path().join(link.trim())).ok()?;
        file.parent().map(Path::to_owned)
    };
    known
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(folder)
        .collect()
}

fn paths(output: String) -> Vec<String> {
    output.split_terminator('\0').map(str::to_owned).collect()
}

/// The tracked files that differ from a commit, whether that's committed or not, or `None` when Git
/// can't tell.
pub fn changed(repo: &Path, since: &str) -> Option<Vec<Changed>> {
    let diff = |renames| run(repo, &["diff", "--name-status", renames, "-z", since]);
    // Git reads the older files to find renames, and a partial clone may not have them.
    let output = diff("-M").or_else(|| diff("--no-renames"))?;
    let mut fields = paths(output).into_iter();
    let mut changed = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let change = match status.as_bytes().first() {
            Some(b'A' | b'C') => Change::Added,
            Some(b'D') => Change::Deleted,
            Some(b'R') => Change::Renamed,
            _ => Change::Modified,
        };
        let mut file = Changed {
            path,
            change,
            from: String::new(),
        };
        // A rename and a copy are followed by both names.
        if status.starts_with(['R', 'C']) {
            let from = std::mem::replace(&mut file.path, fields.next().unwrap_or_default());
            if change == Change::Renamed {
                file.from = from;
            }
        }
        changed.push(file);
    }
    Some(changed)
}

/// How a file differs from a commit, as a patch.
pub fn patch(repo: &Path, since: &str, path: &str, from: &str) -> Option<String> {
    let mut args = vec![
        // A name may have characters that mean something in a pattern.
        "--literal-pathspecs",
        "diff",
        "-M",
        "--no-ext-diff",
        "--no-textconv",
        "--color=never",
        "--submodule=short",
        since,
        "--",
        path,
    ];
    if !from.is_empty() {
        args.push(from);
    }
    run(repo, &args)
}
